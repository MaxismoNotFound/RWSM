//! Who answers on RWSM's port. A plain connect() to 127.0.0.1:17421 also succeeds when another
//! program listens there, so RWSM took that program for its own service, never started rwsmd and
//! showed the browser's "didn't send any data" page.
use crate::win::{from_wide, Handle};
use std::net::Ipv4Addr;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::Networking::WinSock::AF_INET;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;

pub const SERVICE_PORT: u16 = 17421;
pub const SERVICE_EXE: &str = "rwsmd.exe";

/// Every running process: its id and file name ("360tray.exe"). A snapshot, not OpenProcess: that one is
/// refused for a protected or elevated program, the very kind that tends to sit on the port.
pub fn processes() -> Vec<(u32, String)> {
    let mut found = Vec::new();
    unsafe {
        let Some(snap) = Handle::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)) else { return found };
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = size_of_val(&e) as u32;
        let mut more = Process32FirstW(snap.0, &mut e);
        while more != 0 {
            found.push((e.th32ProcessID, from_wide(&e.szExeFile)));
            more = Process32NextW(snap.0, &mut e);
        }
    }
    found
}

/// Processes a connection to 127.0.0.1:port can reach: listening on 127.0.0.1 or on every address.
pub fn port_listeners(port: u16) -> Vec<u32> {
    let mut buf: Vec<u32> = Vec::new();   // u32: the table's alignment
    let mut size = 0u32;
    let mut rc = ERROR_INSUFFICIENT_BUFFER;
    for _ in 0..5 {   // the table can grow in between
        buf.resize((size as usize).div_ceil(4), 0);
        let table = if buf.is_empty() { std::ptr::null_mut() } else { buf.as_mut_ptr().cast() };
        rc = unsafe { GetExtendedTcpTable(table, &mut size, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_LISTENER, 0) };
        if rc != ERROR_INSUFFICIENT_BUFFER { break; }
    }
    if rc != NO_ERROR || buf.is_empty() { return Vec::new(); }
    let rows = unsafe {
        let table = buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
        std::slice::from_raw_parts((&raw const (*table).table).cast::<MIB_TCPROW_OWNER_PID>(), (*table).dwNumEntries as usize)
    };
    rows.iter()
        .filter(|r| u16::from_be(r.dwLocalPort as u16) == port)
        .filter(|r| [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED].contains(&Ipv4Addr::from(u32::from_be(r.dwLocalAddr))))
        .map(|r| r.dwOwningPid)
        .collect()
}

fn named_listeners(port: u16) -> Vec<(u32, String)> {
    let pids = port_listeners(port);
    if pids.is_empty() { return Vec::new(); }
    let all = processes();
    pids.into_iter()
        .map(|pid| (pid, all.iter().find(|p| p.0 == pid).map(|p| p.1.clone()).unwrap_or_default()))
        .collect()
}

/// Is `exe` listening on the port? Windows gives a connection to 127.0.0.1 to the program bound to
/// exactly that address, so rwsmd is reached even while another one listens on 0.0.0.0.
fn listening(port: u16, exe: &str) -> bool {
    named_listeners(port).iter().any(|(_, name)| name.eq_ignore_ascii_case(exe))
}

fn conflict(port: u16, exe: &str) -> Option<String> {
    let (pid, name) = named_listeners(port).into_iter().find(|(_, name)| !name.eq_ignore_ascii_case(exe))?;
    let name = if name.is_empty() { "Process" } else { &name };
    Some(format!("RWSM couldn't start because another program is using port {port} on this PC:\n\n{name} (process ID {pid})\n\n\
                  Close that program, then open RWSM again."))
}

pub fn service_listening() -> bool { listening(SERVICE_PORT, SERVICE_EXE) }

/// What to tell the user when rwsmd couldn't start because of another program on its port; None
/// when none is in the way.
pub fn port_conflict() -> Option<String> { conflict(SERVICE_PORT, SERVICE_EXE) }

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    /// Real sockets on this PC: who is listening on a port, as RWSM's launchers ask it.
    #[test]
    fn tells_rwsmd_from_another_program() {
        let me = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        assert!(processes().iter().any(|(pid, name)| *pid == std::process::id() && *name == me));

        // Another program on every address: it accepts connections to 127.0.0.1, but it isn't rwsmd.
        let other = TcpListener::bind("0.0.0.0:0").unwrap();
        let port = other.local_addr().unwrap().port();
        assert!(!listening(port, "rwsmd.exe"));
        assert!(listening(port, &me));
        let message = conflict(port, "rwsmd.exe").unwrap();
        assert!(message.contains(&me) && message.contains(&port.to_string()), "{message}");
        assert_eq!(conflict(port, &me), None);

        // rwsmd binds beside it and gets the connections.
        let service = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        service.accept().unwrap();
        drop((service, other));

        assert!(!listening(port, &me));
        assert_eq!(conflict(port, "rwsmd.exe"), None);
    }
}
