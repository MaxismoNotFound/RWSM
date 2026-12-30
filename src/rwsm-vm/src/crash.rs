//! Says in the log what ended this program, when its own fault or the GPU's driver did.
use rwsm_runtime::graphics;
use std::ffi::c_void;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::{RtlCaptureStackBackTrace, SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT};

/// The program or library that has this address, with the place in it.
fn module(at: *const c_void) -> Option<(String, usize)> {
    let (mut module, mut name): (HMODULE, _) = (std::ptr::null_mut(), [0u16; 520]);
    let len = unsafe {
        if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, at.cast(), &mut module) == 0 { return None; }
        GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32)
    };
    Some((String::from_utf16_lossy(&name[..len as usize]), at as usize - module as usize))
}

/// Windows keeps the drivers' libraries in a folder of their own; those that this program loads are the GPU's.
fn is_driver(path: &str) -> bool { path.to_ascii_lowercase().contains("\\driverstore\\") }

unsafe extern "system" fn ended(about: *const EXCEPTION_POINTERS) -> i32 {
    let e = &*(*about).ExceptionRecord;
    let mut calls = [std::ptr::null_mut(); 62];
    let count = RtlCaptureStackBackTrace(0, calls.len() as u32, calls.as_mut_ptr(), std::ptr::null_mut());
    let place = |m: Option<(String, usize)>| m.map_or("no module".into(), |(path, at)| format!("{}+{at:#x}", path.rsplit('\\').next().unwrap_or("")));
    // A driver's mistake can also show in Windows' own code that it called.
    let driver = std::iter::once(e.ExceptionAddress).chain(calls[..count as usize].iter().copied()).filter_map(|a| module(a)).find(|m| is_driver(&m.0));
    let what = format!("exception {:#x} at {}", e.ExceptionCode, place(module(e.ExceptionAddress)));
    match driver { Some(d) => crate::note!("{}{}, {what}", graphics::OWN_CRASH, place(Some(d))), None => crate::note!("the engine crashed: {what}") }
    0   // Windows goes on as usual: the program ends
}

pub fn watch() { unsafe { SetUnhandledExceptionFilter(Some(ended)); } }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_module_of_an_address() {
        let (path, at) = module(is_driver as *const c_void).unwrap();
        assert!(path.ends_with(".exe") && at > 0 && !is_driver(&path));
        assert!(is_driver(r"C:\WINDOWS\System32\DriverStore\FileRepository\iigd_dch.inf_amd64_1\igvk64.dll") && module(std::ptr::null()).is_none());
    }
}
