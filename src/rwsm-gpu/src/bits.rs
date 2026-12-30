//! LLVM's bitstream: numbers of any width in blocks and records, as described in LLVM's documentation "LLVM Bitcode File Format".
use crate::{fail, Result};
use std::collections::HashMap;

/// `blob`: bytes that belong to the record, apart from its numbers.
#[derive(Debug, Default, PartialEq)]
pub struct Record { pub code: u32, pub values: Vec<u64>, pub blob: Vec<u8> }

#[derive(Debug, Default)]
pub struct Block { pub id: u32, pub items: Vec<Item> }
#[derive(Debug)]
pub enum Item { Block(Block), Record(Record) }

impl Block {
    pub fn blocks(&self, id: u32) -> impl Iterator<Item = &Block> { self.items.iter().filter_map(move |i| match i { Item::Block(b) if b.id == id => Some(b), _ => None }) }
    pub fn records(&self) -> impl Iterator<Item = &Record> { self.items.iter().filter_map(|i| match i { Item::Record(r) => Some(r), _ => None }) }
}

#[derive(Clone, Copy)]
enum Field { Literal(u64), Fixed(u32), Vbr(u32), Array, Char6, Blob }
type Abbreviation = Vec<Field>;

/// Reads numbers of any width, lowest bit first.
pub struct Bits<'a> { bytes: &'a [u8], at: usize }

impl<'a> Bits<'a> {
    pub fn new(bytes: &'a [u8]) -> Bits<'a> { Bits { bytes, at: 0 } }
    pub fn fixed(&mut self, width: u32) -> Result<u64> {
        if width > 64 { fail!("bitcode: a number of {width} bits"); }
        if self.at + width as usize > self.bytes.len() * 8 { fail!("bitcode: ends too early"); }
        let (mut value, mut done) = (0, 0);
        while done < width {
            let n = (8 - self.at as u32 % 8).min(width - done);
            value |= (self.bytes[self.at / 8] as u64 >> (self.at % 8) & ((1 << n) - 1)) << done;
            self.at += n as usize; done += n;
        }
        Ok(value)
    }
    /// A number in parts of `width` bits, whose highest bit says that another part follows.
    pub fn vbr(&mut self, width: u32) -> Result<u64> {
        if !(2..=32).contains(&width) { fail!("bitcode: parts of {width} bits"); }
        let (mut value, mut shift) = (0, 0);
        loop {
            let part = self.fixed(width)?;
            if shift < 64 { value |= (part & ((1 << (width - 1)) - 1)) << shift; }
            if part >> (width - 1) == 0 { return Ok(value); }
            shift += width - 1;
            if shift > 80 { fail!("bitcode: a number without end"); }
        }
    }
    fn align(&mut self) { self.at = self.at.next_multiple_of(32); }
    fn done(&self) -> bool { self.at + 32 > self.bytes.len() * 8 }

    fn field(&mut self, f: Field) -> Result<u64> {
        Ok(match f {
            Field::Literal(v) => v, Field::Fixed(w) => self.fixed(w)?, Field::Vbr(0) => 0, Field::Vbr(w) => self.vbr(w)?,
            Field::Char6 => b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._"[self.fixed(6)? as usize] as u64,
            Field::Array | Field::Blob => fail!("bitcode: a list inside a list"),
        })
    }

    fn abbreviation(&mut self) -> Result<Abbreviation> {
        let n = self.vbr(5)?;
        let mut fields = Vec::new();
        for _ in 0..n {
            fields.push(if self.fixed(1)? == 1 { Field::Literal(self.vbr(8)?) } else {
                match self.fixed(3)? { 1 => Field::Fixed(self.vbr(5)? as u32), 2 => Field::Vbr(self.vbr(5)? as u32), 3 => Field::Array, 4 => Field::Char6, 5 => Field::Blob, k => fail!("bitcode: field kind {k}") }
            });
        }
        Ok(fields)
    }

    fn record(&mut self, a: &Abbreviation) -> Result<Record> {
        let (mut r, mut fields, mut code) = (Record::default(), a.iter(), None);
        while let Some(&f) = fields.next() {
            match f {
                Field::Array => {
                    let (n, Some(&of)) = (self.vbr(6)?, fields.next()) else { fail!("bitcode: a list of nothing") };
                    for _ in 0..n { r.values.push(self.field(of)?); if r.values.len() > self.bytes.len() * 8 { fail!("bitcode: a list without end"); } }
                }
                Field::Blob => {
                    let n = self.vbr(6)? as usize;
                    self.align();
                    let Some(b) = self.bytes.get(self.at / 8..).and_then(|b| b.get(..n)) else { fail!("bitcode: ends too early") };
                    r.blob = b.to_vec();
                    self.at += n * 8;
                    self.align();
                }
                f => { let v = self.field(f)?; if code.is_none() { code = Some(v); } else { r.values.push(v); } }
            }
        }
        r.code = match code { Some(c) => c as u32, None if !r.values.is_empty() => r.values.remove(0) as u32, None => fail!("bitcode: an empty record") };
        Ok(r)
    }

    /// The content of a block up to its end. `known` has the abbreviations that block 0 gives to other blocks.
    fn block(&mut self, id: u32, width: u32, known: &mut HashMap<u32, Vec<Abbreviation>>, depth: u32) -> Result<Block> {
        if depth > 16 { fail!("bitcode: blocks too deep"); }
        let (mut block, mut own, mut about) = (Block { id, items: Vec::new() }, known.get(&id).cloned().unwrap_or_default(), None);
        loop {
            match self.fixed(width)? {
                0 => { self.align(); return Ok(block); }
                1 => {
                    let (id, w) = (self.vbr(8)? as u32, self.vbr(4)? as u32);
                    self.align(); self.fixed(32)?;
                    block.items.push(Item::Block(self.block(id, w, known, depth + 1)?));
                }
                2 => { let a = self.abbreviation()?; match about { Some(b) if id == 0 => known.entry(b).or_default().push(a), _ => own.push(a) } }
                3 => {
                    let (code, n) = (self.vbr(6)? as u32, self.vbr(6)?);
                    let mut values = Vec::new();
                    for _ in 0..n { values.push(self.vbr(6)?); }
                    if id == 0 && code == 1 { about = values.first().map(|&v| v as u32); }
                    block.items.push(Item::Record(Record { code, values, blob: Vec::new() }));
                }
                a => { let Some(a) = own.get(a as usize - 4) else { fail!("bitcode: abbreviation {a} isn't there") }; let a = a.clone(); block.items.push(Item::Record(self.record(&a)?)); }
            }
        }
    }
}

/// All blocks at the top. The bitcode can be in LLVM's wrapper, which starts with 0x0b17c0de and has the place and length of the content at 8 and 12.
pub fn read(mut bytes: &[u8]) -> Result<Vec<Block>> {
    if bytes.starts_with(&0x0b17c0deu32.to_le_bytes()) {
        let at = |i: usize| bytes.get(i..i + 4).map_or(usize::MAX, |b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
        let Some(b) = bytes.get(at(8)..).and_then(|b| b.get(..at(12))) else { fail!("bitcode: the wrapper has nothing in it") };
        bytes = b;
    }
    let Some(b) = bytes.strip_prefix(b"BC\xc0\xde") else { fail!("not bitcode: it starts with {:02x?}", &bytes[..bytes.len().min(4)]) };
    let (mut bits, mut blocks, mut known) = (Bits::new(b), Vec::new(), HashMap::new());
    while !bits.done() {
        if bits.fixed(2)? != 1 { fail!("bitcode: no block where one has to be"); }
        let (id, width) = (bits.vbr(8)? as u32, bits.vbr(4)? as u32);
        bits.align(); bits.fixed(32)?;
        blocks.push(bits.block(id, width, &mut known, 0)?);
    }
    Ok(blocks)
}
