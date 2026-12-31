//! RWSM's logs in <RWSM folder>\logs. Every line starts with the date and time.
//!
//!   rwsm.log      the main log: what RWSM was run on (written at each start), then what happened
//!                that matters, with INFO / WARN / ERROR, so a report shows what went wrong first.
//!   system.txt   the PC, RWSM and runtime as they were at the last start.
//!   runtime.log, provision.log, window-stream.log ...  each part's own details.
//!
//! A file past its size limit starts over; the one before stays as <name>.1, so a problem is
//! never overwritten by the next start. Writing a log never fails the caller.
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Level { Info, Warn, Error }

static LOCK: Mutex<()> = Mutex::new(());

fn write(root: &Path, file: &str, lines: &str, max_bytes: u64) {
    let dir = root.join("logs");
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(file);
    let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if fs::metadata(&path).is_ok_and(|m| m.len() >= max_bytes) {
        let _ = fs::rename(&path, dir.join(format!("{file}.1")));
    }
    if let Ok(mut out) = OpenOptions::new().append(true).create(true).open(path) {
        let _ = out.write_all(lines.as_bytes());
    }
}

/// Local time, "2026-12-17 16:30:01".
pub fn timestamp() -> String {
    let t = unsafe { let mut t = std::mem::zeroed(); GetLocalTime(&mut t); t };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn trimmed(s: &str) -> &str { s.trim_end_matches(['\n', '\r', ' ']) }

/// "2026-12-17 16:30:01  ERROR  setup     text"; lines after the first are indented under the text.
fn format_line(when: &str, level: Level, area: &str, text: &str) -> String {
    let level = match level { Level::Info => "INFO ", Level::Warn => "WARN ", Level::Error => "ERROR" };
    let head = format!("{when}  {level}  {area:<9.9} ");
    let body = trimmed(text).replace('\r', "").replace('\n', &format!("\n{}", " ".repeat(head.len())));
    format!("{head}{body}\n")
}

/// Appends `text` (its lines each with a time) to logs\<file>.
pub fn append(root: &Path, file: &str, text: &str) { append_max(root, file, text, 4 << 20); }

pub fn append_max(root: &Path, file: &str, text: &str, max_bytes: u64) {
    let body = trimmed(text);
    if body.is_empty() { return; }
    let when = timestamp();
    let lines: String = body.split('\n').map(|l| format!("{when}  {}\n", l.strip_suffix('\r').unwrap_or(l))).collect();
    write(root, file, &lines, max_bytes);
}

/// One event in the main log, logs\rwsm.log.
pub fn event(root: &Path, level: Level, area: &str, text: &str) {
    if trimmed(text).is_empty() { return; }
    write(root, "rwsm.log", &format_line(&timestamp(), level, area, text), 2 << 20);
}

/// The same entry in a part's own log and in the main one.
pub fn both(root: &Path, file: &str, level: Level, area: &str, text: &str) {
    append(root, file, text);
    event(root, level, area, text);
}

/// What a failed command said last: its last line with text, for the main log.
pub fn last_text_line(output: &str, max_chars: usize) -> String {
    output.lines().rev().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("----"))
        .map(|l| l.chars().take(max_chars).collect()).unwrap_or_default()
}

/// Before the engine starts again: its log and macOS' serial output of the run before go to
/// logs\qemu-previous.log and logs\serial-previous.log, and those of the four runs before that to
/// -previous-2 up to -previous-5. Each start begins both files anew,
/// which erased what a crash had written by the time a report was made.
pub fn keep_previous_run(root: &Path, vm_dir: &Path) {
    let logs = root.join("logs");
    let _ = fs::create_dir_all(&logs);
    for name in ["qemu", "serial"] {
        let source = vm_dir.join("logs").join(format!("{name}.log"));
        if fs::metadata(&source).is_ok_and(|m| m.len() > 0) {
            let kept = |n: u32| logs.join(if n == 1 { format!("{name}-previous.log") } else { format!("{name}-previous-{n}.log") });
            for n in (1..5).rev() { let _ = fs::rename(kept(n), kept(n + 1)); }
            let _ = fs::copy(source, kept(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_lines() {
        assert_eq!(format_line("2026-12-17 16:30:01", Level::Error, "setup", "failed\r\nsecond\n"),
            "2026-12-17 16:30:01  ERROR  setup     failed\n                                      second\n");
        assert_eq!(format_line("T", Level::Info, "averyveryverylongarea", "x"), "T  INFO   averyvery x\n");
        assert_eq!(last_text_line("a\nE:\\qemu.exe: Failed to bind socket\n----\n\n", 300), "E:\\qemu.exe: Failed to bind socket");
        assert_eq!(last_text_line("\n \n", 300), "");
    }

    #[test]
    fn writes_and_rotates() {
        let root = &std::env::temp_dir().join(format!("rwsm-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(root);
        let get = |f: &str| fs::read_to_string(root.join("logs").join(f)).unwrap_or_default();
        append(root, "runtime.log", "one\ntwo\n");
        let t = get("runtime.log");
        assert!(t.len() == 2 * 25 && &t[19..24] == "  one" && t.contains("  two\n"), "{t}");
        append_max(root, "runtime.log", "three", 10);   // past the limit: starts over, keeps the old one
        append_max(root, "runtime.log", "four", 1);     // and replaces the one kept before
        assert!(get("runtime.log.1").contains("three") && get("runtime.log").contains("four"));
        both(root, "runtime.log", Level::Warn, "graphics", "lost 2");
        assert!(get("rwsm.log").contains("WARN   graphics  lost 2\n"));
        event(root, Level::Info, "rwsm", "  \n");         // nothing to say: nothing written
        assert!(!get("rwsm.log").contains("INFO"));

        fs::create_dir_all(root.join("vm\\logs")).unwrap();
        fs::write(root.join("vm\\logs\\qemu.log"), "crash").unwrap();
        keep_previous_run(root, &root.join("vm"));
        assert_eq!(get("qemu-previous.log"), "crash");
        assert!(!root.join("logs\\serial-previous.log").exists());
        for n in 1..=6 { fs::write(root.join("vm\\logs\\qemu.log"), n.to_string()).unwrap(); keep_previous_run(root, &root.join("vm")); }
        assert_eq!(["qemu-previous.log", "qemu-previous-2.log", "qemu-previous-5.log", "qemu-previous-6.log"].map(get), ["6", "5", "2", ""]);
        fs::remove_dir_all(root).unwrap();
    }
}
