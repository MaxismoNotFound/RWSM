//! How often the virtual processors stopped, and for what, and how long the stages of drawing took (`rwsm_gpu::times`).
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static EXITS: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];

pub fn exit(reason: i32) { EXITS[(reason as usize & 15) | (reason as usize >> 12 & 1) << 4].fetch_add(1, Relaxed); }

/// `count` gives an exit's number.
fn exits(count: impl Fn(&AtomicU64) -> u64) -> String {
    let names = [(1, "memory"), (2, "ports"), (8, "halt"), (9, "end of interrupt"), (16, "MSR"), (17, "CPUID")];
    names.iter().map(|(i, n)| format!("{n} {}", count(&EXITS[*i]))).collect::<Vec<_>>().join(", ")
}
pub fn show() { crate::note!("exits: {}", exits(|e| e.load(Relaxed))); }

/// The stages of drawing, and the exits, since the last line. Nothing was drawn: no line.
pub fn times() { let t = rwsm_gpu::times::take(); if !t.is_empty() { crate::note!("times: {t}; exits: {}", exits(|e| e.swap(0, Relaxed))); } }
