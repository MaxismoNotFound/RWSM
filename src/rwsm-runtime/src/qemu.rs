//! RWSM's own options, kept in vm.toml as extra arguments. RWSM up to 0.2.9 started QEMU with them and its runtimes have them, so the engine reads the
//! same ones; it takes the setup files from them and does the rest by itself.
use crate::win::{wide, Handle};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::STILL_ACTIVE;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::*;

/// A path inside a QEMU option, where a comma would end it.
pub fn option_path(path: &Path) -> String { path.to_string_lossy().replace('\\', "/").replace(',', ",,") }

fn qmp_socket(vm_dir: &Path, name: &str) -> String { format!("unix:{}/{name}", option_path(vm_dir)) }
fn qmp(vm_dir: &Path, name: &str) -> [String; 2] { ["-qmp".into(), format!("{},server=on,wait=off", qmp_socket(vm_dir, name))] }

/// The QMP socket that every set of extra arguments needs: RWSM's status, pause, shutdown, setup pictures
/// and clicks all use this one.
const MAIN_SOCKET: &str = "qmp.sock";

/// The runtime's options from the first boot on.
pub fn runtime_args(vm_dir: &Path) -> Vec<String> {
    let mut args = ["-vnc", "127.0.0.1:15,display=gfx", "-set", "drive.disk.detect-zeroes=on", "-set", "drive.disk.l2-cache-size=32M"].map(String::from).to_vec();
    for socket in ["rwsm-in.sock", "rwsm-cap.sock", MAIN_SOCKET] { args.extend(qmp(vm_dir, socket)); }
    args
}

/// vm.toml has all of runtime_args, for this folder.
pub fn has_runtime_args(toml: &str, vm_dir: &Path) -> bool {
    toml.contains("l2-cache-size=32M") && toml.contains(&qmp_socket(vm_dir, "rwsm-cap.sock")) && has_main_socket(toml, vm_dir)
}

/// One written by an older version hasn't. Without it setup can't see a runtime that is running.
pub fn has_main_socket(toml: &str, vm_dir: &Path) -> bool { toml.contains(&qmp_socket(vm_dir, MAIN_SOCKET)) }

/// The arguments to set before setup starts the VM, unless vm.toml's are right already.
pub fn setup_args(toml: &str, vm_dir: &Path) -> Option<Vec<String>> {
    let account_stage = toml.contains("rwsmpayload") || toml.contains("rwsm-cap.sock");
    let installing = toml.contains("cache.no-flush=on");
    if (account_stage || installing) && has_main_socket(toml, vm_dir) { return None; }
    // Past the install the disk holds macOS: options that flush, never the install's no-flush.
    if account_stage { return Some(runtime_args(vm_dir)); }
    let mut args = ["-set", "drive.disk.l2-cache-size=32M", "-set", "drive.disk.cache.no-flush=on"].map(String::from).to_vec();
    args.extend(qmp(vm_dir, MAIN_SOCKET));
    Some(args)
}

/// A folder shown to macOS as a read-only USB stick named RWSMPAYLOAD.
pub fn payload_args(folder: &Path, vm_dir: &Path) -> Vec<String> {
    let drive = format!("if=none,id=rwsmpayload,driver=vvfat,dir={},fat-type=16,label=RWSMPAYLOAD,read-only=on", option_path(folder));
    let mut args = vec!["-drive".into(), drive, "-device".into(), "usb-storage,bus=xhci.0,drive=rwsmpayload,removable=on".into()];
    args.extend(qmp(vm_dir, MAIN_SOCKET));
    args
}

/// What a `-drive` of the extra arguments says about its folder or file.
pub fn drive_option(args: &[&str], id: &str, option: &str) -> Option<PathBuf> {
    let marked = |a: &&&str| a.split(',').any(|o| o.strip_prefix("id=") == Some(id));
    let text = args.windows(2).filter(|w| w[0] == "-drive").map(|w| &w[1]).find(marked)?.replace(",,", "\0");
    text.split(',').find_map(|o| o.strip_prefix(option)?.strip_prefix('=')).map(|v| v.replace('\0', ",").into())
}

fn file_id(path: &Path) -> Option<(u32, u32, u32)> {
    unsafe {
        let file = Handle::new(CreateFileW(wide(path).as_ptr(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()))?;
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        (GetFileInformationByHandle(file.0, &mut info) != 0).then_some((info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
    }
}

/// Whether this process runs this program: a saved process id may belong to another one by now. The
/// file is compared, not its path, as the runtime's folder may be a link.
pub fn process_runs(pid: u32, program: &Path) -> bool {
    let mut image = [0u16; 32768];
    unsafe {
        let Some(process) = Handle::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)) else { return false };
        let (mut code, mut length) = (0, image.len() as u32);
        if GetExitCodeProcess(process.0, &mut code) == 0 || code != STILL_ACTIVE as u32
            || QueryFullProcessImageNameW(process.0, 0, image.as_mut_ptr(), &mut length) == 0 { return false; }
    }
    file_id(Path::new(&crate::win::from_wide(&image))).is_some_and(|id| file_id(program) == Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_paths() {
        assert_eq!(option_path(Path::new("C:\\Users\\Alice, Smith")), "C:/Users/Alice,, Smith");
        let args = [payload_args(Path::new("C:\\O'Neil, A\\payload"), Path::new("C:/vm"))].concat();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        assert_eq!([("rwsmpayload", "dir"), ("other", "file")].map(|(id, o)| drive_option(&args, id, o)), [Some("C:/O'Neil, A/payload".into()), None]);
        assert!(payload_args(Path::new("C:\\O'Neil, A\\payload"), Path::new("C:/vm"))[1].starts_with("if=none,id=rwsmpayload,driver=vvfat,dir=C:/O'Neil,, A/payload,"));
        assert!(runtime_args(Path::new("D:\\a,b")).contains(&"unix:D:/a,,b/rwsm-in.sock,server=on,wait=off".into()));
    }

    #[test]
    fn setup_adds_what_vm_toml_lacks() {
        // Parts of vm.toml. Older versions set the install options without a QMP socket.
        let vm = Path::new("C:\\Users\\Alice Smith\\RWSM\\vms\\rwsm-default");
        let socket = "\"unix:C:/Users/Alice Smith/RWSM/vms/rwsm-default/qmp.sock,server=on,wait=off\"";
        let install = "extra_args = [\n    \"-set\",\n    \"drive.disk.cache.no-flush=on\",\n]\n";
        let account = "extra_args = [\n    \"unix:C:/Users/Alice Smith/RWSM/vms/rwsm-default/rwsm-cap.sock,server=on,wait=off\",\n]\n";
        assert!(!has_main_socket(install, vm) && !has_main_socket(account, vm) && has_main_socket(socket, vm));
        assert_eq!(setup_args(&format!("{install}{socket}"), vm), None);
        assert_eq!(setup_args(&format!("{account}{socket}"), vm), None);
        for toml in ["extra_args = []\n", install, socket] {
            let args = setup_args(toml, vm).unwrap().join(" ");
            assert!(args.contains("cache.no-flush=on") && has_main_socket(&args, vm));
        }
        // macOS is installed already: the socket is added, but its writes must reach the disk.
        for toml in [account, "id=rwsmpayload", &format!("{account}{install}")] {
            let args = setup_args(toml, vm).unwrap().join(" ");
            assert!(has_runtime_args(&args, vm) && !args.contains("no-flush"));
        }
        // A runtime moved to another folder: the old socket path doesn't count.
        assert!(setup_args(&format!("{install}{socket}"), Path::new("D:\\RWSM\\vms\\rwsm-default")).is_some());
    }

    #[test]
    fn knows_whose_process_it_is() {
        let own = std::env::current_exe().unwrap();
        assert!(process_runs(std::process::id(), &own));
        assert!(!process_runs(std::process::id(), Path::new("C:\\Windows\\explorer.exe")));
        assert!(!process_runs(0, &own));
    }
}
