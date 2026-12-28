//! The programs the service starts. Children survive a restart of the service; only the user's
//! Quit ends them, all at once through a job. Other installations' programs are never in it.
use crate::win::Handle;
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::{ChildExt, CommandExt};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

struct Job { handle: Option<Handle>, closing: bool }
static JOB: Mutex<Job> = Mutex::new(Job { handle: None, closing: false });

fn job() -> std::sync::MutexGuard<'static, Job> { JOB.lock().unwrap_or_else(|e| e.into_inner()) }

/// Only the service calls this: the window and the command line don't own what they start.
pub fn own_children() -> bool {
    let mut job = job();
    if job.handle.is_none() { job.handle = Handle::new(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) }); }
    job.handle.is_some()
}

/// Starts a program without a console window, with these further creation flags.
pub fn spawn_with(cmd: &mut Command, flags: u32) -> io::Result<Child> {
    let job = job();
    if job.closing { return Err(io::Error::other("RWSM is closing")); }
    let Some(handle) = &job.handle else { return cmd.creation_flags(CREATE_NO_WINDOW | flags).spawn() };
    // Suspended until it is in the job, so nothing it starts can be outside.
    let mut child = cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED | flags).spawn()?;
    unsafe {
        if AssignProcessToJobObject(handle.0, child.as_raw_handle()) == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            return Err(error);
        }
        ResumeThread(child.main_thread_handle().as_raw_handle());
    }
    Ok(child)
}

pub fn spawn(cmd: &mut Command) -> io::Result<Child> { spawn_with(cmd, 0) }

/// Ends every child and lets no new one start.
pub fn stop_all() {
    let mut job = job();
    job.closing = true;
    if let Some(handle) = &job.handle { unsafe { TerminateJobObject(handle.0, 0); } }
}

/// The exit code, or None (and the program is ended) when it takes longer than this.
pub fn wait(child: &mut Child, timeout: Duration) -> Option<i32> {
    let ms = timeout.as_millis().min(INFINITE as u128 - 1) as u32;
    if unsafe { WaitForSingleObject(child.as_raw_handle(), ms) } != WAIT_OBJECT_0 {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    child.wait().ok()?.code()
}

/// Runs a program to its end without its output. None: it didn't start or took too long.
pub fn status(cmd: &mut Command, timeout: Duration) -> Option<i32> {
    wait(&mut spawn(cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())).ok()?, timeout)
}

/// Runs a program with this input. None: it didn't start, didn't take the input or took too long.
pub fn status_with_input(cmd: &mut Command, input: &[u8], timeout: Duration) -> Option<i32> {
    let mut child = spawn(cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())).ok()?;
    let sent = child.stdin.take()?.write_all(input);
    let code = wait(&mut child, timeout)?;
    sent.ok().map(|_| code)
}

/// Runs a program to its end, giving away what it writes (both outputs, in order) as it comes.
/// None: it didn't start or took too long.
pub fn stream(cmd: &mut Command, timeout: Duration, on_output: &mut dyn FnMut(&[u8])) -> Option<i32> {
    let (mut from, to) = io::pipe().ok()?;
    let child = spawn(cmd.stdin(Stdio::null()).stdout(to.try_clone().ok()?).stderr(to));
    cmd.stdout(Stdio::null()).stderr(Stdio::null());   // closes this side's ends, or the read below never ends
    let mut child = child.ok()?;
    std::thread::scope(|s| {
        let end = s.spawn(move || wait(&mut child, timeout));
        let mut chunk = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut chunk) { on_output(&chunk[..n]); }
        end.join().unwrap()
    })
}

/// Runs a program to its end: its exit code and what it wrote. None when it didn't start or took too long.
pub fn output(cmd: &mut Command, timeout: Duration) -> Option<(i32, String)> {
    let mut text = Vec::new();
    let code = stream(cmd, timeout, &mut |chunk| text.extend_from_slice(chunk))?;
    Some((code, String::from_utf8_lossy(&text).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleeper() -> Command {
        let mut c = Command::new("ping");
        c.args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null());
        c
    }

    // One test: the job is the whole process's.
    #[test]
    fn owned_children_stop_and_others_survive() {
        let (code, text) = output(Command::new("cmd").args(["/c", "echo out& echo err>&2& exit 3"]), Duration::from_secs(20)).unwrap();
        assert_eq!((code, text.contains("out"), text.contains("err")), (3, true, true));
        assert_eq!(status_with_input(Command::new("findstr").arg("hello"), b"hello\r\n", Duration::from_secs(20)), Some(0));
        assert_eq!(status(&mut sleeper(), Duration::from_millis(200)), None);
        assert_eq!(output(&mut sleeper(), Duration::from_millis(200)), None);

        let mut outside = sleeper().spawn().unwrap();
        assert!(own_children());
        let mut owned = spawn(&mut sleeper()).unwrap();
        assert!(owned.try_wait().unwrap().is_none());
        stop_all();
        assert_eq!(wait(&mut owned, Duration::from_secs(5)), Some(0));
        assert!(outside.try_wait().unwrap().is_none());
        assert!(spawn(&mut sleeper()).is_err());
        outside.kill().unwrap();
    }
}
