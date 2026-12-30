//! The processor macOS sees: an Intel Skylake with this PC's name and the newer features macOS uses.
use windows_sys::Win32::System::Hypervisor::*;

/// The speeds the hypervisor gives the VM's clocks, in Hz.
pub struct Clock { pub tsc: u64, pub apic: u64 }

impl Clock {
    pub fn of_this_pc() -> Clock {
        let ask = |code| { let (mut hz, mut n) = (0u64, 0); unsafe { WHvGetCapability(code, (&raw mut hz).cast(), 8, &mut n); } hz };
        Clock { tsc: ask(WHvCapabilityCodeProcessorClockFrequency), apic: ask(WHvCapabilityCodeInterruptClockFrequency) }
    }
}

const fn bits(list: &[u32]) -> u32 { let (mut i, mut v) = (0, 0); while i < list.len() { v |= 1 << list[i]; i += 1; } v }

// The features macOS may use, if this PC has them. Those left out are ones this processor model didn't have.
const LEAF1_ECX: u32 = bits(&[0, 1, 9, 12, 13, 17, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30]);
const LEAF1_EDX: u32 = bits(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15, 16, 17, 19, 23, 24, 25, 26]);
const LEAF7_EBX: u32 = bits(&[0, 3, 5, 7, 8, 9, 10, 18, 19, 20, 29]);
const LEAF7_ECX: u32 = bits(&[9, 10]);
const LEAF7_EDX: u32 = bits(&[26]);
const HYPERVISOR: u32 = 1 << 31;
const HYPER_THREADS: u32 = 1 << 28;
/// Family 6, model 94, stepping 3.
const MODEL: u32 = 0x506e3;

/// The CPUID leaves that `cpuid` answers. The hypervisor answers others itself.
pub fn leaves() -> Vec<u32> { (0..=0x1f).chain(0x4000_0000..=0x4000_0010).chain(0x8000_0000..=0x8000_0008).collect() }

/// The answer to CPUID, as eax, ebx, ecx, edx. `own`: what the hypervisor would answer.
pub fn cpuid(leaf: u32, sub: u32, own: [u32; 4], cpu: u32, cpus: u32, clock: &Clock) -> [u32; 4] {
    let text = |t: &[u8; 12]| { let w = |i: usize| u32::from_le_bytes(t[i..i + 4].try_into().unwrap()); [w(0), w(4), w(8)] };
    let threads_shift = cpus.next_power_of_two().trailing_zeros();
    // Type, level, threads sharing it, size: ways and sets of 64-byte lines.
    let cache = |kind: u32, level: u32, sharing: u32, ways: u32, sets: u32, more: u32| [kind | level << 5 | 1 << 8 | (sharing - 1) << 14 | (cpus - 1) << 26, (ways - 1) << 22 | 63, sets - 1, more];
    match leaf {
        0 => { let v = text(b"GenuineIntel"); [0x16, v[0], v[2], v[1]] }
        1 => [MODEL, cpu << 24 | cpus << 16 | 8 << 8, own[2] & LEAF1_ECX | HYPERVISOR, own[3] & LEAF1_EDX | if cpus > 1 { HYPER_THREADS } else { 0 }],
        2 => [0x7603_6301, 0x00f0_b5ff, 0, 0x00c3_0000],
        4 => match sub {   // macOS panics without it
            0 => cache(1, 1, 1, 8, 64, 0),
            1 => cache(2, 1, 1, 8, 64, 0),
            2 => cache(3, 2, 1, 4, 1024, 0),
            3 => cache(3, 3, cpus.next_power_of_two(), 16, 16384, 6),
            _ => [0; 4],
        },
        6 => [4, 0, 0, 0],   // its timer runs in every sleep state
        7 if sub == 0 => [0, own[1] & LEAF7_EBX, own[2] & LEAF7_ECX, own[3] & LEAF7_EDX],
        0xb => match sub {
            0 => [0, 1, 1 << 8, cpu],
            1 => [threads_shift, cpus, 2 << 8 | 1, cpu],
            _ => [0, 0, sub, cpu],
        },
        0xd => match sub {
            0 => [7, own[1].min(0x340), 0x340, 0],   // x87, SSE and AVX
            1 => [own[0] & 7, 0, 0, 0],
            2 => [0x100, 0x240, 0, 0],
            _ => [0; 4],
        },
        // KVM's sign, with which macOS believes the next leaf: the speeds of the clocks in kHz.
        0x4000_0000 => { let v = text(b"KVMKVMKVM\0\0\0"); [0x4000_0010, v[0], v[1], v[2]] }
        0x4000_0010 => [(clock.tsc / 1000) as u32, (clock.apic / 1000) as u32, 0, 0],
        0x8000_0000 => [0x8000_0008, 0, 0, 0],
        0x8000_0001 => [0, 0, own[2] & bits(&[0, 5, 8]), own[3] & bits(&[11, 20, 27, 29])],
        0x8000_0002..=0x8000_0004 => own,
        0x8000_0006 => [0, 0, 0x0100_6040, 0],
        0x8000_0007 => [0, 0, 0, own[3] & 1 << 8],
        0x8000_0008 => [(own[0] & 0xff).min(39) | 48 << 8, 0, 0, 0],
        _ => [0; 4],
    }
}

/// MSRs that the hypervisor doesn't know.
pub fn msr(number: u32, cpus: u32, clock: &Clock) -> Option<u64> {
    let ratio = clock.tsc / 100_000_000;
    Some(match number {
        0x35 => (cpus << 16 | cpus) as u64,   // cores and threads
        0xce => ratio << 8 | 8 << 40,
        0x198 => ratio << 8 | 0x2000 << 32,
        0x199 => ratio << 8,
        0x1ad => ratio * 0x0101_0101,
        0xe2 => 1 << 15,   // sleep states can't be changed
        0x17 | 0x2a | 0x34 | 0x3a | 0x19c | 0x1a2 | 0x1b1 | 0x606 | 0x610 | 0x611 | 0x614 | 0x619 | 0x639 | 0x641 => 0,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_eight_cores() {
        let ask = |leaf, sub| cpuid(leaf, sub, [u32::MAX; 4], 3, 8, &Clock { tsc: 3_400_000_000, apic: 200_000_000 });
        assert_eq!(ask(1, 0)[1], 0x03080800);
        assert_eq!(ask(1, 0)[2] & (1 << 3), 0);   // no MONITOR
        let l3 = ask(4, 3);
        assert_eq!(((l3[1] >> 22) + 1) * 64 * (l3[2] + 1), 16 << 20);
        assert_eq!((l3[0] >> 26) + 1, 8);
        assert_eq!((ask(0xb, 1)[0], ask(0xb, 1)[1], ask(0xb, 2)[1]), (3, 8, 0));
        assert_eq!(ask(0x4000_0010, 0)[..2], [3_400_000, 200_000]);
    }
}
