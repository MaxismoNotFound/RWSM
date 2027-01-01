//! English is the source; the other languages translate its strings (packaging/i18n: keys.json has the
//! English texts and zh.json the Chinese ones; <language>.txt has "N|text" lines, and "dN|text" for texts with a value in them).
//! The window and the service's own dialogs use it.
use crate::win::{self, wide};
use serde_json::Value;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::LazyLock;
use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};

pub const LANGS: [(&str, &str); 13] = [
    ("en", "English"), ("zh-CN", "简体中文"), ("hr", "Hrvatski"), ("de", "Deutsch"), ("es", "Español"), ("fr", "Français"),
    ("it", "Italiano"), ("pt-BR", "Português (Brasil)"), ("pl", "Polski"), ("ru", "Русский"), ("ja", "日本語"), ("ko", "한국어"),
    ("tr", "Türkçe"),
];

macro_rules! table { ($f:literal) => { include_str!(concat!("../../../packaging/i18n/", $f)) } }
const TXT: [(&str, &str); 11] = [
    ("hr", table!("hr.txt")), ("de", table!("de.txt")), ("es", table!("es.txt")), ("fr", table!("fr.txt")), ("it", table!("it.txt")),
    ("pt-BR", table!("pt-BR.txt")), ("pl", table!("pl.txt")), ("ru", table!("ru.txt")), ("ja", table!("ja.txt")),
    ("ko", table!("ko.txt")), ("tr", table!("tr.txt")),
];

/// Splits a segment list: each part is translated on its own.
pub const SEP: char = '\u{1f}';

struct Pattern { prefix: String, digits: bool, suffix: String }

struct Tables {
    patterns: Vec<Pattern>,
    langs: HashMap<&'static str, (HashMap<String, String>, Vec<String>)>,
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let keys: Vec<String> = serde_json::from_str(table!("keys.json")).expect("keys.json");
    let zh: Value = serde_json::from_str(table!("zh.json")).expect("zh.json");
    let strings = |v: &Value| -> Vec<String> { v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect() };
    let mut langs = HashMap::new();
    let zh_map = zh["zh"].as_object().unwrap().iter().map(|(k, v)| (k.trim().to_string(), v.as_str().unwrap().trim().to_string())).collect();
    langs.insert("zh-CN", (zh_map, strings(&zh["zhd"])));
    let patterns: Vec<Pattern> = strings(&zh["pats"]).iter().map(|p| pattern(p)).collect();
    for (code, text) in TXT {
        let mut map = HashMap::new();
        let mut dynamic = vec![String::new(); patterns.len()];
        for (n, t) in text.lines().filter_map(|l| l.split_once('|')) {
            match n.strip_prefix('d') {
                Some(d) => dynamic[d.parse::<usize>().unwrap()] = t.to_string(),
                None => { map.insert(keys[n.parse::<usize>().unwrap()].trim().to_string(), t.trim().to_string()); }
            }
        }
        langs.insert(code, (map, dynamic));
    }
    Tables { patterns, langs }
});

/// "^prefix(group)suffix$": the only form the tables use. A group is digits (\d+) or any text.
fn pattern(p: &str) -> Pattern {
    let p = p.trim_start_matches('^').trim_end_matches('$');
    let (open, close) = (p.find('(').unwrap(), p.rfind(')').unwrap());
    Pattern { prefix: p[..open].replace('\\', ""), digits: p[open..close].contains("\\d"), suffix: p[close + 1..].replace('\\', "") }
}

fn translate(lang: &str, text: &str) -> String {
    let Some((map, dynamic)) = TABLES.langs.get(lang) else { return text.to_string() };
    let body = text.trim();
    let translated = map.get(body).cloned().or_else(|| {
        TABLES.patterns.iter().zip(dynamic).find_map(|(p, d)| {
            let value = body.strip_prefix(p.prefix.as_str())?.strip_suffix(p.suffix.as_str())?;
            let fits = !value.is_empty() && (!p.digits || value.bytes().all(|b| b.is_ascii_digit()));
            fits.then(|| d.replace("$1", value))
        })
    });
    match translated {
        Some(t) if !body.is_empty() => text.replacen(body, &t, 1),   // the spaces around it stay
        _ => text.to_string(),
    }
}

thread_local!(static LOCALE: Cell<usize> = const { Cell::new(0) });

pub fn tr(text: &str) -> String {
    let lang = LANGS[LOCALE.get()].0;
    text.split(SEP).map(|t| translate(lang, t)).collect()
}

pub fn locale() -> usize { LOCALE.get() }
pub fn set_locale(index: usize) { LOCALE.set(index); }

/// This thread speaks what was picked in the window, else what Windows speaks.
pub fn use_users_language() {
    let saved = win::reg_string(HKEY_CURRENT_USER, "Software\\RWSM", "Language").unwrap_or_default();
    set_locale(choose(&saved, &windows_languages()));
}

/// The window's language, once picked there.
pub fn save_language(code: &str) {
    let value = wide(code);
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, wide("Software\\RWSM").as_ptr(), wide("Language").as_ptr(), REG_SZ,
                        value.as_ptr() as _, (value.len() * 2) as u32);
    }
}

fn windows_languages() -> Vec<String> {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
    let (mut count, mut len, mut buf) = (0, 512u32, [0u16; 512]);
    let ok = unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buf.as_mut_ptr(), &mut len) };
    if ok == 0 { return Vec::new(); }
    String::from_utf16_lossy(&buf).split('\0').filter(|s| !s.is_empty()).map(String::from).collect()
}

/// The saved choice, else Windows' display languages in order: exact (pt-BR), then by language
/// (de-AT -> de, zh-TW -> zh-CN, pt-PT -> pt-BR), else English.
pub fn choose(saved: &str, wanted: &[String]) -> usize {
    let base = |s: &str| s.split('-').next().unwrap_or("").to_ascii_lowercase();
    LANGS.iter().position(|l| l.0 == saved)
        .or_else(|| wanted.iter().find_map(|tag| {
            LANGS.iter().position(|l| l.0.eq_ignore_ascii_case(tag)).or_else(|| LANGS.iter().position(|l| base(l.0) == base(tag)))
        }))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_is_complete() {
        let keys: Vec<String> = serde_json::from_str(table!("keys.json")).unwrap();
        for (code, _) in &LANGS[1..] {
            let (map, dynamic) = &TABLES.langs[code];
            for key in keys.iter().filter(|k| LANGS.iter().all(|l| l.1 != *k)) {   // a language's name is its own
                assert!(map.contains_key(key.trim()), "{code} lacks {key:?}");
            }
            assert!(dynamic.iter().all(|d| d.contains("$1")), "{code} lacks a text with a value");
        }
    }

    #[test]
    fn translates_whole_texts_and_values() {
        assert_eq!(translate("de", "System Settings"), "Systemeinstellungen");
        assert_eq!(translate("de", "Uninstalled X.Y."), TABLES.langs["de"].1[5].replace("$1", "X.Y"));
        assert_eq!(translate("zh-CN", "38 apps"), "38 个应用");
        assert_eq!(translate("zh-CN", "many apps"), "many apps");
        assert_eq!(translate("de", "not a key"), "not a key");
        assert_eq!(translate("en", "Settings"), "Settings");
        assert_eq!(translate("de", ""), "");
    }

    #[test]
    fn chooses_the_language() {
        let w = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(LANGS[choose("ja", &w(&["de-DE"]))].0, "ja");
        assert_eq!(LANGS[choose("", &w(&["nl-NL", "pt-PT"]))].0, "pt-BR");
        assert_eq!(LANGS[choose("xx", &w(&["zh-TW"]))].0, "zh-CN");
        assert_eq!(LANGS[choose("", &[])].0, "en");
    }
}
