//! The password of macOS' "rwsm" account: saved on this PC, changed inside macOS, and what macOS
//! needs to sign in with it by itself.
use crate::guest::base64;
use crate::{child, ssh, win::wide};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows_sys::Win32::Storage::FileSystem::*;

const NOT_RESPONDING: &str = "The macOS runtime is not responding. Start it, then try again.";

/// Runs a shell script inside macOS and gives its exit code (255: no connection, -1: not started).
type Runner<'a> = &'a mut dyn FnMut(&str) -> i32;

fn guest_file(root: &Path, name: &str) -> PathBuf { root.join("runtime\\config\\guest").join(name) }

/// macOS' automatic login expects this obfuscated, padded form in /etc/kcpassword.
pub fn kc_password(password: &str) -> Vec<u8> {
    const KEY: [u8; 11] = [0x7D, 0x89, 0x52, 0x23, 0xD2, 0xBC, 0xDD, 0xEA, 0xA3, 0xB9, 0x1F];
    let mut bytes = password.as_bytes().to_vec();
    bytes.resize((bytes.len() + 1).next_multiple_of(12), 0);
    bytes.iter().zip(KEY.iter().cycle()).map(|(b, k)| b ^ k).collect()
}

/// The script and secret are delivered on stdin, not in a command line or the local HTTP API.
fn run_in_guest(root: &Path, script: &str) -> i32 {
    ssh::command(root, "ssh", 8)
        .and_then(|mut c| child::status_with_input(c.args(["-T", ssh::HOST, "/bin/sh", "-s"]), script.as_bytes(), Duration::from_secs(60)))
        .unwrap_or(-1)
}

/// None when the file is missing, empty or too long.
fn saved(path: &Path) -> Option<String> {
    let text = String::from_utf8(fs::read(path).ok()?).ok()?;
    let text = text.trim_end_matches(['\r', '\n']);
    (!text.is_empty() && text.len() <= 128).then(|| text.into())
}

/// An unfinished change leaves password.pending; the saved password stays readable meanwhile
/// (reconcile decides which of the two macOS accepts).
pub fn read(root: &Path) -> Result<String, String> {
    let path = guest_file(root, "password");
    if !path.exists() { return Err("The runtime password is not available on this PC.".into()); }
    saved(&path).ok_or_else(|| "The saved runtime password is invalid.".into())
}

/// True while an interrupted change left password.pending behind.
pub fn pending(root: &Path) -> bool { guest_file(root, "password.pending").exists() }

fn adopt_pending(root: &Path) -> bool {
    let (from, to) = (wide(guest_file(root, "password.pending")), wide(guest_file(root, "password")));
    unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) != 0 }
}

/// Asks macOS which password it accepts and keeps that one (needs the runtime awake).
pub fn reconcile(root: &Path) -> Result<(), String> { reconcile_with(root, &mut |s| run_in_guest(root, s)) }

fn reconcile_with(root: &Path, run: Runner) -> Result<(), String> {
    let file = guest_file(root, "password.pending");
    if !file.exists() { return Ok(()); }
    let Some(proposed) = saved(&file) else {
        let _ = fs::remove_file(file);   // empty or corrupt: nothing to keep
        return Ok(());
    };
    // Exit 0: macOS accepts the pending password (the change went through); 1: it doesn't.
    let script = r#"# rwsm-reconcile
set -u
pw=$(printf %s '@PASSWORD@' | /usr/bin/base64 -D)
/usr/bin/dscl . -authonly rwsm "$pw" >/dev/null 2>&1 && exit 0
exit 1
"#.replace("@PASSWORD@", &base64(proposed.as_bytes()));
    match run(&script) {
        0 if adopt_pending(root) => Ok(()),
        0 => Err("RWSM couldn't save the runtime password. Check that the RWSM folder is writable.".into()),
        1 => { let _ = fs::remove_file(file); Ok(()) }
        _ => Err(NOT_RESPONDING.into()),
    }
}

pub fn change(root: &Path, password: &str) -> Result<(), String> {
    change_with(root, password, &mut |s| run_in_guest(root, s), Duration::from_secs(2))
}

fn change_with(root: &Path, password: &str, run: Runner, retry: Duration) -> Result<(), String> {
    if !(8..=128).contains(&password.len()) { return Err("Use 8 to 128 characters.".into()); }
    if !password.bytes().all(|c| (32..=126).contains(&c)) { return Err("Use standard printable characters without line breaks.".into()); }
    // The macOS runtime may still be waking from an idle pause or finishing its boot: the first SSH
    // connection can fail although the next one, seconds later, succeeds. Users got "not responding"
    // with the runtime visibly running. No pending change is written until one is reachable.
    let reachable = (0..3).any(|attempt| {
        if attempt > 0 { std::thread::sleep(retry); }
        run("exit 0\n") == 0
    });
    if !reachable { return Err(NOT_RESPONDING.into()); }
    // Finish an earlier interrupted change first, instead of refusing every change forever.
    reconcile_with(root, run)?;
    // The saved password is only needed to keep the login keychain in step. The account itself
    // is reset with RWSM's passwordless sudo, so a saved password that no longer matches macOS
    // (the "shown password doesn't work" reports) can always be replaced.
    let old = read(root).unwrap_or_default();
    let file = guest_file(root, "password.pending");
    // Exclusive creation prevents two windows from changing the account at the same time.
    let mut out = fs::OpenOptions::new().write(true).create_new(true).open(&file)
        .map_err(|_| "Another password change is in progress. Try again in a moment.")?;
    if out.write_all(password.as_bytes()).and_then(|_| out.sync_all()).is_err() {
        drop(out);
        let _ = fs::remove_file(file);
        return Err("Could not save the pending password.".into());
    }
    drop(out);
    // With the old password, change it as the account itself: an account holding a Secure
    // Token (the first one made in Setup Assistant) refuses root's reset without it, which
    // read as "the connection was interrupted". Without it, root resets the account.
    // Exit 16: nothing changed, macOS still has the old password (not an interruption).
    // The last step keeps the login keychain unlockable with the new password (no prompt for the old one).
    let script = r#"set -u
old=$(printf %s '@OLD@' | /usr/bin/base64 -D)
new=$(printf %s '@PASSWORD@' | /usr/bin/base64 -D)
sudo -n /usr/bin/true >/dev/null 2>&1 || exit 12
old_ok=0; [ -n "$old" ] && /usr/bin/dscl . -authonly rwsm "$old" >/dev/null 2>&1 && old_ok=1
tmp=$(/usr/bin/mktemp /tmp/rwsm-password.XXXXXX) || exit 13
dest=/private/etc/.rwsm-kcpassword-$$
trap 'rm -f "$tmp"; sudo -n rm -f "$dest"' EXIT
printf %s '@KC@' | /usr/bin/base64 -D > "$tmp" || exit 13
sudo -n /bin/cp "$tmp" "$dest" && sudo -n /bin/chmod 600 "$dest" && sudo -n /usr/sbin/chown root:wheel "$dest" || exit 13
changed=0
if [ "$old_ok" = 1 ]; then /usr/bin/dscl . -passwd /Users/rwsm "$old" "$new" >/dev/null 2>&1 && changed=1; fi
if [ "$changed" = 0 ]; then
  if [ "$old_ok" = 1 ]; then sudo -n /usr/sbin/sysadminctl -resetPasswordFor rwsm -newPassword "$new" -adminUser rwsm -adminPassword "$old" >/dev/null 2>&1 && changed=1; fi
  [ "$changed" = 0 ] && sudo -n /usr/bin/dscl . -passwd /Users/rwsm "$new" >/dev/null 2>&1 && changed=1
fi
[ "$changed" = 1 ] || exit 16
/usr/bin/dscl . -authonly rwsm "$new" >/dev/null 2>&1 || exit 16
if ! sudo -n /bin/mv -f "$dest" /private/etc/kcpassword; then
  [ "$old_ok" = 1 ] && sudo -n /usr/bin/dscl . -passwd /Users/rwsm "$old" && exit 14
  exit 15
fi
if [ "$old_ok" = 1 ]; then /usr/bin/security set-keychain-password -o "$old" -p "$new" "$HOME/Library/Keychains/login.keychain-db" >/dev/null 2>&1 || true; fi
exit 0
"#.replace("@OLD@", &base64(old.as_bytes())).replace("@PASSWORD@", &base64(password.as_bytes())).replace("@KC@", &base64(&kc_password(password)));
    let rc = run(&script);
    if rc == 0 {
        return if adopt_pending(root) { Ok(()) } else {
            Err("macOS accepted the new password, but RWSM could not save it. It will be saved the next time you open Settings.".into())
        };
    }
    if !(11..=14).contains(&rc) && rc != 16 {
        return Err("The connection to the runtime was interrupted. RWSM will check which password macOS accepted the next time you open or change it.".into());
    }
    let _ = fs::remove_file(file);
    Err(match rc {
        12 => "The runtime account can't make changes right now. Restart the runtime and try again.",
        16 => "macOS refused the new password and kept the current one. Try a longer password, with letters and numbers.",
        _ => "The password could not be changed. Start the runtime and try again.",
    }.into())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum AutoLogin {
    /// Nothing was missing.
    Ready,
    /// Written again: macOS signs in at its next boot.
    Restored,
    /// macOS has another password than RWSM saved; nothing was changed.
    PasswordRejected,
    /// macOS didn't answer, or it couldn't be written.
    Unavailable,
}

/// Checks what macOS needs to sign in by itself and writes back what is missing.
pub fn restore_auto_login(root: &Path) -> AutoLogin { restore_auto_login_with(root, &mut |s| run_in_guest(root, s)) }

fn restore_auto_login_with(root: &Path, run: Runner) -> AutoLogin {
    let Ok(password) = read(root) else { return AutoLogin::Unavailable };
    // A password macOS doesn't accept must never reach kcpassword: automatic login would fail with it.
    // loginwindow can't use preferences only root can read, so that counts as missing too.
    let script = r#"# rwsm-auto-login
set -u
pw=$(printf %s '@PASSWORD@' | /usr/bin/base64 -D)
sudo -n /usr/bin/true >/dev/null 2>&1 || exit 12
/usr/bin/dscl . -authonly rwsm "$pw" >/dev/null 2>&1 || exit 16
prefs=/Library/Preferences/com.apple.loginwindow
tmp=$(/usr/bin/mktemp /tmp/rwsm-auto-login.XXXXXX) || exit 13
dest=/private/etc/.rwsm-kcpassword-$$
trap 'rm -f "$tmp"; sudo -n rm -f "$dest"' EXIT
printf %s '@KC@' | /usr/bin/base64 -D > "$tmp" || exit 13
[ -r "$prefs.plist" ] && [ "$(/usr/bin/defaults read "$prefs" autoLoginUser 2>/dev/null)" = rwsm ] && sudo -n /usr/bin/cmp -s "$tmp" /private/etc/kcpassword && exit 0
sudo -n /bin/cp "$tmp" "$dest" && sudo -n /bin/chmod 600 "$dest" && sudo -n /usr/sbin/chown root:wheel "$dest" && sudo -n /bin/mv -f "$dest" /private/etc/kcpassword || exit 13
sudo -n /usr/bin/defaults write "$prefs" autoLoginUser rwsm && sudo -n /bin/chmod 644 "$prefs.plist" || exit 13
exit 10
"#.replace("@PASSWORD@", &base64(password.as_bytes())).replace("@KC@", &base64(&kc_password(&password)));
    match run(&script) {
        0 => AutoLogin::Ready,
        10 => AutoLogin::Restored,
        16 => AutoLogin::PasswordRejected,
        _ => AutoLogin::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obfuscates_as_macos_does() {
        assert_eq!(kc_password("abc"), [0x1c, 0xeb, 0x31, 0x23, 0xd2, 0xbc, 0xdd, 0xea, 0xa3, 0xb9, 0x1f, 0x7d]);
        assert_eq!((kc_password("elevenchars").len(), kc_password("twelve chars").len()), (12, 24));
    }

    #[test]
    fn changes_are_all_or_nothing() {
        let root = &std::env::temp_dir().join(format!("rwsm-password-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(root);
        fs::create_dir_all(guest_file(root, "")).unwrap();
        fs::write(guest_file(root, "password"), "original123").unwrap();
        // (probe, script) results of a pretend macOS, and the last script it got.
        let mut last = String::new();
        let mut change = |password: &str, probe: i32, result: i32| {
            let r = change_with(root, password, &mut |s| if s == "exit 0\n" { probe } else { last = s.into(); result }, Duration::ZERO);
            (r.err().unwrap_or_default(), pending(root), last.clone())
        };
        assert_eq!(change("short", 0, 0).0, "Use 8 to 128 characters.");
        assert!(change("line\nbreaks", 0, 0).0.contains("printable"));
        let (error, waiting, _) = change("new password 123", 255, 0);
        assert!(error == NOT_RESPONDING && !waiting);
        // A saved password that macOS no longer accepts must not block a change (sudo resets it).
        let (error, waiting, script) = change("new password 123", 0, 12);
        assert!(error.contains("can't make changes") && !waiting);
        assert!(!script.contains("authonly rwsm \"$old\" >/dev/null 2>&1 || exit") && !script.contains("new password 123") && !script.contains('@'));
        assert_eq!(read(root).unwrap(), "original123");
        // macOS refused the new password: it kept the old one, so nothing stays pending.
        let (error, waiting, script) = change("new password 123", 0, 16);
        assert!(error.contains("refused") && !waiting && script.contains("-passwd /Users/rwsm \"$old\" \"$new\""));
        // The saved password stays readable while a change is unresolved.
        let (error, waiting, _) = change("new password 123", 0, 255);
        assert!(error.contains("interrupted") && waiting);
        assert_eq!(read(root).unwrap(), "original123");
        // An interrupted change that macOS did apply: the pending password is adopted.
        assert_eq!(reconcile_with(root, &mut |_| 255).unwrap_err(), NOT_RESPONDING);
        reconcile_with(root, &mut |_| 0).unwrap();
        assert!(!pending(root) && read(root).unwrap() == "new password 123");
        // One that macOS did not apply is dropped.
        fs::write(guest_file(root, "password.pending"), "third password 789").unwrap();
        reconcile_with(root, &mut |_| 1).unwrap();
        assert!(!pending(root) && read(root).unwrap() == "new password 123");
        // A pending file left behind is resolved by the next change.
        fs::write(guest_file(root, "password.pending"), "third password 789").unwrap();
        change_with(root, "fourth password 000", &mut |_| 0, Duration::ZERO).unwrap();
        assert!(!pending(root) && read(root).unwrap() == "fourth password 000");

        // Automatic login is checked and written back, only with a password macOS accepts.
        let mut script = String::new();
        for (code, want) in [(0, AutoLogin::Ready), (10, AutoLogin::Restored), (16, AutoLogin::PasswordRejected), (13, AutoLogin::Unavailable), (255, AutoLogin::Unavailable)] {
            assert_eq!(restore_auto_login_with(root, &mut |s| { script = s.into(); code }), want);
        }
        assert!(!script.contains("fourth password 000") && script.contains("autoLoginUser rwsm") && !script.contains('@'));
        assert!(script.find("-authonly rwsm") < script.find("/private/etc/kcpassword"));
        assert_eq!(restore_auto_login_with(&root.join("missing"), &mut |_| 0), AutoLogin::Unavailable);
        fs::remove_dir_all(root).unwrap();
    }
}
