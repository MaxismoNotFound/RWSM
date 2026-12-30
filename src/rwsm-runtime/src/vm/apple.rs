//! Downloads macOS from Apple and makes the installer disk setup starts: Apple's recovery system, which
//! OpenCore boots, and the full installer package on a volume of its own. Apple publishes a checksum for
//! every 10 MB of both, so an interrupted download carries on after the last part that is right.
use super::disk::{self, Hfs, Part, Place};
use super::{Failure, Problem};
use crate::net::{self, download, get, sha256, Request};
use crate::updater::compare_versions;
use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Apple's list of everything Software Update offers.
const CATALOG: &str = "https://swscan.apple.com/content/catalogs/others/index-26-15-14-13-12-10.16-10.15-10.14-10.13-10.12-10.11-10.10-10.9-mountainlion-lion-snowleopard-leopard.merged-1.sucatalog";
const TAHOE: &str = "com.apple.pkg.InstallAssistant.macOSTahoe";
/// The board of the VM's model, iMac20,1. Tahoe is the last macOS for it, so its newest recovery is Tahoe's.
const BOARD: &str = "Mac-CFF7D910A743CAAF";
/// Apple's key for the recovery system's chunk list (from OpenCore's macrecovery). Apple serves that over plain http.
const APPLE_KEY: &str = "c3e748cad9cd384329e10e25a91e43e1a762ff529ade578c935bddf9b13f2179d4855e6fc89e9e29ca12517d17dfa1edce0bebf0ea7b461ffe61d94e2bdf72c1\
    96f89acd3536b644064014dae25a15db6bb0852ecbd120916318d1ccdea3c84c92ed743fc176d0baca920d3fcf3158aff731f88ce0623182a8ed67e650515f75\
    745909f07d415f55fc15a35654d118c55a462d37a3acda08612f3f3f6571761efccbcc299aee99b3a4fd6212ccfff5ef37a2c334e871191f7e1c31960e010a54\
    e86fa3f62e6d6905e1cd57732410a3eb0c6b4defdabe9f59bf1618758c751cd56cef851d1c0eaa1c558e37ac108da9089863d20e2e7e4bf475ec66fe6b3efdcf";
const RECOVERY_AGENT: &str = "InternetRecovery/1.0";
const AGENT: &str = "RWSM";

fn unreachable(e: net::Error) -> Failure { Failure { problem: Problem::Apple, detail: e.to_string() } }
fn unexpected(what: impl std::fmt::Display) -> Failure { Failure { problem: Problem::Other, detail: what.to_string() } }

/// A file at Apple with the checksums of its parts.
struct Source { url: String, headers: String, agent: &'static str, chunks: Vec<(usize, [u8; 32])> }

impl Source {
    fn size(&self) -> u64 { self.chunks.iter().map(|c| c.0 as u64).sum() }
}

/// The parts in one of Apple's chunk lists: their sizes and SHA-256. It ends with Apple's signature, or, where
/// `signed` doesn't ask for one, a checksum.
fn chunks(list: &[u8], signed: bool) -> Option<Vec<(usize, [u8; 32])>> {
    let number = |at: usize| Some(u64::from_le_bytes(list.get(at..at + 8)?.try_into().ok()?));
    if !list.starts_with(b"CNKL\x24\0\0\0\x01\x01") { return None; }
    let (count, first, signature) = (number(12)?, number(20)?, number(28)?);
    if count == 0 || count > 1 << 20 || first != 36 || signature != first + count * 36 { return None; }
    let (body, signature) = list.split_at_checked(signature as usize)?;
    let right = match list[10] {
        1 => {
            let key: Vec<u8> = (0..APPLE_KEY.len()).step_by(2).filter_map(|i| u8::from_str_radix(&APPLE_KEY[i..i + 2], 16).ok()).collect();
            let first_byte_first: Vec<u8> = signature.iter().rev().copied().collect();
            net::signed_by(&key, &sha256(body), &first_byte_first)
        }
        2 => !signed && signature == sha256(body),
        _ => false,
    };
    if !right { return None; }
    let parts: Vec<_> = body[36..].chunks(36).map(|c| (u32::from_le_bytes(c[..4].try_into().unwrap()) as usize, c[4..].try_into().unwrap())).collect();
    parts.iter().all(|&(size, _)| (1..=1 << 28).contains(&size)).then_some(parts)
}

struct Offer { description: String, package: String, checksums: String }

/// The full Tahoe installers in the catalog.
fn offers(catalog: &[u8]) -> Result<Vec<Offer>, Failure> {
    let catalog: plist::Value = plist::from_bytes(catalog).map_err(|e| unexpected(format!("Apple's catalog can't be read: {e}")))?;
    let products = catalog.as_dictionary().and_then(|c| c.get("Products")?.as_dictionary()).ok_or_else(|| unexpected("Apple's catalog lists no products"))?;
    let text = |d: &plist::Dictionary, key: &str| Some(d.get(key)?.as_string()?.to_string());
    Ok(products.values().filter_map(|p| {
        let p = p.as_dictionary()?;
        let ids = p.get("ExtendedMetaInfo")?.as_dictionary()?.get("InstallAssistantPackageIdentifiers")?.as_dictionary()?;
        if !ids.values().any(|id| id.as_string() == Some(TAHOE)) { return None; }
        let package = p.get("Packages")?.as_array()?.iter().filter_map(|k| k.as_dictionary())
            .find(|k| text(k, "URL").is_some_and(|u| u.ends_with("/InstallAssistant.pkg")))?;
        Some(Offer { description: text(p.get("Distributions")?.as_dictionary()?, "English")?, package: text(package, "URL")?, checksums: text(package, "IntegrityDataURL")? })
    }).collect())
}

/// `<key>KEY</key> <string>value</string>` in an installer's description.
fn value_of<'a>(description: &'a str, key: &str) -> Option<&'a str> {
    let rest = description.split_once(&format!("<key>{key}</key>"))?.1.trim_start().strip_prefix("<string>")?;
    // It becomes a part of a file's name.
    rest.split_once("</string>").map(|(v, _)| v).filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'))
}

/// The newest macOS Tahoe: the installer's file name here, and its package.
fn newest() -> Result<(String, Source), Failure> {
    fn ask(url: &str) -> Request<'_> { Request { url, agent: AGENT, ..Default::default() } }
    let mut best: Option<(String, String, Offer)> = None;
    for offer in offers(&get(&ask(CATALOG), 64 << 20).map_err(unreachable)?)? {
        let description = match get(&ask(&offer.description), 4 << 20) {
            Ok(text) => String::from_utf8_lossy(&text).into_owned(),
            // Apple removed it. Any other failure isn't skipped: the newest could be missed, and an older one downloaded instead.
            Err(net::Error::Status(..)) => continue,
            Err(e) => return Err(unreachable(e)),
        };
        let (Some(version), Some(build)) = (value_of(&description, "VERSION"), value_of(&description, "BUILD")) else { continue };
        if best.as_ref().is_none_or(|(v, b, _)| compare_versions(version, v).then_with(|| build.cmp(b)).is_gt()) { best = Some((version.into(), build.into(), offer)); }
    }
    let Some((version, build, offer)) = best else { return Err(unexpected("Apple's catalog has no macOS Tahoe installer")) };
    let list = get(&ask(&offer.checksums), 16 << 20).map_err(unreachable)?;
    let chunks = chunks(&list, false).ok_or_else(|| unexpected("the checksums of Apple's installer can't be read"))?;
    Ok((format!("macOS-Tahoe-{version}-{build}-offline-installer.img"), Source { url: offer.package, headers: String::new(), agent: AGENT, chunks }))
}

/// The newest recovery system and its chunk list, asked for as Macs do (OpenCore's macrecovery describes it).
fn recovery() -> Result<(Source, Vec<u8>), Failure> {
    let id = |bytes: usize| crate::win::random_text("0123456789ABCDEF", bytes * 2);
    let base = "https://osrecovery.apple.com/";
    let session = download(&Request { url: base, agent: RECOVERY_AGENT, ..Default::default() }, &mut |_| Ok(())).map_err(unreachable)?;
    let body = format!("cid={}\nsn=00000000000000000\nbid={BOARD}\nk={}\nfg={}\nos=latest", id(8), id(32), id(32));
    let reply = get(&Request { url: &format!("{base}InstallationPayload/RecoveryImage"), agent: RECOVERY_AGENT,
        headers: format!("Cookie: {session}\r\nContent-Type: text/plain\r\n"), body: body.as_bytes(), ..Default::default() }, 1 << 20).map_err(unreachable)?;
    let reply = String::from_utf8_lossy(&reply);
    let value = |key: &str| reply.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(": ")).map(str::trim).ok_or_else(|| unexpected(format!("Apple's recovery server gave no {key}")));
    let token = |key: &str| Ok::<_, Failure>(format!("Cookie: AssetToken={}\r\n", value(key)?));
    let list = get(&Request { url: &value("CU")?, agent: RECOVERY_AGENT, headers: token("CT")?, plain: true, ..Default::default() }, 1 << 20).map_err(unreachable)?;
    let chunks = chunks(&list, true).ok_or_else(|| unexpected("the checksums of Apple's recovery system aren't Apple's"))?;
    Ok((Source { url: value("AU")?.into(), headers: token("AT")?, agent: RECOVERY_AGENT, chunks }, list))
}

/// Downloads what `to` doesn't hold yet. Only parts whose checksum is right are written.
fn fill(to: &mut (impl Read + Write + Seek), source: &Source, progress: &dyn Fn(u64)) -> Result<(), Failure> {
    let full = |e: io::Error| Failure::from(e);
    let (mut next, mut at) = (0, 0u64);
    to.seek(SeekFrom::Start(0)).map_err(full)?;
    let mut part = Vec::new();
    for &(size, sum) in &source.chunks {
        part.resize(size, 0);
        if to.read_exact(&mut part).is_err() || sha256(&part) != sum { break; }
        (next, at) = (next + 1, at + size as u64);
        progress(at);
    }
    let mut failures = 0;
    while next < source.chunks.len() {
        to.seek(SeekFrom::Start(at)).map_err(full)?;
        part.clear();
        let (before, mut broken) = (next, None);
        let ask = Request { url: &source.url, agent: source.agent, headers: source.headers.clone(), from: at, plain: true, ..Default::default() };   // each part is checked
        let done = download(&ask, &mut |mut bytes| {
            while !bytes.is_empty() {
                let &(size, sum) = source.chunks.get(next).ok_or("it is longer than its checksums say")?;
                let take = bytes.len().min(size - part.len());
                part.extend_from_slice(&bytes[..take]);
                bytes = &bytes[take..];
                if part.len() < size { return Ok(()); }
                if sha256(&part) != sum { return Err("a part arrived damaged".into()); }
                // Flushed: only then does a FAT volume know how long the file is, should RWSM end now.
                if let Err(e) = to.write_all(&part).and_then(|_| to.flush()) { broken = Some(e); return Err("it couldn't be written".into()); }
                (next, at) = (next + 1, at + size as u64);
                part.clear();
                progress(at);
            }
            Ok(())
        });
        if let Some(e) = broken { return Err(full(e)); }
        if next == source.chunks.len() { break; }
        failures = if next > before { 1 } else { failures + 1 };
        // About five minutes without a network.
        if failures > 10 { return Err(unreachable(done.err().unwrap_or(net::Error::Interrupted(source.url.clone())))); }
        std::thread::sleep(Duration::from_secs(if failures == 1 { 2 } else { 15 }));
    }
    Ok(())
}

const MIB: u64 = 1 << 20;
const DMG: &str = "com.apple.recovery.boot/BaseSystem.dmg";

/// The recovery system on a FAT volume, where OpenCore looks for it.
fn write_recovery(disk: &File, place: Place, source: &Source, list: &[u8], progress: &dyn Fn(u64)) -> Result<(), Failure> {
    let open = || FileSystem::new(Part::new(disk, place)?, FsOptions::new());
    // An interrupted download is still there.
    let kept = open().ok().filter(|fs| fs.root_dir().open_file(DMG).is_ok());
    let fs = match kept {
        Some(fs) => fs,
        None => {
            let options = FormatVolumeOptions::new().fat_type(FatType::Fat32).bytes_per_cluster(8192).volume_label(*b"RECOVERY   ").volume_id(u32::from_le_bytes(disk::random()));
            fatfs::format_volume(Part::new(disk, place)?, options)?;
            let fs = open()?;
            fs.root_dir().create_dir("com.apple.recovery.boot")?;
            fs
        }
    };
    {
        let root = fs.root_dir();
        let mut dmg = root.create_file(DMG)?;
        fill(&mut dmg, source, progress)?;
        dmg.seek(SeekFrom::Start(source.size()))?;
        dmg.truncate()?;   // an older and larger one
        drop(dmg);
        let mut file = root.create_file("com.apple.recovery.boot/BaseSystem.chunklist")?;
        file.truncate()?;
        file.write_all(list)?;
        file.flush()?;
    }
    Ok(fs.unmount()?)
}

/// Downloads the newest macOS Tahoe into an installer disk in this folder; `progress` gets the bytes done
/// and all of them. An interrupted one carries on.
pub fn make_installer(folder: &Path, progress: &dyn Fn(u64, u64)) -> Result<PathBuf, Failure> {
    fs::create_dir_all(folder)?;
    let (name, package) = newest()?;
    let (system, list) = recovery()?;
    let all = package.size() + system.size();
    let recovery = Place { start: MIB, length: (system.size() + 40 * MIB).next_multiple_of(256 * MIB) };   // so that a slightly different one leaves the package in its place
    let hfs = Hfs::for_file(package.size());
    let installer = Place { start: recovery.start + recovery.length, length: hfs.size() };
    let size = installer.start + installer.length + MIB;

    let part = folder.join(format!("{name}.part"));
    // Those of a version that is no longer the newest.
    for old in fs::read_dir(folder)?.flatten().map(|e| e.path()).filter(|p| *p != part && p.to_string_lossy().ends_with("-offline-installer.img.part")) { let _ = fs::remove_file(old); }
    let there = fs::metadata(&part).map_or(0, |m| m.len());
    if crate::host::disk_space(folder).is_some_and(|(free, _)| free + there < size + 1000 * MIB) {
        return Err(Failure { problem: Problem::Full, detail: format!("{} needs {size} bytes", folder.display()) });
    }
    let disk = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&part)?;
    if let Err(e) = write_recovery(&disk, recovery, &system, &list, &|done| progress(done, all)) {
        // Its volume may be damaged, by a power cut for example: the next try makes a new one.
        if e.problem == Problem::Other { let _ = Part::new(&disk, recovery).and_then(|mut p| p.write_all(&[0; 512])); }
        return Err(e);
    }
    let mut volume = Part::new(&disk, installer)?;
    let file = hfs.file();
    let place = Place { start: installer.start + file.start, length: file.length };
    fill(&mut Part::new(&disk, place)?, &package, &|done| progress(system.size() + done, all))?;
    // What stands around the package last: until then the file only grows, and nothing takes it for a whole one.
    hfs.write(&mut volume, "Installer", "InstallAssistant.pkg")?;
    disk::write_gpt(&mut &disk, size, &[(disk::BASIC_DATA, "macOS Recovery", recovery), (disk::APPLE_HFS, "macOS Installer", installer)])?;
    disk.sync_all()?;
    drop(disk);
    let whole = folder.join(name);
    fs::rename(&part, &whole)?;
    Ok(whole)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn list(method: u8, parts: &[&[u8]]) -> Vec<u8> {
        let mut l = b"CNKL\x24\0\0\0\x01\x01".to_vec();
        l.extend([method, 0]);
        for n in [parts.len() as u64, 36, 36 + 36 * parts.len() as u64] { l.extend(n.to_le_bytes()); }
        for p in parts { l.extend((p.len() as u32).to_le_bytes()); l.extend(sha256(p)); }
        let sum = sha256(&l);
        l.extend(sum);
        l
    }

    #[test]
    fn reads_chunk_lists() {
        let good = list(2, &[b"abc", b"de"]);
        assert_eq!(chunks(&good, false).unwrap(), [(3, sha256(b"abc")), (2, sha256(b"de"))]);
        let mut bad = good.clone();
        bad[40] ^= 1;
        assert!(chunks(&good, true).is_none() && chunks(&list(1, &[b"abc"]), true).is_none());
        assert!(chunks(&bad, false).is_none() && chunks(&good[..50], false).is_none() && chunks(b"", false).is_none() && chunks(&list(2, &[]), false).is_none());
    }

    #[test]
    fn keeps_what_is_already_right() {
        // Both parts there: nothing is asked for, or this address would fail.
        let source = Source { url: "none".into(), headers: String::new(), agent: "", chunks: chunks(&list(2, &[b"abc", b"de"]), false).unwrap() };
        let seen = std::cell::RefCell::new(Vec::new());
        fill(&mut Cursor::new(b"abcde".to_vec()), &source, &|n| seen.borrow_mut().push(n)).unwrap();
        assert_eq!((seen.into_inner(), source.size()), (vec![3, 5], 5));
    }

    /// A server on this PC with one file: http://127.0.0.1:port/.
    fn serve(file: &'static [u8]) -> String {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        std::thread::spawn(move || for client in server.incoming() {
            let mut client = client.unwrap();
            let mut ask = [0; 2048];
            let n = client.read(&mut ask).unwrap();
            let ask = String::from_utf8_lossy(&ask[..n]).to_lowercase();
            let from = ask.split_once("bytes=").map_or(0, |(_, r)| r.split_once('-').unwrap().0.parse().unwrap());
            let status = if from > 0 { format!("206 Partial Content\r\nContent-Range: bytes {from}-{}/{}", file.len() - 1, file.len()) } else { "200 OK".into() };
            let _ = write!(client, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", file.len() - from);
            let _ = client.write_all(&file[from..]);
        });
        url
    }

    #[test]
    fn a_recovery_system_survives_an_interruption() {
        let path = std::env::temp_dir().join(format!("rwsm-recovery-{}", std::process::id()));
        let disk = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        let place = Place { start: MIB, length: 768 * MIB };
        disk.set_len(place.start + place.length).unwrap();
        // What another program would find there if this one ended now.
        let there = || {
            let again = OpenOptions::new().read(true).write(true).open(&path).unwrap();
            let fs = FileSystem::new(Part::new(&again, place).unwrap(), FsOptions::new()).unwrap();
            let mut text = String::new();
            fs.root_dir().open_file(DMG).unwrap().read_to_string(&mut text).unwrap();
            text
        };
        let source = |parts: &[&[u8]]| Source { url: serve(b"abcde"), headers: String::new(), agent: "", chunks: chunks(&list(2, parts), false).unwrap() };
        let seen = std::cell::RefCell::new(Vec::new());
        write_recovery(&disk, place, &source(&[b"abc", b"de"]), b"list", &|_| seen.borrow_mut().push(there())).unwrap();
        assert_eq!(seen.into_inner(), ["abc", "abcde"]);
        // A newer and smaller one leaves nothing of the old one behind.
        write_recovery(&disk, place, &source(&[b"abc"]), b"list", &|_| ()).unwrap();
        assert_eq!(there(), "abc");
        drop(disk);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn finds_tahoe_in_the_catalog() {
        let product = |id: &str| format!("<dict><key>Packages</key><array><dict><key>URL</key><string>https://a/Other.pkg</string></dict><dict><key>URL</key><string>https://a/InstallAssistant.pkg</string><key>IntegrityDataURL</key><string>https://a/i</string></dict></array>
            <key>ExtendedMetaInfo</key><dict><key>InstallAssistantPackageIdentifiers</key><dict><key>SharedSupport</key><string>{id}</string></dict></dict><key>Distributions</key><dict><key>English</key><string>https://a/d</string></dict></dict>");
        let catalog = format!("<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Products</key><dict><key>1</key>{}<key>2</key>{}<key>3</key><dict/></dict></dict></plist>", product(TAHOE), product("com.apple.pkg.InstallAssistant.macOSSonoma"));
        let found = offers(catalog.as_bytes()).ok().unwrap();
        assert_eq!((found.len(), found[0].package.as_str(), found[0].checksums.as_str()), (1, "https://a/InstallAssistant.pkg", "https://a/i"));
        assert!(offers(b"<html>").is_err());
        let text = "<key>BUILD</key>\n   <string>25G450</string><key>VERSION</key><string>../x</string>";
        assert_eq!((value_of(text, "BUILD"), value_of(text, "VERSION")), (Some("25G450"), None));
    }

    /// Asks Apple: cargo test -- --ignored apple_offers
    #[test]
    #[ignore]
    fn apple_offers_tahoe() {
        let (name, package) = newest().unwrap_or_else(|e| panic!("{}", e.detail));
        let (system, _) = recovery().unwrap_or_else(|e| panic!("{}", e.detail));
        println!("{name}: {} bytes, recovery {} bytes from {}", package.size(), system.size(), system.url);
        assert!(package.size() > 10_000_000_000 && system.size() > 500_000_000);
    }

    /// Downloads all of it (19 GB) into RWSM_TEST_FOLDER.
    #[test]
    #[ignore]
    fn downloads_an_installer() {
        let folder = PathBuf::from(std::env::var_os("RWSM_TEST_FOLDER").expect("RWSM_TEST_FOLDER"));
        let made = make_installer(&folder, &|done, all| if done / (1 << 30) != done.saturating_sub(10 << 20) / (1 << 30) { println!("{done} of {all}"); });
        println!("{}", made.unwrap_or_else(|e| panic!("{}", e.detail)).display());
    }
}
