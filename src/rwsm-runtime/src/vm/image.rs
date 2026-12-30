//! Disk images: raw, and QEMU's qcow2 format as its documentation describes it.
//!
//! All of an image's index is kept in memory. It reaches the file in an order that a crash can't turn into a
//! damaged image: data and the counts of used clusters first, then what points to them; a cluster that is given
//! back is only used again once nothing in the file points to it. The worst that a crash leaves is lost space.
use super::file::File;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Error, ErrorKind, Read, Result};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, RwLock};
use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

pub struct Disk { file: File, size: u64, write: bool, qcow2: Option<Qcow2> }

struct Qcow2 {
    bits: u32,
    zstd: bool,
    /// Has an entry that says "zeros".
    zero_entries: bool,
    l1_at: u64,
    refs_at: u64,
    backing: Option<Box<Disk>>,
    index: RwLock<Index>,
    /// Clusters that a thread is writing for the first time.
    busy: (Mutex<HashSet<u64>>, Condvar),
    flushing: Mutex<()>,
    /// Held to read or write a cluster after looking up its place, so that it isn't given to another meanwhile.
    using: RwLock<()>,
}

#[derive(Default)]
struct Index {
    l1: Vec<u64>,
    l2: HashMap<usize, Vec<u64>>,
    /// How often each cluster of the file is used, and where the file keeps these counts.
    refs: Vec<u16>,
    ref_blocks: Vec<u64>,
    l1_changed: bool,
    blocks_changed: bool,
    l2_changed: BTreeSet<usize>,
    refs_changed: BTreeSet<usize>,
    /// Clusters to give back once the file no longer points to them.
    freed: Vec<u64>,
    /// No cluster before this one is free.
    first_free: u64,
}

const COPIED: u64 = 1 << 63;
const COMPRESSED: u64 = 1 << 62;
const ZERO: u64 = 1;
const PLACE: u64 = 0x00ff_ffff_ffff_fe00;

/// Where the content of a cluster is.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Place { Nowhere, Zeros, At(u64), Shared(u64), Packed(u64) }

fn bad(why: impl Into<String>) -> Error { Error::new(ErrorKind::InvalidData, why.into()) }

impl Disk {
    pub fn open(path: &Path, format: &str, write: bool) -> std::result::Result<Disk, String> {
        Disk::open_file(path, format, write).map_err(|e| format!("the disk image {} can't be used: {e}", path.display()))
    }

    fn open_file(path: &Path, format: &str, write: bool) -> Result<Disk> {
        let file = File::open(path, write)?;
        match format { "raw" => { let size = file.len()?; return Ok(Disk { file, size, write, qcow2: None }) } "qcow2" => {} other => return Err(bad(format!("unknown format {other}"))) }
        let mut h = [0u8; 512];
        file.read(0, &mut h)?;
        let w = |at: usize| u32::from_be_bytes(h[at..at + 4].try_into().unwrap());
        let d = |at: usize| u64::from_be_bytes(h[at..at + 8].try_into().unwrap());
        let version = w(4);
        if h[..4] != *b"QFI\xfb" || !(2..=3).contains(&version) { return Err(bad("not a qcow2 image")); }
        let (bits, size, l1_len) = (w(20), d(24), w(36) as usize);
        let features = if version == 3 { d(72) } else { 0 };
        if features & 2 != 0 { return Err(bad("it is marked as damaged")); }
        // 8: the kind of compression is named. Dirty counts, a second data file or parts of clusters aren't supported.
        if features & !8 != 0 || w(32) != 0 || w(60) != 0 || !(9..=21).contains(&bits) || version == 3 && w(96) != 4 { return Err(bad(format!("it uses features RWSM doesn't have (features {features:#x}, {} snapshots)", w(60)))); }
        let zstd = features & 8 != 0 && h[104] == 1;
        if features & 8 != 0 && h[104] > 1 { return Err(bad("unknown compression")); }
        let cluster = 1u64 << bits;
        if (l1_len as u64) << (2 * bits - 3) < size || l1_len > 1 << 22 { return Err(bad("its index is too short")); }

        let backing = if d(8) == 0 { None } else {
            let mut name = vec![0; w(16).min(1023) as usize];
            file.read(d(8), &mut name)?;
            // The format is in the header's extensions.
            let (mut at, mut format) = (if version == 3 { w(100) as u64 } else { 72 }, "raw".to_string());
            loop {
                let mut e = [0u8; 8];
                file.read(at, &mut e)?;
                let (kind, len) = (u32::from_be_bytes(e[..4].try_into().unwrap()), u32::from_be_bytes(e[4..].try_into().unwrap()));
                if kind == 0 || at + len as u64 > cluster { break; }
                if kind == 0xe279_2aca { let mut b = vec![0; len as usize]; file.read(at + 8, &mut b)?; format = String::from_utf8_lossy(&b).into(); }
                at += 8 + (len as u64).next_multiple_of(8);
            }
            let name = String::from_utf8(name).map_err(|_| bad("the name of its base can't be read"))?;
            Some(Box::new(Disk::open_file(&path.parent().unwrap_or(Path::new("")).join(name), &format, false)?))
        };
        let table = |at: u64, len: usize| -> Result<Vec<u64>> { let mut b = vec![0; len * 8]; file.read(at, &mut b)?; Ok(b.chunks(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect()) };
        let mut index = Index { l1: table(d(40), l1_len)?, ..Index::default() };
        if write {
            index.ref_blocks = table(d(48), (w(56) as usize) << (bits - 3))?;
            let per = 1usize << (bits - 1);
            let last = index.ref_blocks.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
            for &at in &index.ref_blocks[..last] {
                let mut b = vec![0u8; cluster as usize];
                if at != 0 { file.read(at, &mut b)?; }
                index.refs.extend(b.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])));
            }
            debug_assert_eq!(index.refs.len(), last * per);
            index.first_free = index.refs.iter().position(|&r| r == 0).unwrap_or(index.refs.len()) as u64;
            // Extras that others keep in step with the content, as dirty bitmaps, no longer are.
            if version == 3 && d(88) != 0 { file.write(88, &[0; 8])?; }
        }
        let qcow2 = Qcow2 { bits, zstd, zero_entries: version == 3, l1_at: d(40), refs_at: d(48), backing, index: RwLock::new(index), busy: Default::default(), flushing: Mutex::new(()), using: RwLock::new(()) };
        Ok(Disk { file, size, write, qcow2: Some(qcow2) })
    }

    /// This disk with what is written to it in a file of its own, a new one if there is none.
    pub fn with_changes_in(self, path: &Path) -> std::result::Result<Disk, String> {
        if !path.exists() { create(path, self.size).map_err(|e| format!("{} can't be made: {e}", path.display()))?; }
        let mut changes = Disk::open(path, "qcow2", true)?;
        if let Some(q) = &mut changes.qcow2 { q.backing = Some(Box::new(self)); }
        Ok(changes)
    }

    pub fn size(&self) -> u64 { self.size }
    pub fn writable(&self) -> bool { self.write }

    pub fn read(&self, mut offset: u64, mut to: &mut [u8]) -> Result<()> {
        if offset >= self.size { to.fill(0); return Ok(()); }
        if to.len() as u64 > self.size - offset { let (a, b) = to.split_at_mut((self.size - offset) as usize); b.fill(0); to = a; }
        let Some(q) = &self.qcow2 else { return self.file.read(offset, to) };
        while !to.is_empty() {
            let _using = q.using.read().unwrap();
            let (place, len) = self.find(q, offset, to.len())?;
            let (part, rest) = to.split_at_mut(len);
            let inside = offset & (q.cluster() - 1);
            match place {
                Place::At(at) | Place::Shared(at) => self.file.read(at + inside, part)?,
                Place::Zeros => part.fill(0),
                Place::Nowhere => match &q.backing { Some(b) => b.read(offset, part)?, None => part.fill(0) },
                Place::Packed(entry) => part.copy_from_slice(&self.unpack(q, entry)?[inside as usize..][..len]),
            }
            to = rest;
            offset += len as u64;
        }
        Ok(())
    }

    /// Where the content from here on is, and how far it lies there in one piece.
    fn find(&self, q: &Qcow2, offset: u64, len: usize) -> Result<(Place, usize)> {
        self.load(q, offset)?;
        let index = q.index.read().unwrap();
        let place = q.place(&index, offset);
        let cluster = q.cluster();
        let mut have = (cluster - (offset & (cluster - 1))) as usize;
        if !matches!(place, Place::Packed(_)) {
            let mut n = 1;
            while have < len {
                let next = offset + have as u64;
                if q.split(next).1 == 0 { break; }   // another table, which may not be loaded
                let same = match place { Place::At(at) => Place::At(at + n * cluster), Place::Shared(at) => Place::Shared(at + n * cluster), other => other };
                if q.place(&index, next) != same { break; }
                have += cluster as usize;
                n += 1;
            }
        }
        Ok((place, have.min(len)))
    }

    /// Reads the part of the index for this offset, if it isn't in memory yet.
    fn load(&self, q: &Qcow2, offset: u64) -> Result<()> {
        let table = q.split(offset).0;
        { let index = q.index.read().unwrap(); if index.l1[table] & PLACE == 0 || index.l2.contains_key(&table) { return Ok(()); } }
        let mut index = q.index.write().unwrap();
        if index.l2.contains_key(&table) { return Ok(()); }
        let mut b = vec![0u8; q.cluster() as usize];
        self.file.read(index.l1[table] & PLACE, &mut b)?;
        index.l2.insert(table, b.chunks(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect());
        Ok(())
    }

    fn unpack(&self, q: &Qcow2, entry: u64) -> Result<Vec<u8>> {
        let (at, len) = q.packed(entry);
        let mut b = vec![0; len];
        self.file.read(at, &mut b)?;
        let mut out = vec![0; q.cluster() as usize];
        if q.zstd { ruzstd::decoding::StreamingDecoder::new(&b[..]).map_err(|e| bad(e.to_string()))?.read_exact(&mut out)?; } else { flate2::read::DeflateDecoder::new(&b[..]).read_exact(&mut out)?; }
        Ok(out)
    }

    pub fn write(&self, mut offset: u64, mut from: &[u8]) -> Result<()> {
        if !self.write { return Err(ErrorKind::PermissionDenied.into()); }
        if offset.checked_add(from.len() as u64).is_none_or(|end| end > self.size) { return Err(ErrorKind::UnexpectedEof.into()); }
        let Some(q) = &self.qcow2 else { return self.file.write(offset, from) };
        while !from.is_empty() {
            let using = q.using.read().unwrap();
            let (place, len) = self.find(q, offset, from.len())?;
            let len = if let Place::At(at) = place { self.file.write(at + (offset & (q.cluster() - 1)), &from[..len])?; len } else { drop(using); self.write_new(q, offset, &from[..len])? };
            from = &from[len..];
            offset += len as u64;
        }
        Ok(())
    }

    /// Writes where the image has no cluster of its own yet. Gives how much was written, 0 if another
    /// thread was faster.
    fn write_new(&self, q: &Qcow2, offset: u64, from: &[u8]) -> Result<usize> {
        let cluster = q.cluster();
        let (first, last) = (offset >> q.bits, (offset + from.len() as u64 - 1) >> q.bits);
        // Claims the clusters: from here on, no other thread gives them a place.
        let mut mine: Vec<u64> = Vec::new();
        {
            let mut busy = q.busy.0.lock().unwrap();
            while busy.contains(&first) { busy = q.busy.1.wait(busy).unwrap(); }
            for c in first..=last { if busy.contains(&c) { break; } mine.push(c); }
            busy.extend(&mine);
        }
        struct Claim<'a>(&'a Qcow2, Vec<u64>);
        impl Drop for Claim<'_> { fn drop(&mut self) { let mut busy = self.0.busy.0.lock().unwrap(); for c in &self.1 { busy.remove(c); } self.0.busy.1.notify_all(); } }
        let mut claim = Claim(q, mine);
        let (at, count) = {
            let mut index = q.index.write().unwrap();
            let still = claim.1.iter().take_while(|&&c| !matches!(q.place(&index, c << q.bits), Place::At(_))).count();
            if still == 0 { return Ok(0); }
            q.take(&mut index, still as u64)?
        };
        { let mut busy = q.busy.0.lock().unwrap(); for c in claim.1.drain(count as usize..) { busy.remove(&c); } q.busy.1.notify_all(); }

        let start = first << q.bits;
        let end = start + count * cluster;
        let len = from.len().min((end - offset) as usize);
        let write = || -> Result<()> {
            if offset == start && len as u64 == end - start { return self.file.write(at, &from[..len]); }
            let mut whole = vec![0u8; (end - start) as usize];
            let (head, tail) = ((offset - start) as usize, (offset - start) as usize + len);
            if head > 0 { self.read(start, &mut whole[..head])?; }
            if tail < whole.len() { self.read(offset + len as u64, &mut whole[tail..])?; }
            whole[head..tail].copy_from_slice(&from[..len]);
            self.file.write(at, &whole)
        };
        let done = write();
        let mut index = q.index.write().unwrap();
        let done = done.and_then(|()| { for i in 0..count { self.point(q, &mut index, (first + i) << q.bits, (at + i * cluster) | COPIED)?; } Ok(len) });
        if done.is_err() { for i in 0..count { index.freed.push((at >> q.bits) + i); } }
        done
    }

    /// Changes an entry of the index and gives back what it pointed to.
    fn point(&self, q: &Qcow2, index: &mut Index, offset: u64, entry: u64) -> Result<()> {
        let (table, i) = q.split(offset);
        if index.l1[table] & COPIED == 0 {   // no table yet, or one that is shared
            let old = index.l1[table] & PLACE;
            let (at, _) = q.take(index, 1)?;
            if !index.l2.contains_key(&table) { index.l2.insert(table, vec![0; 1 << (q.bits - 3)]); }
            if old != 0 { index.freed.push(old >> q.bits); }
            index.l1[table] = at | COPIED;
            index.l1_changed = true;
        }
        let old = std::mem::replace(&mut index.l2.get_mut(&table).ok_or_else(|| bad("a part of the index isn't loaded"))?[i], entry);
        index.l2_changed.insert(table);
        if old & COMPRESSED != 0 {
            index.freed.extend(clusters_of(q.bits, old));
        } else if old & PLACE != 0 { index.freed.push((old & PLACE) >> q.bits); }
        Ok(())
    }

    /// Gives the space of this range back. It reads as zeros afterwards, as far as it covers whole clusters.
    /// With `exact` the rest is written as zeros too.
    pub fn discard(&self, offset: u64, len: u64, exact: bool) -> Result<()> {
        let end = offset.saturating_add(len).min(self.size);
        if !self.write || offset >= end { return Ok(()); }
        let zeros = |from: u64, to: u64| -> Result<()> { let mut at = from; while at < to { let n = (to - at).min(1 << 20); self.write(at, &vec![0; n as usize])?; at += n; } Ok(()) };
        let Some(q) = &self.qcow2 else { return if exact { zeros(offset, end) } else { Ok(()) } };
        let (first, last) = (offset.next_multiple_of(q.cluster()), if end == self.size { end.next_multiple_of(q.cluster()) } else { end & !(q.cluster() - 1) });
        if first >= last { return if exact { zeros(offset, end) } else { Ok(()) }; }
        if exact { zeros(offset, first)?; if last < end { zeros(last, end)?; } }
        for at in (first..last).step_by(q.cluster() as usize) {
            self.load(q, at)?;
            {
                let index = q.index.read().unwrap();
                let place = q.place(&index, at);
                if place == Place::Zeros || place == Place::Nowhere && q.backing.is_none() { continue; }
            }
            // Not while a thread writes this cluster for the first time.
            let mut busy = q.busy.0.lock().unwrap();
            while busy.contains(&(at >> q.bits)) { busy = q.busy.1.wait(busy).unwrap(); }
            let mut index = q.index.write().unwrap();
            if q.backing.is_none() { self.point(q, &mut index, at, 0)?; }
            else if q.zero_entries { self.point(q, &mut index, at, ZERO)?; }
            else if exact { drop(index); drop(busy); zeros(at, (at + q.cluster()).min(self.size))?; }
        }
        Ok(())
    }

    /// Everything written so far survives a crash.
    pub fn flush(&self) -> Result<()> {
        let Some(q) = self.qcow2.as_ref().filter(|_| self.write) else { return if self.write { self.file.sync() } else { Ok(()) } };
        let _one = q.flushing.lock().unwrap();
        let bytes = |v: &[u64]| v.iter().flat_map(|e| e.to_be_bytes()).collect::<Vec<u8>>();
        let per = 1usize << (q.bits - 1);
        let (refs, blocks, l2, l1, freed) = {
            let mut index = q.index.write().unwrap();
            let i = &mut *index;
            if i.refs_changed.is_empty() && i.l2_changed.is_empty() && !i.l1_changed && i.freed.is_empty() { drop(index); return self.file.sync(); }
            let refs: Vec<(u64, Vec<u8>)> = std::mem::take(&mut i.refs_changed).into_iter().map(|b| (i.ref_blocks[b], i.refs[b * per..(b + 1) * per].iter().flat_map(|r| r.to_be_bytes()).collect())).collect();
            let blocks = std::mem::take(&mut i.blocks_changed).then(|| bytes(&i.ref_blocks));
            let l2: Vec<(u64, Vec<u8>)> = std::mem::take(&mut i.l2_changed).into_iter().map(|t| (i.l1[t] & PLACE, bytes(&i.l2[&t]))).collect();
            let l1 = std::mem::take(&mut i.l1_changed).then(|| bytes(&i.l1));
            (refs, blocks, l2, l1, std::mem::take(&mut i.freed))
        };
        let write = || -> Result<()> {
            for (at, b) in &refs { self.file.write(*at, b)?; }
            if let Some(b) = &blocks { self.file.sync()?; self.file.write(q.refs_at, b)?; }
            self.file.sync()?;
            for (at, b) in &l2 { self.file.write(*at, b)?; }
            if let Some(b) = &l1 { self.file.sync()?; self.file.write(q.l1_at, b)?; }
            self.file.sync()
        };
        let done = write();
        let mut index = q.index.write().unwrap();
        if done.is_err() {
            // On a full drive, for example: everything is written again the next time.
            let blocks = index.refs.len() / per;
            index.refs_changed.extend(0..blocks);
            let all: Vec<usize> = index.l2.keys().copied().filter(|&t| index.l1[t] & COPIED != 0).collect();
            index.l2_changed.extend(all);
            (index.l1_changed, index.blocks_changed) = (true, true);
            index.freed.extend(freed);
            return done;
        }
        drop(index);
        if freed.is_empty() { return Ok(()); }
        let _nobody = q.using.write().unwrap();
        let mut index = q.index.write().unwrap();
        for c in freed {
            let c = c as usize;
            index.refs[c] = index.refs[c].saturating_sub(1);
            index.refs_changed.insert(c / per);
            if index.refs[c] == 0 { index.first_free = index.first_free.min(c as u64); }
        }
        Ok(())
    }

    /// Writes everything, also the counts of what the last flush gave back.
    pub fn close(&self) -> Result<()> { self.flush()?; self.flush() }
}

// New images. They have clusters of 64 KB, as QEMU's own.
const BITS: u32 = 16;
const CLUSTER: u64 = 1 << BITS;
/// The entries of a table of the index.
const TABLE: u64 = CLUSTER / 8;
/// What a thread takes at a time while a whole disk is read.
const CHUNK: u64 = 256 * CLUSTER;

/// Writes the index, the counts and the header of a new image whose content ends at `end`, each cluster of the
/// disk with its entry. The header comes last: without it the file is no image.
fn finish(file: &File, size: u64, entries: &[u64], mut end: u64) -> Result<()> {
    let bytes = |v: &[u64]| v.iter().flat_map(|e| e.to_be_bytes()).collect::<Vec<u8>>();
    end = end.next_multiple_of(CLUSTER);
    let mut l1 = vec![0u64; entries.len().div_ceil(TABLE as usize).max(1)];
    for (at, table) in l1.iter_mut().zip(entries.chunks(TABLE as usize)) {
        if table.iter().all(|&e| e == 0) { continue; }
        let mut b = bytes(table);
        b.resize(CLUSTER as usize, 0);
        file.write(end, &b)?;
        *at = end | COPIED;
        end += CLUSTER;
    }
    let l1_at = end;
    file.write(l1_at, &bytes(&l1))?;
    let counts_at = (l1_at + l1.len() as u64 * 8).next_multiple_of(CLUSTER);
    let blocks_at = counts_at + CLUSTER;
    // The counts count themselves too.
    let per = CLUSTER / 2;
    let mut blocks = 1;
    while (blocks_at >> BITS) + blocks > blocks * per { blocks += 1; }
    if blocks > TABLE { return Err(ErrorKind::StorageFull.into()); }
    let mut refs = vec![0u16; (blocks * per) as usize];
    refs[0] = 1;
    for c in (l1_at >> BITS)..(blocks_at >> BITS) + blocks { refs[c as usize] = 1; }
    for &at in l1.iter().filter(|&&at| at != 0) { refs[((at & PLACE) >> BITS) as usize] = 1; }
    for &e in entries.iter().filter(|&&e| e != 0) { for c in clusters_of(BITS, e) { refs[c as usize] = refs[c as usize].checked_add(1).ok_or_else(|| bad("too much in one cluster"))?; } }
    file.write(counts_at, &bytes(&(0..TABLE).map(|i| if i < blocks { blocks_at + i * CLUSTER } else { 0 }).collect::<Vec<_>>()))?;
    file.write(blocks_at, &refs.iter().flat_map(|r| r.to_be_bytes()).collect::<Vec<_>>())?;
    file.sync()?;
    let mut h = [0u8; 112];
    let mut put = |at: usize, b: &[u8]| h[at..at + b.len()].copy_from_slice(b);
    put(0, b"QFI\xfb");
    for (at, v) in [(4, 3), (20, BITS), (36, l1.len() as u32), (56, 1), (96, 4), (100, 104)] { put(at, &v.to_be_bytes()); }
    for (at, v) in [(24, size), (40, l1_at), (48, counts_at)] { put(at, &v.to_be_bytes()); }
    file.write(0, &h)?;
    file.sync()
}

/// The place of a compressed cluster: its offset, and how many sectors after its first it reaches into.
fn packed_place(bits: u32, entry: u64) -> (u64, u64) {
    let split = 62 - (bits - 8);
    (entry & ((1 << split) - 1), (entry & !COPIED & !COMPRESSED) >> split)
}

/// The clusters of the file that an entry of the index uses.
fn clusters_of(bits: u32, entry: u64) -> std::ops::RangeInclusive<u64> {
    if entry & COMPRESSED == 0 { let c = (entry & PLACE) >> bits; return c..=c; }
    let (at, more) = packed_place(bits, entry);
    at >> bits..=((at & !511) + (more + 1) * 512 - 1) >> bits
}

/// Runs this for each chunk of a disk, on several threads that leave Windows the processor when it needs it.
fn each_chunk(size: u64, run: impl Fn(u64, u64, &mut Vec<u8>) -> Result<()> + Sync) -> Result<()> {
    let next = AtomicU64::new(0);
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..std::thread::available_parallelism().map_or(4, |n| n.get()).min(8)).map(|_| s.spawn(|| {
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL); }
            let mut buffer = Vec::new();
            loop {
                let at = next.fetch_add(CHUNK, Relaxed);
                if at >= size { return Ok(()); }
                let done = run(at, CHUNK.min(size - at), &mut buffer);
                if done.is_err() { next.store(size, Relaxed); return done; }
            }
        })).collect();
        threads.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(bad("a thread ended early")))).collect()
    })
}

/// An empty disk. It takes space only for what is written to it.
pub fn create(path: &Path, size: u64) -> Result<()> { finish(&File::create(path)?, size, &vec![0; size.div_ceil(CLUSTER) as usize], CLUSTER) }

/// Writes a disk as a new image: without its free space, without a base, and compressed. QEMU reads it too.
pub fn pack(from: &Disk, to: &Path) -> Result<()> {
    let file = File::create(to)?;
    let (entries, end) = (Mutex::new(vec![0u64; from.size.div_ceil(CLUSTER) as usize]), Mutex::new(CLUSTER));
    each_chunk(from.size, |start, len, buffer| {
        if !from.holds(start, len)? { return Ok(()); }
        buffer.resize(len.next_multiple_of(CLUSTER) as usize, 0);   // what lies past the end reads as zeros
        from.read(start, buffer)?;
        // First what doesn't get smaller, then the rest, each piece right after the one before.
        let (mut plain, mut packed, mut places) = (Vec::new(), Vec::new(), Vec::new());
        for (i, c) in buffer.chunks(CLUSTER as usize).enumerate() {
            if is_zero(c) { continue; }
            // Readers of the format may keep only the last 4 KB.
            let mut z = flate2::Compress::new_with_window_bits(flate2::Compression::new(6), false, 12);
            let before = packed.len();
            packed.reserve(CLUSTER as usize);
            let done = z.compress_vec(c, &mut packed, flate2::FlushCompress::Finish).map_err(|e| bad(e.to_string()))?;
            if done == flate2::Status::StreamEnd && packed.len() - before < CLUSTER as usize - 512 { places.push((i, before as u64, Some((packed.len() - before) as u64))); }
            else { packed.truncate(before); places.push((i, plain.len() as u64, None)); plain.extend_from_slice(c); }
        }
        let (at, packed_at) = {
            let mut end = end.lock().unwrap();
            if !plain.is_empty() { *end = end.next_multiple_of(CLUSTER); }
            let at = *end;
            *end += (plain.len() + packed.len()) as u64;
            (at, at + plain.len() as u64)
        };
        file.write(at, &plain)?;
        file.write(packed_at, &packed)?;
        let mut entries = entries.lock().unwrap();
        for (i, offset, length) in places {
            entries[(start >> BITS) as usize + i] = match length {
                None => (at + offset) | COPIED,
                Some(n) => { let at = packed_at + offset; COMPRESSED | ((at + n - 1) / 512 - at / 512) << (62 - (BITS - 8)) | at }
            };
        }
        Ok(())
    })?;
    // The last piece's sector has to be there whole.
    let end = end.into_inner().unwrap();
    file.write(end, &vec![0; (end.next_multiple_of(CLUSTER) - end) as usize])?;
    finish(&file, from.size, &entries.into_inner().unwrap(), end)
}

/// Writes a disk as a raw file.
pub fn unpack(from: &Disk, to: &Path) -> Result<()> {
    let file = std::fs::File::create(to)?;
    file.set_len(from.size)?;
    drop(file);
    let file = File::open(to, true)?;
    each_chunk(from.size, |at, len, buffer| {
        if !from.holds(at, len)? { return Ok(()); }
        buffer.resize(len as usize, 0);
        from.read(at, buffer)?;
        if is_zero(buffer) { Ok(()) } else { file.write(at, buffer) }
    })?;
    file.sync()
}

/// Whether two disks have the same content.
pub fn same(a: &Disk, b: &Disk) -> Result<bool> {
    if a.size != b.size { return Ok(false); }
    let differ = std::sync::atomic::AtomicBool::new(false);
    each_chunk(a.size, |at, len, buffer| {
        if differ.load(Relaxed) || !a.holds(at, len)? && !b.holds(at, len)? { return Ok(()); }
        buffer.resize(2 * len as usize, 0);
        let (x, y) = buffer.split_at_mut(len as usize);
        a.read(at, x)?;
        b.read(at, y)?;
        if x != y { differ.store(true, Relaxed); }
        Ok(())
    })?;
    Ok(!differ.into_inner())
}

pub fn is_zero(b: &[u8]) -> bool { b.chunks(4096).all(|c| *c == [0; 4096][..c.len()]) }

impl Disk {
    /// False: this range was never written, or given back.
    fn holds(&self, mut at: u64, len: u64) -> Result<bool> {
        let end = at + len;
        let Some(q) = &self.qcow2 else { return Ok(true) };
        while at < end {
            let (place, n) = self.find(q, at, (end - at) as usize)?;
            match place { Place::Zeros => {} Place::Nowhere => if let Some(b) = &q.backing { if b.holds(at, n as u64)? { return Ok(true); } }, _ => return Ok(true) }
            at += n as u64;
        }
        Ok(false)
    }

    /// Looks for a damaged index: what points outside the file, and clusters used more often than they are
    /// counted. Those would be given to something else while they are still in use. The disk must be open for writing.
    pub fn check(&self) -> Result<()> {
        let Some(q) = &self.qcow2 else { return Ok(()) };
        for at in (0..self.size).step_by(1 << (2 * q.bits - 3)) { self.load(q, at)?; }
        let index = q.index.read().unwrap();
        let mut used = vec![0u32; index.refs.len()];
        let mut uses = |c: u64| used.get_mut(c as usize).map(|u| *u += 1).ok_or_else(|| bad("a part lies outside the image"));
        uses(0)?;
        let size = |n: usize| (n as u64 * 8).div_ceil(q.cluster());
        for (at, n) in [(q.l1_at, size(index.l1.len())), (q.refs_at, size(index.ref_blocks.len()))] { for i in 0..n { uses((at >> q.bits) + i)?; } }
        for &at in index.ref_blocks.iter().chain(&index.l1).filter(|&&at| at & PLACE != 0) { uses((at & PLACE) >> q.bits)?; }
        for &e in index.l2.values().flatten().filter(|&&e| e & (PLACE | COMPRESSED) != 0) { for c in clusters_of(q.bits, e) { uses(c)?; } }
        if used.iter().zip(&index.refs).any(|(&u, &r)| u > r as u32) { return Err(bad("parts of the image are used twice")); }
        Ok(())
    }
}

impl Qcow2 {
    fn cluster(&self) -> u64 { 1 << self.bits }
    /// Which table of the index, and which entry in it.
    fn split(&self, offset: u64) -> (usize, usize) { ((offset >> (2 * self.bits - 3)) as usize, (offset >> self.bits) as usize & ((1 << (self.bits - 3)) - 1)) }

    /// Offset and length of a compressed cluster.
    fn packed(&self, entry: u64) -> (u64, usize) {
        let (at, sectors) = packed_place(self.bits, entry);
        (at, ((sectors + 1) * 512 - (at & 511)) as usize)
    }

    fn place(&self, index: &Index, offset: u64) -> Place {
        let (table, i) = self.split(offset);
        let Some(entry) = index.l2.get(&table).map(|t| t[i]) else { return Place::Nowhere };
        if entry & COMPRESSED != 0 { return Place::Packed(entry); }
        if self.zero_entries && entry & ZERO != 0 { return Place::Zeros; }
        match (entry & PLACE, entry & COPIED != 0) { (0, _) => Place::Nowhere, (at, true) => Place::At(at), (at, false) => Place::Shared(at) }
    }

    /// Takes up to this many free clusters that lie in one piece. Gives their offset and number.
    fn take(&self, index: &mut Index, wanted: u64) -> Result<(u64, u64)> {
        let per = 1u64 << (self.bits - 1);
        let mut c = index.first_free;
        loop {
            while (c as usize) < index.refs.len() && index.refs[c as usize] != 0 { c += 1; }
            let block = (c / per) as usize;
            if block >= index.ref_blocks.len() { return Err(ErrorKind::StorageFull.into()); }
            if (block + 1) * per as usize > index.refs.len() { index.refs.resize((block + 1) * per as usize, 0); }
            if index.ref_blocks[block] != 0 { break; }
            // A new block of counts, in the first cluster that it counts.
            index.ref_blocks[block] = c << self.bits;
            index.blocks_changed = true;
            index.refs[c as usize] = 1;
            index.refs_changed.insert(block);
            c += 1;
        }
        index.first_free = c;
        let mut n = 0;
        // Not into the next block, which may not exist.
        while n < wanted && (c + n) / per == c / per && index.refs[(c + n) as usize] == 0 { index.refs[(c + n) as usize] = 1; n += 1; }
        index.refs_changed.insert((c / per) as usize);
        index.first_free = c + n;
        Ok((c << self.bits, n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// The real qemu-img, as a second opinion only.
    fn qemu_img(args: &[&str]) -> Option<String> {
        let program = std::env::var("RWSM_QEMU_IMG").ok()?;
        let out = Command::new(program).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        Some(String::from_utf8_lossy(&out.stdout).into())
    }

    struct Random(u64);
    impl Random { fn next(&mut self, below: u64) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 % below } }

    #[test]
    fn packs_and_unpacks() {
        let dir = std::env::temp_dir().join(format!("rwsm-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| dir.join(name);
        // Text, noise and gaps; the end lies in the middle of a cluster.
        const SIZE: usize = (600 << 20) + 5 * 512;
        let mut random = Random(0x0bad_cafe_1234_5678);
        let mut content = vec![0u8; SIZE];
        for i in 0..300 {
            let at = random.next(SIZE as u64) as usize;
            let end = (at + random.next(400_000) as usize).min(SIZE);
            for (n, b) in content[at..end].iter_mut().enumerate() { *b = if i % 3 == 0 { random.next(256) as u8 } else { (n / 100) as u8 }; }
        }
        content[SIZE - 100..].fill(9);
        create(&file("a.qcow2"), SIZE as u64).unwrap();
        let a = Disk::open(&file("a.qcow2"), "qcow2", true).unwrap();
        a.check().unwrap();
        assert!(!a.holds(0, SIZE as u64).unwrap());
        for (i, c) in content.chunks(1 << 20).enumerate() { if !is_zero(c) { a.write((i as u64) << 20, c).unwrap(); } }
        a.close().unwrap();
        pack(&a, &file("b.qcow2")).unwrap();
        let b = Disk::open(&file("b.qcow2"), "qcow2", true).unwrap();
        b.check().unwrap();
        assert!(same(&a, &b).unwrap() && b.file.len().unwrap() < a.file.len().unwrap());
        // The compressed one can be written like any other.
        for _ in 0..300 {
            let at = random.next(SIZE as u64 / 512 - 300) as usize * 512;
            let len = (random.next(299) as usize + 1) * 512;
            if random.next(4) == 0 { content[at..at + len].fill(0); b.discard(at as u64, len as u64, true).unwrap(); }
            else { content[at..at + len].fill(random.next(256) as u8); b.write(at as u64, &content[at..at + len]).unwrap(); }
        }
        b.close().unwrap();
        b.check().unwrap();
        assert!(!same(&a, &b).unwrap());
        unpack(&b, &file("u.raw")).unwrap();
        assert!(std::fs::read(file("u.raw")).unwrap() == content);
        // From a raw file, as OpenCore's image is made.
        let raw = Disk::open(&file("u.raw"), "raw", false).unwrap();
        pack(&raw, &file("c.qcow2")).unwrap();
        drop((a, b));
        for name in ["b.qcow2", "c.qcow2"] { check(&file(name), &content); }
        // Counts that are too low are found.
        let c = Disk::open(&file("c.qcow2"), "qcow2", true).unwrap();
        assert!(same(&raw, &c).unwrap());
        c.check().unwrap();
        c.qcow2.as_ref().unwrap().index.write().unwrap().refs[1] = 0;
        assert!(c.check().is_err());
        drop((c, raw));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_changes_apart() {
        let (base, changes) = ["base.raw", "changes.qcow2"].map(|n| std::env::temp_dir().join(format!("rwsm-{}-{n}", std::process::id()))).into();
        std::fs::write(&base, vec![7; 1 << 20]).unwrap();
        for n in 1..3u8 {
            let disk = Disk::open(&base, "raw", false).unwrap().with_changes_in(&changes).unwrap();
            let mut b = [0; 4];
            disk.read(70_000, &mut b).unwrap();
            assert_eq!(b, if n == 1 { [7; 4] } else { [7, 1, 7, 7] });   // the change is there the next time
            disk.write(70_001, &[n]).unwrap();
            disk.close().unwrap();
        }
        assert!(std::fs::read(&base).unwrap().iter().all(|&b| b == 7));
        for p in [base, changes] { std::fs::remove_file(p).unwrap(); }
    }

    /// Packs a real disk, RWSM_TEST_DISK, into a file of its own, RWSM_TEST_OUT, which it deletes at the end.
    #[test]
    #[ignore = "needs a runtime's disk"]
    fn packs_a_real_disk() {
        let path = |name| std::path::PathBuf::from(std::env::var_os(name).expect(name));
        let (from, to) = (path("RWSM_TEST_DISK"), path("RWSM_TEST_OUT"));
        let start = std::time::Instant::now();
        let disk = Disk::open(&from, "qcow2", false).unwrap();
        pack(&disk, &to).unwrap();
        println!("packed {} MB to {} MB in {:.0} s", disk.file.len().unwrap() >> 20, std::fs::metadata(&to).unwrap().len() >> 20, start.elapsed().as_secs_f64());
        let packed = Disk::open(&to, "qcow2", true).unwrap();
        packed.check().unwrap();
        assert!(same(&disk, &packed).unwrap());
        println!("the same, after {:.0} s", start.elapsed().as_secs_f64());
        drop(packed);
        println!("{}", qemu_img(&["check", to.to_str().unwrap()]).unwrap_or_default());
        std::fs::remove_file(to).unwrap();
    }

    /// An empty image, as qemu-img makes it.
    fn image(path: &Path, size: u64, backing: Option<&str>) {
        let mut h = vec![0u8; 4 << 16];
        let mut put = |at: usize, b: &[u8]| h[at..at + b.len()].copy_from_slice(b);
        put(0, b"QFI\xfb");
        for (at, v) in [(4, 3u32), (20, 16), (36, (size >> 29) as u32 + 1), (56, 1), (96, 4), (100, 104)] { put(at, &v.to_be_bytes()); }
        for (at, v) in [(24, size), (40, 3 << 16), (48, 1 << 16)] { put(at, &v.to_be_bytes()); }
        if let Some(name) = backing {
            for (at, v) in [(104usize, 0xe279_2acau32), (108, 5)] { put(at, &v.to_be_bytes()); }
            put(112, b"qcow2");
            put(8, &200u64.to_be_bytes());
            put(16, &(name.len() as u32).to_be_bytes());
            put(200, name.as_bytes());
        }
        put(1 << 16, &(2u64 << 16).to_be_bytes());
        for i in 0..4 { put((2 << 16) + i * 2, &1u16.to_be_bytes()); }
        std::fs::write(path, h).unwrap();
    }

    fn check(path: &Path, content: &[u8]) {
        let Some(out) = qemu_img(&["check", path.to_str().unwrap()]) else { eprintln!("RWSM_QEMU_IMG isn't set: not compared with qemu-img"); return };
        assert!(out.contains("No errors were found"), "{out}");
        let raw = path.with_extension("raw");
        qemu_img(&["convert", "-O", "raw", path.to_str().unwrap(), raw.to_str().unwrap()]);
        assert!(std::fs::read(&raw).unwrap() == content);
    }

    #[test]
    fn keeps_what_is_written() {
        const SIZE: u64 = 40 << 20;
        let dir = std::env::temp_dir().join(format!("rwsm-disk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (base, top) = (dir.join("base.qcow2"), dir.join("top.qcow2"));
        let mut content = vec![0u8; SIZE as usize];
        let mut random = Random(0x1234_5678_9abc_def1);
        for path in [&base, &top] {
            image(path, SIZE, (path == &top).then_some("base.qcow2"));
            for _ in 0..3 {
                let disk = Disk::open(path, "qcow2", true).unwrap();
                for _ in 0..150 {
                    let at = random.next(SIZE / 512) * 512;
                    let len = (random.next(600) + 1) * 512;
                    let len = len.min(SIZE - at) as usize;
                    let range = at as usize..at as usize + len;
                    match random.next(8) {
                        0 => { disk.discard(at, len as u64, true).unwrap(); content[range].fill(0); }
                        1 => disk.flush().unwrap(),
                        2 | 3 => { let mut b = vec![1; len]; disk.read(at, &mut b).unwrap(); assert!(b == content[range], "at {at:#x}+{len:#x}"); }
                        _ => { let fill = random.next(255) as u8; for (i, b) in content[range.clone()].iter_mut().enumerate() { *b = fill.wrapping_add((i / 512) as u8); } disk.write(at, &content[range]).unwrap(); }
                    }
                }
                disk.close().unwrap();
                drop(disk);
                check(path, &content);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn threads_share_new_clusters() {
        let dir = std::env::temp_dir().join(format!("rwsm-disk-threads-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.qcow2");
        image(&path, 64 << 20, None);
        let disk = Disk::open(&path, "qcow2", true).unwrap();
        // Eight threads, each writing every eighth sector.
        std::thread::scope(|s| for t in 0..8u64 {
            let disk = &disk;
            s.spawn(move || for i in 0..4096 { disk.write((i * 8 + t) * 512, &[t as u8 + 1; 512]).unwrap(); if i % 512 == t { disk.flush().unwrap(); } });
        });
        disk.close().unwrap();
        let mut content = vec![0; 64 << 20];
        disk.read(0, &mut content).unwrap();
        assert!(content[..16 << 20].chunks(512).enumerate().all(|(i, c)| c.iter().all(|&b| b as usize == i % 8 + 1)));
        drop(disk);
        check(&path, &content);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_compressed_images() {
        if std::env::var("RWSM_QEMU_IMG").is_err() { eprintln!("RWSM_QEMU_IMG isn't set: not run"); return; }
        let dir = std::env::temp_dir().join(format!("rwsm-disk-packed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let original: Vec<u8> = (0..8u32 << 20).map(|i| (i >> 9).wrapping_mul(i >> 14) as u8).collect();
        std::fs::write(dir.join("in.raw"), &original).unwrap();
        for kind in ["zlib", "zstd"] {
            let path = dir.join(format!("{kind}.qcow2"));
            qemu_img(&["convert", "-c", "-O", "qcow2", "-o", &format!("compression_type={kind}"), dir.join("in.raw").to_str().unwrap(), path.to_str().unwrap()]);
            let disk = Disk::open(&path, "qcow2", true).unwrap();
            let mut content = original.clone();
            let mut b = vec![0; content.len()];
            disk.read(0, &mut b).unwrap();
            assert!(b == content, "{kind}");
            for at in [512usize, 3 << 16, (5 << 16) + 100 * 512] { content[at..at + 70_000 / 512 * 512].fill(7); disk.write(at as u64, &content[at..at + 70_000 / 512 * 512]).unwrap(); }
            disk.close().unwrap();
            drop(disk);
            check(&path, &content);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
