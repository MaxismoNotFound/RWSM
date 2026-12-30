//! Finds, in a version of Apple's Metal driver for virtual Macs that RWSM's kernel extension doesn't know, the places that the extension has to change.
//! rwsm-kext's patch.rs says what changes and why. Each place follows from the file's own tables: method lists, imports, unused bytes. When one isn't
//! as expected nothing is changed, and macOS runs with compatible graphics.
//! Sources: Apple's mach-o/loader.h, mach-o/fixup-chains.h and objc4's published layout of classes and method lists; docs/rust-vm-engine-gpu.md.

#[path = "../../rwsm-kext/src/patch.rs"]
#[allow(dead_code)]
mod patch;
use crate::graphics::{Driver, Fault, COMPATIBLE, GPU};
use crate::log::Level;
use crate::runtime::Runtime;
use crate::{net, paths, ssh, VERSION};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use patch::{Places, Version, PAGE, SPARE, VERSIONS};

/// Where macOS keeps it.
pub const FILE: &str = "/System/Library/Extensions/AppleParavirtGPUMetal.bundle/Contents/MacOS/AppleParavirtGPUMetal";
const SPARE_LEN: usize = size_of::<Version>();

#[derive(Clone)]
struct Section { name: String, address: u64, size: u64, first: u32, each: u32 }
struct Segment { name: String, address: u64, size: u64, place: u64, stored: u64, sections: Vec<Section> }
struct Program<'a> { b: &'a [u8], segments: Vec<Segment>, fixups: (usize, usize), symbols: (usize, usize), names: (usize, usize), indirect: (usize, usize), signature: (usize, usize) }

fn part(b: &[u8], at: usize, len: usize) -> Option<&[u8]> { b.get(at..at.checked_add(len)?) }
fn u32_at(b: &[u8], at: usize) -> Option<u32> { Some(u32::from_le_bytes(part(b, at, 4)?.try_into().unwrap())) }
fn u64_at(b: &[u8], at: usize) -> Option<u64> { Some(u64::from_le_bytes(part(b, at, 8)?.try_into().unwrap())) }
/// Signatures and the file with several programs have the high byte first.
fn big_at(b: &[u8], at: usize) -> Option<usize> { Some(u32::from_be_bytes(part(b, at, 4)?.try_into().unwrap()) as usize) }
fn text_at(b: &[u8], at: usize) -> Option<&[u8]> { b.get(at..)?.split(|c| *c == 0).next() }
fn name16(b: &[u8]) -> String { String::from_utf8_lossy(b).trim_end_matches('\0').into() }

impl<'a> Program<'a> {
    fn read(b: &'a [u8]) -> Option<Program<'a>> {
        if u32_at(b, 0)? != 0xfeed_facf { return None; }
        let mut p = Program { b, segments: Vec::new(), fixups: (0, 0), symbols: (0, 0), names: (0, 0), indirect: (0, 0), signature: (0, 0) };
        let mut at = 32;
        for _ in 0..u32_at(b, 16)? {
            let size = u32_at(b, at + 4)? as usize;
            if size < 8 { return None; }
            let c = part(b, at, size)?;
            at += size;
            let pair = |n| Some((u32_at(c, n)? as usize, u32_at(c, n + 4)? as usize));
            match u32_at(c, 0)? {
                0x19 => {
                    let sections = (0..u32_at(c, 64)? as usize).map(|n| {
                        let s = part(c, 72 + 80 * n, 80)?;
                        Some(Section { name: name16(&s[..16]), address: u64_at(s, 32)?, size: u64_at(s, 40)?, first: u32_at(s, 68)?, each: u32_at(s, 72)? })
                    }).collect::<Option<Vec<_>>>()?;
                    p.segments.push(Segment { name: name16(part(c, 8, 16)?), address: u64_at(c, 24)?, size: u64_at(c, 32)?, place: u64_at(c, 40)?, stored: u64_at(c, 48)?, sections });
                }
                0x2 => (p.symbols, p.names) = (pair(8)?, pair(16)?),
                0xb => p.indirect = pair(56)?,
                0x1d => p.signature = pair(8)?,
                0x8000_0034 => p.fixups = pair(8)?,
                _ => {}
            }
        }
        Some(p)
    }

    fn segment(&self, name: &str) -> Option<&Segment> { self.segments.iter().find(|s| s.name == name) }
    fn section(&self, name: &str) -> Option<&Section> { self.segments.iter().flat_map(|s| &s.sections).find(|s| s.name == name) }
    /// The place in the file of an address.
    fn place(&self, address: u64) -> Option<usize> {
        let s = self.segments.iter().find(|s| address >= s.address && address - s.address < s.stored)?;
        Some((s.place + (address - s.address)) as usize)
    }
    fn text(&self, address: u64) -> Option<&[u8]> { text_at(self.b, self.place(address)?) }
    /// An address that is stored in the data: the upper bits lead to the next one and say whether it is an import.
    fn pointer(&self, address: u64) -> Option<u64> { u64_at(self.b, self.place(address)?).filter(|v| v >> 63 == 0).map(|v| v & 0xf_ffff_ffff) }
    /// A distance from its own place.
    fn distance(&self, address: u64) -> Option<u64> { Some(address.wrapping_add_signed(u32_at(self.b, self.place(address)?)? as i32 as i64)) }

    /// The entries (address, selector's name) of every class's own methods.
    fn methods(&self) -> Option<Vec<(u64, Vec<u8>)>> {
        let (list, mut all) = (self.section("__objc_classlist")?, Vec::new());
        for n in 0..list.size / 8 {
            let class = self.pointer(list.address + 8 * n)?;
            for about in [Some(class), self.pointer(class)].into_iter().flatten() {   // the class, and what holds its class methods
                let about = self.pointer(about + 32)? & !7;
                let methods = self.pointer(about + 32)?;
                if methods == 0 { continue; }
                let at = self.place(methods)?;
                let (flags, count) = (u32_at(self.b, at)?, u32_at(self.b, at + 4)?);
                if flags >> 31 == 0 || flags & 0xfffc != 12 { return None; }   // three distances for each
                for entry in (0..count as u64).map(|n| methods + 8 + 12 * n) { all.push((entry, self.text(self.pointer(self.distance(entry)?)?)?.to_vec())); }
            }
        }
        Some(all)
    }

    /// What the program's code calls to reach an import.
    fn stub(&self, name: &[u8]) -> Option<u64> {
        let s = self.section("__stubs")?;
        if s.each == 0 { return None; }
        (0..s.size / s.each as u64).find(|n| (|| {
            let number = s.first as usize + *n as usize;
            let symbol = u32_at(self.b, self.indirect.0 + 4 * (number < self.indirect.1).then_some(number)?)? as usize;
            let entry = self.symbols.0 + 16 * (symbol < self.symbols.1).then_some(symbol)?;
            Some(text_at(self.b, self.names.0 + u32_at(self.b, entry)? as usize)? == name)
        })() == Some(true)).map(|n| s.address + n * s.each as u64)
    }

    /// Where an import's name stands, and the number of the library it is from.
    fn import(&self, name: &[u8]) -> Option<(usize, u8)> {
        let f = part(self.b, self.fixups.0, self.fixups.1)?;
        let [list, names, count, form] = [8, 12, 16, 20].map(|n| u32_at(f, n));
        let step = match form? { 1 => 4, 2 => 8, _ => return None };
        let mut found = (0..count? as usize).filter_map(|n| {
            let entry = u32_at(f, list? as usize + step * n)?;
            let at = names? as usize + (entry >> 9) as usize;
            (text_at(f, at)? == name).then_some((self.fixups.0 + at, entry as u8))
        });
        found.next().filter(|_| found.next().is_none())
    }

    /// The name and the hash that the kernel knows the file by: the start of its strongest list of hashes, hashed.
    fn hash(&self) -> Option<[u8; 20]> {
        let s = part(self.b, self.signature.0, self.signature.1)?;
        if big_at(s, 0)? != 0xfade_0cc0 { return None; }
        let mut found = None;
        for n in 0..big_at(s, 8)? {
            let (kind, at) = (big_at(s, 12 + 8 * n)?, big_at(s, 16 + 8 * n)?);
            if kind != 0 && kind >> 4 != 0x100 { continue; }
            let list = part(s, at, big_at(s, at + 4)?)?;
            match list.get(37)? { 2 => found = Some(list), 1 | 3 => {} _ => return None }
        }
        let list = found?;
        if text_at(list, big_at(list, 20)?)? != patch::NAME { return None; }
        net::sha256(list)[..20].try_into().ok()
    }

    fn places(&self, slice: u64) -> Result<Option<Places>, &'static str> {
        let methods = self.methods().ok_or("its method lists have another form")?;
        if methods.iter().any(|m| m.1 == b"targetDeviceArchitecture") { return Ok(None); }
        let mut given: Vec<_> = methods.iter().filter(|m| m.1 == b"supportsFunctionPointersFromRender").collect();
        let (Some((entry, _)), true) = (given.pop(), given.is_empty()) else { return Err("the method that gives its entry isn't there once") };
        // The class above says no too. Only then is nothing lost: push rbp; mov rbp, rsp; xor eax, eax; pop rbp; ret.
        let old = self.distance(entry + 8).and_then(|a| part(self.b, self.place(a)?, 8));
        if old != Some(&[0x55, 0x48, 0x89, 0xe5, 0x31, 0xc0, 0x5d, 0xc3]) { return Err("the method that gives its entry does something"); }

        let selectors = self.section("__objc_selrefs").ok_or("it has no selectors")?;
        let selector = (0..selectors.size / 8).map(|n| selectors.address + 8 * n).find(|a| self.pointer(*a).and_then(|a| self.text(a)) == Some(b"targetDeviceArchitecture")).ok_or("the selector is missing")?;
        let types = self.section("__objc_methtype").ok_or("it has no types")?;
        let all = self.place(types.address).and_then(|at| part(self.b, at, types.size as usize)).ok_or("its types are missing")?;
        let types = types.address + all.windows(9).position(|w| w == b"\0@16@0:8\0").ok_or("the type is missing")? as u64 + 1;

        let end = |s: &Segment| s.sections.iter().map(|s| s.address + s.size).max().unwrap_or(s.address);
        let text = self.segment("__TEXT").filter(|s| s.address == 0 && s.place == 0 && s.stored == s.size).ok_or("its code is somewhere else")?;
        let code = end(text).next_multiple_of(16);
        let class = (code + 69).next_multiple_of(16);
        if class + 28 > text.size || part(self.b, code as usize, (text.size - code) as usize).is_none_or(|b| b.iter().any(|b| *b != 0)) { return Err("no room after its code"); }
        let data = self.segment("__DATA").ok_or("it has no data")?;
        let kept = data.address + data.size - 8;
        if data.stored != data.size || end(data) > kept || u64_at(self.b, (data.place + data.size - 8) as usize) != Some(0) { return Err("no room after its data"); }

        let (import, library) = self.import(b"_objc_enumerationMutation").ok_or("the import that gives its name is missing")?;
        let stubs = [&b"_objc_enumerationMutation"[..], b"_objc_alloc_init"].map(|n| self.stub(n));
        let ([Some(get_class), Some(alloc_init)], Some((_, same))) = (stubs, self.import(b"_objc_alloc_init")) else { return Err("a call it needs is missing") };
        if library != same { return Err("the imports are from two libraries"); }
        Ok(Some(Places { slice, entry: *entry, selector, types, code, class, kept, import: import as u64, get_class, alloc_init }))
    }
}

/// What the extension has to know about this file. None: it knows it already.
pub fn entry(file: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let slice = if big_at(file, 0) == Some(0xcafe_babe) {
        (0..big_at(file, 4).unwrap_or(0).min(16)).map(|n| 8 + 20 * n).find(|at| big_at(file, *at) == Some(0x0100_0007)).and_then(|at| Some((big_at(file, at + 8)?, big_at(file, at + 12)?)))
    } else { Some((0, file.len())) };
    let (at, b) = slice.and_then(|(at, len)| Some((at as u64, part(file, at, len)?))).ok_or("it has no part for Intel")?;
    if at % PAGE != 0 { return Err("its part for Intel starts inside a page".into()); }
    let p = Program::read(b).ok_or("it isn't a program that RWSM can read")?;
    let hash = p.hash().ok_or("its signature isn't as expected")?;
    if VERSIONS.iter().any(|v| v.hash == hash) { return Ok(None); }
    let v = match p.places(at)? { Some(places) => patch::version(hash, &places), None => patch::answers(hash, at) };
    let mut out = v.hash.to_vec();
    out.resize(24, 0);
    for e in &v.edits { out.extend(e.at.to_le_bytes()); out.extend(e.len.to_le_bytes()); out.extend(e.bytes); }
    Ok(Some(out))
}

/// Puts such an entry into the extension's program.
pub fn fill(extension: &mut [u8], entry: &[u8]) -> bool {
    let Some(at) = extension.windows(SPARE.len()).position(|w| w == SPARE).map(|at| at + SPARE.len()) else { return false };
    match extension.get_mut(at..at + SPARE_LEN) { Some(to) if entry.len() == SPARE_LEN => { to.copy_from_slice(entry); true } _ => false }
}

/// What `Fitting::look` did to macOS.
#[derive(Debug, PartialEq)]
pub enum Done { Nothing, Restarted, GaveUp }

/// Whether Metal in macOS gets the answer now; "no" if not. Each program that needs it ends without it.
const WORKS: &str = r#"osascript -l JavaScript -e "ObjC.import('Metal'); ObjC.bindFunction('MTLCreateSystemDefaultDevice',['id',[]]); $.MTLCreateSystemDefaultDevice().targetDeviceArchitecture.className.js" || echo no"#;
const SOON: Duration = Duration::from_secs(20);

/// What the extension's spare entry holds.
pub fn entry_file(root: &std::path::Path) -> PathBuf { paths::config(root, "metal-driver") }

/// Gets macOS a picture again after an update that brought a Metal driver which the extension doesn't know: with it on the GPU the whole screen stays
/// dark. The new places are looked for once and tried; when that fails macOS gets compatible graphics, and the GPU back when RWSM or macOS is a newer one.
#[derive(Default)]
pub struct Fitting { settled: u32, reachable: Option<Instant> }

impl Fitting {
    /// Every few seconds while macOS runs. `idle`: macOS may restart although it works.
    pub fn look(&mut self, vm: &Runtime, idle: bool) -> Done {
        let pid = vm.pid();
        if pid == 0 || pid == self.settled { self.reachable = None; return Done::Nothing; }
        let (root, on_gpu, driver, own) = (vm.root(), vm.graphics() == GPU, vm.metal_driver(), entry_file(vm.root()));
        let waits = !on_gpu && paths::saved(root, "graphics-fallback.json")["reason"] == Fault::UnknownDriver.name();
        if (on_gpu && driver == Some(Driver::Known) && !own.exists()) || !(on_gpu || waits) { self.settled = pid; return Done::Nothing; }
        let build = ssh::text(root, "sw_vers -buildVersion", SOON).trim().to_string();
        if build.is_empty() { self.reachable = None; return Done::Nothing; }   // macOS isn't up yet
        let reachable = *self.reachable.get_or_insert_with(Instant::now);
        let (tried, now) = (paths::config(root, "metal-driver-tried"), format!("{VERSION} {build}"));

        let why = if !on_gpu {
            if fs::read_to_string(&tried).is_ok_and(|t| t == now) { self.settled = pid; return Done::Nothing; }
            if !idle { return Done::Nothing; }
            match self.prepare(vm) {
                Ok(_) => return self.restart(vm, GPU),
                Err(why) => { let _ = fs::write(tried, now); self.settled = pid; vm.note(Level::Warn, "graphics", &format!("graphics: macOS's Metal driver still can't be used: {why}")); return Done::Nothing; }
            }
        } else {
            match driver {
                Some(Driver::Known) => match ssh::text(root, WORKS, SOON).trim() {
                    "MTLTargetDeviceArchitecture" => { self.settled = pid; return Done::Nothing; }
                    "no" => "the places found in it don't help".into(),
                    _ => return Done::Nothing,   // no answer: asked again
                },
                Some(Driver::OtherKernel) => "the extension doesn't fit macOS's kernel".into(),
                Some(Driver::Unknown) => match self.prepare(vm) {
                    Ok(true) => return self.restart(vm, GPU),
                    Ok(false) => "the extension doesn't use the places found in it".into(),
                    Err(why) => why,
                },
                None if reachable.elapsed() < Duration::from_secs(60) => return Done::Nothing,
                None => "the extension didn't start".to_string(),
            }
        };
        vm.note(Level::Error, "graphics", &format!("graphics: macOS's Metal driver can't be used: {why}"));
        let _ = fs::write(tried, now);
        self.restart(vm, COMPATIBLE)
    }

    /// Fills the spare entry for the driver that macOS has. True: it's another one than before.
    fn prepare(&self, vm: &Runtime) -> Result<bool, String> {
        let copy = vm.vm_dir().join("metal-driver.tmp");
        let file = ssh::copy_out(vm.root(), FILE, &copy).then(|| fs::read(&copy).ok()).flatten();
        let _ = fs::remove_file(&copy);
        let own = entry_file(vm.root());
        let Some(entry) = entry(&file.ok_or("it couldn't be read")?)? else { return Ok(fs::remove_file(own).is_ok()) };
        if fs::read(&own).is_ok_and(|old| old == entry) { return Ok(false); }
        fs::write(own, entry).map_err(|e| format!("its places couldn't be saved: {e}"))?;
        vm.note(Level::Info, "graphics", "graphics: macOS has a new Metal driver; RWSM found the places to change in it");
        Ok(true)
    }

    fn restart(&mut self, vm: &Runtime, graphics: &str) -> Done {
        self.reachable = None;
        let stop = || { let _ = ssh::exec(vm.root(), "sudo -n shutdown -h now", Duration::from_secs(5)); };
        let changed = if vm.graphics() == graphics { stop(); vm.shutdown() } else { vm.set_graphics(graphics, &stop) };
        if changed.is_ok() && graphics == COMPATIBLE { vm.record_fallback(Fault::UnknownDriver); }
        if let Err(why) = changed.and_then(|_| vm.ensure_running()) { vm.note(Level::Error, "graphics", &format!("graphics: macOS couldn't be restarted: {why}")); }
        if graphics == COMPATIBLE { Done::GaveUp } else { Done::Restarted }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_the_spare_entry_only() {
        let mut file = [&[1, 2][..], SPARE, &[0; SPARE_LEN], &[3]].concat();
        assert!(!fill(&mut file, &[7; 5]) && !fill(&mut [0; 40], &[7; SPARE_LEN]));
        assert!(fill(&mut file, &[7; SPARE_LEN]));
        assert_eq!((file[17], file[18], file[17 + SPARE_LEN], file[18 + SPARE_LEN]), (b'y', 7, 7, 3));
        for file in [&b""[..], b"\xca\xfe\xba\xbe\0\0\0\x09", &[0xcf, 0xfa, 0xed, 0xfe], &[0; 4096]] { assert!(entry(file).is_err()); }
    }

    /// Needs Apple's driver, which isn't RWSM's to give: RWSM_METAL_DRIVER names a copy from a macOS that patch.rs knows. The places found have to be the known ones.
    #[test]
    #[ignore]
    fn finds_the_known_places() {
        let mut file = std::fs::read(std::env::var("RWSM_METAL_DRIVER").unwrap()).unwrap();
        assert_eq!(entry(&file), Ok(None));
        let p = Program::read(&file[0x4000..]).unwrap();
        let found = patch::version(p.hash().unwrap(), &p.places(0x4000).unwrap().unwrap());
        let known = &VERSIONS[0];
        assert_eq!(found.hash, known.hash);
        for (a, b) in found.edits.iter().zip(&known.edits) { assert_eq!((a.at, a.len, a.bytes), (b.at, b.len, b.bytes)); }
        // Damaged files give an answer too, never a crash.
        for n in 0..40_000usize {
            let at = 0x4000 + n.wrapping_mul(7919) % if n % 2 == 0 { 0xca0 } else { 0x5cf10 };
            let old = std::mem::replace(&mut file[at], (n >> 3) as u8);
            if n % 8 < 2 { let _ = Program::read(&file[0x4000..]).map(|p| (p.places(0x4000).is_ok(), p.hash())); }
            file[at] = old;
        }
        for len in (0..file.len()).step_by(4099) { let _ = entry(&file[..len]); }
    }
}
