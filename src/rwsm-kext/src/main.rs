//! Builds RWSM's kernel extension for macOS on Windows: `cargo run -p rwsm-kext -- <folder>` makes RwsmGraphics.kext in it, for OpenCore to load.
//! Rust and its own linker make a library of kext.rs; the linker knows no kernel extensions, so `extension` turns the library into one.
#[allow(dead_code)]   // kext.rs uses them; here they are only tested
mod kernel;
#[allow(dead_code)]
mod patch;
use std::path::Path;
use std::process::Command;

const NAME: &str = "RwsmGraphics";
const ID: &str = "org.rwsm.graphics";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// What kext.rs calls, in the order of its Imports.
const IMPORTS: [&str; 4] = ["_IOLog", "_PE_parse_boot_argn", "_IOMalloc", "_IOFree"];
const PAGE: usize = 0x1000;

fn u32_at(b: &[u8], at: usize) -> u32 { u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) }
fn u64_at(b: &[u8], at: usize) -> u64 { u64::from_le_bytes(b[at..at + 8].try_into().unwrap()) }
fn set(b: &mut [u8], at: usize, bytes: &[u8]) { b[at..at + bytes.len()].copy_from_slice(bytes); }
fn halves(all: &[u32]) -> Vec<u8> { all.iter().flat_map(|n| n.to_le_bytes()).collect() }

struct Segment { name: String, address: u64, place: usize, size: usize }

/// The places that hold an address of the library itself, as (segment, place in it): the linker's list, in the short form of Apple's mach-o/loader.h.
fn addresses(list: &[u8]) -> Result<Vec<(usize, u64)>, String> {
    let (mut all, mut segment, mut place, mut at) = (Vec::new(), 0, 0u64, 0);
    fn number(list: &[u8], at: &mut usize) -> Result<u64, String> {
        let (mut value, mut shift) = (0u64, 0);
        loop {
            let b = *list.get(*at).ok_or("the list of addresses ends too early")?;
            *at += 1;
            if shift < 64 { value |= (b as u64 & 0x7f) << shift; }
            shift += 7;
            if b & 0x80 == 0 { return Ok(value); }
        }
    }
    while let Some(b) = list.get(at) {
        at += 1;
        let n = (b & 15) as u64;
        let (times, more) = match b >> 4 {
            0 => break,
            1 if n == 1 => continue,
            2 => { segment = n as usize; place = number(list, &mut at)?; continue }
            3 => { place = place.wrapping_add(number(list, &mut at)?); continue }
            4 => { place += n * 8; continue }
            5 => (n, 0),
            6 => (number(list, &mut at)?, 0),
            7 => (1, number(list, &mut at)?),
            8 => (number(list, &mut at)?, number(list, &mut at)?),
            _ => return Err(format!("the list of addresses has {b:#x}, which isn't known")),
        };
        for _ in 0..times { all.push((segment, place)); place = place.wrapping_add(8 + more); }
    }
    Ok(all)
}

/// Makes a kernel extension (MH_KEXT_BUNDLE) of a library: the same code and data at address 0, with the tables OpenCore needs to put it into the kernel.
fn extension(library: &[u8]) -> Result<Vec<u8>, String> {
    if u32_at(library, 0) != 0xfeed_facf { return Err("the linker's file isn't a 64-bit Mac program".into()); }
    let (mut commands, mut kept, mut segments, mut names) = (Vec::new(), 0u32, Vec::new(), Vec::new());
    let (mut at, mut list) = (32, &[][..]);
    for _ in 0..u32_at(library, 16) {
        let size = u32_at(library, at + 4) as usize;
        let c = &library[at..at + size];
        at += size;
        match u32_at(c, 0) {
            0x19 => {
                let name = String::from_utf8_lossy(&c[8..24]).trim_end_matches('\0').to_string();
                if name == "__LINKEDIT" { continue; }
                if u64_at(c, 32) as usize > (u64_at(c, 48) as usize).next_multiple_of(PAGE) { return Err(format!("{name} needs memory that isn't in the file")); }
                segments.push(Segment { name, address: u64_at(c, 24), place: u64_at(c, 40) as usize, size: u64_at(c, 48) as usize });
            }
            0x2 => {
                let [symbols, count, text, _] = [8, 12, 16, 20].map(|n| u32_at(c, n) as usize);
                for s in (0..count).map(|n| symbols + 16 * n) {
                    let name = text + u32_at(library, s) as usize;
                    let name = library[name..].split(|b| *b == 0).next().unwrap_or_default();
                    names.push((String::from_utf8_lossy(name).to_string(), library[s + 4], library[s + 5], u64_at(library, s + 8)));
                }
                continue;
            }
            0x8000_0022 => { list = &library[u32_at(c, 8) as usize..][..u32_at(c, 12) as usize]; continue }
            0x1b | 0x32 => {}   // UUID and the macOS it was built for
            _ => continue,
        }
        kept += 1;
        commands.extend(c);
    }
    if let Some((name, ..)) = names.iter().find(|n| n.1 & 0x0e == 0 && n.0 != "dyld_stub_binder") { return Err(format!("{name} isn't in the extension")); }
    let symbol = |name: &str| names.iter().find(|n| n.0 == name && n.1 & 0x0e == 0x0e).map(|n| (n.3, n.2)).ok_or(format!("{name} is missing"));
    let data = segments.iter().find(|s| s.name == "__DATA").ok_or("the extension has no data")?;
    let end = segments.iter().map(|s| s.place + s.size).max().unwrap_or(0);
    let mut out = library[..end].to_vec();
    let place = |address: u64| segments.iter().find(|s| address >= s.address && address < s.address + s.size as u64).map(|s| s.place + (address - s.address) as usize).ok_or("an address outside the extension");

    // struct kmod_info in XNU's mach/kmod.h: version 1, name, version, start and stop.
    let ((info, section), (imports, _), (start, _), (stop, _)) = (symbol("_kmod_info")?, symbol("_rwsm_imports")?, symbol("_rwsm_start")?, symbol("_rwsm_stop")?);
    let i = place(info)?;
    set(&mut out, i + 8, &1u32.to_le_bytes());
    set(&mut out, i + 16, ID.as_bytes());
    set(&mut out, i + 80, VERSION.as_bytes());
    set(&mut out, i + 180, &start.to_le_bytes());
    set(&mut out, i + 188, &stop.to_le_bytes());

    // An entry: an 8-byte address at this place moves with the extension, or gets the address of an import.
    let entry = |address: u64, number: u32, import: bool| halves(&[address as u32, number | 3 << 25 | (import as u32) << 27]);
    let mut moved = [entry(info + 180, 1, false), entry(info + 188, 1, false)].concat();
    for (segment, at) in addresses(list)? {
        // The library's segments come first in its header, so their numbers are the same here.
        let s = segments.get(segment).filter(|s| s.name != "__TEXT" && at + 8 <= s.size as u64).ok_or("an address in a place that can't have one")?;
        moved.extend(entry(s.address + at, 1, false));
    }
    let imported: Vec<u8> = (0..IMPORTS.len()).flat_map(|n| entry(imports + 8 * n as u64, 1 + n as u32, true)).collect();

    // Symbols: _kmod_info, then the imports.
    let mut text = vec![0u8];
    let mut symbols = Vec::new();
    for (n, name) in ["_kmod_info"].iter().chain(&IMPORTS).enumerate() {
        symbols.extend((text.len() as u32).to_le_bytes());
        symbols.extend(if n == 0 { [0x0f, section, 0, 0] } else { [1, 0, 0, 0] });
        symbols.extend((if n == 0 { info } else { 0 }).to_le_bytes());
        text.extend(name.bytes().chain([0]));
    }
    text.resize(text.len().next_multiple_of(8), 0);

    out.resize(end.next_multiple_of(PAGE), 0);
    let tables = out.len();
    let last = segments.iter().map(|s| s.address as usize + s.size.next_multiple_of(PAGE)).max().unwrap_or(0);
    if data.address as usize + data.size.next_multiple_of(PAGE) != last { return Err("the data isn't at the end".into()); }
    let [at_symbols, at_imported, at_moved, at_text] = [0, symbols.len(), symbols.len() + imported.len(), symbols.len() + imported.len() + moved.len()].map(|n| (tables + n) as u32);
    for part in [&symbols, &imported, &moved, &text] { out.extend(part); }
    let size = out.len() - tables;
    let mut linkedit = halves(&[0x19, 72]);
    linkedit.extend(b"__LINKEDIT\0\0\0\0\0\0");
    for n in [last, size.next_multiple_of(PAGE), tables, size] { linkedit.extend((n as u64).to_le_bytes()); }
    linkedit.extend(halves(&[1, 1, 0, 0]));
    commands.extend(linkedit);
    commands.extend(halves(&[0x2, 24, at_symbols, 1 + IMPORTS.len() as u32, at_text, text.len() as u32]));
    let mut dynamic = [0u32; 20];
    (dynamic[0], dynamic[1]) = (0xb, 80);
    (dynamic[5], dynamic[6], dynamic[7]) = (1, 1, IMPORTS.len() as u32);
    (dynamic[16], dynamic[17], dynamic[18], dynamic[19]) = (at_imported, (imported.len() / 8) as u32, at_moved, (moved.len() / 8) as u32);
    commands.extend(halves(&dynamic));

    // The first section starts after the space the linker left for this.
    let first = u32_at(&commands, 72 + 48) as usize;
    if 32 + commands.len() > first { return Err("no room for the header".into()); }
    out[32..first].fill(0);
    // The flag MH_DYLDLINK: OpenCore leaves an extension without it as it is, with no address right.
    set(&mut out, 12, &halves(&[0xb, kept + 3, commands.len() as u32, 4]));
    set(&mut out, 32, &commands);
    Ok(out)
}

fn info() -> String {
    format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key><string>{NAME}</string>
	<key>CFBundleIdentifier</key><string>{ID}</string>
	<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
	<key>CFBundleName</key><string>{NAME}</string>
	<key>CFBundlePackageType</key><string>KEXT</string>
	<key>CFBundleShortVersionString</key><string>{VERSION}</string>
	<key>CFBundleVersion</key><string>{VERSION}</string>
	<key>IOKitPersonalities</key>
	<dict>
		<key>{NAME}</key>
		<dict>
			<key>CFBundleIdentifier</key><string>{ID}</string>
			<key>IOClass</key><string>IOService</string>
			<key>IOMatchCategory</key><string>{NAME}</string>
			<key>IOProviderClass</key><string>IOResources</string>
			<key>IOResourceMatch</key><string>IOKit</string>
		</dict>
	</dict>
	<key>OSBundleLibraries</key>
	<dict>
		<key>com.apple.kpi.iokit</key><string>20.0</string>
		<key>com.apple.kpi.libkern</key><string>20.0</string>
	</dict>
	<key>OSBundleRequired</key><string>Root</string>
</dict>
</plist>
"#)
}

fn build(to: &Path) -> Result<(), String> {
    let error = |e: std::io::Error| e.to_string();
    let folder = to.join(format!("{NAME}.kext")).join("Contents");
    std::fs::create_dir_all(folder.join("MacOS")).map_err(error)?;
    let library = to.join("kext.dylib");
    // The kernel's code has to leave the registers for floating point numbers alone, and interrupts use its stack.
    // shortcut: Rust warns that it will refuse these features for this target one day; then build for x86_64-unknown-none and read its ELF file in `extension`.
    let made = Command::new("rustc").arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src/kext.rs")).args(["--edition", "2021", "--crate-type", "cdylib", "--crate-name", "rwsm_graphics", "--target", "x86_64-apple-darwin",
        "-C", "opt-level=s", "-C", "panic=abort", "-C", "codegen-units=1", "-C", "lto=fat", "-C", "no-redzone=yes", "-C", "force-unwind-tables=no", "-C", "target-feature=-sse,-sse2,-sse3,-ssse3,-sse4.1,+soft-float",
        "-C", "linker=rust-lld", "-C", "linker-flavor=ld64.lld", "-C", "link-arg=-undefined", "-C", "link-arg=dynamic_lookup", "-C", "link-arg=-no_fixup_chains", "-C", "link-arg=-no_data_const",
        "-C", "link-arg=-headerpad", "-C", "link-arg=0x800", "-C", "link-arg=-exported_symbol", "-C", "link-arg=_kmod_info", "-o"]).arg(&library)
        // rustc asks for a macOS SDK only for the names of macOS's libraries, and the extension uses none.
        .env("SDKROOT", to).env("MACOSX_DEPLOYMENT_TARGET", "11.0").output().map_err(error)?;
    if !made.status.success() { return Err(String::from_utf8_lossy(&made.stderr).into()); }
    let program = extension(&std::fs::read(&library).map_err(error)?)?;
    std::fs::remove_file(&library).map_err(error)?;
    std::fs::write(folder.join("MacOS").join(NAME), &program).map_err(error)?;
    std::fs::write(folder.join("Info.plist"), info()).map_err(error)?;
    println!("{}: {} bytes", folder.parent().unwrap().display(), program.len());
    Ok(())
}

fn main() {
    let Some(to) = std::env::args_os().nth(1) else { eprintln!("rwsm-kext <folder>"); std::process::exit(2) };
    if let Err(why) = build(Path::new(&to)) { eprintln!("{why}"); std::process::exit(1); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_linkers_list() {
        // Segment 1 from 0x100: two places in a row, one after a gap of 16, three with 8 between them.
        assert_eq!(addresses(&[0x11, 0x21, 0x80, 0x02, 0x52, 0x42, 0x51, 0x80, 3, 8, 0]).unwrap(), [0x100, 0x108, 0x120, 0x128, 0x138, 0x148].map(|p| (1, p)));
        assert!(addresses(&[0x20, 0x80]).is_err() && addresses(&[0x90]).is_err());
    }

    /// Needs rustc's target x86_64-apple-darwin, so it is run by hand: cargo test -p rwsm-kext -- --ignored
    #[test]
    #[ignore]
    fn builds_an_extension() {
        let to = std::env::temp_dir().join(format!("rwsm-kext-{}", std::process::id()));
        build(&to).unwrap();
        let b = std::fs::read(to.join("RwsmGraphics.kext/Contents/MacOS/RwsmGraphics")).unwrap();
        assert_eq!((u32_at(&b, 0), u32_at(&b, 12), u32_at(&b, 24)), (0xfeed_facf, 0xb, 4));
        std::fs::remove_dir_all(to).unwrap();
    }
}
