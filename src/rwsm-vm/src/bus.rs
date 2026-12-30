//! Which device answers at which port or memory address.
use std::sync::{Arc, RwLock};

/// Registers of a device. `region` tells apart what the device registered: the number of a PCI BAR, for example.
pub trait Device: Send + Sync {
    fn read(&self, region: u8, offset: u64, size: u8) -> u64;
    fn write(&self, region: u8, offset: u64, size: u8, value: u64);
}

#[derive(Clone)]
struct Range { start: u64, end: u64, region: u8, device: Arc<dyn Device> }

#[derive(Default)]
pub struct Bus(RwLock<Vec<Range>>);

/// All bits of a value this many bytes long.
pub fn ones(size: u8) -> u64 { if size >= 8 { u64::MAX } else { (1 << (size * 8)) - 1 } }

impl Bus {
    pub fn add(&self, start: u64, size: u64, device: Arc<dyn Device>, region: u8) {
        let mut ranges = self.0.write().unwrap();
        ranges.push(Range { start, end: start + size, region, device });
        ranges.sort_by_key(|r| r.start);
    }

    pub fn remove(&self, start: u64, size: u64, region: u8) { self.0.write().unwrap().retain(|r| (r.start, r.end, r.region) != (start, start + size, region)); }

    pub fn clear(&self) { self.0.write().unwrap().clear(); }

    /// The lock is let go before the device is asked, as a device may change the ranges.
    fn find(&self, address: u64) -> Option<Range> {
        let ranges = self.0.read().unwrap();
        // Ranges overlap only while firmware moves BARs around; the one that starts last wins.
        ranges[..ranges.partition_point(|r| r.start <= address)].iter().rev().find(|r| address < r.end).cloned()
    }

    pub fn read(&self, address: u64, size: u8) -> Option<u64> { self.find(address).map(|r| r.device.read(r.region, address - r.start, size) & ones(size)) }

    pub fn write(&self, address: u64, size: u8, value: u64) -> bool {
        self.find(address).map(|r| r.device.write(r.region, address - r.start, size, value & ones(size))).is_some()
    }
}

/// Reads part of a register file kept as bytes.
pub fn get(bytes: &[u8], offset: u64, size: u8) -> u64 {
    (0..size as usize).fold(0, |v, i| v | (bytes.get(offset as usize + i).copied().unwrap_or(0) as u64) << (i * 8))
}
pub fn put(bytes: &mut [u8], offset: u64, size: u8, value: u64) {
    for i in 0..size as usize { if let Some(b) = bytes.get_mut(offset as usize + i) { *b = (value >> (i * 8)) as u8; } }
}
