//! Everything a shader reads and writes in memory. Metal has pointers everywhere, SPIR-V hardly any:
//! - Buffers and constants: a pointer is its address on the GPU, a number of 64 bits.
//! - The shader's own memory and that of a group of threads: pointers that can meet (by an if, for example) share one list of numbers, and a pointer is the offset in it, 32 bits. The list's numbers are as small as the smallest one that is used there.
use crate::module::{Cast, Constant, Function, Id, Op, Step, Ty, Type, What};
use crate::spirv::{op, place};
use crate::translate::Work;
use crate::{fail, Result};
use std::collections::HashMap;

/// Most numbers that one step copies one by one.
const MOST: u64 = 16_384;

/// One list. `unit`: the size of its numbers in bytes. `slot`: its length comes from the program, by group memory number.
struct Room { unit: u32, length: u64, shared: bool, slot: Option<u32>, variable: u32 }
#[derive(Default)]
pub struct Rooms { above: HashMap<Id, Id>, list: HashMap<Id, Room>, start: HashMap<Id, u32> }

#[derive(Clone, Copy, Debug)]
pub enum Where { Far(u32), Near(Id, u32) }

/// The largest power of 2 that a number is a multiple of.
fn grain(n: u64) -> u32 { if n == 0 { 1 << 20 } else { 1 << n.trailing_zeros().min(20) } }

impl Rooms {
    fn top(&self, mut i: Id) -> Id { while let Some(&a) = self.above.get(&i) { i = a; } i }
    fn join(&mut self, a: Id, b: Id) { let (a, b) = (self.top(a), self.top(b)); if a != b { self.above.insert(a.max(b), a.min(b)); } }
}

impl Work<'_> {
    /// Whether it is a pointer into the shader's or the group's memory.
    pub fn near(&self, i: Id) -> bool { matches!(self.m.types[self.values[i].ty], Type::Pointer(0 | 3)) && !matches!(self.values[i].what, What::Function(_) | What::Constant(Constant::Null | Constant::Undefined)) }

    /// Finds out which pointers belong together, and makes their lists.
    pub fn find_rooms(&mut self, f: &Function, slots: &HashMap<Id, u32>) -> Result<()> {
        let mut r = Rooms::default();
        let mut limits: Vec<(Id, u32)> = Vec::new();
        for i in 0..self.values.len() {
            if let What::Constant(Constant::Cast(b) | Constant::Place { base: b, .. }) = self.values[i].what { if self.near(i) && self.near(b) { r.join(i, b); } }
            if let What::Constant(Constant::Place { of, steps, .. }) = &self.values[i].what { if self.near(i) { limits.push((i, self.way_grain(*of, steps)?)); } }
        }
        let mut roots: Vec<(Id, u64, Option<u32>)> = Vec::new();
        for Step { op, result, .. } in f.blocks.iter().flatten() {
            let mine = result.filter(|&x| self.near(x));
            match op {
                Op::Place { of, base, steps } => if let Some(x) = mine { r.join(x, *base); limits.push((x, self.way_grain(*of, steps)?)); },
                Op::Cast(Cast::Bits | Cast::Space, a) | Op::Copy(a) => if let Some(x) = mine { if !self.near(*a) { fail!("a pointer of another kind in the shader's own memory"); } r.join(x, *a); },
                Op::Select(_, a, b) => if let Some(x) = mine { for y in [a, b] { if self.near(*y) { r.join(x, *y); } } },
                Op::Phi(from) => if let Some(x) = mine { for (y, _) in from { if self.near(*y) { r.join(x, *y); } } },
                Op::Room { of, count } => if let Some(x) = mine { let Some(n) = self.number(*count) else { fail!("memory of a length that isn't fixed") }; roots.push((x, self.m.size(*of)?.0.saturating_mul(n.max(1) as u64), None)); },
                Op::Load { from, .. } => if let (true, Some(x)) = (self.near(*from), result) { limits.push((*from, self.least(self.values[*x].ty)?)); },
                Op::Store { to, value, .. } => if self.near(*to) { limits.push((*to, self.least(self.values[*value].ty)?)); },
                Op::Call(to, args) => {
                    let copy = self.called(*to).is_some_and(|n| n.starts_with("llvm.mem"));
                    let least = if copy { args.get(2).and_then(|&n| self.number(n)).map_or(1, |n| grain(n as u64)) } else { match result { Some(x) => self.least(self.values[*x].ty).unwrap_or(4), None => 4 } };
                    if self.called(*to).is_some_and(|n| n.starts_with("llvm.life")) { continue; }
                    for &a in args { if self.near(a) { limits.push((a, least)); } }
                }
                _ => {}
            }
        }
        for (&i, &slot) in slots { roots.push((i, 0, Some(slot))); }
        for (n, g) in self.m.globals.iter().enumerate() { if g.space == 3 { if let Some(i) = self.m.values.iter().position(|v| v.what == What::Global(n)) { roots.push((i, self.m.size(g.ty)?.0, None)); } } }
        roots.sort();
        for (i, length, slot) in roots {
            let shared = self.m.types[self.values[i].ty] == Type::Pointer(3);
            let top = r.top(i);
            if (slot.is_some() && r.list.contains_key(&top)) || r.list.get(&top).is_some_and(|l| l.slot.is_some()) { fail!("group memory of the program that is mixed with the shader's"); }
            let room = r.list.entry(top).or_insert(Room { unit: 4, length: 0, shared, slot, variable: 0 });
            let start = room.length.next_multiple_of(16);
            room.length = start + length;
            if room.length > 1 << 24 { fail!("a shader with {} bytes of its own memory", room.length); }
            r.start.insert(i, start as u32);
        }
        for (i, most) in limits { if let Some(room) = r.list.get_mut(&r.top(i)) { room.unit = room.unit.min(most); } }
        self.rooms = r;
        for (&i, &slot) in slots { let unit = self.rooms.list[&self.rooms.top(i)].unit; self.found.room.push((slot, unit)); }
        self.found.room.sort();
        Ok(())
    }

    /// Where a piece of the shader's or the group's memory starts.
    pub fn room_start(&mut self, i: Id) -> Result<u32> { let Some(&at) = self.rooms.start.get(&i) else { fail!("memory that nobody has set aside") }; Ok(self.s.u32(at)) }

    /// The size of a list's numbers in bytes.
    pub fn unit(&self, top: Id) -> u32 { self.rooms.list.get(&top).map_or(0, |r| r.unit) }
    fn variable(&mut self, top: Id) -> Result<(u32, u32, bool)> {
        let Some(room) = self.rooms.list.get(&top) else { fail!("a pointer to nowhere") };
        let (unit, shared, slot, bytes) = (room.unit, room.shared, room.slot, room.length);
        if room.variable != 0 { return Ok((room.variable, unit, shared)); }
        let whole = self.s.int(32);
        let count = match slot { Some(n) => self.s.chosen(whole, 3 + n, 1), None => self.s.u32((bytes.max(1)).div_ceil(unit as u64) as u32) };
        let number = self.s.int(unit * 8);
        let list = self.s.ty(op::TYPE_ARRAY, &[number, count]);
        let v = if shared { self.s.global(place::WORKGROUP, list) } else { self.s.local(list) };
        if shared && slot.is_none() { self.found.group_memory += bytes as u32; }
        self.rooms.list.get_mut(&top).unwrap().variable = v;
        Ok((v, unit, shared))
    }

    /// The smallest number in a value of this type, and how it lies in it: every part starts at a multiple of the result.
    fn least(&self, ty: Ty) -> Result<u32> {
        Ok(match &self.m.types[ty] {
            Type::Vector(_, of) => self.least(*of)?,
            Type::Array(_, of) => self.least(*of)?.min(grain(self.m.size(*of)?.0)),
            Type::Struct { packed, fields } => { let at = self.m.offsets(*packed, fields)?; let mut least = 1 << 20; for (f, at) in fields.iter().zip(at) { least = least.min(self.least(*f)?).min(grain(at)); } least }
            _ => self.m.size(ty)?.0 as u32,
        })
    }

    /// The way that a `Place` goes from its base: a fixed number of bytes, and values that count steps of a fixed size.
    pub fn distance(&self, of: Ty, steps: &[Id]) -> Result<(i64, Vec<(Id, u64)>)> {
        let (mut fixed, mut more, mut ty) = (0i64, Vec::new(), of);
        for (n, &i) in steps.iter().enumerate() {
            let stride = if n == 0 { self.m.size(of)?.0 } else {
                match &self.m.types[ty] {
                    Type::Struct { packed, fields } => {
                        let Some(k) = self.number(i).filter(|&k| k >= 0 && (k as usize) < fields.len()) else { fail!("a field that isn't there") };
                        fixed += self.m.offsets(*packed, fields)?[k as usize] as i64;
                        ty = fields[k as usize];
                        continue;
                    }
                    Type::Array(_, of) => { ty = *of; self.m.size(*of)?.0 }
                    Type::Vector(_, of) => { ty = *of; self.m.size(*of)?.0 }
                    t => fail!("a place inside of {t:?}"),
                }
            };
            match self.number(i) { Some(k) => fixed = fixed.wrapping_add(k.wrapping_mul(stride as i64)), None => more.push((i, stride)) }
        }
        Ok((fixed, more))
    }
    fn way_grain(&self, of: Ty, steps: &[Id]) -> Result<u32> { let (fixed, more) = self.distance(of, steps)?; Ok(more.iter().map(|m| grain(m.1)).fold(grain(fixed as u64), u32::min)) }

    /// A pointer some way from another one.
    pub fn moved(&mut self, base: u32, near: bool, of: Ty, steps: &[Id]) -> Result<u32> {
        let (fixed, more) = self.distance(of, steps)?;
        let (mut at, bits) = (base, if near { 32 } else { 64 });
        for (i, stride) in more {
            let Type::Int(from) = self.m.types[self.values[i].ty] else { fail!("a place by something that isn't a number") };
            let i = self.v(i)?;
            let i = self.resize(i, from, bits, true, 1)?;
            let t = self.s.int(bits);
            let by = if stride == 1 { i } else { let k = self.whole(stride, bits); self.s.make(op::I_MUL, t, &[i, k]) };
            at = self.s.make(op::I_ADD, t, &[at, by]);
        }
        Ok(self.further(at, near, fixed as u64))
    }
    fn further(&mut self, at: u32, near: bool, by: u64) -> u32 {
        if by == 0 { return at; }
        if near { if let Some(n) = self.s.number(at) { return self.s.u32(n.wrapping_add(by as u32)); } }
        let bits = if near { 32 } else { 64 };
        let (t, by) = (self.s.int(bits), self.whole(by, bits));
        self.s.make(op::I_ADD, t, &[at, by])
    }

    pub fn place(&mut self, pointer: Id) -> Result<Where> {
        let at = self.v(pointer)?;
        Ok(if matches!(self.m.types[self.values[pointer].ty], Type::Pointer(0 | 3)) { Where::Near(self.rooms.top(pointer), at) } else { Where::Far(at) })
    }
    /// SPIR-V's pointer to a value of a type.
    pub fn pointer(&mut self, w: Where, plus: u64, ty: u32) -> Result<u32> {
        Ok(match w {
            Where::Far(at) => { let (at, t) = (self.further(at, false, plus), self.s.pointer(place::ADDRESS, ty)); self.s.make(op::U_TO_POINTER, t, &[at]) }
            Where::Near(top, at) => {
                let (list, unit, shared) = self.variable(top)?;
                let (at, whole, number) = (self.further(at, true, plus), self.s.int(32), self.s.int(unit * 8));
                let index = if unit == 1 { at } else if let Some(n) = self.s.number(at) { self.s.u32(n / unit) } else { let by = self.s.u32(unit.trailing_zeros()); self.s.make(op::SHIFT_RIGHT, whole, &[at, by]) };
                let t = self.s.pointer(if shared { place::WORKGROUP } else { place::FUNCTION }, number);
                self.s.make(op::ACCESS_CHAIN, t, &[list, index])
            }
        })
    }
    fn far(&mut self, bytes: u32) { match bytes { 1 => { self.s.capabilities.insert(4448); } 2 => { self.s.capabilities.insert(4433); } _ => {} } }
    fn get(&mut self, w: Where, plus: u64, ty: u32, bytes: u32, align: u32) -> Result<u32> {
        let p = self.pointer(w, plus, ty)?;
        Ok(if let Where::Far(_) = w { self.far(bytes); self.s.make(op::LOAD, ty, &[p, 2, align]) } else { self.s.make(op::LOAD, ty, &[p]) })
    }
    fn set(&mut self, w: Where, plus: u64, value: u32, bytes: u32, align: u32) -> Result<()> {
        let ty = self.s.type_of(value);
        let p = self.pointer(w, plus, ty)?;
        if let Where::Far(_) = w { self.far(bytes); self.s.step(op::STORE, &[p, value, 2, align]) } else { self.s.step(op::STORE, &[p, value]) }
        Ok(())
    }

    /// The parts of a list or structure with their offsets.
    fn parts(&self, ty: Ty) -> Result<Option<Vec<(Ty, u64)>>> {
        Ok(match &self.m.types[ty] {
            Type::Struct { packed, fields } => Some(fields.iter().copied().zip(self.m.offsets(*packed, fields)?).collect()),
            Type::Array(n, of) => { if *n > MOST { fail!("a list of {n} parts at once"); } let size = self.m.size(*of)?.0; Some((0..*n).map(|i| (*of, i * size)).collect()) }
            _ => None,
        })
    }
    /// How a number or vector lies in memory: how many, their size in bytes, and the size of the pieces in which it has to be read.
    fn lie(&self, w: Where, ty: Ty, align: u32) -> Result<(u32, u32, u32)> {
        let n = match self.m.types[ty] { Type::Vector(n, _) => n, _ => 1 };
        let bytes = match self.m.part(ty) { Type::Int(1) if n == 1 => 1, Type::Int(w @ (8 | 16 | 32 | 64)) | Type::Float(w @ (16 | 32)) => w / 8, Type::Pointer(1 | 2) => 8, t => fail!("{t:?} in memory") };
        Ok((n, bytes, match w { Where::Far(_) => align.min(bytes), Where::Near(top, _) => self.rooms.list.get(&top).map_or(1, |r| r.unit).min(bytes) }))
    }

    pub fn read(&mut self, w: Where, plus: u64, ty: Ty, align: u32) -> Result<u32> {
        let align = align.min(grain(plus));
        if let Some(parts) = self.parts(ty)? {
            let mut all = Vec::new();
            for (t, at) in parts { all.push(self.read(w, plus + at, t, align)?); }
            let t = self.ty(ty)?;
            return Ok(self.s.make(op::COMPOSITE, t, &all));
        }
        let ((n, bytes, piece), t) = (self.lie(w, ty, align)?, self.ty(ty)?);
        let bit = *self.m.part(ty) == Type::Int(1);
        if piece == bytes && matches!(w, Where::Far(_)) && !bit { return self.get(w, plus, t, bytes, align); }
        let mut all = Vec::new();
        for i in 0..n {
            let whole = self.s.int(piece * 8);
            let mut pieces = Vec::new();
            for k in 0..bytes / piece { pieces.push(self.get(w, plus + (i * bytes + k * piece) as u64, whole, piece, piece)?); }
            let mut size = piece;
            while size < bytes {
                let (small, large) = (self.s.int(size * 8), self.s.int(size * 16));
                let two = self.s.vector(small, 2);
                pieces = pieces.chunks(2).map(|p| { let v = self.s.make(op::COMPOSITE, two, p); self.s.make(op::BITCAST, large, &[v]) }).collect();
                size *= 2;
            }
            all.push(pieces[0]);
        }
        let of = self.scalar(ty)?;
        for x in &mut all { *x = if bit { let zero = self.whole(0, 8); self.s.make(op::I_NOT_EQUAL, of, &[*x, zero]) } else { self.cast(*x, of) }; }
        Ok(if n == 1 { all[0] } else { self.s.make(op::COMPOSITE, t, &all) })
    }

    pub fn write(&mut self, w: Where, plus: u64, value: u32, ty: Ty, align: u32) -> Result<()> {
        let align = align.min(grain(plus));
        if let Some(parts) = self.parts(ty)? {
            for (n, (t, at)) in parts.into_iter().enumerate() { let of = self.ty(t)?; let x = self.s.make(op::EXTRACT, of, &[value, n as u32]); self.write(w, plus + at, x, t, align)?; }
            return Ok(());
        }
        let (n, bytes, piece) = self.lie(w, ty, align)?;
        let bit = *self.m.part(ty) == Type::Int(1);
        if piece == bytes && matches!(w, Where::Far(_)) && !bit { return self.set(w, plus, value, bytes, align); }
        let (of, whole) = (self.scalar(ty)?, self.s.int(bytes * 8));
        for i in 0..n {
            let x = if n == 1 { value } else { self.s.make(op::EXTRACT, of, &[value, i]) };
            let x = if bit { let (one, zero) = (self.whole(1, 8), self.whole(0, 8)); self.s.make(op::SELECT, whole, &[x, one, zero]) } else { self.cast(x, whole) };
            let (mut pieces, mut size) = (vec![x], bytes);
            while size > piece {
                size /= 2;
                let small = self.s.int(size * 8);
                let two = self.s.vector(small, 2);
                pieces = pieces.into_iter().flat_map(|p| { let v = self.s.make(op::BITCAST, two, &[p]); [0, 1].map(|k| self.s.make(op::EXTRACT, small, &[v, k])) }).collect();
            }
            for (k, p) in pieces.into_iter().enumerate() { self.set(w, plus + (i * bytes + k as u32 * piece) as u64, p, piece, piece)?; }
        }
        Ok(())
    }

    /// Copies bytes, or fills them if `from` is a byte's value.
    pub fn copy(&mut self, to: Where, from: std::result::Result<Where, u8>, length: u64, align: u32) -> Result<()> {
        // The shader's own memory can only be read in its own pieces.
        let mut whole = align.min(4).min(grain(length));
        for w in [Some(to), from.ok()].into_iter().flatten() { if let Where::Near(top, _) = w { whole = whole.max(self.rooms.list.get(&top).map_or(1, |r| r.unit)); } }
        if length / whole as u64 > MOST || length % whole as u64 != 0 { fail!("a copy of {length} bytes in pieces of {whole}"); }
        let ty = self.m.intern(Type::Int(whole * 8));
        for i in 0..length / whole as u64 {
            let at = i * whole as u64;
            let x = match from { Ok(w) => self.read(w, at, ty, align)?, Err(b) => self.whole(u64::from_le_bytes([b; 8]), whole * 8) };
            self.write(to, at, x, ty, align)?;
        }
        Ok(())
    }
}
