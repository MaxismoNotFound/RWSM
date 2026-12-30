//! How often the virtual processors stopped, and for what.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static EXITS: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];

pub fn exit(reason: i32) { EXITS[(reason as usize & 15) | (reason as usize >> 12 & 1) << 4].fetch_add(1, Relaxed); }

pub fn show() {
    let names = [(1, "memory"), (2, "ports"), (8, "halt"), (9, "end of interrupt"), (16, "MSR"), (17, "CPUID")];
    crate::note!("exits: {}", names.iter().map(|(i, n)| format!("{n} {}", EXITS[*i].load(Relaxed))).collect::<Vec<_>>().join(", "));
}
