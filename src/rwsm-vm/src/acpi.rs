//! The tables that describe the machine to macOS: ACPI, and SMBIOS's list of parts.
use crate::chipset::{Hpet, IoApic, Legacy, OFF};
use crate::pci::{ECAM, ECAM_SIZE};

// AML, the byte code of ACPI's device descriptions.
fn package(mut body: Vec<u8>, head: &[u8]) -> Vec<u8> {
    // The length counts its own bytes: one, or up to four with the low four bits in the first.
    let more = [0x3f, 0xfff, 0xf_ffff].iter().enumerate().filter(|(more, &longest)| body.len() + 1 + more > longest).count();
    let len = body.len() + 1 + more;
    let mut out = head.to_vec();
    if more == 0 { out.push(len as u8); } else { out.push((more as u8) << 6 | (len & 15) as u8); for i in 0..more { out.push((len >> (4 + i * 8)) as u8); } }
    out.append(&mut body);
    out
}
fn integer(n: u64) -> Vec<u8> {
    match n { 0 => vec![0], 1 => vec![1], 2..=0xff => vec![0x0a, n as u8], 0x100..=0xffff => [&[0x0b][..], &(n as u16).to_le_bytes()].concat(), _ => [&[0x0c][..], &(n as u32).to_le_bytes()].concat() }
}
/// A compressed id such as PNP0A08.
fn eisa(id: &str) -> Vec<u8> {
    let b = id.as_bytes();
    let letters = b[..3].iter().fold(0u32, |v, c| v << 5 | (c - 0x40) as u32);
    integer((letters << 16 | u32::from_str_radix(&id[3..], 16).unwrap()).swap_bytes() as u64)
}
fn name(n: &str, value: Vec<u8>) -> Vec<u8> { [&[0x08], n.as_bytes(), &value].concat() }
fn device(n: &str, parts: Vec<Vec<u8>>) -> Vec<u8> { package([n.as_bytes().to_vec(), parts.concat()].concat(), &[0x5b, 0x82]) }
fn list(parts: Vec<Vec<u8>>) -> Vec<u8> { package([vec![parts.len() as u8], parts.concat()].concat(), &[0x12]) }
fn resources(parts: Vec<Vec<u8>>) -> Vec<u8> {
    let content = [parts.concat(), vec![0x79, 0]].concat();
    name("_CRS", package([integer(content.len() as u64), content].concat(), &[0x11]))
}
fn ports(start: u16, count: u8) -> Vec<u8> { let s = start.to_le_bytes(); vec![0x47, 1, s[0], s[1], s[0], s[1], 1, count] }
fn line(n: u8) -> Vec<u8> { let m = (1u16 << n).to_le_bytes(); vec![0x22, m[0], m[1]] }
fn memory(start: u32, size: u32) -> Vec<u8> { [&[0x86, 9, 0, 1][..], &start.to_le_bytes(), &size.to_le_bytes()].concat() }
/// A range that the PCI bus passes on: kind 0 memory, 1 ports, 2 bus numbers.
fn window(kind: u8, start: u64, end: u64) -> Vec<u8> {
    let flags = if kind == 1 { 3 } else { (kind == 0) as u8 };
    let numbers = [0, start, end, 0, end - start + 1];
    if kind == 0 { [vec![0x87, 23, 0, kind, 0x0c, flags], numbers.iter().flat_map(|&n| (n as u32).to_le_bytes()).collect()].concat() }
    else { [vec![0x88, 13, 0, kind, 0x0c, flags], numbers.iter().flat_map(|&n| (n as u16).to_le_bytes()).collect()].concat() }
}

fn description(cpus: u32, low: u64, pci: &[u32]) -> Vec<u8> {
    // The older way to list processors: macOS waits forever for them if they are devices.
    let mut parts: Vec<Vec<u8>> = (0..cpus).map(|i| package([format!("C{i:03X}").as_bytes(), &[i as u8, 0, 0, 0, 0, 0]].concat(), &[0x5b, 0x83])).collect();
    parts.push(device("HPET", vec![name("_HID", eisa("PNP0103")), name("_UID", integer(0)), resources(vec![memory(Hpet::ADDRESS as u32, 0x400)])]));
    parts.push(device("MRES", vec![name("_HID", eisa("PNP0C02")), resources(vec![memory(ECAM as u32, ECAM_SIZE as u32), ports(Legacy::POWER as u16, 0x80)])]));
    let mut bus = vec![name("_HID", eisa("PNP0A08")), name("_CID", eisa("PNP0A03")), name("_ADR", integer(0)), name("_UID", integer(0)),
        resources(vec![window(2, 0, 0xff), ports(0xcf8, 8), window(1, 0, 0xcf7), window(1, 0xd00, 0xffff), window(0, 0xa0000, 0xbffff), window(0, low, ECAM - 1), window(0, ECAM + ECAM_SIZE, IoApic::ADDRESS - 1)])];
    for &f in pci {
        let mut about = vec![name("_ADR", integer((f >> 3 << 16 | f & 7) as u64))];
        if f == 0x1f << 3 {
            about.push(device("RTC_", vec![name("_HID", eisa("PNP0B00")), resources(vec![ports(0x70, 8), line(8)])]));
            about.push(device("PIC_", vec![name("_HID", eisa("PNP0000")), resources(vec![ports(0x20, 2), ports(0xa0, 2), line(2)])]));
            about.push(device("TIMR", vec![name("_HID", eisa("PNP0100")), resources(vec![ports(0x40, 4), line(0)])]));
            about.push(device("SMC_", vec![name("_HID", eisa("APP0001")), name("_STA", integer(0x0b)), resources(vec![ports(0x300, 0x20), line(6)])]));
        }
        bus.push(device(&format!("S{f:02X}_"), about));
    }
    parts.push(device("PCI0", bus));
    [package([b"\\_SB_".to_vec(), parts.concat()].concat(), &[0x10]), name("_S5_", list(vec![integer(OFF as u64), integer(OFF as u64), integer(0), integer(0)]))].concat()
}

/// A table with its header. The checksum is firmware's to fill in.
fn table(sign: &[u8; 4], revision: u8, body: &[u8]) -> Vec<u8> {
    [&sign[..], &(body.len() as u32 + 36).to_le_bytes(), &[revision, 0], b"RWSM  ", b"RWSMVM  ", &1u32.to_le_bytes(), b"RWSM", &1u32.to_le_bytes(), body].concat()
}

/// The files for fw_cfg: the tables, the pointer to them, and the instructions how to put them into memory.
pub fn files(cpus: u32, low: u64, pci: &[u32]) -> Vec<(&'static str, Vec<u8>)> {
    const TABLES: &str = "etc/acpi/tables";
    const POINTER: &str = "etc/acpi/rsdp";
    let field = |t: &str| { let mut b = t.as_bytes().to_vec(); b.resize(56, 0); b };
    let step = |kind: u32, parts: Vec<Vec<u8>>| { let mut b = [kind.to_le_bytes().to_vec(), parts.concat()].concat(); b.resize(128, 0); b };
    let mut steps = vec![step(1, vec![field(TABLES), 64u32.to_le_bytes().into(), vec![1]]), step(1, vec![field(POINTER), 16u32.to_le_bytes().into(), vec![2]])];
    let mut all: Vec<u8> = Vec::new();
    let mut place = |t: Vec<u8>, all: &mut Vec<u8>, sum: bool| {
        all.resize(all.len().next_multiple_of(64), 0);
        let at = all.len();
        if sum { steps.push(step(3, vec![field(TABLES), (at as u32 + 9).to_le_bytes().into(), (at as u32).to_le_bytes().into(), (t.len() as u32).to_le_bytes().into()])); }
        all.extend(t);
        at as u32
    };

    let mut facs = [&b"FACS"[..], &64u32.to_le_bytes()].concat();
    facs.resize(64, 0);
    facs[32] = 2;
    let facs = place(facs, &mut all, false);
    let dsdt = place(table(b"DSDT", 2, &description(cpus, low, pci)), &mut all, true);

    let p = Legacy::POWER as u32;
    let mut f = vec![0u8; 244];
    let mut put = |at: usize, b: &[u8]| f[at..at + b.len()].copy_from_slice(b);
    let address = |space: u8, bits: u8, at: u32| [&[space, bits, 0, 0][..], &(at as u64).to_le_bytes()].concat();
    put(36, &facs.to_le_bytes());
    put(40, &dsdt.to_le_bytes());
    put(45, &[1]);      // a desktop
    put(46, &[9, 0]);   // the interrupt of power events
    put(56, &p.to_le_bytes());
    put(64, &(p + 4).to_le_bytes());
    put(76, &(p + 8).to_le_bytes());
    put(88, &[4, 2, 0, 4]);
    put(96, &[0xff, 0x0f, 0xff, 0x0f]);   // no C2 or C3
    put(108, &[0x32]);
    // WBINVD works, C1 on every processor, no fixed sleep button, no wake by clock, resets by register, clocks can be trusted.
    put(112, &(1u32 | 1 << 2 | 1 << 5 | 1 << 7 | 1 << 10 | 1 << 15).to_le_bytes());
    put(116, &address(1, 8, 0xcf9));
    put(128, &[0x0f]);
    put(131, &[1]);
    put(140, &(dsdt as u64).to_le_bytes());
    put(148, &address(1, 32, p));
    put(172, &address(1, 16, p + 4));
    put(208, &address(1, 32, p + 8));
    let fadt = place(table(b"FACP", 3, &f[36..]), &mut all, true);

    let mut m = [0xfee0_0000u32.to_le_bytes(), 1u32.to_le_bytes()].concat();
    for i in 0..cpus as u8 { m.extend([0, 8, i, i, 1, 0, 0, 0]); }
    m.extend([1, 12, 0, 0]);
    m.extend((IoApic::ADDRESS as u32).to_le_bytes());
    m.extend(0u32.to_le_bytes());
    m.extend([2, 10, 0, 0, 2, 0, 0, 0, 0, 0]);     // the old timer is on line 2
    m.extend([2, 10, 0, 9, 9, 0, 0, 0, 0x0d, 0]);   // power events are a level, high
    m.extend([4, 6, 0xff, 0, 0, 1]);
    let madt = place(table(b"APIC", 3, &m), &mut all, true);
    let hpet = place(table(b"HPET", 1, &[&(Hpet::ABOUT as u32).to_le_bytes()[..], &address(0, 0, Hpet::ADDRESS as u32), &[0, 0, 0, 0]].concat()), &mut all, true);
    let mcfg = place(table(b"MCFG", 1, &[&[0; 8][..], &ECAM.to_le_bytes(), &[0, 0, 0, 0xff], &[0; 4]].concat()), &mut all, true);
    let entries = [fadt, madt, hpet, mcfg];
    let xsdt = place(table(b"XSDT", 1, &entries.iter().flat_map(|&e| (e as u64).to_le_bytes()).collect::<Vec<_>>()), &mut all, true);

    let mut rsdp = [&b"RSD PTR "[..], &[0], b"RWSM  ", &[2], &0u32.to_le_bytes(), &36u32.to_le_bytes(), &(xsdt as u64).to_le_bytes(), &[0; 4]].concat();
    rsdp.resize(36, 0);
    // Pointers hold offsets until firmware knows where the tables are. Checksums come after them.
    let point = |file: &str, at: u32, size: u8| step(2, vec![field(file), field(TABLES), at.to_le_bytes().into(), vec![size]]);
    let mut pointers = vec![point(TABLES, fadt + 36, 4), point(TABLES, fadt + 40, 4), point(TABLES, fadt + 140, 8), point(POINTER, 24, 8)];
    pointers.extend((0..entries.len() as u32).map(|i| point(TABLES, xsdt + 36 + i * 8, 8)));
    steps.splice(2..2, pointers);
    steps.push(step(3, vec![field(POINTER), 8u32.to_le_bytes().into(), 0u32.to_le_bytes().into(), 20u32.to_le_bytes().into()]));
    steps.push(step(3, vec![field(POINTER), 32u32.to_le_bytes().into(), 0u32.to_le_bytes().into(), 36u32.to_le_bytes().into()]));
    vec![(TABLES, all), (POINTER, rsdp), ("etc/table-loader", steps.concat())]
}

/// SMBIOS 3.0: this PC's parts. OpenCore replaces most of it with those of the Mac model.
pub fn parts(cpus: u32, memory_mib: u64, cpu_name: &str) -> Vec<(&'static str, Vec<u8>)> {
    let mut all = Vec::new();
    let mut part = |kind: u8, handle: u16, body: Vec<u8>, texts: &[&str]| {
        all.extend([kind, body.len() as u8 + 4]);
        all.extend(handle.to_le_bytes());
        all.extend(body);
        for t in texts { all.extend(t.as_bytes()); all.push(0); }
        if texts.is_empty() { all.push(0); }
        all.push(0);
    };
    let w = |n: u64, size: usize| n.to_le_bytes()[..size].to_vec();
    part(0, 0, [vec![1, 2, 0, 0xe8, 3, 0], w(8, 8), vec![0, 0x0c, 0, 0, 0xff, 0xff]].concat(), &["RWSM", "1"]);
    part(1, 0x100, [vec![1, 2, 3, 4], vec![0; 16], vec![6, 0, 0]].concat(), &["RWSM", "RWSM VM", "1", "0"]);
    part(2, 0x200, [vec![1, 2, 3, 4, 0, 1, 0], w(0x300, 2), vec![10, 0]].concat(), &["RWSM", "RWSM VM", "1", "0"]);
    part(3, 0x300, vec![1, 3, 0, 0, 0, 3, 3, 3, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0], &["RWSM"]);
    let cores = cpus.min(255) as u8;
    part(4, 0x400, [vec![1, 3, 0xc6, 2], w(0, 8), vec![3, 0, 100, 0], w(3400, 2), w(3400, 2), vec![0x41, 1], w(0xffff, 2), w(0xffff, 2), w(0xffff, 2), vec![0, 0, 0, cores, cores, cores], w(4, 2), w(0xc6, 2)].concat(), &["CPU", "GenuineIntel", cpu_name]);
    let kib = memory_mib << 10;
    part(16, 0x1000, [vec![3, 3, 3], w(if kib < 0x8000_0000 { kib } else { 0x8000_0000 }, 4), w(0xfffe, 2), w(1, 2), w(if kib < 0x8000_0000 { 0 } else { kib << 10 }, 8)].concat(), &[]);
    part(17, 0x1100, [w(0x1000, 2), w(0xfffe, 2), w(64, 2), w(64, 2), w(if memory_mib < 0x7fff { memory_mib } else { 0x7fff }, 2), vec![13, 0, 1, 0, 26], w(0, 2), w(2666, 2), vec![2, 0, 0, 0, 0], w(memory_mib, 4), w(2666, 2)].concat(), &["DIMM 0", "RWSM"]);
    part(19, 0x1300, [w(0, 4), w(kib - 1, 4), w(0x1000, 2), vec![1]].concat(), &[]);
    part(32, 0x2000, vec![0; 7], &[]);
    part(127, 0x7f00, vec![], &[]);
    let mut anchor = [&b"_SM3_"[..], &[0, 24, 3, 0, 0, 1, 0], &(all.len() as u32).to_le_bytes(), &[0; 8]].concat();
    anchor[5] = 0u8.wrapping_sub(anchor.iter().fold(0, |s, b| s.wrapping_add(*b)));
    vec![("etc/smbios/smbios-tables", all), ("etc/smbios/smbios-anchor", anchor)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_count_themselves() {
        for (n, head) in [(1, vec![2]), (62, vec![63]), (63, vec![0x41, 4]), (4093, vec![0x4f, 0xff]), (4094, vec![0x81, 0, 1])] { assert_eq!(package(vec![0; n], &[])[..head.len()], head, "{n}"); }
        assert_eq!(eisa("PNP0A08"), [0x0c, 0x41, 0xd0, 0x0a, 0x08]);
        assert_eq!(window(2, 0, 255), [0x88, 13, 0, 2, 0x0c, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0, 1]);
    }

    #[test]
    fn firmware_can_place_the_tables() {
        let files = files(8, 2 << 30, &[0, 0xf8]);
        let (mut tables, mut pointer) = (files[0].1.clone(), files[1].1.clone());
        for s in files[2].1.chunks(128) {
            let w = |at: usize| u32::from_le_bytes(s[at..at + 4].try_into().unwrap()) as usize;
            let target = |at: usize| s[at..].starts_with(b"etc/acpi/rsdp");
            match s[0] {
                2 => { let (at, size) = (w(116), s[120] as usize); let b = if target(4) { &mut pointer } else { &mut tables }; let v = crate::bus::get(b, at as u64, size as u8); crate::bus::put(b, at as u64, size as u8, v + 0x7000_0000); }
                3 => { let b = if target(4) { &mut pointer } else { &mut tables }; let sum = b[w(64)..w(64) + w(68)].iter().fold(0u8, |a, b| a.wrapping_add(*b)); b[w(60)] = 0u8.wrapping_sub(sum); }
                _ => {}
            }
        }
        let table = |at: u64| { let at = (at - 0x7000_0000) as usize; let len = crate::bus::get(&tables, at as u64 + 4, 4) as usize; &tables[at..at + len] };
        let sums = |b: &[u8]| b.iter().fold(0u8, |a, b| a.wrapping_add(*b)) == 0;
        let xsdt = table(crate::bus::get(&pointer, 24, 8));
        assert!(sums(&pointer) && sums(xsdt) && xsdt.starts_with(b"XSDT"));
        let found: Vec<_> = xsdt[36..].chunks(8).map(|p| table(crate::bus::get(p, 0, 8))).collect();
        assert_eq!(found.iter().map(|t| &t[..4]).collect::<Vec<_>>(), [b"FACP", b"APIC", b"HPET", b"MCFG"]);
        assert!(found.iter().all(|t| sums(t)));
        assert!(table(crate::bus::get(found[0], 40, 4)).starts_with(b"DSDT") && table(crate::bus::get(found[0], 140, 8)).starts_with(b"DSDT"));
    }
}
