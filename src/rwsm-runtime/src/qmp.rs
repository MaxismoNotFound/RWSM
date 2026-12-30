//! The engine's control connection, in QEMU's protocol (QMP), over its unix sockets: keys, clicks, pictures of the screen.
use crate::{paths, win};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::windows::io::FromRawSocket;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinSock::*;

/// A short wait for a reply, for keys and clicks.
const INPUT: Duration = Duration::from_secs(2);

/// A unix stream socket at this path, not inherited by child processes: an ssh that inherited one
/// would keep the engine's single-client monitor busy after this program closed it.
fn unix_socket(path: &Path, use_address: unsafe extern "system" fn(SOCKET, *const SOCKADDR, i32) -> i32) -> Option<SOCKET> {
    static WINSOCK: std::sync::Once = std::sync::Once::new();
    WINSOCK.call_once(|| unsafe { WSAStartup(0x202, &mut std::mem::zeroed()); });
    // The same bytes the engine got on its command line, which is in Windows' own code page.
    let bytes = win::ansi(path);
    let mut address = SOCKADDR_UN { sun_family: AF_UNIX, sun_path: [0; 108] };
    if bytes.len() >= address.sun_path.len() { return None; }
    for (to, from) in address.sun_path.iter_mut().zip(&bytes) { *to = *from as _; }
    unsafe {
        let socket = WSASocketW(AF_UNIX as i32, SOCK_STREAM, 0, std::ptr::null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
        if socket == INVALID_SOCKET { return None; }
        if use_address(socket, (&raw const address).cast(), size_of::<SOCKADDR_UN>() as i32) != 0 { closesocket(socket); return None; }
        Some(socket)
    }
}

/// The other end, for RWSM's own engine.
pub struct Server(SOCKET);

impl Server {
    pub fn new(path: &Path) -> Option<Server> { let s = Server(unix_socket(path, bind)?); (unsafe { listen(s.0, 4) } == 0).then_some(s) }

    /// The next client. Rust's own listener refuses addresses that aren't the internet's.
    pub fn accept(&self) -> Option<TcpStream> {
        let s = unsafe { accept(self.0, std::ptr::null_mut(), std::ptr::null_mut()) };
        (s != INVALID_SOCKET).then(|| unsafe { TcpStream::from_raw_socket(s as _) })
    }
}
impl Drop for Server { fn drop(&mut self) { unsafe { closesocket(self.0); } } }

struct Conn { socket: TcpStream, unread: Vec<u8> }

impl Conn {
    fn open(path: &Path, timeout: Duration) -> Option<Conn> {
        let socket = unsafe { TcpStream::from_raw_socket(unix_socket(path, connect)? as _) };
        socket.set_write_timeout(Some(timeout)).ok()?;
        let mut conn = Conn { socket, unread: Vec::new() };
        conn.socket.set_read_timeout(Some(timeout)).ok()?;
        conn.line()?;   // the greeting
        conn.command(r#"{"execute":"qmp_capabilities"}"#, timeout)?.ok()?;
        Some(conn)
    }

    fn line(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.unread.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.unread.drain(..=end).collect();
                return Some(String::from_utf8_lossy(line.trim_ascii_end()).into_owned());
            }
            if self.unread.len() > 1 << 20 { return None; }
            let mut buf = [0; 8192];
            let n = self.socket.read(&mut buf).ok().filter(|&n| n > 0)?;
            self.unread.extend_from_slice(&buf[..n]);
        }
    }

    /// The engine's reply: Ok when it did it, Err when it refused. None: the connection is gone.
    fn command(&mut self, json: &str, timeout: Duration) -> Option<Result<String, String>> {
        self.socket.set_read_timeout(Some(timeout)).ok()?;
        self.socket.write_all(format!("{json}\n").as_bytes()).ok()?;
        loop {   // past the events the engine sends on its own
            let line = self.line()?;
            if line.contains("\"return\"") { return Some(Ok(line)); }
            if line.contains("\"error\"") { return Some(Err(line)); }
        }
    }

    fn done(&mut self, json: &str) -> bool { matches!(self.command(json, INPUT), Some(Ok(_))) }
}

/// The qcode of the key that types this character, and whether it needs Shift.
fn key_for(c: char) -> Option<(bool, &'static str)> {
    const LETTERS: &str = "abcdefghijklmnopqrstuvwxyz";
    const DIGITS: &str = "0123456789";
    const SHIFTED_DIGITS: &str = ")!@#$%^&*(";
    let letter = c.to_ascii_lowercase();
    if let Some(i) = LETTERS.find(letter) { return Some((c.is_ascii_uppercase(), &LETTERS[i..=i])); }
    if let Some(i) = DIGITS.find(c) { return Some((false, &DIGITS[i..=i])); }
    if let Some(i) = SHIFTED_DIGITS.find(c) { return Some((true, &DIGITS[i..=i])); }
    Some(match c {
        ' ' => (false, "spc"),
        '\n' => (false, "ret"),
        '\t' => (false, "tab"),
        '-' => (false, "minus"),
        '_' => (true, "minus"),
        '=' => (false, "equal"),
        '+' => (true, "equal"),
        '/' => (false, "slash"),
        '?' => (true, "slash"),
        '\\' => (false, "backslash"),
        '|' => (true, "backslash"),
        '.' => (false, "dot"),
        '>' => (true, "dot"),
        ',' => (false, "comma"),
        '<' => (true, "comma"),
        ';' => (false, "semicolon"),
        ':' => (true, "semicolon"),
        '\'' => (false, "apostrophe"),
        '"' => (true, "apostrophe"),
        '[' => (false, "bracket_left"),
        '{' => (true, "bracket_left"),
        ']' => (false, "bracket_right"),
        '}' => (true, "bracket_right"),
        '`' => (false, "grave_accent"),
        '~' => (true, "grave_accent"),
        _ => return None,
    })
}

/// The command that presses (true) or releases (false) these keys.
fn keys(events: &[(&str, bool)]) -> String {
    let events: Vec<_> = events.iter()
        .map(|(key, down)| format!(r#"{{"type":"key","data":{{"down":{down},"key":{{"type":"qcode","data":"{key}"}}}}}}"#))
        .collect();
    format!(r#"{{"execute":"input-send-event","arguments":{{"events":[{}]}}}}"#, events.join(","))
}

fn screendump(picture: &Path) -> String {
    let file = picture.to_string_lossy().replace('\\', "/");
    format!(r#"{{"execute":"screendump","arguments":{{"filename":"{file}","device":"gfx","head":0,"format":"ppm"}}}}"#)
}

/// One connection per call. The engine serves one client at a time on each socket.
#[derive(Clone)]
pub struct Client { socket: PathBuf }

impl Default for Client {
    /// The runtime's own socket. RWSM_QMP_SOCKET (dev aid) drives another VM, e.g. a test copy.
    fn default() -> Client {
        let other = std::env::var_os("RWSM_QMP_SOCKET").filter(|s| !s.is_empty()).map(PathBuf::from);
        Client { socket: other.unwrap_or_else(|| paths::root().join("runtime\\reims-ctl\\vms\\rwsm-default\\qmp.sock")) }
    }
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Client { Client { socket: socket.into() } }

    /// The engine's reply. Err holds what the engine refused with, or nothing when it couldn't be reached.
    pub fn execute(&self, json: &str, timeout: Duration) -> Result<String, String> {
        Conn::open(&self.socket, timeout).and_then(|mut c| c.command(json, timeout)).unwrap_or_else(|| Err(String::new()))
    }

    /// What the VM is doing ("running", "paused", ...). None: it couldn't be asked.
    pub fn status(&self, timeout: Duration) -> Option<String> {
        let reply: serde_json::Value = serde_json::from_str(&self.execute(r#"{"execute":"query-status"}"#, timeout).ok()?).ok()?;
        Some(reply["return"]["status"].as_str()?.into())
    }

    /// Writes the guest's screen to a PPM file.
    pub fn screendump(&self, picture: &Path) -> Result<(), String> { self.execute(&screendump(picture), Duration::from_secs(5)).map(|_| ()) }

    /// Clicks with the left button at this place; the whole screen is 32767 wide and high.
    pub fn click(&self, x: i32, y: i32) -> bool {
        let Some(mut c) = Conn::open(&self.socket, INPUT) else { return false };
        let move_to = |x: i32| format!(r#"{{"execute":"input-send-event","arguments":{{"device":"gfx","head":0,"events":[{{"type":"abs","data":{{"axis":"x","value":{x}}}}},{{"type":"abs","data":{{"axis":"y","value":{y}}}}}]}}}}"#);
        let button = |down: bool| format!(r#"{{"execute":"input-send-event","arguments":{{"events":[{{"type":"btn","data":{{"down":{down},"button":"left"}}}}]}}}}"#);
        // From a little beside it, so that macOS sees the pointer move even when it was already there.
        c.done(&move_to(if x >= 64 { x - 64 } else { x + 64 }));
        sleep(Duration::from_millis(30));
        if !c.done(&move_to(x)) { return false; }
        // The tablet is polled every 10 ms and macOS needs a moment to settle what is under the
        // pointer; a short press gets lost under the load of the first sign-in.
        sleep(Duration::from_millis(80));
        if !c.done(&button(true)) { return false; }
        sleep(Duration::from_millis(80));
        let released = c.done(&button(false));
        if !released { c.done(&button(false)); }   // or the button stays down
        released
    }

    /// Presses (true) and releases (false) these keys at once.
    pub fn keys(&self, events: &[(&str, bool)]) -> bool { self.execute(&keys(events), INPUT).is_ok() }

    /// Turns macOS's display on again. Some screens ignore Shift alone, so the pointer moves too; neither does anything.
    pub fn wake(&self) {
        let _ = self.execute(r#"{"execute":"input-send-event","arguments":{"events":[{"type":"abs","data":{"axis":"x","value":1000}},{"type":"abs","data":{"axis":"y","value":1000}}]}}"#, INPUT);
        self.key("shift");
    }

    pub fn key(&self, key: &str) -> bool { self.combo(&[key], Duration::from_millis(30)) }

    /// Presses these keys together, holds them and lets them go.
    pub fn combo(&self, combo: &[&str], hold: Duration) -> bool {
        let Some(mut c) = Conn::open(&self.socket, INPUT) else { return false };
        let down: Vec<_> = combo.iter().map(|&k| (k, true)).collect();
        let up: Vec<_> = combo.iter().rev().map(|&k| (k, false)).collect();
        let pressed = c.done(&keys(&down));
        if pressed { sleep(hold); }
        let released = c.done(&keys(&up));
        if pressed && !released { c.done(&keys(&up)); }   // or the modifiers stay down
        pressed && released
    }

    /// Types this text. Each wait has to stay above usb-kbd's 10 ms poll, or its 16-entry queue
    /// overflows and loses releases.
    pub fn type_text(&self, text: &str, hold: Duration, gap: Duration) -> bool {
        if text.is_empty() { return true; }
        let Some(mut c) = Conn::open(&self.socket, INPUT) else { return false };
        // Any modifier an earlier shortcut or a failed attempt left down.
        if !c.done(&keys(&["shift", "shift_r", "ctrl", "ctrl_r", "meta_l", "meta_r"].map(|k| (k, false)))) { return false; }
        sleep(hold.min(Duration::from_millis(15)));
        let mut shift = false;
        let typed = text.chars().all(|ch| {
            let Some((needs_shift, key)) = key_for(ch) else { return false };
            if needs_shift != shift {
                shift = true;   // released below if this fails
                if !c.done(&keys(&[("shift", needs_shift)])) { return false; }
                shift = needs_shift;
                sleep(hold);
            }
            let pressed = c.done(&keys(&[(key, true)]));
            if pressed { sleep(hold); }
            let released = c.done(&keys(&[(key, false)]));
            if pressed && !released { c.done(&keys(&[(key, false)])); }
            sleep(gap);
            pressed && released
        });
        if !shift { return typed; }
        let released = c.done(&keys(&[("shift", false)]));
        if !released { c.done(&keys(&[("shift", false)])); }
        sleep(gap);
        typed && released
    }
}

/// One connection kept open for many commands: a Client pays the connection and the greeting each
/// time, which put them into every keystroke and every picture. It needs a socket of its own;
/// while that isn't there (an older runtime profile, or a stopped runtime) it uses the shared one.
pub struct Session { own: PathBuf, shared: Client, state: Mutex<State> }
#[derive(Default)]
struct State { conn: Option<Conn>, missing_since: Option<Instant> }

impl Session {
    pub fn new(own: impl Into<PathBuf>, shared: Client) -> Session { Session { own: own.into(), shared, state: Mutex::default() } }

    fn state(&self) -> std::sync::MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }

    pub fn execute(&self, json: &str, timeout: Duration) -> Result<String, String> {
        let mut state = self.state();
        for _ in 0..2 {   // again on a new connection when the engine dropped this one
            if state.conn.is_none() {
                if state.missing_since.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) { break; }
                state.conn = Conn::open(&self.own, timeout);
                state.missing_since = state.conn.is_none().then(Instant::now);
            }
            let Some(conn) = &mut state.conn else { break };
            if let Some(reply) = conn.command(json, timeout) { return reply; }
            state.conn = None;
        }
        drop(state);
        self.shared.execute(json, timeout)
    }

    pub fn screendump(&self, picture: &Path) -> Result<(), String> { self.execute(&screendump(picture), Duration::from_secs(5)).map(|_| ()) }

    pub fn close(&self) { self.state().conn = None; }
}

/// The width, height and RGB pixels of a binary PPM picture.
pub fn read_ppm(file: &[u8]) -> Option<(usize, usize, &[u8])> {
    let mut rest = file;
    let mut word = || {
        rest = rest.trim_ascii_start();
        let (word, after) = rest.split_at(rest.iter().position(u8::is_ascii_whitespace)?);
        rest = after;
        std::str::from_utf8(word).ok()
    };
    if word()? != "P6" { return None; }
    let (width, height, max) = (word()?.parse::<usize>().ok()?, word()?.parse::<usize>().ok()?, word()?);
    if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) || max != "255" { return None; }
    Some((width, height, rest.get(1..1 + width * height * 3)?))
}

/// What stands before the pixels of a BMP: BGR rows from the top down, each padded to 4 bytes.
pub fn bmp_header(width: usize, height: usize) -> Vec<u8> {
    let size = (width * 3).next_multiple_of(4) * height;
    let mut header = b"BM".to_vec();
    for n in [54 + size, 0, 54, 40, width] { header.extend((n as u32).to_le_bytes()); }
    header.extend((-(height as i32)).to_le_bytes());
    for n in [1 | 24 << 16, 0, size, 0, 0, 0, 0] { header.extend((n as u32).to_le_bytes()); }   // 1 plane, 24 bits
    header
}

/// A PPM picture as a BMP, half the size when it is wider than 1280.
pub fn ppm_to_bmp(file: &[u8]) -> Option<Vec<u8>> {
    let (width, height, rgb) = read_ppm(file)?;
    let step = if width > 1280 { 2 } else { 1 };
    let (w, h) = (width / step, height / step);
    let mut bmp = bmp_header(w, h);
    for y in 0..h {
        let row = &rgb[y * step * width * 3..];
        for x in 0..w { let p = x * step * 3; bmp.extend([row[p + 2], row[p + 1], row[p]]); }
        bmp.extend(std::iter::repeat_n(0, w % 4));
    }
    Some(bmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn listen_at(name: &str) -> (PathBuf, TcpListener) {
        let path = std::env::temp_dir().join(format!("rwsm-qmp-{name}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let socket = unix_socket(&path, bind).unwrap();
        assert_eq!(unsafe { listen(socket, 1) }, 0);
        (path, unsafe { TcpListener::from_raw_socket(socket as _) })
    }

    /// Greets one client and gives each of its commands the next reply; returns the commands.
    /// `on_first` runs while the connection is open.
    fn serve(listener: &TcpListener, replies: &[&str], on_first: impl FnOnce()) -> (Vec<String>, BufReader<TcpStream>) {
        let socket = unsafe { accept(std::os::windows::io::AsRawSocket::as_raw_socket(listener) as _, std::ptr::null_mut(), std::ptr::null_mut()) };
        let mut to = unsafe { TcpStream::from_raw_socket(socket as _) };
        to.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut from = BufReader::new(to.try_clone().unwrap());
        to.write_all(b"{\"QMP\":{}}\n").unwrap();
        let mut on_first = Some(on_first);
        let commands = std::iter::once(&r#"{"return":{}}"#).chain(replies).map(|reply| {
            let mut line = String::new();
            from.read_line(&mut line).unwrap();
            if let Some(f) = on_first.take() { f(); }
            to.write_all(format!("{{\"event\":\"RESUME\"}}\n{reply}\n").as_bytes()).unwrap();
            line
        }).skip(1).collect();
        (commands, from)
    }

    #[test]
    fn retries_a_rejected_key_release() {
        let (path, listener) = listen_at("keys");
        let (sent, ok) = std::thread::scope(|s| {
            let server = s.spawn(|| serve(&listener, &[r#"{"return":{}}"#, r#"{"error":{"class":"GenericError"}}"#, r#"{"return":{}}"#], || {}).0);
            let ok = Client::new(&path).combo(&["ctrl", "c"], Duration::ZERO);
            (server.join().unwrap(), ok)
        });
        std::fs::remove_file(path).unwrap();
        assert!(!ok);
        assert_eq!(sent[0].trim(), keys(&[("ctrl", true), ("c", true)]));
        assert_eq!(sent[1].trim(), keys(&[("c", false), ("ctrl", false)]));
        assert_eq!(sent[1], sent[2]);
    }

    #[test]
    fn children_do_not_keep_the_connection() {
        for persistent in [false, true] {
            let (path, listener) = listen_at(if persistent { "session" } else { "client" });
            std::thread::scope(|s| {
                let server = s.spawn(|| {
                    let mut child = None;
                    let (_, mut from) = serve(&listener, &[r#"{"return":{"status":"running"}}"#], || {
                        // Piped, so that Windows lets it inherit whatever can be.
                        child = Some(std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::piped()).spawn().unwrap());
                    });
                    // Twice: Windows sometimes doesn't wake a read that waits while the other end closes.
                    let end = from.read_line(&mut String::new()).or_else(|_| from.read_line(&mut String::new()));
                    let mut child = child.unwrap();
                    assert!(child.try_wait().unwrap().is_none());
                    child.kill().unwrap();
                    assert_eq!(end.unwrap(), 0);
                });
                let query = r#"{"execute":"query-status"}"#;
                let client = Client::new(&path);
                let reply = if persistent { Session::new(&path, client).execute(query, INPUT) } else { client.execute(query, INPUT) };
                assert!(reply.unwrap().contains("running"));
                server.join().unwrap();
            });
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn knows_every_key_of_a_us_keyboard() {
        for c in (' '..='~').chain(['\n', '\t']) { assert!(key_for(c).is_some(), "{c:?}"); }
        assert_eq!((key_for('Q'), key_for('2'), key_for('@'), key_for('č')), (Some((true, "q")), Some((false, "2")), Some((true, "2")), None));
    }

    #[test]
    fn makes_a_bmp() {
        let bmp = ppm_to_bmp(b"P6\n1 2\n255\n\x01\x02\x03\x04\x05\x06").unwrap();
        assert_eq!(bmp.len(), 62);
        assert_eq!(&bmp[2..6], &62u32.to_le_bytes());
        assert_eq!(&bmp[22..26], &(-2i32).to_le_bytes());
        assert_eq!(&bmp[54..], &[3, 2, 1, 0, 6, 5, 4, 0]);
        let wide = [b"P6 1282 2 255 ".as_slice(), &[7; 1282 * 2 * 3]].concat();
        assert_eq!(ppm_to_bmp(&wide).unwrap().len(), 54 + 1924);
        assert!(ppm_to_bmp(b"P6 2 2 255 short").is_none());
    }
}
