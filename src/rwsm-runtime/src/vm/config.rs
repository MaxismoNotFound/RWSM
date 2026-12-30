//! vm.toml, the one definition of the VM. Lines RWSM doesn't know, comments and their order stay.
use std::fs;
use std::io::Write;
use std::path::Path;
use toml_edit::{Array, DocumentMut, Item, Table, Value};

pub struct Toml(DocumentMut);

impl Toml {
    pub fn parse(text: &str) -> Result<Toml, String> { text.parse().map(Toml).map_err(|e| format!("vm.toml can't be read: {e}")) }

    pub fn read(vm_dir: &Path) -> Result<Toml, String> {
        Toml::parse(&fs::read_to_string(vm_dir.join("vm.toml")).map_err(|e| format!("vm.toml can't be read: {e}"))?)
    }

    /// `table` "" is what stands before the first table.
    fn item(&self, table: &str, key: &str) -> Option<&Item> { if table.is_empty() { self.0.get(key) } else { self.0.get(table)?.get(key) } }

    pub fn text(&self, table: &str, key: &str) -> Option<&str> { self.item(table, key)?.as_str().filter(|t| !t.is_empty()) }
    pub fn number(&self, table: &str, key: &str) -> Option<u64> { self.item(table, key)?.as_integer()?.try_into().ok() }
    pub fn flag(&self, table: &str, key: &str, missing: bool) -> bool { self.item(table, key).and_then(Item::as_bool).unwrap_or(missing) }

    pub fn has(&self, table: &str) -> bool { self.0.contains_key(table) }

    pub fn list(&self, table: &str, key: &str) -> Vec<&str> {
        self.item(table, key).and_then(Item::as_array).into_iter().flatten().filter_map(Value::as_str).collect()
    }

    pub fn set(&mut self, table: &str, key: &str, value: impl Into<Value>) {
        let mut value = value.into();
        let table: &mut dyn toml_edit::TableLike = if table.is_empty() { self.0.as_table_mut() } else {
            let item = self.0.entry(table).or_insert_with(|| Item::Table(Table::new()));
            if !item.is_table_like() { *item = Item::Table(Table::new()); }
            item.as_table_like_mut().expect("made above")
        };
        // What stands around the old value: a comment after it.
        if let Some(old) = table.get(key).and_then(Item::as_value) { *value.decor_mut() = old.decor().clone(); }
        table.insert(key, Item::Value(value));
    }

    pub fn set_list(&mut self, table: &str, key: &str, values: &[String]) {
        let mut list: Array = values.iter().map(String::as_str).collect();
        for value in list.iter_mut() { value.decor_mut().set_prefix("\n    "); }
        if !values.is_empty() { list.set_trailing_comma(true); list.set_trailing("\n"); }
        self.set(table, key, list);
    }

    pub fn remove(&mut self, table: &str, key: &str) {
        if let Some(table) = self.0.get_mut(table).and_then(Item::as_table_like_mut) { table.remove(key); }
    }

    /// Replaces the file in one step: a crash leaves the old one or the new one.
    pub fn save(&self, vm_dir: &Path) -> Result<(), String> {
        let temp = vm_dir.join("vm.toml.tmp");
        let write = || {
            let mut file = fs::File::create(&temp)?;
            file.write_all(self.0.to_string().as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, vm_dir.join("vm.toml"))
        };
        write().map_err(|e| format!("vm.toml can't be written: {e}"))
    }
}

/// Reads vm.toml, changes it and writes it.
pub fn change(vm_dir: &Path, edit: impl FnOnce(&mut Toml)) -> Result<(), String> {
    let mut toml = Toml::read(vm_dir)?;
    edit(&mut toml);
    toml.save(vm_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics;

    #[test]
    fn changes_only_what_it_is_told() {
        let dir = std::env::temp_dir().join(format!("rwsm-toml-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let old = "# mine\nname = \"x\"\ncpus = 6 # cores\nextra_args = []\nunknown = 1\n\n[q35]\ninstaller = 'C:\\a b\\i.img'\nopencore = \"opencore.qcow2\"\n";
        fs::write(dir.join("vm.toml"), old).unwrap();
        change(&dir, |_| ()).unwrap();
        assert_eq!(fs::read_to_string(dir.join("vm.toml")).unwrap(), old);

        let args = vec!["-qmp".to_string(), "unix:C:/a,,b/qmp.sock,server=on".into()];
        change(&dir, |t| {
            assert_eq!(t.text("q35", "installer"), Some("C:\\a b\\i.img"));
            t.set("", "cpus", 8);
            t.set_list("", "extra_args", &args);
            t.remove("q35", "installer");
            t.set("logs", "enabled", true);
            t.set("extra_env", "X", "0");
        }).unwrap();
        let text = fs::read_to_string(dir.join("vm.toml")).unwrap();
        let toml = Toml::parse(&text).unwrap();
        assert_eq!((toml.number("", "cpus"), toml.list("", "extra_args"), toml.text("q35", "installer")), (Some(8), args.iter().map(String::as_str).collect(), None));
        assert_eq!((toml.flag("logs", "enabled", false), toml.text("extra_env", "X")), (true, Some("0")));
        assert!(text.starts_with("# mine\nname = \"x\"\ncpus = 8 # cores\n") && text.contains("unknown = 1\n"), "{text}");
        // The other code reads it line by line.
        assert!(text.contains("X = \"0\"") && graphics::toml_text(&text, "q35", "opencore") == Some("opencore.qcow2"), "{text}");
        fs::remove_dir_all(dir).unwrap();
    }
}
