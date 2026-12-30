//! Gives Apple devices (iPhone, iPad) and USB Bluetooth adapters to macOS through the engine's UsbDk.
//!
//! An iPhone resets and comes back at a new USB address while it pairs ("Trust This Computer"), when
//! usbmuxd switches its configuration and after every unlock prompt. A device bound to the old bus
//! and address then never sees it again, so Finder and Xcode found no device. A device that is alone of its
//! kind is therefore given by vendor and product only: the engine follows it to any address. Two identical ones
//! still go by bus and address.
//!
//! iPhones and iPads connect by themselves while macOS runs, as they do on a Mac; Disconnect in Settings
//! keeps that one with Windows until it is unplugged. Bluetooth adapters stay manual: Windows loses the
//! adapter while macOS has it, and macOS drives only Apple-compatible (Broadcom) chips.
use crate::{paths, runtime, vm};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const APPLE: u16 = 0x05ac;
pub const NO_USBDK: &str = "To connect USB devices to macOS, install UsbDk (github.com/daynix/UsbDk) on Windows and restart it.";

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

/// The devices that can be given to macOS: Apple's and Bluetooth adapters, but no hubs. Opens none of them. None: Windows has no UsbDk.
fn devices() -> Option<Vec<Device>> {
    Some(vm::usbdk::devices()?.iter().filter(|d| { let b = d.descriptor; b[4] != 9 && (d.vendor() == APPLE || b[4..7] == [0xE0, 1, 1]) })
        .map(|d| Device { bus: d.place().0, address: d.place().1, vendor: d.vendor(), product: d.product() }).collect())
}

/// What macOS has, for one run of the engine: its devices end with it.
#[derive(Default)]
struct State {
    run: String,
    /// Each device's name in the engine.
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
        let run = std::fs::read_to_string(vm::dir(&self.root, runtime::VM).join("qemu.pid")).unwrap_or_default();
        if run != s.run { *s = State { run, off: std::mem::take(&mut s.off), ..Default::default() }; }
        s
    }

    fn macos_ready(&self, s: &State) -> bool { !s.run.is_empty() && !paths::setup_running(&self.root) }

    fn engine(&self, command: &str, arguments: Value) -> bool {
        crate::qmp::Client::new(vm::dir(&self.root, runtime::VM).join("qmp.sock"))
            .execute(&json!({ "execute": command, "arguments": arguments }).to_string(), Duration::from_secs(10)).is_ok()
    }

    pub fn to_json(&self) -> Option<Value> {
        let s = self.state();
        let all = devices()?;
        let list: Vec<Value> = all.iter().map(|d| json!({
            "bus": d.bus, "address": d.address, "product": d.product, "vendor": d.vendor, "kind": if d.vendor == APPLE { "apple" } else { "bluetooth" },
            "auto": d.is_ios(), "attached": s.attached.contains_key(&d.key(&all)),
        })).collect();
        Some(json!({ "ok": true, "devices": list }))
    }

    /// Connects or disconnects a device from the list.
    pub fn change(&self, attach: bool, device: &Value) -> Result<(), String> {
        let mut s = self.state();
        let all = devices().ok_or(NO_USBDK)?;
        let is = |d: &&Device| device["bus"] == d.bus && device["address"] == d.address && device["product"] == d.product && device["vendor"] == d.vendor;
        let found = all.iter().find(is).filter(|_| self.macos_ready(&s)).ok_or("Device unavailable. Refresh the list and start macOS.")?;
        let key = found.key(&all);
        if attach {
            s.off.remove(&key);
            if s.attached.contains_key(&key) || self.attach(&mut s, found, &all) { return Ok(()); }
            return Err("Could not connect the device. Windows may be using it (close iTunes, Apple Devices or 3uTools on Windows).".into());
        }
        if found.is_ios() { s.off.insert(key.clone()); }
        let Some(name) = s.attached.get(&key) else { return Ok(()) };
        if !self.engine("device_del", json!({ "id": name })) { return Err("Could not disconnect the device.".into()); }
        s.attached.remove(&key);
        Ok(())
    }

    fn attach(&self, s: &mut State, d: &Device, all: &[Device]) -> bool {
        let name = format!("rwsmusb_{}_{}_{}_{}", d.vendor, d.product, d.bus, d.address);
        let mut arguments = json!({ "driver": "usb-host", "bus": "xhci.0", "id": name, "vendorid": d.vendor, "productid": d.product });
        if !d.alone(all) { (arguments["hostbus"], arguments["hostaddr"]) = (d.bus.into(), d.address.into()); }
        let done = self.engine("device_add", arguments);
        if done { s.attached.insert(d.key(all), name); }
        done
    }

    /// Every few seconds while macOS runs: connects iPhones and iPads that appeared, forgets unplugged ones.
    pub fn tick(&self) {
        let mut s = self.state();
        if !self.macos_ready(&s) { return; }
        let Some(all) = devices() else { return };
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
    }

    #[test]
    #[ignore = "needs UsbDk"]
    fn lists_real_devices() { println!("{:?}", devices().unwrap()); }
}
