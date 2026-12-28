//! RWSM's own options for QEMU, given to reims-ctl as one line of extra arguments that it splits like a shell.
use crate::guest::shell_quote;
use crate::win::{wide, Handle};
use std::path::Path;
use windows_sys::Win32::Foundation::STILL_ACTIVE;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::*;

/// A path inside a QEMU option, where a comma would end it.
fn option_path(path: &Path) -> String { path.to_string_lossy().replace('\\', "/").replace(',', ",,") }

fn qmp_socket(vm_dir: &Path, name: &str) -> String { format!("unix:{}/{name}", option_path(vm_dir)) }
fn qmp(vm_dir: &Path, name: &str) -> String { format!(" -qmp {}", shell_quote(&format!("{},server=on,wait=off", qmp_socket(vm_dir, name)))) }

/// The QMP socket that every set of extra arguments needs: reims-ctl since 2026-12-14 keeps its own in
/// %TEMP%, and RWSM's status, pause, shutdown, setup pictures and clicks all use this one.
const MAIN_SOCKET: &str = "qmp.sock";

/// The runtime's options from the first boot on: frames pushed by QEMU's VNC server (key to pixel ~46 ms
/// instead of ~580 ms with screendumps), zero writes stored as nothing, so that the image can shrink, and
/// two more QMP sockets, held open for input and pictures (QEMU serves one client per socket).
pub fn runtime_args(vm_dir: &Path) -> String {
    format!("-vnc 127.0.0.1:15,display=gfx -set drive.disk.detect-zeroes=on -set drive.disk.l2-cache-size=32M{}{}{}",
        qmp(vm_dir, "rwsm-in.sock"), qmp(vm_dir, "rwsm-cap.sock"), qmp(vm_dir, MAIN_SOCKET))
}

/// vm.toml has all of runtime_args, for this folder.
pub fn has_runtime_args(toml: &str, vm_dir: &Path) -> bool {
    toml.contains("l2-cache-size=32M") && toml.contains(&qmp_socket(vm_dir, "rwsm-cap.sock")) && has_main_socket(toml, vm_dir)
}

/// One written by an older version hasn't: reims-ctl made that socket itself then. Without it setup
/// can't see a runtime that is running.
pub fn has_main_socket(toml: &str, vm_dir: &Path) -> bool { toml.contains(&qmp_socket(vm_dir, MAIN_SOCKET)) }

/// The arguments to set before setup starts the VM, unless vm.toml's are right already.
pub fn setup_args(toml: &str, vm_dir: &Path) -> Option<String> {
    let account_stage = toml.contains("rwsmpayload") || toml.contains("rwsm-cap.sock");
    let installing = toml.contains("cache.no-flush=on");
    if (account_stage || installing) && has_main_socket(toml, vm_dir) { return None; }
    // Past the install the disk holds macOS: options that flush, never the install's no-flush.
    if account_stage { return Some(runtime_args(vm_dir)); }
    Some(format!("-set drive.disk.l2-cache-size=32M -set drive.disk.cache.no-flush=on{}", qmp(vm_dir, MAIN_SOCKET)))
}

/// A folder shown to macOS as a read-only USB stick named RWSMPAYLOAD.
pub fn payload_args(folder: &Path, vm_dir: &Path) -> String {
    let drive = format!("if=none,id=rwsmpayload,driver=vvfat,dir={},fat-type=16,label=RWSMPAYLOAD,read-only=on", option_path(folder));
    format!("-drive {} -device usb-storage,bus=xhci.0,drive=rwsmpayload,removable=on{}", shell_quote(&drive), qmp(vm_dir, MAIN_SOCKET))
}

/// The macOS 27 build's work disk, which macOS formats as "RWSMWork".
pub const WORK_DISK_MARK: &str = "id=rwsmwork";
pub fn work_disk_args(disk: &Path) -> String {
    let drive = format!("file={},if=none,{WORK_DISK_MARK},format=qcow2,cache=writeback", option_path(disk));
    format!("-drive {} -device virtio-blk-pci,drive=rwsmwork", shell_quote(&drive))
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
        assert!(payload_args(Path::new("C:/Users/Alice Smith/payload"), Path::new("C:/vm")).starts_with("-drive 'if=none,id=rwsmpayload,driver=vvfat,dir=C:/Users/Alice Smith/payload,"));
        assert!(payload_args(Path::new("C:\\O'Neil"), Path::new("C:/vm")).contains("dir=C:/O'\\''Neil,"));
        assert!(runtime_args(Path::new("D:\\a,b")).contains("'unix:D:/a,,b/rwsm-in.sock,"));
        assert_eq!(work_disk_args(Path::new("D:\\RWSM,x\\work.qcow2")),
            "-drive 'file=D:/RWSM,,x/work.qcow2,if=none,id=rwsmwork,format=qcow2,cache=writeback' -device virtio-blk-pci,drive=rwsmwork");
    }

    #[test]
    fn setup_adds_what_vm_toml_lacks() {
        // vm.toml as reims-ctl writes it. Older versions set the install options without a QMP socket.
        let vm = Path::new("C:\\Users\\Alice Smith\\RWSM\\vms\\rwsm-default");
        let socket = "\"unix:C:/Users/Alice Smith/RWSM/vms/rwsm-default/qmp.sock,server=on,wait=off\"";
        let install = "extra_args = [\n    \"-set\",\n    \"drive.disk.cache.no-flush=on\",\n]\n";
        let account = "extra_args = [\n    \"unix:C:/Users/Alice Smith/RWSM/vms/rwsm-default/rwsm-cap.sock,server=on,wait=off\",\n]\n";
        assert!(!has_main_socket(install, vm) && !has_main_socket(account, vm) && has_main_socket(socket, vm));
        assert_eq!(setup_args(&format!("{install}{socket}"), vm), None);
        assert_eq!(setup_args(&format!("{account}{socket}"), vm), None);
        for toml in ["extra_args = []\n", install, socket] {
            let args = setup_args(toml, vm).unwrap();
            assert!(args.contains("cache.no-flush=on") && has_main_socket(&args, vm));
        }
        // macOS is installed already: the socket is added, but its writes must reach the disk.
        for toml in [account, "id=rwsmpayload", &format!("{account}{install}")] {
            let args = setup_args(toml, vm).unwrap();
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
