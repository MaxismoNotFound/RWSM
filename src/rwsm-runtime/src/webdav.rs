//! The Windows drives for macOS, like WSL's /mnt/c: ~/Windows/C is C:\.
//!
//! A small WebDAV (class 1 and 2) server on 127.0.0.1, which macOS reaches as 10.0.2.2 through the engine's
//! network and mounts with its own mount_webdav. Every address starts with a random token that nothing
//! else on this PC can guess. The "._*" and .DS_Store files macOS puts next to everything stay in memory.
use crate::{host, ssh, storage, win};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Globalization::{NormalizationC, NormalizeString};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Time::FileTimeToSystemTime;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

const MAX_CLIENTS: usize = 32;

pub struct Share { port: u16, token: String, enabled: AtomicBool, clients: AtomicUsize, litter: Mutex<HashMap<String, Vec<u8>>> }

impl Share {
    /// Serves the drives for as long as this program runs. Port 0 takes any free one.
    pub fn start(port: u16, token: &str) -> Result<Arc<Share>, String> {
        let listener = ssh::bind_exclusive(port).map_err(|_| format!("port {port} is in use"))?;
        let port = listener.local_addr().map_or(port, |a| a.port());
        let share = Arc::new(Share { port, token: token.into(), enabled: true.into(), clients: 0.into(), litter: Mutex::default() });
        let this = share.clone();
        std::thread::spawn(move || for client in listener.incoming() {
            let Ok(client) = client else { std::thread::sleep(Duration::from_millis(50)); continue };
            if this.clients.load(Ordering::SeqCst) >= MAX_CLIENTS { continue; }
            this.clients.fetch_add(1, Ordering::SeqCst);
            let this = this.clone();
            std::thread::spawn(move || {
                let _ = this.serve(client);
                this.clients.fetch_sub(1, Ordering::SeqCst);
            });
        });
        Ok(share)
    }

    /// While off, every request is refused.
    pub fn set_enabled(&self, on: bool) { self.enabled.store(on, Ordering::SeqCst); }
    pub fn enabled(&self) -> bool { self.enabled.load(Ordering::SeqCst) }

    /// What macOS mounts.
    pub fn guest_url(&self) -> String { format!("http://10.0.2.2:{}/{}/", self.port, self.token) }

    fn serve(&self, client: TcpStream) -> io::Result<()> {
        client.set_read_timeout(Some(Duration::from_secs(120)))?;
        let mut client = Client { socket: client, unread: Vec::new() };
        loop {
            let request = client.request()?;
            let enabled = self.enabled();
            let Some(target) = self.target(&request.path).filter(|_| enabled) else {
                client.skip(&request)?;
                return client.socket.write_all(&reply(if enabled { "404 Not Found" } else { "403 Forbidden" }));
            };
            let answer = if target.litter { self.litter(&mut client, &request, &target)? } else { self.answer(&mut client, &request, &target)? };
            if let Some(log) = std::env::var_os("RWSM_SHARE_LOG") {   // diagnostics: a line for each request
                if let Ok(mut log) = fs::OpenOptions::new().append(true).create(true).open(log) {
                    let _ = writeln!(log, "{} {} -> {} depth={}", request.method, target.path.display(), String::from_utf8_lossy(answer.get(9..12).unwrap_or_default()), request.header("depth"));
                }
            }
            client.socket.write_all(&answer)?;
            if request.header("connection").eq_ignore_ascii_case("close") { return Ok(()); }
        }
    }

    /// The Windows path for a request's address, or None when it isn't one of ours.
    fn target(&self, address: &str) -> Option<Target> {
        let decoded = decode(address.split('?').next()?)?;
        let rest = decoded.strip_prefix('/')?.strip_prefix(&self.token)?;
        if !rest.is_empty() && !rest.starts_with('/') { return None; }
        let mut parts: Vec<String> = rest.split('/').filter(|p| !p.is_empty()).map(String::from).collect();
        let bad = |c: char| c < ' ' || "\\:*?\"<>|".contains(c);
        if parts.iter().any(|p| p == "." || p == ".." || p.contains(bad)) { return None; }
        let mut path = PathBuf::new();
        if let Some(drive) = parts.first() {
            if drive.len() != 1 || !drive.as_bytes()[0].is_ascii_alphabetic() { return None; }
            path = format!("{}:\\", drive.to_ascii_uppercase()).into();
        }
        for part in parts.iter_mut().skip(1) {
            // macOS writes ž as z and a caron, Windows as one letter. The file that is there counts.
            if !part.is_ascii() && fs::symlink_metadata(path.join(&*part)).is_err() { *part = composed(part); }
            path.push(&*part);
        }
        let href = format!("/{}/{}", self.token, parts.iter().map(|p| encode(p)).collect::<Vec<_>>().join("/"));
        Some(Target { litter: parts.len() > 1 && is_mac_litter(parts.last()?), depth: parts.len(), name: parts.last().cloned().unwrap_or_default(), path, href })
    }

    fn destination(&self, request: &Request) -> Option<Target> {
        let to = request.header("destination");
        self.target(to.split_once("://").map_or(to, |(_, rest)| &rest[rest.find('/').unwrap_or(rest.len())..]))
    }

    /// macOS writes a "._name" next to a file before opening it and reads it back; when that failed it
    /// said the file itself couldn't be opened for lack of permission.
    fn litter(&self, client: &mut Client, request: &Request, target: &Target) -> io::Result<Vec<u8>> {
        let key = |t: &Target| t.path.to_string_lossy().to_lowercase();
        let mut data = Vec::new();
        client.body(request, |part| if data.len() < 1 << 20 { data.extend_from_slice(part); })?;
        let mut store = self.litter.lock().unwrap_or_else(|e| e.into_inner());
        let known = store.get(&key(target));
        Ok(match (request.method.as_str(), known) {
            ("PUT", known) => {
                let existed = known.is_some();
                if store.len() < 20_000 { store.insert(key(target), data); }
                reply(if existed { "204 No Content" } else { "201 Created" })
            }
            ("DELETE", _) => { store.remove(&key(target)); reply("204 No Content") }
            ("UNLOCK", _) => reply("204 No Content"),
            ("LOCK", _) => reply_with("200 OK", "", "Lock-Token: <opaquelocktoken:rwsm-litter>\r\n", b""),
            ("PROPPATCH" | "OPTIONS", _) => reply("200 OK"),
            (_, None) => reply("404 Not Found"),
            ("PROPFIND", Some(data)) => multistatus(&Entry::file(target.href.clone(), &target.name, data.len() as u64, now()).to_xml()),
            ("GET", Some(data)) => reply_with("200 OK", "application/octet-stream", "", data),
            ("HEAD", Some(_)) => reply_with("200 OK", "application/octet-stream", "", b""),
            ("MOVE" | "COPY", Some(data)) => {
                let data = data.clone();
                if let Some(to) = self.destination(request).filter(|t| t.litter) {
                    if request.method == "MOVE" { store.remove(&key(target)); }
                    store.insert(key(&to), data);
                }
                reply("201 Created")
            }
            _ => reply("405 Method Not Allowed"),
        })
    }

    fn answer(&self, client: &mut Client, request: &Request, target: &Target) -> io::Result<Vec<u8>> {
        let path = target.path.as_path();
        if request.method == "PUT" { return put(client, request, target); }
        client.skip(request)?;
        let found = if target.depth == 0 { None } else { fs::metadata(path).ok() };
        let is_folder = target.depth == 0 || found.as_ref().is_some_and(|m| m.is_dir());
        let exists = is_folder || found.is_some();
        let parent_exists = path.parent().is_some_and(Path::is_dir);
        // The list of drives, and a drive itself, can't be changed.
        let fixed = target.depth < 2;
        Ok(match request.method.as_str() {
            "OPTIONS" => reply_with("200 OK", "", "Allow: OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, COPY, MOVE, PROPFIND, PROPPATCH, LOCK, UNLOCK\r\n", b""),
            "PROPFIND" if exists => multistatus(&list(target, found, request.header("depth") != "0")),
            "GET" | "HEAD" if is_folder => reply_with("200 OK", "text/html", "", b"<html><body>RWSM: Windows drives for macOS.</body></html>"),
            "GET" | "HEAD" if exists => return send_file(client, request, path),
            "DELETE" if fixed => reply("403 Forbidden"),
            "DELETE" if exists => reply(if remove(path).is_ok() { "204 No Content" } else { "403 Forbidden" }),
            "PROPFIND" | "GET" | "HEAD" | "DELETE" => reply("404 Not Found"),
            "MKCOL" if fixed => reply("403 Forbidden"),
            "MKCOL" if exists => reply("405 Method Not Allowed"),
            "MKCOL" if !parent_exists => reply("409 Conflict"),
            "MKCOL" => reply(if fs::create_dir(path).is_ok() { "201 Created" } else { "403 Forbidden" }),
            "MOVE" | "COPY" => match self.destination(request) {
                Some(to) if !fixed && to.depth >= 2 => reply(if to.litter { "201 Created" } else if exists { transfer(request, path, &to.path) } else { "404 Not Found" }),
                _ => reply("403 Forbidden"),
            },
            "PROPPATCH" => multistatus(&format!("<D:response><D:href>{}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>", escape(&target.href))),
            "LOCK" => {
                // Every lock is given: there is one user and one Mac, and macOS mounts read-only without them.
                static NEXT: AtomicUsize = AtomicUsize::new(1);
                let token = format!("opaquelocktoken:rwsm-{:08x}-{:08x}", win::ticks() as u32, NEXT.fetch_add(1, Ordering::SeqCst));
                if !exists && !fixed && parent_exists { let _ = File::create_new(path); }   // a lock on a new name creates it
                reply_with("200 OK", XML, &format!("Lock-Token: <{token}>\r\n"), format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery>\
                    <D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth>\
                    <D:timeout>Second-3600</D:timeout><D:locktoken><D:href>{token}</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>").as_bytes())
            }
            "UNLOCK" => reply("204 No Content"),
            _ => reply("405 Method Not Allowed"),
        })
    }
}

struct Target { path: PathBuf, href: String, name: String, depth: usize, litter: bool }

/// Files macOS writes next to others on a network volume.
fn is_mac_litter(name: &str) -> bool {
    name.starts_with("._") || [".DS_Store", ".localized", ".metadata_never_index", ".Spotlight-V100", ".Trashes", ".fseventsd", ".hidden"].contains(&name)
}

/// Windows' own files, which nobody can open or which only confuse a Mac app.
fn is_windows_system(name: &str) -> bool {
    ["$recycle.bin", "system volume information", "pagefile.sys", "hiberfil.sys", "swapfile.sys", "dumpstack.log.tmp", "dumpstack.log",
        "$winreagent", "config.msi", "recovery", "$windows.~ws", "$windows.~bt", "$sysreset"].contains(&name.to_lowercase().as_str())
}

// ---- requests

struct Request { method: String, path: String, headers: HashMap<String, String> }
impl Request {
    fn header(&self, name: &str) -> &str { self.headers.get(name).map_or("", String::as_str) }
}

struct Client { socket: TcpStream, unread: Vec<u8> }

impl Client {
    fn fill(&mut self) -> io::Result<()> {
        let mut buffer = [0; 65536];
        match self.socket.read(&mut buffer)? {
            0 => Err(io::ErrorKind::UnexpectedEof.into()),
            n => { self.unread.extend_from_slice(&buffer[..n]); Ok(()) }
        }
    }

    fn line(&mut self) -> io::Result<String> {
        loop {
            if let Some(end) = self.unread.windows(2).position(|w| w == b"\r\n") {
                let line = String::from_utf8_lossy(&self.unread[..end]).into_owned();
                self.unread.drain(..end + 2);
                return Ok(line);
            }
            if self.unread.len() > 65536 { return Err(io::ErrorKind::InvalidData.into()); }
            self.fill()?;
        }
    }

    fn request(&mut self) -> io::Result<Request> {
        let mut first = self.line()?;
        while first.is_empty() { first = self.line()?; }
        let mut words = first.split_ascii_whitespace();
        let (Some(method), Some(path)) = (words.next(), words.next()) else { return Err(io::ErrorKind::InvalidData.into()) };
        let mut request = Request { method: method.into(), path: path.into(), headers: HashMap::new() };
        loop {
            let line = self.line()?;
            if line.is_empty() { return Ok(request); }
            let (name, value) = line.split_once(':').ok_or(io::ErrorKind::InvalidData)?;
            request.headers.insert(name.to_ascii_lowercase(), value.trim().into());
        }
    }

    fn take(&mut self, mut length: u64, sink: &mut impl FnMut(&[u8])) -> io::Result<()> {
        while length > 0 {
            if self.unread.is_empty() { self.fill()?; }
            let n = length.min(self.unread.len() as u64) as usize;
            sink(&self.unread[..n]);
            self.unread.drain(..n);
            length -= n as u64;
        }
        Ok(())
    }

    /// Hands over the request's whole body. Err: it ended before that.
    fn body(&mut self, request: &Request, mut sink: impl FnMut(&[u8])) -> io::Result<()> {
        if !request.header("transfer-encoding").to_ascii_lowercase().contains("chunked") {
            let length = request.header("content-length");
            let length = if length.is_empty() { 0 } else { length.parse().map_err(|_| io::ErrorKind::InvalidData)? };
            return self.take(length, &mut sink);
        }
        loop {
            let line = self.line()?;
            let size = u64::from_str_radix(line.split(';').next().unwrap_or_default().trim(), 16).map_err(|_| io::ErrorKind::InvalidData)?;
            if size == 0 {
                while !self.line()?.is_empty() {}
                return Ok(());
            }
            self.take(size, &mut sink)?;
            self.line()?;
        }
    }

    fn skip(&mut self, request: &Request) -> io::Result<()> { self.body(request, |_| {}) }
}

fn decode(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut out = Vec::new();
    while let Some(b) = bytes.next() {
        if b != b'%' { out.push(b); continue; }
        let digits = [bytes.next()?, bytes.next()?];
        out.push(u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?);
    }
    String::from_utf8(out).ok()
}

/// With letters and their accents as one character, as Windows writes them.
fn composed(text: &str) -> String {
    let from: Vec<u16> = text.encode_utf16().collect();
    let mut to = vec![0; from.len() + 1];   // it only gets shorter
    let length = unsafe { NormalizeString(NormalizationC, from.as_ptr(), from.len() as i32, to.as_mut_ptr(), to.len() as i32) };
    if length > 0 { String::from_utf16_lossy(&to[..length as usize]) } else { text.into() }
}

fn encode(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { out.push(b as char); } else { let _ = write!(out, "%{b:02X}"); }
        out
    })
}

fn escape(text: &str) -> String { text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;") }

// ---- replies

const XML: &str = "application/xml; charset=utf-8";

fn reply(status: &str) -> Vec<u8> { reply_with(status, "", "", b"") }

fn reply_with(status: &str, kind: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let kind = if kind.is_empty() { String::new() } else { format!("Content-Type: {kind}\r\n") };
    let mut out = format!("HTTP/1.1 {status}\r\nServer: RWSM\r\nDAV: 1,2\r\nMS-Author-Via: DAV\r\nContent-Length: {}\r\n{kind}{headers}\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

fn multistatus(responses: &str) -> Vec<u8> {
    reply_with("207 Multi-Status", XML, "", format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">{responses}</D:multistatus>").as_bytes())
}

/// Windows' file time.
fn now() -> u64 {
    let mut t = FILETIME::default();
    unsafe { GetSystemTimeAsFileTime(&mut t); }
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}

fn utc(time: u64) -> SYSTEMTIME {
    let mut t = SYSTEMTIME::default();
    unsafe { FileTimeToSystemTime(&FILETIME { dwLowDateTime: time as u32, dwHighDateTime: (time >> 32) as u32 }, &mut t); }
    t
}

fn http_date(time: u64) -> String {
    let t = utc(time);
    let day = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][t.wDayOfWeek as usize % 7];
    let month = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(t.wMonth as usize + 11) % 12];
    format!("{day}, {:02} {month} {:04} {:02}:{:02}:{:02} GMT", t.wDay, t.wYear, t.wHour, t.wMinute, t.wSecond)
}

fn iso_date(time: u64) -> String {
    let t = utc(time);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default().as_str() {
        "txt" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" => "text/javascript",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

struct Entry<'a> { href: String, name: &'a str, folder: bool, size: u64, time: u64, space: Option<(u64, u64)> }

impl<'a> Entry<'a> {
    fn file(href: String, name: &'a str, size: u64, time: u64) -> Entry<'a> { Entry { href, name, folder: false, size, time, space: None } }
    fn folder(href: String, name: &'a str, time: u64) -> Entry<'a> { Entry { href, name, folder: true, size: 0, time, space: None } }

    fn to_xml(&self) -> String {
        let mut x = format!("<D:response><D:href>{}</D:href><D:propstat><D:prop><D:displayname>{}</D:displayname>{}<D:getlastmodified>{}</D:getlastmodified><D:creationdate>{}</D:creationdate>",
            escape(&self.href), escape(self.name), if self.folder { "<D:resourcetype><D:collection/></D:resourcetype>" } else { "<D:resourcetype/>" },
            http_date(self.time), iso_date(self.time));
        if !self.folder {
            let _ = write!(x, "<D:getcontentlength>{}</D:getcontentlength><D:getcontenttype>{}</D:getcontenttype><D:getetag>\"{:x}-{:x}\"</D:getetag>", self.size, content_type(self.name), self.time, self.size);
        }
        if let Some((free, size)) = self.space {
            let _ = write!(x, "<D:quota-available-bytes>{free}</D:quota-available-bytes><D:quota-used-bytes>{}</D:quota-used-bytes>", size.saturating_sub(free));
        }
        x + "<D:supportedlock><D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock>\
            <D:lockdiscovery/></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
    }
}

/// A PROPFIND's answer: the folder or file itself, then what is in it.
fn list(target: &Target, found: Option<fs::Metadata>, children: bool) -> String {
    let space = |drive: &str| Some(host::disk_space(Path::new(&format!("{drive}:\\"))).unwrap_or_default());
    let Some(found) = found else {
        let mut out = Entry::folder(target.href.clone(), "Windows", now()).to_xml();
        for (drive, _) in storage::drives().filter(|(_, kind)| children && [DRIVE_FIXED, DRIVE_REMOVABLE].contains(kind)) {
            let letter = &drive[..1];
            out += &Entry { space: space(letter), ..Entry::folder(format!("{}{letter}/", target.href), letter, now()) }.to_xml();
        }
        return out;
    };
    if !found.is_dir() { return Entry::file(target.href.clone(), &target.name, found.len(), found.last_write_time()).to_xml(); }
    let folder = Entry::folder(format!("{}/", target.href), &target.name, found.last_write_time());
    let mut out = if target.depth == 1 { Entry { space: space(&target.name), ..folder } } else { folder }.to_xml();
    for item in fs::read_dir(&target.path).into_iter().flatten().flatten().filter(|_| children) {
        let name = item.file_name().to_string_lossy().into_owned();
        if is_windows_system(&name) || is_mac_litter(&name) { continue; }
        // The folder listing has the details already; only links need another look.
        let Ok(about) = item.metadata().and_then(|m| if m.is_symlink() { fs::metadata(item.path()) } else { Ok(m) }) else { continue };
        let href = format!("{}/{}", target.href, encode(&name));
        out += &if about.is_dir() { Entry::folder(href + "/", &name, about.last_write_time()) } else { Entry::file(href, &name, about.len(), about.last_write_time()) }.to_xml();
    }
    out
}

/// The part of a file a Range header asks for, as start and length. Err: it starts past the end.
fn range(header: &str, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some((from, to)) = header.strip_prefix("bytes=").and_then(|r| r.split_once('-')).filter(|_| size > 0) else { return Ok(None) };
    let (start, end) = match (from.trim().parse::<u64>(), to.trim().parse::<u64>()) {
        (Ok(start), Ok(end)) => (start, end.min(size - 1)),
        (Ok(start), Err(_)) if to.trim().is_empty() => (start, size - 1),
        (Err(_), Ok(last)) if from.trim().is_empty() => (if last == 0 { size } else { size.saturating_sub(last) }, size - 1),
        _ => return Ok(None),
    };
    if start >= size { return Err(()); }
    Ok((start <= end).then(|| (start, end - start + 1)))   // a reversed range is ignored
}

/// Sends the file itself and gives back nothing more to send, or the refusal.
fn send_file(client: &mut Client, request: &Request, path: &Path) -> io::Result<Vec<u8>> {
    let Ok((mut file, about)) = File::open(path).and_then(|f| { let m = f.metadata()?; Ok((f, m)) }) else { return Ok(reply("403 Forbidden")) };
    let size = about.len();
    let Ok(part) = range(request.header("range"), size) else {
        return Ok(reply_with("416 Range Not Satisfiable", "", &format!("Content-Range: bytes */{size}\r\n"), b""));
    };
    let (start, length) = part.unwrap_or((0, size));
    let mut head = format!("HTTP/1.1 {}\r\nServer: RWSM\r\nAccept-Ranges: bytes\r\nContent-Type: {}\r\nContent-Length: {length}\r\nLast-Modified: {}\r\n",
        if part.is_some() { "206 Partial Content" } else { "200 OK" }, content_type(&path.to_string_lossy()), http_date(about.last_write_time()));
    if part.is_some() { let _ = write!(head, "Content-Range: bytes {start}-{}/{size}\r\n", start + length - 1); }
    client.socket.write_all((head + "\r\n").as_bytes())?;
    if request.method == "GET" && length > 0 {
        file.seek(SeekFrom::Start(start))?;
        // Short: the reply can't be finished, so the connection ends here.
        let mut file = io::BufReader::with_capacity(1 << 20, file.take(length));
        if io::copy(&mut file, &mut client.socket)? != length { return Err(io::ErrorKind::UnexpectedEof.into()); }
    }
    Ok(Vec::new())
}

fn put(client: &mut Client, request: &Request, target: &Target) -> io::Result<Vec<u8>> {
    let path = &target.path;
    if target.depth < 2 || !path.parent().is_some_and(Path::is_dir) {
        client.skip(request)?;
        return Ok(reply(if target.depth < 2 { "403 Forbidden" } else { "409 Conflict" }));
    }
    let existed = path.exists();
    // Into a file next to it first: an upload that stops (the Mac sleeps, the connection drops) must
    // leave the Windows file as it was, not emptied or half written.
    let mut part = path.clone().into_os_string();
    part.push(".rwsm-upload");
    let mut file = File::create(&part);
    let mut failed = false;
    let received = client.body(request, |data| failed |= !file.as_mut().is_ok_and(|f| f.write_all(data).is_ok()));
    let saved = !failed && file.is_ok();
    drop(file);
    let done = received.is_ok() && saved && fs::rename(&part, path).is_ok();
    if !done { let _ = fs::remove_file(&part); }
    received?;
    Ok(reply(if !done { "403 Forbidden" } else if existed { "204 No Content" } else { "201 Created" }))
}

fn remove(path: &Path) -> io::Result<()> { if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) } }

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if !from.is_dir() { return fs::copy(from, to).map(|_| ()); }
    fs::create_dir_all(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        copy(&item.path(), &to.join(item.file_name()))?;
    }
    Ok(())
}

/// MOVE and COPY.
fn transfer(request: &Request, from: &Path, to: &Path) -> &'static str {
    let moving = request.method == "MOVE";
    let rename = || match fs::rename(from, to) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => copy(from, to).and_then(|_| remove(from)),
        done => done,
    };
    let real = |p: &Path| fs::canonicalize(p).ok();
    let (source, target) = (real(from), real(to));
    // Windows ignores case: renaming "photos" to "Photos" names the source itself, which replacing
    // the target would delete first.
    if source.is_some() && source == target {
        return if moving && rename().is_err() { "409 Conflict" } else { "204 No Content" };
    }
    // Into itself, or over a folder it is in: replacing that one would delete the source.
    let target_at = target.clone().or_else(|| Some(real(to.parent()?)?.join(to.file_name()?)));
    if let (Some(source), Some(target)) = (&source, &target_at) {
        if source.starts_with(target) || target.starts_with(source) { return "403 Forbidden"; }
    }
    if target.is_some() && request.header("overwrite").eq_ignore_ascii_case("f") { return "412 Precondition Failed"; }
    // A file replaces a file in one go; folders can't.
    if target.is_some() && (from.is_dir() || to.is_dir()) && remove(to).is_err() { return "409 Conflict"; }
    match if moving { rename() } else { copy(from, to) } {
        Err(_) => "409 Conflict",
        Ok(()) if target.is_some() => "204 No Content",
        Ok(()) => "201 Created",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture { share: Arc<Share>, folder: PathBuf, base: String }
    impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.folder); } }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let folder = std::env::temp_dir().join(format!("rwsm-share-{name}-{}", std::process::id()));
            fs::create_dir_all(&folder).unwrap();
            let base = format!("/secret/{}", folder.to_string_lossy().replace(':', "").split('\\').map(encode).collect::<Vec<_>>().join("/"));
            Fixture { share: Share::start(0, "secret").unwrap(), folder, base }
        }

        /// The whole answer to one request, whose connection then ends.
        fn send(&self, method: &str, name: &str, headers: &str, body: &str) -> String {
            let mut socket = TcpStream::connect(("127.0.0.1", self.share.port)).unwrap();
            write!(socket, "{method} {}/{name} HTTP/1.1\r\nConnection: close\r\n{headers}\r\n{body}", self.base).unwrap();
            socket.shutdown(std::net::Shutdown::Write).unwrap();
            let mut answer = Vec::new();
            let _ = socket.read_to_end(&mut answer);
            String::from_utf8_lossy(&answer).into_owned()
        }

        fn status(&self, method: &str, name: &str, headers: &str, body: &str) -> String {
            self.send(method, name, headers, body).get(9..12).unwrap_or_default().into()
        }

        fn to(&self, name: &str) -> String { format!("Destination: http://10.0.2.2:1{}/{name}\r\n", self.base) }
        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    #[test]
    fn renames_without_losing_files() {
        let f = Fixture::new("move");
        fs::create_dir(f.folder.join("photos")).unwrap();
        fs::write(f.folder.join("photos\\a.txt"), "keep").unwrap();
        assert_eq!(f.status("MOVE", "photos", &f.to("Photos"), ""), "204");
        assert_eq!(f.names(), ["Photos"]);
        assert_eq!(f.status("MOVE", "Photos/a.txt", &f.to("Photos/a.txt"), ""), "204");
        // Over the folder it is in, and into itself.
        assert_eq!(f.status("MOVE", "Photos/a.txt", &f.to("Photos"), ""), "403");
        assert_eq!(f.status("COPY", "Photos", &f.to("Photos/inner"), ""), "403");
        assert_eq!(fs::read_to_string(f.folder.join("Photos\\a.txt")).unwrap(), "keep");

        assert_eq!(f.status("COPY", "Photos", &f.to("Copy"), ""), "201");
        fs::write(f.folder.join("b.txt"), "new").unwrap();
        assert_eq!(f.status("MOVE", "b.txt", &(f.to("Copy/a.txt") + "Overwrite: F\r\n"), ""), "412");
        assert_eq!(f.status("MOVE", "b.txt", &f.to("Copy/a.txt"), ""), "204");
        assert_eq!(fs::read_to_string(f.folder.join("Copy\\a.txt")).unwrap(), "new");
        assert_eq!(f.status("MOVE", "gone", &f.to("x"), ""), "404");
        assert_eq!(f.status("DELETE", "Copy", "", ""), "204");
        assert_eq!(f.names(), ["Photos"]);
    }

    #[test]
    fn an_upload_replaces_a_file_only_when_complete() {
        let f = Fixture::new("put");
        let file = f.folder.join("ž.txt");
        fs::write(&file, "old").unwrap();
        assert_eq!(f.send("PUT", "%C5%BE.txt", "Content-Length: 100\r\n", "half"), "");
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        assert_eq!(f.names(), ["ž.txt"]);
        assert_eq!(f.status("PUT", "%C5%BE.txt", "Content-Length: 3\r\n", "new"), "204");
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(f.status("PUT", "chunked", "Transfer-Encoding: chunked\r\n", "3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n"), "201");
        assert_eq!(fs::read_to_string(f.folder.join("chunked")).unwrap(), "abcde");
        assert_eq!(f.status("PUT", "none/x", "Content-Length: 1\r\n", "x"), "409");
        assert_eq!(f.status("MKCOL", "new", "", ""), "201");
        assert_eq!(f.status("LOCK", "locked", "", ""), "200");
        assert_eq!(f.names(), ["chunked", "locked", "new", "ž.txt"]);
    }

    #[test]
    fn finds_names_as_macos_spells_them() {
        let f = Fixture::new("accents");
        fs::create_dir(f.folder.join("ž")).unwrap();
        assert_eq!(f.status("PUT", "z%CC%8C/e%CC%81.txt", "Content-Length: 3\r\n", "new"), "201");
        assert_eq!(fs::read_to_string(f.folder.join("ž\\é.txt")).unwrap(), "new");
        assert_eq!(f.status("GET", "%C5%BE/e%CC%81.txt", "", ""), "200");
        fs::write(f.folder.join("e\u{301}"), "").unwrap();   // made by a Mac, on a USB stick
        assert_eq!(f.status("DELETE", "e%CC%81", "", ""), "204");
        assert_eq!(f.names(), ["ž"]);
    }

    #[test]
    fn sends_parts_of_a_file() {
        let f = Fixture::new("range");
        fs::write(f.folder.join("f.bin"), "0123456789".repeat(10)).unwrap();
        let past = f.send("GET", "f.bin", "Range: bytes=200-\r\n", "");
        assert!(past.starts_with("HTTP/1.1 416 ") && past.contains("Content-Range: bytes */100\r\n"));
        let reversed = f.send("GET", "f.bin", "Range: bytes=50-10\r\n", "");
        assert!(reversed.starts_with("HTTP/1.1 200 ") && reversed.contains("Content-Length: 100\r\n"));
        let part = f.send("GET", "f.bin", "Range: bytes=10-19\r\n", "");
        assert!(part.starts_with("HTTP/1.1 206 ") && part.contains("Content-Range: bytes 10-19/100\r\n") && part.ends_with("\r\n\r\n0123456789"));
        assert!(f.send("GET", "f.bin", "Range: bytes=-3\r\n", "").ends_with("\r\n\r\n789"));
        assert!(f.send("HEAD", "f.bin", "", "").ends_with("\r\n\r\n"));
    }

    #[test]
    fn lists_folders_and_keeps_mac_litter_away() {
        let f = Fixture::new("list");
        fs::write(f.folder.join("a & b.txt"), "12345").unwrap();
        fs::create_dir(f.folder.join("sub")).unwrap();
        fs::write(f.folder.join("pagefile.sys"), "").unwrap();
        assert_eq!(f.status("PUT", "._a", "Content-Length: 4\r\n", "meta"), "201");
        assert!(f.send("GET", "._a", "", "").ends_with("meta"));
        assert_eq!(f.names(), ["a & b.txt", "pagefile.sys", "sub"]);
        let list = f.send("PROPFIND", "", "Depth: 1\r\n", "");
        assert!(list.contains("<D:displayname>a &amp; b.txt</D:displayname>") && list.contains("/a%20%26%20b.txt</D:href>"));
        assert!(list.contains("<D:getcontentlength>5<") && list.contains("/sub/</D:href>"));
        assert!(!list.contains("pagefile") && !list.contains("._a"));
        assert!(!f.send("PROPFIND", "", "Depth: 0\r\n", "").contains("/sub/"));
        assert_eq!(http_date(116444736000000000), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(iso_date(116444736000000000), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn answers_only_its_own_addresses() {
        let f = Fixture::new("paths");
        for bad in ["/", "/other/C", "/secretC", "/secret/CC", "/secret/C/../x", "/secret/C/%2e%2e/x", "/secret/C/a%5Cb", "/secret/C/a%3Ab", "/secret/C/%zz"] {
            assert!(f.share.target(bad).is_none(), "{bad}");
        }
        assert_eq!(f.share.target("/secret/c/Users/x%20y?q").unwrap().path, Path::new("C:\\Users\\x y"));
        assert_eq!(f.share.target("/secret/c").unwrap().path, Path::new("C:\\"));
        assert_eq!(f.share.target("/secret/").unwrap().depth, 0);
        assert!(f.share.guest_url().ends_with("/secret/"));
        f.share.set_enabled(false);
        assert_eq!(f.status("PROPFIND", "", "", ""), "403");
    }
}
