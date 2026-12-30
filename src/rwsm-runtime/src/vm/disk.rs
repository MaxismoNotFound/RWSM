//! Disk images: GPT (UEFI specification 5.3), a part of a file as a disk of its own, and an HFS+ volume
//! with one file (Apple's Technical Note TN1150).
use crate::win;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::time::{SystemTime, UNIX_EPOCH};

pub const SECTOR: u64 = 512;
/// Partition types, as they are stored.
pub const EFI_SYSTEM: [u8; 16] = [0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b];
pub const BASIC_DATA: [u8; 16] = [0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99, 0xc7];
pub const APPLE_HFS: [u8; 16] = [0x00, 0x53, 0x46, 0x48, 0x00, 0x00, 0xaa, 0x11, 0xaa, 0x11, 0x00, 0x30, 0x65, 0x43, 0xec, 0xac];

pub fn random<const N: usize>() -> [u8; N] { std::array::from_fn(|_| u8::from_str_radix(&win::random_text("0123456789abcdef", 2), 16).unwrap_or(0)) }

/// A random (version 4) UUID, in the order it is written out.
pub fn random_uuid() -> [u8; 16] {
    let mut id = random::<16>();
    id[6] = id[6] & 0x0f | 0x40;
    id[8] = id[8] & 0x3f | 0x80;
    id
}

/// Where a partition is, in bytes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place { pub start: u64, pub length: u64 }

const ENTRIES: usize = 128;
const ENTRY: usize = 128;
/// The sectors of the entries.
const TABLE: u64 = (ENTRIES * ENTRY) as u64 / SECTOR;

/// Writes both partition tables of a disk of this size.
pub fn write_gpt(disk: &mut (impl Write + Seek), size: u64, parts: &[([u8; 16], &str, Place)]) -> io::Result<()> {
    let last = size / SECTOR - 1;
    let mut table = vec![0u8; ENTRIES * ENTRY];
    for (entry, (kind, name, place)) in table.chunks_mut(ENTRY).zip(parts) {
        entry[..16].copy_from_slice(kind);
        entry[16..32].copy_from_slice(&random_uuid());
        entry[32..40].copy_from_slice(&(place.start / SECTOR).to_le_bytes());
        entry[40..48].copy_from_slice(&((place.start + place.length) / SECTOR - 1).to_le_bytes());
        for (to, unit) in entry[56..].chunks_mut(2).zip(name.encode_utf16()) { to.copy_from_slice(&unit.to_le_bytes()); }
    }
    let id = random_uuid();
    let header = |own: u64, other: u64, entries: u64| {
        let mut h = b"EFI PART\0\0\x01\0".to_vec();
        for n in [92u32, 0, 0] { h.extend(n.to_le_bytes()); }   // its size, its checksum (below)
        for n in [own, other, 2 + TABLE, last - TABLE - 1] { h.extend(n.to_le_bytes()); }
        h.extend(id);
        h.extend(entries.to_le_bytes());
        for n in [ENTRIES as u32, ENTRY as u32, crc32fast::hash(&table)] { h.extend(n.to_le_bytes()); }
        let sum = crc32fast::hash(&h);
        h[16..20].copy_from_slice(&sum.to_le_bytes());
        h.resize(SECTOR as usize, 0);
        h
    };
    // One entry over the whole disk, for programs that only know MBR.
    let mut mbr = [0u8; SECTOR as usize];
    mbr[446..462].copy_from_slice(&[0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff, 1, 0, 0, 0, 0, 0, 0, 0]);
    mbr[458..462].copy_from_slice(&u32::try_from(last).unwrap_or(u32::MAX).to_le_bytes());
    mbr[510..].copy_from_slice(&[0x55, 0xaa]);

    disk.seek(SeekFrom::Start(0))?;
    disk.write_all(&mbr)?;
    disk.write_all(&header(1, last, 2))?;
    disk.write_all(&table)?;
    disk.seek(SeekFrom::Start((last - TABLE) * SECTOR))?;
    disk.write_all(&table)?;
    disk.write_all(&header(last, 1, last - TABLE))
}

/// A folder's files on a FAT volume, as the content of a USB stick.
pub fn folder_image(folder: &std::path::Path, name: &str) -> io::Result<Vec<u8>> {
    let files = std::fs::read_dir(folder)?.map(|e| { let e = e?; Ok((e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path())?)) }).collect::<io::Result<Vec<_>>>()?;
    // FAT16 has 4085 to 65524 clusters, here of 1 KB.
    let mut image = io::Cursor::new(vec![0; files.iter().map(|f| f.1.len().next_multiple_of(1024)).sum::<usize>() + (8 << 20)]);
    let mut label = [b' '; 11];
    label.iter_mut().zip(name.bytes()).for_each(|(to, b)| *to = b);
    fatfs::format_volume(&mut image, fatfs::FormatVolumeOptions::new().fat_type(fatfs::FatType::Fat16).bytes_per_cluster(1024).volume_label(label).volume_id(u32::from_le_bytes(random())))?;
    {
        let volume = fatfs::FileSystem::new(&mut image, fatfs::FsOptions::new())?;
        for (name, content) in files { volume.root_dir().create_file(&name)?.write_all(&content)?; }
    }
    Ok(image.into_inner())
}

/// The first partition of a GPT disk.
pub fn first_partition(disk: &mut (impl Read + Seek)) -> io::Result<Place> {
    let mut table = [0u8; 2 * SECTOR as usize];
    disk.seek(SeekFrom::Start(SECTOR))?;
    disk.read_exact(&mut table)?;
    let sector = |at: usize| u64::from_le_bytes(table[at..at + 8].try_into().unwrap());
    let (first, last) = (sector(512 + 32), sector(512 + 40));
    if !table.starts_with(b"EFI PART") || first < 2 || last < first || last > 1 << 40 { return Err(io::Error::other("it has no partition table")); }
    Ok(Place { start: first * SECTOR, length: (last - first + 1) * SECTOR })
}

/// A part of a file, as a file of its own.
pub struct Part<T> { disk: T, place: Place, at: u64 }

impl<T: Seek> Part<T> {
    pub fn new(mut disk: T, place: Place) -> io::Result<Part<T>> {
        disk.seek(SeekFrom::Start(place.start))?;
        Ok(Part { disk, place, at: 0 })
    }
}
impl Place {
    /// How much of `wanted` is left from this place in it on.
    fn room(&self, at: u64, wanted: usize) -> usize { self.length.saturating_sub(at).min(wanted as u64) as usize }
}
impl<T: Read> Read for Part<T> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let room = self.place.room(self.at, to.len());
        let n = self.disk.read(&mut to[..room])?;
        self.at += n as u64;
        Ok(n)
    }
}
impl<T: Write> Write for Part<T> {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        let n = self.disk.write(&from[..self.place.room(self.at, from.len())])?;
        self.at += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> { self.disk.flush() }
}
impl<T: Seek> Seek for Part<T> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
            SeekFrom::End(n) => self.place.length.checked_add_signed(n),
        }.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.disk.seek(SeekFrom::Start(self.place.start + at))?;
        self.at = at;
        Ok(at)
    }
}

/// An HFS+ volume with one file in one piece.
pub struct Hfs { blocks: u32, bitmap_blocks: u32, file_blocks: u32, file_size: u64 }

const BLOCK: u32 = 4096;
const EXTENTS_NODE: u32 = 4096;
const CATALOG_NODE: u32 = 8192;
/// The blocks of each of its two index files.
const EXTENTS_BLOCKS: u32 = 128;
const CATALOG_BLOCKS: u32 = 256;
/// What macOS itself may write to it.
const ROOM: u32 = 16 << 10;
const ROOT_FOLDER: u32 = 2;
const FIRST_FILE: u32 = 16;

impl Hfs {
    pub fn for_file(size: u64) -> Hfs {
        let file_blocks = size.div_ceil(BLOCK as u64) as u32;
        let rest = 1 + EXTENTS_BLOCKS + CATALOG_BLOCKS + file_blocks + ROOM + 1;
        // One bit for each block, the bitmap's own as well.
        let bitmap_blocks = (rest + rest / (BLOCK * 8) + 2).div_ceil(BLOCK * 8);
        Hfs { blocks: (rest + bitmap_blocks).next_multiple_of(256), bitmap_blocks, file_blocks, file_size: size }
    }

    pub fn size(&self) -> u64 { self.blocks as u64 * BLOCK as u64 }
    fn extents_at(&self) -> u32 { 1 + self.bitmap_blocks }
    fn catalog_at(&self) -> u32 { self.extents_at() + EXTENTS_BLOCKS }
    fn file_block(&self) -> u32 { self.catalog_at() + CATALOG_BLOCKS }
    /// Where in the volume the file's contents go.
    pub fn file(&self) -> Place { Place { start: self.file_block() as u64 * BLOCK as u64, length: self.file_size } }

    /// Writes all of the volume but the file's contents.
    pub fn write(&self, to: &mut (impl Write + Seek), volume: &str, file: &str) -> io::Result<()> {
        let block = |n: u32| SeekFrom::Start(n as u64 * BLOCK as u64);
        let used = self.file_block() + self.file_blocks;
        let mut bitmap = vec![0u8; (self.bitmap_blocks * BLOCK) as usize];
        bitmap[..used as usize / 8].fill(0xff);
        for bit in (used / 8 * 8..used).chain([self.blocks - 1]) { bitmap[bit as usize / 8] |= 0x80 >> (bit % 8); }
        let header = self.header(used);
        let (extents, catalog) = (tree(EXTENTS_NODE, EXTENTS_BLOCKS, 10, 2, &[]), tree(CATALOG_NODE, CATALOG_BLOCKS, 516, 6, &self.catalog(volume, file)));
        for (at, bytes) in [(SeekFrom::Start(1024), &header), (block(1), &bitmap), (block(self.extents_at()), &extents), (block(self.catalog_at()), &catalog),
            (SeekFrom::Start(self.size() - 1024), &header)] {   // the second one is a copy for repairs
            to.seek(at)?;
            to.write_all(bytes)?;
        }
        Ok(())
    }

    fn header(&self, used: u32) -> Vec<u8> {
        let now = hfs_time();
        let mut h = b"H+\0\x04".to_vec();
        be32(&mut h, &[1 << 8 /* cleanly unmounted */, u32::from_be_bytes(*b"10.0"), 0, now, now, 0, now, 1, 0, BLOCK, self.blocks, self.blocks - used - 1, used, 1 << 16, 1 << 16, FIRST_FILE + 1, 1, 0, 1]);
        be32(&mut h, &[0; 6]);
        h.extend(random::<8>());   // the volume's identity
        for (at, blocks) in [(1, self.bitmap_blocks), (self.extents_at(), EXTENTS_BLOCKS), (self.catalog_at(), CATALOG_BLOCKS), (0, 0), (0, 0)] {
            h.extend(fork(blocks as u64 * BLOCK as u64, blocks * BLOCK, at, blocks));
        }
        h
    }

    /// The catalog's records in the order of their keys: the folder a name is in, then the name.
    fn catalog(&self, volume: &str, file: &str) -> Vec<Vec<u8>> {
        let now = hfs_time();
        let name = |s: &str| {
            let units: Vec<u16> = s.encode_utf16().collect();
            [units.len() as u16].iter().chain(&units).flat_map(|u| u.to_be_bytes()).collect::<Vec<u8>>()
        };
        let key = |parent: u32, s: &str| {
            let name = name(s);
            [((4 + name.len()) as u16).to_be_bytes().as_slice(), &parent.to_be_bytes(), &name].concat()
        };
        let thread = |kind: u8, parent: u32, s: &str| [[0, kind, 0, 0].as_slice(), &parent.to_be_bytes(), &name(s)].concat();
        // Dates, then owner root, group wheel, flags and mode.
        let about = |mode: u16| {
            let mut b = Vec::new();
            be32(&mut b, &[now, now, now, now, 0, 0, 0, mode as u32, 1]);
            b
        };
        let mut folder = vec![0, 1, 0, 0];
        be32(&mut folder, &[1 /* one file in it */, ROOT_FOLDER]);
        folder.extend(about(0o40755));
        folder.resize(88, 0);
        let mut record = vec![0, 2, 0, 2 /* has a thread */];
        be32(&mut record, &[0, FIRST_FILE]);
        record.extend(about(0o100644));
        record.resize(88, 0);
        record.extend(fork(self.file_size, 0, self.file_block(), self.file_blocks));
        record.resize(248, 0);
        vec![
            [key(1, volume), folder].concat(), [key(ROOT_FOLDER, ""), thread(3, 1, volume)].concat(),
            [key(ROOT_FOLDER, file), record].concat(), [key(FIRST_FILE, ""), thread(4, ROOT_FOLDER, file)].concat(),
        ]
    }
}

fn be32(to: &mut Vec<u8>, numbers: &[u32]) { for n in numbers { to.extend(n.to_be_bytes()); } }

/// Seconds since 1904.
fn hfs_time() -> u32 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs()).wrapping_add(2_082_844_800) as u32 }

/// Where a file's contents are, in one piece.
fn fork(size: u64, clump: u32, start: u32, blocks: u32) -> Vec<u8> {
    let mut f = size.to_be_bytes().to_vec();
    be32(&mut f, &[clump, blocks, start, blocks]);
    f.resize(80, 0);
    f
}

/// A B-tree file with a header node and, when there are records, one leaf.
fn tree(node: u32, blocks: u32, max_key: u16, attributes: u32, records: &[Vec<u8>]) -> Vec<u8> {
    let nodes = blocks * BLOCK / node;
    let leaf = !records.is_empty() as u32;
    let build = |kind: u8, height: u8, records: &[Vec<u8>]| {
        let mut n = vec![0u8; 8];
        n.extend([kind, height]);
        n.extend((records.len() as u16).to_be_bytes());
        n.extend([0, 0]);
        let mut ends = Vec::new();
        for record in records {
            ends.push(n.len() as u16);
            n.extend(record);
            if n.len() % 2 == 1 { n.push(0); }
        }
        ends.push(n.len() as u16);
        n.resize(node as usize - 2 * ends.len(), 0);
        for end in ends.iter().rev() { n.extend(end.to_be_bytes()); }
        n
    };
    let mut header = (leaf as u16).to_be_bytes().to_vec();   // the tree's depth
    be32(&mut header, &[leaf, records.len() as u32, leaf, leaf]);
    header.extend((node as u16).to_be_bytes());
    header.extend(max_key.to_be_bytes());
    be32(&mut header, &[nodes, nodes - 1 - leaf]);
    header.extend([0, 0]);
    be32(&mut header, &[blocks * BLOCK, 0]);   // grows by this; its kind and the order of its keys
    be32(&mut header, &[attributes]);
    header.resize(106, 0);
    let mut map = vec![0u8; node as usize - 14 - 106 - 128 - 8];
    map[0] = if leaf == 1 { 0xc0 } else { 0x80 };
    let mut file = build(1, 0, &[header, vec![0; 128], map]);
    if leaf == 1 { file.extend(build(0xff, 1, records)); }
    file.resize((blocks * BLOCK) as usize, 0);
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn puts_a_folder_on_a_stick() {
        let folder = std::env::temp_dir().join(format!("rwsm-folder-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("rwsm-offline-setup.sh"), vec![9; 5000]).unwrap();
        let mut image = io::Cursor::new(folder_image(&folder, "RWSMPAYLOAD").unwrap());
        let volume = fatfs::FileSystem::new(&mut image, fatfs::FsOptions::new()).unwrap();
        let mut content = Vec::new();
        volume.root_dir().open_file("rwsm-offline-setup.sh").unwrap().read_to_end(&mut content).unwrap();
        assert_eq!((volume.volume_label().as_str(), volume.fat_type(), content), ("RWSMPAYLOAD", fatfs::FatType::Fat16, vec![9; 5000]));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn writes_partitions_and_finds_the_first() {
        let size = 4 << 20;
        let place = Place { start: 1 << 20, length: 2 << 20 };
        let mut disk = Cursor::new(vec![0u8; size]);
        write_gpt(&mut disk, size as u64, &[(EFI_SYSTEM, "EFI System Partition", place)]).unwrap();
        assert_eq!(disk.get_ref().len(), size);
        assert_eq!(first_partition(&mut disk).unwrap(), place);
        let sum = |bytes: &[u8]| { let mut h = bytes.to_vec(); h[16..20].fill(0); (crc32fast::hash(&h).to_le_bytes(), <[u8; 4]>::try_from(&bytes[16..20]).unwrap()) };
        for at in [512, size - 512] {
            let (made, written) = sum(&disk.get_ref()[at..at + 92]);
            assert_eq!(made, written);
        }
        assert_eq!(disk.get_ref()[1024..1024 + 16384], disk.get_ref()[size - 512 - 16384..size - 512]);
        assert!(first_partition(&mut Cursor::new(vec![0u8; 4096])).is_err());

        let mut part = Part::new(&mut disk, place).unwrap();
        part.seek(SeekFrom::End(-2)).unwrap();
        assert_eq!(part.write(b"abc").unwrap(), 2);   // no further than its end
        assert_eq!(&disk.get_ref()[(3 << 20) - 2..(3 << 20) + 1], b"ab\0");
    }

    #[test]
    fn makes_an_hfs_volume() {
        for size in [1u64, 5000, 18_389_700_804] {
            let hfs = Hfs::for_file(size);
            assert!(hfs.bitmap_blocks as u64 * BLOCK as u64 * 8 >= hfs.blocks as u64);
            assert!(hfs.file().start + size < hfs.size() - 2 * BLOCK as u64);
        }
        let hfs = Hfs::for_file(5000);
        let mut to = Cursor::new(vec![0u8; hfs.size() as usize]);
        hfs.write(&mut to, "Installer", "InstallAssistant.pkg").unwrap();
        let v = to.into_inner();
        assert_eq!(v.len() as u64, hfs.size());
        assert_eq!(v[1024..1536], v[v.len() - 1024..v.len() - 512]);
        let be = |at: usize| u32::from_be_bytes(v[at..at + 4].try_into().unwrap());
        let (blocks, free) = (be(1024 + 44), be(1024 + 48));
        let used: u32 = v[4096..4096 + (hfs.bitmap_blocks * BLOCK) as usize].iter().map(|b| b.count_ones()).sum();
        assert_eq!((blocks, used + free), (hfs.blocks, hfs.blocks));
        // The catalog's leaf: four records, their offsets at its end.
        let leaf = (hfs.catalog_at() * BLOCK + CATALOG_NODE) as usize;
        assert_eq!((v[leaf + 8], v[leaf + 11]), (0xff, 4));
        let end = leaf + CATALOG_NODE as usize;
        assert_eq!(v[end - 2..end], [0, 14]);
        assert_eq!(u16::from_be_bytes([v[leaf + 14], v[leaf + 15]]), 6 + 2 * 9);
    }
}
