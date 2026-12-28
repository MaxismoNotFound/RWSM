//! Gives Apple devices (iPhone, iPad) and USB Bluetooth adapters to macOS through QEMU's usb-host.
//!
//! An iPhone resets and comes back at a new USB address while it pairs ("Trust This Computer"), when
//! usbmuxd switches its configuration and after every unlock prompt. A usb-host device bound to the old bus
//! and address then never sees it again, so Finder and Xcode found no device. A device that is alone of its
//! kind is therefore given by vendor and product only: QEMU follows it to any address. Two identical ones
//! still go by bus and address.
//!
//! iPhones and iPads connect by themselves while macOS runs, as they do on a Mac; Disconnect in Settings
//! keeps that one with Windows until it is unplugged. Bluetooth adapters stay manual: Windows loses the
//! adapter while macOS has it, and macOS drives only Apple-compatible (Broadcom) chips.
use crate::{paths, reims, runtime, win};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::core::s;
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::*;

const APPLE: u16 = 0x05ac;

#[derive(Clone, PartialEq, Debug)]
struct Device { bus: u8, address: u8, vendor: u16, product: u16 }

impl Device {
    /// Apple's iPhone, iPod touch and iPad.
    fn is_ios(&self) -> bool { self.vendor == APPLE && (0x1290..=0x12af).contains(&self.product) }

    fn alone(&self, all: &[Device]) -> bool { all.iter().filter(|d| (d.vendor, d.product) == (self.vendor, self.product)).count() == 1 }

    /// Names it for as long as it is plugged in.
    fn key(&self, all: &[Device]) -> String {
        if self.alone(all) { format!("{}:{}", self.vendor, self.product) } else { format!("{}:{}@{}-{}", self.vendor, self.product, self.bus, self.address) }
    }
}

#[repr(C)]
#[derive(Default)]
struct Descriptor { length: u8, kind: u8, usb: u16, class: u8, subclass: u8, protocol: u8, packet: u8, vendor: u16, product: u16, release: u16, names: [u8; 3], configurations: u8 }
const _: () = assert!(size_of::<Descriptor>() == 18);

/// The devices that can be given to macOS, listed by the libusb that comes with QEMU. Opens none of them.
/// None: this runtime has no libusb.
fn devices(root: &Path) -> Option<Vec<Device>> {
    unsafe {
        let dll = LoadLibraryW(win::wide(reims::qemu_tool(root, "libusb-1.0.dll")).as_ptr());
        if dll.is_null() { return None; }
        let found = list(dll);
        FreeLibrary(dll);
        found
    }
}

unsafe fn list(dll: windows_sys::Win32::Foundation::HMODULE) -> Option<Vec<Device>> {
    macro_rules! function { ($name:literal, $type:ty) => { std::mem::transmute::<unsafe extern "system" fn() -> isize, $type>(GetProcAddress(dll, s!($name))?) }; }
    type Any = *mut c_void;
    let init = function!("libusb_init", extern "C" fn(*mut Any) -> i32);
    let exit = function!("libusb_exit", extern "C" fn(Any));
    let get_list = function!("libusb_get_device_list", extern "C" fn(Any, *mut *mut Any) -> isize);
    let free_list = function!("libusb_free_device_list", extern "C" fn(*mut Any, i32));
    let descriptor = function!("libusb_get_device_descriptor", extern "C" fn(Any, *mut Descriptor) -> i32);
    let bus = function!("libusb_get_bus_number", extern "C" fn(Any) -> u8);
    let address = function!("libusb_get_device_address", extern "C" fn(Any) -> u8);
    let set_option = function!("libusb_set_option", unsafe extern "C" fn(Any, i32, ...) -> i32);

    let mut context = std::ptr::null_mut();
    if init(&mut context) != 0 { return None; }
    // QEMU uses libusb's UsbDk backend when UsbDk is installed. It numbers buses and addresses in its own
    // way, so the list must use it too or device_add looks for the wrong device. Without UsbDk this fails
    // and changes nothing.
    set_option(context, 1 /* LIBUSB_OPTION_USE_USBDK */);
    let mut all = std::ptr::null_mut();
    let count = get_list(context, &mut all);
    let found = (count >= 0).then(|| {
        (0..count as usize).filter_map(|i| {
            let device = *all.add(i);
            let mut d = Descriptor::default();
            let bluetooth = |d: &Descriptor| (d.class, d.subclass, d.protocol) == (0xE0, 1, 1);
            let wanted = descriptor(device, &mut d) == 0 && d.class != 9 /* a hub */ && (d.vendor == APPLE || bluetooth(&d));
            wanted.then(|| Device { bus: bus(device), address: address(device), vendor: d.vendor, product: d.product })
        }).collect()
    });
    if !all.is_null() { free_list(all, 1); }
    exit(context);
    found
}

/// What macOS has, for one run of QEMU: its devices end with it.
#[derive(Default)]
struct State {
    run: String,
    /// Each device's name in QEMU.
    attached: HashMap<String, String>,
    /// Disconnected in Settings.
    off: HashSet<String>,
    refusals: HashMap<String, u32>,
}

pub struct Usb { root: PathBuf, state: Mutex<State> }

impl Usb {
    pub fn new(root: &Path) -> Usb { Usb { root: root.into(), state: Mutex::default() } }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let run = std::fs::read_to_string(reims::vm_dir(&self.root, runtime::VM).join("qemu.pid")).unwrap_or_default();
        if run != s.run { *s = State { run, off: std::mem::take(&mut s.off), ..Default::default() }; }
        s
    }

    fn macos_ready(&self, s: &State) -> bool { !s.run.is_empty() && !paths::setup_running(&self.root) }

    fn qemu(&self, command: &str, arguments: Value) -> bool {
        crate::qmp::Client::new(reims::vm_dir(&self.root, runtime::VM).join("qmp.sock"))
            .execute(&json!({ "execute": command, "arguments": arguments }).to_string(), Duration::from_secs(10)).is_ok()
    }

    pub fn to_json(&self) -> Option<Value> {
        let s = self.state();
        let all = devices(&self.root)?;
        let list: Vec<Value> = all.iter().map(|d| json!({
            "bus": d.bus, "address": d.address, "product": d.product, "vendor": d.vendor, "kind": if d.vendor == APPLE { "apple" } else { "bluetooth" },
            "auto": d.is_ios(), "attached": s.attached.contains_key(&d.key(&all)),
        })).collect();
        Some(json!({ "ok": true, "devices": list }))
    }

    /// Connects or disconnects a device from the list.
    pub fn change(&self, attach: bool, device: &Value) -> Result<(), String> {
        let mut s = self.state();
        let all = devices(&self.root).ok_or("USB support is unavailable in this runtime.")?;
        let is = |d: &&Device| device["bus"] == d.bus && device["address"] == d.address && device["product"] == d.product && device["vendor"] == d.vendor;
        let found = all.iter().find(is).filter(|_| self.macos_ready(&s)).ok_or("Device unavailable. Refresh the list and start macOS.")?;
        let key = found.key(&all);
        if attach {
            s.off.remove(&key);
            if s.attached.contains_key(&key) || self.attach(&mut s, found, &all) { return Ok(()); }
            return Err("Could not connect the device. Windows may be using it (close iTunes, Apple Devices or 3uTools on Windows), or UsbDk isn't installed.".into());
        }
        if found.is_ios() { s.off.insert(key.clone()); }
        let Some(name) = s.attached.get(&key) else { return Ok(()) };
        if !self.qemu("device_del", json!({ "id": name })) { return Err("Could not disconnect the device.".into()); }
        s.attached.remove(&key);
        Ok(())
    }

    fn attach(&self, s: &mut State, d: &Device, all: &[Device]) -> bool {
        let name = format!("rwsmusb_{}_{}_{}_{}", d.vendor, d.product, d.bus, d.address);
        let mut arguments = json!({ "driver": "usb-host", "bus": "xhci.0", "id": name, "vendorid": d.vendor, "productid": d.product });
        if !d.alone(all) { (arguments["hostbus"], arguments["hostaddr"]) = (d.bus.into(), d.address.into()); }
        let done = self.qemu("device_add", arguments);
        if done { s.attached.insert(d.key(all), name); }
        done
    }

    /// Every few seconds while macOS runs: connects iPhones and iPads that appeared, forgets unplugged ones.
    pub fn tick(&self) {
        let mut s = self.state();
        if !self.macos_ready(&s) { return; }
        let Some(all) = devices(&self.root) else { return };
        let present: HashSet<String> = all.iter().map(|d| d.key(&all)).collect();
        s.off.retain(|key| present.contains(key));
        for d in all.iter().filter(|d| d.is_ios()) {
            let key = d.key(&all);
            let refusals = s.refusals.get(&key).copied().unwrap_or(0);   // Settings says why
            if s.attached.contains_key(&key) || s.off.contains(&key) || refusals >= 3 { continue; }
            let done = self.attach(&mut s, d, &all);
            s.refusals.insert(key, if done { 0 } else { refusals + 1 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_twins_by_place() {
        let phone = |address| Device { bus: 1, address, vendor: APPLE, product: 0x12a8 };
        assert!(phone(1).is_ios() && !Device { product: 0x8290, ..phone(1) }.is_ios() && !Device { vendor: 0x0a5c, ..phone(1) }.is_ios());
        assert_eq!(phone(4).key(&[phone(4)]), phone(9).key(&[phone(9)]));   // still the same one at a new address
        assert_ne!(phone(4).key(&[phone(4), phone(9)]), phone(9).key(&[phone(4), phone(9)]));
        assert!(devices(Path::new("C:\\none")).is_none());
    }

    #[test]
    #[ignore = "needs a runtime's libusb: RWSM_ROOT"]
    fn lists_real_devices() { println!("{:?}", devices(paths::root()).unwrap()); }
}
