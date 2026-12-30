//! A read-only USB stick with a folder's files, for setup in macOS's Recovery: USB's mass storage class
//! ("Bulk-Only Transport" 1.0) and the few SCSI commands a disk needs (SPC, SBC). It exists only in memory.
use crate::usb::{End, Host, Usb};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, Weak};

const SECTOR: usize = 512;

enum Ask { Request(u64, [u8; 8]), Take(u64, Vec<u8>), Give(u64, usize), Cancel(u64), Reset }

pub struct Stick(Mutex<Sender<Ask>>);

impl Stick {
    pub fn new(usb: &Arc<Usb>, folder: &Path, name: &str) -> Result<Arc<Stick>, String> {
        let image = rwsm_runtime::vm::disk::folder_image(folder, name).map_err(|e| format!("the stick {name} can't be made: {e}"))?;
        let (asks, taken) = channel();
        let usb: Weak<Usb> = Arc::downgrade(usb);
        std::thread::spawn(move || {
            let mut d = Disk { image, ..Disk::default() };
            let mut waiting: VecDeque<(u64, usize)> = VecDeque::new();
            while let Ok(ask) = taken.recv() {
                let mut answers = Vec::new();
                match ask {
                    Ask::Request(token, setup) => answers.push(match d.request(setup) { Some(data) => (token, End::Done, data), None => (token, End::Stalled, Vec::new()) }),
                    Ask::Take(token, data) => { d.take(&data); answers.push((token, End::Done, Vec::new())); }
                    Ask::Give(token, len) => waiting.push_back((token, len)),
                    Ask::Cancel(token) => if let Some(i) = waiting.iter().position(|w| w.0 == token) { waiting.remove(i); answers.push((token, End::Cancelled, Vec::new())); },
                    Ask::Reset => d.replies.clear(),
                }
                while let (Some(&(token, len)), false) = (waiting.front(), d.replies.is_empty()) { answers.push((token, End::Done, d.give(len))); waiting.pop_front(); }
                let Some(usb) = usb.upgrade() else { return };
                for (token, end, data) in answers { usb.done(token, end, data); }
            }
        });
        Ok(Arc::new(Stick(Mutex::new(asks))))
    }
    fn ask(&self, ask: Ask) { let _ = self.0.lock().unwrap().send(ask); }
}

impl Host for Stick {
    fn speed(&self) -> u32 { 3 }
    fn transfer(&self, token: u64, address: u8, _: bool, data: Vec<u8>) { self.ask(if address & 0x80 == 0 { Ask::Take(token, data) } else { Ask::Give(token, data.len()) }); }
    fn cancel(&self, token: u64, _: u8) { self.ask(Ask::Cancel(token)); }
    fn request(&self, token: u64, setup: [u8; 8], _: Vec<u8>) { self.ask(Ask::Request(token, setup)); }
    fn reset(&self) { self.ask(Ask::Reset); }
}

#[derive(Default)]
struct Disk {
    image: Vec<u8>, configured: u8,
    /// What the Mac hasn't fetched yet, and how much it still sends that nobody wants.
    replies: VecDeque<Vec<u8>>, unwanted: usize,
    /// Why the last command failed: SCSI's key and its code.
    sense: (u8, u8),
}

impl Disk {
    fn request(&mut self, s: [u8; 8]) -> Option<Vec<u8>> {
        let text = |t: &str| [vec![t.len() as u8 * 2 + 2, 3], t.encode_utf16().flat_map(u16::to_le_bytes).collect()].concat();
        let mut answer = match (s[0], s[1]) {
            (0x80, 6) => match (s[3], s[2]) {
                (1, _) => vec![18, 1, 0, 2, 0, 0, 0, 64, 0xf4, 0x46, 1, 0, 0, 1, 1, 2, 3, 1],
                (2, 0) => vec![9, 2, 32, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 2, 8, 6, 0x50, 0, 7, 5, 0x81, 2, 0, 2, 0, 7, 5, 0x02, 2, 0, 2, 0],
                (3, 0) => vec![4, 3, 9, 4],
                (3, 1) => text("RWSM"),
                (3, 2) => text("Files"),
                (3, 3) => text("525753440001"),
                _ => return None,
            },
            (0x80, 8) => vec![self.configured],
            (0, 9) => { self.configured = s[2]; vec![] }
            (0x80, 0) => vec![1, 0],   // it has power of its own
            (0x81 | 0x82, 0) => vec![0, 0],
            (0x81, 10) => vec![0],
            (0..=2, 1 | 3) | (1, 11) => vec![],
            (0xa1, 0xfe) => vec![0],   // one disk
            (0x21, 0xff) => { self.replies.clear(); self.unwanted = 0; vec![] }
            _ => return None,
        };
        answer.truncate(u16::from_le_bytes([s[6], s[7]]) as usize);
        Some(answer)
    }

    /// Takes what the Mac sends: a command, or data for one.
    fn take(&mut self, data: &[u8]) {
        if self.unwanted > 0 { self.unwanted = self.unwanted.saturating_sub(data.len()); return; }
        if data.len() != 31 || data[..4] != *b"USBC" { return; }
        let wanted = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        let result = self.command(&data[15..31]);
        let mut reply = result.clone().unwrap_or_default();
        self.sense = result.err().unwrap_or_default();
        reply.truncate(wanted);
        let left = (wanted - reply.len()) as u32;
        if data[12] & 0x80 == 0 { self.unwanted = wanted; } else if wanted > 0 { self.replies.push_back(reply); }
        self.replies.push_back([&b"USBS"[..], &data[4..8], &left.to_le_bytes(), &[(self.sense.0 != 0) as u8]].concat());
    }

    /// The next part of what the Mac fetches.
    fn give(&mut self, len: usize) -> Vec<u8> {
        let Some(mut reply) = self.replies.pop_front() else { return Vec::new() };
        if reply.len() > len { let rest = reply.split_off(len); self.replies.push_front(rest); }
        reply
    }

    fn command(&self, c: &[u8]) -> Result<Vec<u8>, (u8, u8)> {
        const UNKNOWN: (u8, u8) = (5, 0x20);
        let number = |at: usize| u32::from_be_bytes(c[at..at + 4].try_into().unwrap()) as usize;
        let sectors = self.image.len() / SECTOR;
        Ok(match c[0] {
            // Ready, start and stop, leave the lid alone, verify, write what is waiting.
            0x00 | 0x1b | 0x1e | 0x2f | 0x35 => vec![],
            0x03 => vec![0x70, 0, self.sense.0, 0, 0, 0, 0, 10, 0, 0, 0, 0, self.sense.1, 0, 0, 0, 0, 0],
            0x12 if c[1] & 1 == 0 => [&[0, 0x80, 4, 2, 31, 0, 0, 0][..], b"RWSM    Files           1   "].concat(),
            0x12 => return Err((5, 0x24)),
            // Read-only.
            0x1a => vec![3, 0, 0x80, 0],
            0x5a => vec![0, 6, 0, 0x80, 0, 0, 0, 0],
            0x23 => [&[0, 0, 0, 8][..], &(sectors as u32).to_be_bytes(), &[2, 0, 2, 0]].concat(),
            0x25 => [(sectors as u32 - 1).to_be_bytes(), (SECTOR as u32).to_be_bytes()].concat(),
            0x28 => {
                let (from, count) = (number(2), u16::from_be_bytes([c[7], c[8]]) as usize);
                if from + count > sectors { return Err((5, 0x21)); }
                self.image[from * SECTOR..][..count * SECTOR].to_vec()
            }
            0x2a => return Err((7, 0x27)),
            _ => return Err(UNKNOWN),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_scsi_commands() {
        let mut d = Disk { image: (0..8 * SECTOR).map(|i| (i / SECTOR) as u8).collect(), ..Disk::default() };
        let mut run = |wanted: u32, from_device: bool, c: &[u8]| {
            let mut block = [&b"USBC"[..], &[9, 9, 9, 9], &wanted.to_le_bytes(), &[(from_device as u8) << 7, 0, c.len() as u8], c].concat();
            block.resize(31, 0);
            d.take(&block);
            if !from_device && wanted > 0 { d.take(&vec![0; wanted as usize]); }
            let mut data = Vec::new();
            while d.replies.len() > 1 { data.extend(d.give(700)); }
            let end = d.give(13);
            assert_eq!((end.len(), &end[..8]), (13, &b"USBS\x09\x09\x09\x09"[..]));
            (data, u32::from_le_bytes(end[8..12].try_into().unwrap()), end[12])
        };
        assert_eq!(run(8, true, &[0x25]), (vec![0, 0, 0, 7, 0, 0, 2, 0], 0, 0));
        assert_eq!(run(1024, true, &[0x28, 0, 0, 0, 0, 5, 0, 0, 2]), ([[5; SECTOR], [6; SECTOR]].concat(), 0, 0));
        assert_eq!(run(1024, true, &[0x28, 0, 0, 0, 0, 7, 0, 0, 2]), (vec![], 1024, 1));   // past the end
        assert_eq!(run(255, true, &[0x12]).0.len(), 36);
        assert_eq!(run(512, false, &[0x2a, 0, 0, 0, 0, 0, 0, 0, 1]).2, 1);   // no writing
        assert_eq!(run(18, true, &[3]).0[2..13], [7, 0, 0, 0, 0, 10, 0, 0, 0, 0, 0x27]);
        assert_eq!(run(0, true, &[0]), (vec![], 0, 0));
    }
}
