//! Windows' OpenSSH, the way into macOS: its programs, RWSM's key and the forwarded port.
use crate::child;
use crate::win::{wide, Handle};
use std::ffi::OsStr;
use std::net::TcpListener;
use std::os::windows::io::AsRawSocket;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, OpenProcessToken};

pub const TOOLS_MISSING: &str = "OpenSSH tools (ssh, scp and ssh-keygen) were not found. RWSM checks Windows System32/OpenSSH, Program Files/OpenSSH and PATH. Install Windows' OpenSSH Client or add a complete OpenSSH installation to PATH, then try again. Your macOS disk is kept.";
const DEFAULT_PORT: u16 = 2222;
const OPTIONS: [&str; 4] = ["IdentitiesOnly=yes", "BatchMode=yes", "StrictHostKeyChecking=no", "UserKnownHostsFile=NUL"];

fn find_tool(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    folders.iter().filter(|f| !f.as_os_str().is_empty()).map(|f| f.join(format!("{name}.exe"))).find(|f| f.is_file())
}

fn tool_folders() -> Vec<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let mut folders = Vec::new();
    folders.extend(var("SystemRoot").map(|s| Path::new(&s).join("System32\\OpenSSH")));
    folders.extend(["ProgramW6432", "ProgramFiles"].into_iter().filter_map(var).map(|p| Path::new(&p).join("OpenSSH")));
    folders.extend(var("PATH").iter().flat_map(std::env::split_paths));
    folders
}

/// "ssh", "scp" or "ssh-keygen", with its full path.
pub fn tool(name: &str) -> Option<PathBuf> { find_tool(name, &tool_folders()) }

pub fn tools_available() -> bool { ["ssh", "scp", "ssh-keygen"].iter().all(|t| tool(t).is_some()) }

/// Leaves a file or folder to the current account alone, without inherited permissions.
pub fn restrict_to_current_account(path: &Path) -> bool {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 { return false; }
        let token = Handle(token);
        let mut size = 0;
        GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut size);
        let mut user = vec![0u64; (size as usize).div_ceil(8)];   // u64: TOKEN_USER's alignment
        if size == 0 || GetTokenInformation(token.0, TokenUser, user.as_mut_ptr().cast(), size, &mut size) == 0 { return false; }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;

        let mut entry: EXPLICIT_ACCESS_W = std::mem::zeroed();
        entry.grfAccessPermissions = FILE_ALL_ACCESS;
        entry.grfAccessMode = SET_ACCESS;
        entry.grfInheritance = if path.is_dir() { SUB_CONTAINERS_AND_OBJECTS_INHERIT } else { NO_INHERITANCE };
        entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
        entry.Trustee.TrusteeType = TRUSTEE_IS_USER;
        entry.Trustee.ptstrName = sid.cast();
        let mut acl = null_mut();
        if SetEntriesInAclW(1, &entry, null(), &mut acl) != ERROR_SUCCESS { return false; }
        let name = wide(path);
        let rc = SetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, null_mut(), null_mut(), acl, null());
        LocalFree(acl.cast());
        if rc != ERROR_SUCCESS { return false; }

        // Some drives take the call and keep no permissions (exFAT): read back what is there.
        let (mut actual, mut descriptor) = (null_mut(), null_mut());
        if GetNamedSecurityInfoW(name.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
            null_mut(), null_mut(), &mut actual, null_mut(), &mut descriptor) != ERROR_SUCCESS { return false; }
        let (mut control, mut revision, mut ace) = (0, 0, null_mut());
        let ok = !actual.is_null()
            && GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0 && control & SE_DACL_PROTECTED != 0
            && (*actual).AceCount == 1 && GetAce(actual, 0, &mut ace) != 0 && {
                let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                (*ace).Header.AceType == 0 /* ACCESS_ALLOWED_ACE_TYPE */ && EqualSid(sid, (&raw mut (*ace).SidStart).cast()) != 0
                    && (*ace).Mask & FILE_ALL_ACCESS == FILE_ALL_ACCESS
            };
        LocalFree(descriptor);
        ok
    }
}

/// RWSM's private key for macOS, readable by this account alone. The key stays in its installation. If that
/// drive can't keep permissions, a protected copy on the Windows profile's drive is used, one per
/// installation.
pub fn private_key(root: &Path) -> Option<PathBuf> {
    let key = root.join("runtime\\config\\guest\\id_ed25519");
    if !key.is_file() { return None; }
    if restrict_to_current_account(&key) { return Some(key); }
    profile_copy(root, &key, Path::new(&std::env::var_os("LOCALAPPDATA")?))
}

fn profile_copy(root: &Path, key: &Path, local: &Path) -> Option<PathBuf> {
    // FNV-1a: a stable name, and not the same one for unrelated installations.
    let id = root.components().collect::<PathBuf>().to_string_lossy().bytes()
        .fold(14695981039346656037u64, |h, c| (h ^ c as u64).wrapping_mul(1099511628211));
    let dir = local.join("RWSM\\ssh").join(format!("{id:016x}"));
    std::fs::create_dir_all(&dir).ok()?;
    if !restrict_to_current_account(&dir) { return None; }
    let copy = dir.join("id_ed25519");
    let same = std::fs::read(key).ok()? == std::fs::read(&copy).unwrap_or_default();
    if same && restrict_to_current_account(&copy) { return Some(copy); }
    let temp = dir.join(format!("key-{}-{}.tmp", std::process::id(), unsafe { GetCurrentThreadId() }));
    let made = std::fs::copy(key, &temp).is_ok() && restrict_to_current_account(&temp)
        && unsafe { MoveFileExW(wide(&temp).as_ptr(), wide(&copy).as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } != 0;
    if !made { let _ = std::fs::remove_file(&temp); return None; }
    restrict_to_current_account(&copy).then_some(copy)
}

pub fn vm_toml(root: &Path) -> PathBuf { root.join("runtime\\reims-ctl\\vms\\rwsm-default\\vm.toml") }

/// The runtime's SSH forward (127.0.0.1:<port> -> macOS :22): `ssh_port` in vm.toml, 2222 without it.
/// It used to be 2222 everywhere; another program already there (a dev container, another VM, Docker,
/// WSL's port proxy) made the engine fail to start or RWSM talk to the wrong server. RuntimeHost and setup
/// move it to a free port before starting the runtime.
pub fn port(root: &Path) -> u16 { port_in(&std::fs::read_to_string(vm_toml(root)).unwrap_or_default()) }

fn port_in(toml: &str) -> u16 {
    toml.lines().filter_map(|l| l.split_once('=')).filter(|(k, _)| k.trim() == "ssh_port")
        .find_map(|(_, v)| leading_number(v).filter(|&p| p > 0)).unwrap_or(DEFAULT_PORT)
}

/// The number a value starts with ("2222 # comment").
pub fn leading_number<T: std::str::FromStr>(v: &str) -> Option<T> {
    let v = v.trim_start();
    v[..v.find(|c: char| !c.is_ascii_digit()).unwrap_or(v.len())].parse().ok()
}

/// Listens on 127.0.0.1:<port> with nobody else able to: std's sockets would share it.
pub fn bind_exclusive(port: u16) -> std::io::Result<TcpListener> {
    use windows_sys::Win32::Networking::WinSock::*;
    unsafe {
        drop(TcpListener::bind("127.0.0.1:0")?);   // starts Winsock
        let s = WSASocketW(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP, null(), 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
        if s == INVALID_SOCKET { return Err(std::io::Error::from_raw_os_error(WSAGetLastError())); }
        let listener = <TcpListener as std::os::windows::io::FromRawSocket>::from_raw_socket(s as _);
        let on = 1i32;
        setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (&raw const on).cast(), 4);
        let mut a: SOCKADDR_IN = std::mem::zeroed();
        a.sin_family = AF_INET;
        a.sin_port = port.to_be();
        a.sin_addr.S_un.S_addr = u32::from(std::net::Ipv4Addr::LOCALHOST).to_be();
        if bind(listener.as_raw_socket() as SOCKET, (&raw const a).cast(), size_of_val(&a) as i32) != 0
            || listen(listener.as_raw_socket() as SOCKET, SOMAXCONN as i32) != 0 {
            return Err(std::io::Error::from_raw_os_error(WSAGetLastError()));
        }
        Ok(listener)
    }
}

/// Nothing listens on 127.0.0.1:<port> and nothing holds it exclusively.
pub fn port_free(port: u16) -> bool { bind_exclusive(port).is_ok() }

/// A free port for the SSH forward: the preferred one, 2222, then a RWSM range, then one the system
/// hands out. None only if the system has no ports at all.
pub fn free_port(preferred: u16) -> Option<u16> {
    [preferred, DEFAULT_PORT].into_iter().chain(52222..52322).find(|&p| p > 0 && port_free(p))
        .or_else(|| Some(bind_exclusive(0).ok()?.local_addr().ok()?.port()))
}

/// `ssh` or `scp` with RWSM's key and options, up to the host. None without the program or the key.
pub fn command(root: &Path, name: &str, connect_timeout_s: u32) -> Option<Command> {
    let mut c = Command::new(tool(name)?);
    c.arg("-i").arg(private_key(root)?).arg(if name == "scp" { "-P" } else { "-p" }).arg(port(root).to_string());
    for o in OPTIONS { c.args(["-o", o]); }
    c.args(["-o", "LogLevel=ERROR", "-o", &format!("ConnectTimeout={connect_timeout_s}")]);
    Some(c)
}

pub const HOST: &str = "rwsm@127.0.0.1";

/// When something last ran in macOS or was copied, in win::ticks(): RWSM pauses an idle macOS.
pub static LAST_ACTIVITY: AtomicU64 = AtomicU64::new(0);
pub fn touch() { LAST_ACTIVITY.store(crate::win::ticks(), Ordering::Relaxed); }

/// `ssh` with a check that macOS still answers, up to the command to run there.
pub fn session(root: &Path) -> Option<Command> {
    let mut c = command(root, "ssh", 10)?;
    c.args(["-o", "ServerAliveInterval=10", "-o", "ServerAliveCountMax=3", HOST]);
    Some(c)
}

fn run(cmd: Option<Command>, timeout: Duration) -> Option<(i32, String)> {
    touch();
    let done = child::output(&mut cmd?, timeout);
    touch();
    done
}

/// Runs a shell command in macOS as its user: its exit code and what it wrote. None: it couldn't start
/// or took too long; ssh itself gives 255 when macOS doesn't answer.
pub fn exec(root: &Path, command: &str, timeout: Duration) -> Option<(i32, String)> {
    let mut c = session(root)?;
    c.arg(command);
    run(Some(c), timeout)
}

/// What a command in macOS wrote, whatever its exit code.
pub fn text(root: &Path, command: &str, timeout: Duration) -> String { exec(root, command, timeout).map_or_else(String::new, |(_, out)| out) }

pub fn ok(root: &Path, command: &str, timeout: Duration) -> bool { exec(root, command, timeout).is_some_and(|(code, _)| code == 0) }

fn copy(root: &Path, from: &OsStr, to: &OsStr, timeout: Duration) -> bool {
    let c = command(root, "scp", 10).map(|mut c| { c.arg("-q").arg(from).arg(to); c });
    run(c, timeout).is_some_and(|(code, _)| code == 0)
}

/// Copies a file into macOS; `to` is relative to its user's home.
pub fn copy_in(root: &Path, file: &Path, to: &str) -> bool {
    copy(root, file.as_os_str(), format!("{HOST}:{to}").as_ref(), Duration::from_secs(2 * 3600))   // a 12 GB Xcode archive on a slow disk
}

pub fn copy_out(root: &Path, from: &str, file: &Path) -> bool {
    copy(root, format!("{HOST}:{from}").as_ref(), file.as_os_str(), Duration::from_secs(120))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_port() {
        assert_eq!(port_in(""), 2222);
        assert_eq!(port_in("[network]\r\n  ssh_port = 52230\r\n"), 52230);
        assert_eq!(port_in("my_ssh_port = 5\nssh_port=0\nssh_port = 70000\nssh_port = 2300 # moved"), 2300);
    }

    #[test]
    fn a_taken_port_is_not_free() {
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(!port_free(port));
        assert!(free_port(port).is_some_and(|p| p != port));
        drop(held);
        assert!(port_free(port));
    }

    #[test]
    fn protects_the_key() {
        let root = &std::env::temp_dir().join(format!("rwsm-key-test-{}", std::process::id()));
        let guest = root.join("runtime\\config\\guest");
        std::fs::create_dir_all(&guest).unwrap();
        assert_eq!(private_key(root), None);
        let key = guest.join("id_ed25519");
        std::fs::write(&key, "one").unwrap();
        assert_eq!(private_key(root).as_ref(), Some(&key));   // the temp folder is on a drive with permissions
        let copy = profile_copy(root, &key, root).unwrap();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "one");
        std::fs::write(&key, "two").unwrap();
        assert_eq!(profile_copy(root, &key, root).as_ref(), Some(&copy));
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "two");
        assert!(std::fs::read_dir(copy.parent().unwrap()).unwrap().count() == 1);
        std::fs::remove_dir_all(root).unwrap();
    }
}
