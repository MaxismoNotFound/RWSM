//! Calls to rwsmd's local HTTP API. Every call blocks, so the window makes them on a worker thread (ui::task).
use serde_json::Value;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const SERVICE: &str = "127.0.0.1:17421";

pub fn http(method: &str, path: &str, body: &str) -> io::Result<(u16, Vec<u8>)> { http_within(method, path, body, None) }

/// Gives up when rwsmd sends nothing for this long.
fn http_within(method: &str, path: &str, body: &str, silence: Option<Duration>) -> io::Result<(u16, Vec<u8>)> {
    let mut s = TcpStream::connect(SERVICE)?;
    s.set_read_timeout(silence)?;
    s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {SERVICE}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())?;
    let mut raw = Vec::new();
    let end = s.read_to_end(&mut raw);
    match parse(&raw) {
        Some(reply) => Ok(reply),   // whole, even if the connection was then reset instead of closed
        None => Err(end.err().unwrap_or_else(|| io::ErrorKind::UnexpectedEof.into())),
    }
}

fn parse(raw: &[u8]) -> Option<(u16, Vec<u8>)> {
    let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..head_end]).ok()?;
    let mut lines = head.split("\r\n");
    let code = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let len: usize = lines.find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")))?.1.trim().parse().ok()?;
    Some((code, raw.get(head_end + 4..head_end + 4 + len)?.to_vec()))
}

/// None: rwsmd didn't answer. An error status without its own "ok" gets "ok": false.
fn call(method: &str, path: &str, body: &str, silence: Option<Duration>) -> Option<Value> {
    let (code, bytes) = http_within(method, path, body, silence).ok()?;
    let mut v = serde_json::from_slice(&bytes)
        .or_else(|_| serde_json::from_str(&String::from_utf8_lossy(&bytes)))
        .unwrap_or_else(|_| serde_json::json!({}));
    if !(200..300).contains(&code) {
        if let Some(o) = v.as_object_mut() {
            o.entry("ok").or_insert(Value::Bool(false));
        }
    }
    Some(v)
}

pub fn get(path: &str) -> Option<Value> { call("GET", path, "", None) }
pub fn post(path: &str, body: &str) -> Option<Value> { call("POST", path, body, None) }
pub fn get_within(path: &str, silence: Duration) -> Option<Value> { call("GET", path, "", Some(silence)) }
pub fn post_within(path: &str, body: &str, silence: Duration) -> Option<Value> { call("POST", path, body, Some(silence)) }

/// Reading the answers: a missing or differently typed field is empty, zero or false.
pub trait Json {
    fn s(&self, key: &str) -> &str;
    fn b(&self, key: &str) -> bool;
    fn n(&self, key: &str) -> f64;
    fn ok(&self) -> bool { self.b("ok") }
    /// The service's own error, or `other` when it sent none.
    fn error_or(&self, other: &str) -> String {
        Some(self.s("error")).filter(|e| !e.is_empty()).unwrap_or(other).to_string()
    }
}

impl Json for Value {
    fn s(&self, key: &str) -> &str { self[key].as_str().unwrap_or("") }
    fn b(&self, key: &str) -> bool { self[key].as_bool().unwrap_or(false) }
    fn n(&self, key: &str) -> f64 { self[key].as_f64().unwrap_or(0.0) }
}

/// No answer reads as {}: not ok, no error text.
impl Json for Option<Value> {
    fn s(&self, key: &str) -> &str { self.as_ref().map_or("", |v| v.s(key)) }
    fn b(&self, key: &str) -> bool { self.as_ref().is_some_and(|v| v.b(key)) }
    fn n(&self, key: &str) -> f64 { self.as_ref().map_or(0.0, |v| v.n(key)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_whole_replies_only() {
        let raw = b"HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd";
        assert_eq!(parse(raw), Some((409, b"abcd".to_vec())));
        assert_eq!(parse(&raw[..raw.len() - 1]), None);
        assert_eq!(parse(b""), None);
    }

    #[test]
    fn missing_fields_are_empty() {
        let v: Option<Value> = None;
        assert!(!v.ok());
        assert_eq!(v.error_or("x"), "x");
        assert_eq!(serde_json::json!({"error": "e"}).error_or("x"), "e");
    }
}
