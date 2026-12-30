//! What UEFI firmware (OVMF) needs of its machine: its flash memory and the table of files it asks for.
use crate::bus::{get, Device};
use crate::hv::Machine;
use crate::mem::pages;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// The flash ends at 4 GB: first the variables, which macOS's startup settings are part of, then the code.
pub struct Flash { machine: Weak<Machine>, memory: *mut u8, size: usize, address: u64, state: Mutex<FlashState>, file: Option<PathBuf> }
unsafe impl Send for Flash {}
unsafe impl Sync for Flash {}
struct FlashState { command: u8, status: u8, mapped: bool, changed: bool }

const BLOCK: usize = 0x1000;

impl Flash {
    /// `file`: where changes are written. None: read-only.
    fn new(machine: &Arc<Machine>, content: &[u8], end: u64, file: Option<PathBuf>) -> Arc<Flash> {
        let size = content.len();
        let memory = pages(size);
        unsafe { std::ptr::copy_nonoverlapping(content.as_ptr(), memory, size); }
        let address = end - size as u64;
        machine.partition.map(address, memory, size as u64, false);
        let f = Arc::new(Flash { machine: Arc::downgrade(machine), memory, size, address, state: Mutex::new(FlashState { command: 0xff, status: 0, mapped: true, changed: false }), file });
        machine.memory.add(address, size as u64, f.clone(), 0);
        f
    }

    fn content(&self) -> &[u8] { unsafe { std::slice::from_raw_parts(self.memory, self.size) } }

    /// While its status is read, reads have to come here too.
    fn map(&self, s: &mut FlashState, on: bool) {
        if s.mapped == on { return; }
        s.mapped = on;
        let Some(m) = self.machine.upgrade() else { return };
        if on { m.partition.map(self.address, self.memory, self.size as u64, false); } else { m.partition.unmap(self.address, self.size as u64); }
    }

    /// Writes changed variables to their file, in one step.
    pub fn save(&self) {
        let content = {
            let mut s = self.state.lock().unwrap();
            if !std::mem::take(&mut s.changed) { return; }
            self.content().to_vec()
        };
        let Some(file) = &self.file else { return };
        let temp = file.with_extension("new");
        if let Err(e) = std::fs::write(&temp, content).and_then(|()| std::fs::File::options().write(true).open(&temp)?.sync_all()).and_then(|()| std::fs::rename(&temp, file)) {
            crate::note!("the Mac's startup settings can't be saved: {e}");
            self.state.lock().unwrap().changed = true;
        }
    }
}

impl Drop for Flash {
    fn drop(&mut self) { unsafe { windows_sys::Win32::System::Memory::VirtualFree(self.memory.cast(), 0, windows_sys::Win32::System::Memory::MEM_RELEASE); } }
}

// Intel's command set, as far as OVMF's driver uses it.
impl Device for Flash {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 {
        let s = self.state.lock().unwrap();
        if s.mapped { get(self.content(), offset, size) } else { s.status as u64 * 0x0101_0101_0101_0101 }
    }

    fn write(&self, _: u8, offset: u64, size: u8, value: u64) {
        if self.file.is_none() { return; }
        let mut s = self.state.lock().unwrap();
        match (s.command, value as u8) {
            (0x10 | 0x40, _) => {
                for i in 0..size as usize { if offset as usize + i < self.size { unsafe { *self.memory.add(offset as usize + i) = (value >> (i * 8)) as u8; } } }
                (s.command, s.status, s.changed) = (0x70, 0x80, true);
            }
            (0x20, 0xd0) => {
                unsafe { std::ptr::write_bytes(self.memory.add(offset as usize / BLOCK * BLOCK), 0xff, BLOCK); }
                (s.command, s.status, s.changed) = (0x70, 0x80, true);
            }
            (_, 0x50) => { (s.command, s.status) = (0x50, 0); self.map(&mut s, false); }
            (_, 0x70) => { s.command = 0x70; self.map(&mut s, false); }
            (_, command @ (0x10 | 0x20 | 0x40)) => s.command = command,
            _ => { s.command = 0xff; self.map(&mut s, true); }
        }
    }
}

/// Takes deleted entries out of the variables once they fill half of the store, as EDK2's variable format describes
/// it. Every start adds some, and a firmware that finds the store full does this itself, a byte at a time: 30 seconds.
fn tidy(v: &mut [u8]) {
    const AUTHENTICATED: [u8; 16] = [0x78, 0x2c, 0xf3, 0xaa, 0x7b, 0x94, 0x9a, 0x43, 0xa1, 0x80, 0x2e, 0x14, 0x4e, 0xc3, 0x77, 0x92];
    const HEAD: usize = 28;
    const ENTRY: usize = 60;
    let start = get(v, 48, 2) as usize;
    if v.get(40..44) != Some(b"_FVH") || v.get(start..start + 16) != Some(&AUTHENTICATED) || get(v, start as u64 + 20, 2) != 0xfe5a { return; }
    let (first, end) = (start + HEAD, start + get(v, start as u64 + 16, 4) as usize);
    if end > v.len() { return; }
    let (mut entries, mut at) = (Vec::new(), first);   // state, name with its owner, all of it
    while at + ENTRY <= end && get(v, at as u64, 2) == 0x55aa {
        let (name, data) = (get(v, at as u64 + 36, 4) as usize, get(v, at as u64 + 40, 4) as usize);
        let next = (at + ENTRY + name + data).next_multiple_of(4);
        if next > end { return; }
        entries.push((v[at + 2], at + 44..at + ENTRY + name, at..next));
        at = next;
    }
    if at - first < (end - first) / 2 { return; }
    // 0x3f: valid. 0x3e: about to be replaced, and still valid if its replacement didn't get finished.
    let valid = |s: u8, name: &std::ops::Range<usize>| s == 0x3f || s == 0x3e && !entries.iter().any(|e| e.0 == 0x3f && v[e.1.clone()] == v[name.clone()]);
    let mut kept: Vec<u8> = entries.iter().filter(|e| valid(e.0, &e.1)).flat_map(|e| v[e.2.clone()].iter().copied()).collect();
    kept.resize(end - first, 0xff);
    v[first..end].copy_from_slice(&kept);
}

/// Maps both parts of the firmware. Gives the one that keeps the variables.
pub fn load(machine: &Arc<Machine>, code: &Path, variables: &Path) -> Result<Vec<Arc<Flash>>, String> {
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("{} can't be read: {e}", p.display()));
    let (code, mut start) = (read(code)?, read(variables)?);
    if code.is_empty() || start.is_empty() || (code.len() | start.len()) % BLOCK != 0 || code.len() + start.len() > 16 << 20 { return Err("the firmware's files have an unexpected size".into()); }
    tidy(&mut start);
    let end = 1 << 32;
    Ok(vec![Flash::new(machine, &start, end - code.len() as u64, Some(variables.into())), Flash::new(machine, &code, end, None)])
}

/// The files firmware asks for, over QEMU's documented interface "fw_cfg".
pub struct Files { machine: Weak<Machine>, items: Vec<(u16, Vec<u8>)>, state: Mutex<(u16, usize, u64)> }

const FIRST_FILE: u16 = 0x20;

impl Files {
    pub const PORT: u64 = 0x510;
    pub fn new(machine: &Arc<Machine>, files: Vec<(&str, Vec<u8>)>) -> Arc<Files> {
        let mut list = (files.len() as u32).to_be_bytes().to_vec();
        let mut items = vec![(0, b"QEMU".to_vec()), (1, 3u32.to_le_bytes().to_vec()), (5, (machine.cpus as u16).to_le_bytes().to_vec()), (0x0f, (machine.cpus as u16).to_le_bytes().to_vec())];
        for (i, (name, content)) in files.into_iter().enumerate() {
            let key = FIRST_FILE + i as u16;
            list.extend((content.len() as u32).to_be_bytes());
            list.extend(key.to_be_bytes());
            list.extend([0, 0]);
            let mut field = name.as_bytes().to_vec();
            field.resize(56, 0);
            list.extend(field);
            items.push((key, content));
        }
        items.push((0x19, list));
        let f = Arc::new(Files { machine: Arc::downgrade(machine), items, state: Mutex::new((0, 0, 0)) });
        machine.ports.add(Files::PORT, 12, f.clone(), 0);
        f
    }

    fn take(&self, s: &mut (u16, usize, u64), len: usize) -> Vec<u8> {
        let item = self.items.iter().find(|i| i.0 == s.0).map_or(&[][..], |i| &i.1);
        let from = s.1.min(item.len());
        let mut part = item[from..(from + len).min(item.len())].to_vec();
        part.resize(len, 0);
        s.1 = from + len;
        part
    }

    /// Carries out the request at this address in the VM's memory.
    fn transfer(&self, s: &mut (u16, usize, u64), at: u64) {
        const ERROR: u32 = 1;
        let Some(m) = self.machine.upgrade() else { return };
        let request = m.ram.bytes::<16>(at);
        let word = |i: usize| u32::from_be_bytes(request[i..i + 4].try_into().unwrap());
        let (control, len, address) = (word(0), word(4) as usize, (word(8) as u64) << 32 | word(12) as u64);
        if control & 8 != 0 { *s = ((control >> 16) as u16, 0, s.2); }
        let mut result = 0;
        if control & 2 != 0 {
            if m.ram.at(address, len as u64).is_none() { result = ERROR; } else { let part = self.take(s, len); m.ram.write(address, &part); }
        } else if control & 4 != 0 { s.1 = s.1.saturating_add(len);
        } else if control & 16 != 0 { result = ERROR; }
        m.ram.write(at, &u32::to_be_bytes(result));
    }
}

impl Device for Files {
    fn read(&self, _: u8, offset: u64, size: u8) -> u64 {
        let mut s = self.state.lock().unwrap();
        match offset {
            1 => self.take(&mut s, 1)[0] as u64,
            4.. => get(b"QEMU CFG", offset - 4, size),
            _ => 0,
        }
    }
    fn write(&self, _: u8, offset: u64, size: u8, value: u64) {
        let mut s = self.state.lock().unwrap();
        match (offset, size) {
            (0, 2) => *s = (value as u16, 0, s.2),
            (4, 4) => s.2 = (value as u32).swap_bytes() as u64,
            (8, 4) => { let at = s.2 << 32 | (value as u32).swap_bytes() as u64; s.2 = 0; self.transfer(&mut s, at); }
            _ => {}
        }
    }
}

/// The map of the VM's memory.
pub fn memory_map(machine: &Machine) -> Vec<u8> {
    machine.ram.blocks().iter().flat_map(|&(start, _, size)| [start.to_le_bytes(), size.to_le_bytes()].concat().into_iter().chain(1u32.to_le_bytes())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidies_a_full_store_of_variables() {
        let entry = |state: u8, name: &str, data: &[u8]| {
            let name: Vec<u8> = name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
            let mut e = vec![0u8; 60];
            e[..3].copy_from_slice(&[0xaa, 0x55, state]);
            e[36..40].copy_from_slice(&(name.len() as u32).to_le_bytes());
            e[40..44].copy_from_slice(&(data.len() as u32).to_le_bytes());
            e.extend(name);
            e.extend(data);
            e.resize(e.len().next_multiple_of(4), 0xff);
            e
        };
        let store = |entries: &[Vec<u8>]| {
            let mut v = vec![0u8; 72];
            v[40..44].copy_from_slice(b"_FVH");
            v[48] = 72;
            v.extend([0x78, 0x2c, 0xf3, 0xaa, 0x7b, 0x94, 0x9a, 0x43, 0xa1, 0x80, 0x2e, 0x14, 0x4e, 0xc3, 0x77, 0x92]);
            v.extend(1000u32.to_le_bytes());
            v.extend([0x5a, 0xfe, 0, 0, 0, 0, 0, 0]);
            v.extend(entries.concat());
            v.resize(1072, 0xff);
            v.extend([1; 100]);   // what comes after the store
            v
        };
        let (a, b, c) = (entry(0x3f, "a", b"new"), entry(0x3e, "b", b"only"), entry(0x3f, "c", &[7; 200]));
        let mut v = store(&[entry(0x3c, "a", b"old"), entry(0x3e, "a", b"older"), b.clone(), a.clone(), entry(0x3d, "c", &[6; 200]), c.clone()]);
        tidy(&mut v);
        assert!(v == store(&[b, a.clone(), c]));
        // Less than half full, or something else.
        for mut v in [store(&[entry(0x3c, "a", b"old"), a]), vec![0xff; 0x1000], vec![0; 10]] { let before = v.clone(); tidy(&mut v); assert!(v == before); }
    }
}
