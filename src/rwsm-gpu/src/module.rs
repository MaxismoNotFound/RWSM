//! LLVM's program from its bitcode: types, constants, functions, and the notes that Apple's compiler leaves about a shader. The numbers of blocks and records are those of LLVM's public "LLVMBitCodes.h".
//! Apple writes a form of about LLVM 4 to 5 for older shader versions, with typed pointers, and one with plain pointers for new ones. Both are read.
use crate::bits::{self, Block, Item, Record};
use crate::{fail, Result};
use std::collections::HashMap;

pub type Ty = usize;
#[derive(Clone, Debug, PartialEq)]
pub enum Type { Void, Float(u32), Int(u32), Pointer(u32), Array(u64, Ty), Vector(u32, Ty), Struct { packed: bool, fields: Vec<Ty> }, Function { result: Ty, params: Vec<Ty> }, Other }

/// A value's number inside its function. The module's own values (globals, functions, constants) have the same numbers in every function.
pub type Id = usize;
#[derive(Clone, Debug, PartialEq)]
pub struct Value { pub ty: Ty, pub what: What }
#[derive(Clone, Debug, PartialEq)]
pub enum What { Global(usize), Function(usize), Constant(Constant), Argument(usize), Result }
/// `Bits` are a number's bits, lowest word first; `Data` the same for each part of a list.
#[derive(Clone, Debug, PartialEq)]
pub enum Constant { Null, Undefined, Bits(Vec<u64>), Data(Vec<u64>), List(Vec<Id>), Cast(Id), Place { of: Ty, base: Id, steps: Vec<Id> } }

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Binary { Add, Sub, Mul, UDiv, SDiv, URem, SRem, Shl, LShr, AShr, And, Or, Xor }
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cast { Trunc, ZExt, SExt, FToU, FToS, UToF, SToF, FTrunc, FExt, PointerToInt, IntToPointer, Bits, Space }

/// `exact`: the result has to follow the rules for numbers to the letter (no fast math).
#[derive(Clone, Debug, PartialEq)]
pub struct Step { pub op: Op, pub result: Option<Id>, pub exact: bool }
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Binary(Binary, Id, Id), Negate(Id), Cast(Cast, Id), Copy(Id), Compare(u32, Id, Id), Select(Id, Id, Id),
    Place { of: Ty, base: Id, steps: Vec<Id> }, Load { from: Id, align: u32 }, Store { to: Id, value: Id, align: u32 }, Room { of: Ty, count: Id },
    Element(Id, Id), SetElement(Id, Id, Id), Shuffle(Id, Id, Id), Field(Id, Vec<u32>), SetField(Id, Id, Vec<u32>),
    Phi(Vec<(Id, usize)>), Call(Id, Vec<Id>),
    Return(Option<Id>), Jump(usize), Branch(Id, usize, usize), Switch { on: Id, other: usize, cases: Vec<(u64, usize)> }, Unreachable,
}

impl Op {
    /// The values that it uses, without those of a phi.
    pub fn uses(&self) -> Vec<Id> {
        match self {
            Op::Binary(_, a, b) | Op::Compare(_, a, b) | Op::Element(a, b) | Op::SetField(a, b, _) => vec![*a, *b],
            Op::Negate(a) | Op::Cast(_, a) | Op::Copy(a) | Op::Load { from: a, .. } | Op::Field(a, _) | Op::Room { count: a, .. } | Op::Branch(a, ..) | Op::Switch { on: a, .. } | Op::Return(Some(a)) => vec![*a],
            Op::Select(a, b, c) | Op::SetElement(a, b, c) | Op::Shuffle(a, b, c) => vec![*a, *b, *c],
            Op::Place { base, steps, .. } => [*base].into_iter().chain(steps.iter().copied()).collect(),
            Op::Store { to, value, .. } => vec![*to, *value],
            Op::Call(f, args) => [*f].into_iter().chain(args.iter().copied()).collect(),
            Op::Phi(_) | Op::Return(None) | Op::Jump(_) | Op::Unreachable => vec![],
        }
    }
    /// Gives the values other numbers.
    pub fn rename(&mut self, new: &dyn Fn(Id) -> Id) {
        let one = |i: &mut Id| *i = new(*i);
        match self {
            Op::Binary(_, a, b) | Op::Compare(_, a, b) | Op::Element(a, b) | Op::SetField(a, b, _) => { one(a); one(b); }
            Op::Negate(a) | Op::Cast(_, a) | Op::Copy(a) | Op::Load { from: a, .. } | Op::Field(a, _) | Op::Room { count: a, .. } | Op::Branch(a, ..) | Op::Switch { on: a, .. } | Op::Return(Some(a)) => one(a),
            Op::Select(a, b, c) | Op::SetElement(a, b, c) | Op::Shuffle(a, b, c) => { one(a); one(b); one(c); }
            Op::Place { base, steps, .. } => { one(base); steps.iter_mut().for_each(one); }
            Op::Store { to, value, .. } => { one(to); one(value); }
            Op::Call(f, args) => { one(f); args.iter_mut().for_each(one); }
            Op::Phi(from) => from.iter_mut().for_each(|f| one(&mut f.0)),
            Op::Return(None) | Op::Jump(_) | Op::Unreachable => {}
        }
    }
    /// The blocks that can come next.
    pub fn next(&self) -> Vec<usize> {
        match self { Op::Jump(b) => vec![*b], Op::Branch(_, a, b) => vec![*a, *b], Op::Switch { other, cases, .. } => [*other].into_iter().chain(cases.iter().map(|c| c.1)).collect(), _ => vec![] }
    }
    pub fn next_mut(&mut self) -> Vec<&mut usize> {
        match self { Op::Jump(b) => vec![b], Op::Branch(_, a, b) => vec![a, b], Op::Switch { other, cases, .. } => [other].into_iter().chain(cases.iter_mut().map(|c| &mut c.1)).collect(), _ => vec![] }
    }
    pub fn ends(&self) -> bool { matches!(self, Op::Return(_) | Op::Jump(_) | Op::Branch(..) | Op::Switch { .. } | Op::Unreachable) }
}

/// Each block of `blocks` ends with a step that leaves it. Without blocks: only declared.
#[derive(Clone, Debug, Default)]
pub struct Function { pub name: String, pub ty: Ty, pub values: Vec<Value>, pub arguments: Vec<Id>, pub blocks: Vec<Vec<Step>> }
#[derive(Clone, Debug)]
pub struct Global { pub name: String, pub ty: Ty, pub space: u32, pub start: Option<Id> }

/// Notes: text, a value of the program, a list of notes.
#[derive(Clone, Debug, PartialEq)]
pub enum Note { Text(String), Value(Id), List(Vec<Option<usize>>), Other }

#[derive(Debug, Default)]
pub struct Module { pub types: Vec<Type>, pointees: HashMap<Ty, u64>, pub values: Vec<Value>, pub globals: Vec<Global>, pub functions: Vec<Function>, pub notes: Vec<Note>, pub named: HashMap<String, Vec<usize>> }

/// Most of anything in one shader. More is a mistake or an attack.
const MOST: usize = 1 << 20;

impl Module {
    pub fn read(bitcode: &[u8]) -> Result<Module> {
        let blocks = bits::read(bitcode)?;
        let Some(top) = blocks.iter().find(|b| b.id == 8) else { fail!("bitcode without a program") };
        let names = blocks.iter().filter(|b| b.id == 23).flat_map(|b| b.records()).find(|r| r.code == 1).map(|r| &r.blob[..]).unwrap_or_default();
        let version = top.records().find(|r| r.code == 1).and_then(|r| r.values.first()).copied().unwrap_or(0);
        if version == 0 { fail!("bitcode of version 0"); }
        let mut m = Module::default();
        let mut bodies = Vec::new();
        for b in top.blocks(17) { m.read_types(b)?; }
        for item in &top.items {
            match item {
                Item::Record(r) if r.code == 7 || r.code == 8 => {
                    let (name, r) = if version >= 2 { let (at, n) = (num(r, 0)? as usize, num(r, 1)? as usize); (names.get(at..at.saturating_add(n)).map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default(), &r.values[2..]) } else { (String::new(), &r.values[..]) };
                    let (Some(&ty), Some(&second), Some(&third)) = (r.first(), r.get(1), r.get(2)) else { fail!("bitcode: a global that isn't whole") };
                    if item_is_global(item) {
                        let ty = m.plain(ty, second & 2 != 0)?;
                        let space = if second & 2 != 0 { (second >> 2) as u32 } else { m.space(r[0] as usize)? };
                        let place = m.pointer(space);
                        m.values.push(Value { ty: place, what: What::Global(m.globals.len()) });
                        m.globals.push(Global { name, ty, space, start: (third as usize).checked_sub(1) });
                    } else {
                        let ty = m.plain(ty, false)?;
                        if third == 0 { bodies.push(m.functions.len()); }
                        let place = m.pointer(0);
                        m.values.push(Value { ty: place, what: What::Function(m.functions.len()) });
                        m.functions.push(Function { name, ty, ..Default::default() });
                    }
                }
                Item::Block(b) if b.id == 11 => { let v = m.constants(b)?; m.values.extend(v); }
                Item::Block(b) if b.id == 15 => m.read_notes(b)?,
                Item::Block(b) if b.id == 14 => for r in b.records() {   // names in older forms
                    let skip = match r.code { 1 => 1, 3 => 2, _ => continue };
                    let (Some(&of), Some(name)) = (r.values.first(), r.values.get(skip..)) else { continue };
                    let name = name.iter().map(|&c| c as u8 as char).collect();
                    match m.values.get(of as usize).map(|v| &v.what) { Some(What::Global(g)) => m.globals[*g].name = name, Some(What::Function(f)) => m.functions[*f].name = name, _ => {} }
                },
                _ => {}
            }
        }
        for (b, &f) in top.blocks(12).zip(&bodies) { m.body(b, f)?; }
        if top.blocks(12).count() != bodies.len() { fail!("bitcode: {} functions have no content", bodies.len()); }
        Ok(m)
    }

    fn get(&self, ty: u64) -> Result<Ty> { if (ty as usize) < self.types.len() { Ok(ty as usize) } else { fail!("bitcode: type {ty} isn't there") } }
    /// The type itself or, in older forms, what the pointer type points to.
    fn plain(&self, ty: u64, itself: bool) -> Result<Ty> {
        let t = self.get(ty)?;
        match self.pointees.get(&t) { Some(&to) if !itself => self.get(to), _ => Ok(t) }
    }
    fn space(&self, ty: Ty) -> Result<u32> { match self.types.get(ty) { Some(Type::Pointer(s)) => Ok(*s), t => fail!("a pointer is expected, not {t:?}") } }
    pub fn intern(&mut self, t: Type) -> Ty { self.types.iter().position(|x| *x == t).unwrap_or_else(|| { self.types.push(t); self.types.len() - 1 }) }
    pub fn pointer(&mut self, space: u32) -> Ty { self.intern(Type::Pointer(space)) }

    fn read_types(&mut self, b: &Block) -> Result<()> {
        for r in b.records() {
            let list = |from: usize| r.values.iter().skip(from).map(|&t| t as Ty).collect::<Vec<_>>();
            let t = match r.code {
                1 | 19 => continue,   // their number, a struct's name
                2 => Type::Void, 3 => Type::Float(32), 4 => Type::Float(64), 10 => Type::Float(16), 7 => Type::Int(num(r, 0)? as u32),
                8 => { self.pointees.insert(self.types.len(), num(r, 0)?); Type::Pointer(r.values.get(1).copied().unwrap_or(0) as u32) }
                25 => Type::Pointer(num(r, 0)? as u32),
                11 => Type::Array(num(r, 0)?, num(r, 1)? as Ty), 12 => Type::Vector(num(r, 0)? as u32, num(r, 1)? as Ty),
                18 | 20 => Type::Struct { packed: num(r, 0)? != 0, fields: list(1) },
                21 => Type::Function { result: num(r, 1)? as Ty, params: list(2) },
                _ => Type::Other,
            };
            self.types.push(t);
        }
        // A type names earlier ones, except behind a pointer: nothing can contain itself.
        for (n, t) in self.types.iter().enumerate() {
            let inside: &[Ty] = match t { Type::Array(_, t) | Type::Vector(_, t) => std::slice::from_ref(t), Type::Struct { fields, .. } => fields, Type::Function { params, result } => { if *result >= self.types.len() || params.iter().any(|&p| p >= self.types.len()) { fail!("bitcode: type {n} names one that isn't there"); } &[] } _ => &[] };
            if inside.iter().any(|&t| t >= n) { fail!("bitcode: type {n} contains a later one"); }
        }
        Ok(())
    }

    fn constants(&mut self, b: &Block) -> Result<Vec<Value>> {
        let (mut ty, mut all) = (0, Vec::new());
        for r in b.records() {
            let signed = |v: u64| if v & 1 == 0 { v >> 1 } else { (v >> 1).wrapping_neg() };
            let constant = match r.code {
                1 => { ty = self.get(num(r, 0)?)?; continue }
                2 => Constant::Null, 3 | 26 => Constant::Undefined,
                4 => Constant::Bits(vec![signed(num(r, 0)?)]), 5 => Constant::Bits(r.values.iter().map(|&v| signed(v)).collect()), 6 => Constant::Bits(r.values.clone()),
                7 => Constant::List(r.values.iter().map(|&v| v as Id).collect()),
                8 | 22 => Constant::Data(r.values.clone()), 9 => Constant::Data(r.values.iter().copied().chain([0]).collect()),
                11 => Constant::Cast(num(r, 2)? as Id),
                12 | 20 => {
                    let (of, rest) = if r.values.len() % 2 == 1 { (self.get(r.values[0])?, &r.values[1..]) } else { (self.plain(num(r, 0)?, false)?, &r.values[..]) };
                    let mut values = rest.chunks(2).map(|c| c[1] as Id);
                    let Some(base) = values.next() else { fail!("bitcode: a place without a start") };
                    Constant::Place { of, base, steps: values.collect() }
                }
                c => fail!("constant of kind {c}"),
            };
            all.push(Value { ty, what: What::Constant(constant) });
        }
        Ok(all)
    }

    fn read_notes(&mut self, b: &Block) -> Result<()> {
        let mut name = None;
        for r in b.records() {
            let text = || r.values.iter().map(|&c| c as u8 as char).collect::<String>();
            let note = match r.code {
                1 => Note::Text(text()),
                2 => Note::Value(num(r, 1)? as Id),
                3 | 5 => Note::List(r.values.iter().map(|&v| (v as usize).checked_sub(1)).collect()),
                4 => { name = Some(text()); continue }
                10 => { if let Some(n) = name.take() { self.named.insert(n, r.values.iter().map(|&v| v as usize).collect()); } continue }
                6 | 11 | 36 | 38 | 39 | 46 => continue,   // kinds, attachments, an index: they have no number
                35 => {
                    let (count, start) = (num(r, 0)?, num(r, 1)? as usize);
                    let (Some(lengths), Some(mut chars)) = (r.blob.get(..start), r.blob.get(start..)) else { fail!("bitcode: texts that aren't there") };
                    let mut lengths = bits::Bits::new(lengths);
                    for _ in 0..count {
                        let Some((t, rest)) = chars.split_at_checked(lengths.vbr(6)? as usize) else { fail!("bitcode: a text that isn't whole") };
                        self.notes.push(Note::Text(String::from_utf8_lossy(t).into_owned()));
                        chars = rest;
                    }
                    continue;
                }
                _ => Note::Other,
            };
            self.notes.push(note);
        }
        Ok(())
    }

    fn body(&mut self, b: &Block, number: usize) -> Result<()> {
        let mut f = std::mem::take(&mut self.functions[number]);
        let Type::Function { params, .. } = self.types[f.ty].clone() else { fail!("{}: not a function's type", f.name) };
        f.values = self.values.clone();
        for (n, ty) in params.into_iter().enumerate() { f.arguments.push(f.values.len()); f.values.push(Value { ty, what: What::Argument(n) }); }
        let mut blocks: Vec<Vec<Step>> = vec![vec![]];
        let mut count = 0;
        for item in &b.items {
            let r = match item { Item::Block(b) if b.id == 11 => { let v = self.constants(b)?; f.values.extend(v); continue } Item::Record(r) => r, _ => continue };
            if r.code == 1 { count = num(r, 0)? as usize; continue; }
            if matches!(r.code, 33 | 35 | 55 | 60) { continue; }   // lines of the source, bundles
            let mut a = Args { r, at: 0, base: f.values.len(), types: self.types.len(), values: &f.values };
            let mut exact = false;
            let (op, ty) = self.step(&mut a, &mut exact)?;
            let ends = op.ends();
            let result = ty.filter(|&t| self.types[t] != Type::Void).map(|ty| { f.values.push(Value { ty, what: What::Result }); f.values.len() - 1 });
            if f.values.len() > MOST { fail!("{}: too long", f.name); }
            let Some(last) = blocks.last_mut() else { unreachable!() };
            last.push(Step { op, result, exact });
            if ends { blocks.push(vec![]); }
        }
        if blocks.pop().is_none_or(|b| !b.is_empty()) || blocks.len() != count { fail!("{}: {} blocks instead of {count}", f.name, blocks.len()); }
        for s in blocks.iter().flatten() {
            let from: Vec<usize> = if let Op::Phi(from) = &s.op { from.iter().map(|f| f.1).collect() } else { s.op.next() };
            let values: Vec<Id> = if let Op::Phi(from) = &s.op { from.iter().map(|f| f.0).collect() } else { s.op.uses() };
            if from.iter().any(|&b| b >= count) || values.iter().any(|&v| v >= f.values.len()) { fail!("{}: {:?} names what isn't there", f.name, s.op); }
        }
        f.blocks = blocks;
        self.functions[number] = f;
        Ok(())
    }

    /// One step and the type of its result.
    fn step(&mut self, a: &mut Args, exact: &mut bool) -> Result<(Op, Option<Ty>)> {
        // Of the flags for fast math, 1 meant all of them before LLVM 6. Later 0x20 allows to join a product and a sum, 0x80 to change the order.
        let fast = |flags: Option<u64>| flags.is_some_and(|f| f & 0xa1 != 0);
        Ok(match a.r.code {
            2 => {
                let ((x, ty), kind) = (a.typed()?, (a.value()?, a.next()?));
                let float = matches!(self.part(ty), Type::Float(_));
                *exact = float && !fast(a.r.values.get(a.at).copied());
                use Binary::*;
                let Some(&op) = [Add, Sub, Mul, UDiv, SDiv, URem, SRem, Shl, LShr, AShr, And, Or, Xor].get(kind.1 as usize) else { fail!("calculation {}", kind.1) };
                (Op::Binary(op, x, kind.0), Some(ty))
            }
            3 => {
                let (x, _) = a.typed()?;
                let ty = self.get(a.next()?)?;
                use Cast::*;
                let kind = a.next()?;
                let Some(&op) = [Trunc, ZExt, SExt, FToU, FToS, UToF, SToF, FTrunc, FExt, PointerToInt, IntToPointer, Bits, Space].get(kind as usize) else { fail!("conversion {kind}") };
                (Op::Cast(op, x), Some(ty))
            }
            6 => { let ((v, ty), (i, _)) = (a.typed()?, a.typed()?); let Type::Vector(_, of) = self.types[ty] else { fail!("a part of something that isn't a vector") }; (Op::Element(v, i), Some(of)) }
            7 => { let ((v, ty), x, (i, _)) = (a.typed()?, a.value()?, a.typed()?); (Op::SetElement(v, x, i), Some(ty)) }
            8 => {
                let ((x, ty), y, (mask, m)) = (a.typed()?, a.value()?, a.typed()?);
                let (Type::Vector(_, of), Type::Vector(n, _)) = (self.types[ty].clone(), self.types[m].clone()) else { fail!("a shuffle of something that isn't a vector") };
                (Op::Shuffle(x, y, mask), Some(self.intern(Type::Vector(n, of))))
            }
            9 | 28 => {
                let ((x, ty), y, kind) = (a.typed()?, a.value()?, a.next()?);
                let bit = self.intern(Type::Int(1));
                (Op::Compare(kind as u32, x, y), Some(match self.types[ty] { Type::Vector(n, _) => self.intern(Type::Vector(n, bit)), _ => bit }))
            }
            10 => (Op::Return(if a.r.values.is_empty() { None } else { Some(a.typed()?.0) }), None),
            11 => { let to = a.next()? as usize; (if a.r.values.len() == 1 { Op::Jump(to) } else { let other = a.next()? as usize; Op::Branch(a.value()?, to, other) }, None) }
            12 => {
                a.next()?;
                let (on, other) = (a.value()?, a.next()? as usize);
                let mut cases = Vec::new();
                for c in a.r.values[a.at..].chunks(2) {
                    let (Some(Value { what: What::Constant(value), .. }), Some(&to)) = (a.values.get(c[0] as usize), c.get(1)) else { fail!("a switch that isn't whole") };
                    cases.push((match value { Constant::Bits(b) if b.len() == 1 => b[0], Constant::Null => 0, v => fail!("a switch on {v:?}") }, to as usize));
                }
                (Op::Switch { on, other, cases }, None)
            }
            15 => (Op::Unreachable, None),
            16 => {
                let ty = self.get(a.next()?)?;
                let from = a.r.values[1..].chunks_exact(2).map(|c| { let by = if c[0] & 1 == 0 { (c[0] >> 1) as i64 } else { -((c[0] >> 1) as i64) }; ((a.base as i64 - by) as Id, c[1] as usize) }).collect();
                (Op::Phi(from), Some(ty))
            }
            19 => {
                let (ty, _, count, flags) = (a.next()?, a.next()?, a.next()? as Id, a.next()?);
                let of = self.plain(ty, flags & 1 << 6 != 0)?;
                if count >= a.values.len() { fail!("room for a number that isn't there"); }
                (Op::Room { of, count }, Some(self.pointer(0)))
            }
            20 => { let (from, _) = a.typed()?; let ty = self.get(a.next()?)?; (Op::Load { from, align: align(a.next()?)? }, Some(ty)) }
            44 => { let ((to, _), (value, _)) = (a.typed()?, a.typed()?); (Op::Store { to, value, align: align(a.next()?)? }, None) }
            26 => { let (v, ty) = a.typed()?; let way: Vec<u32> = a.r.values[a.at..].iter().map(|&i| i as u32).collect(); let ty = self.inside(ty, &way)?; (Op::Field(v, way), Some(ty)) }
            27 => { let ((v, ty), (x, _)) = (a.typed()?, a.typed()?); let way: Vec<u32> = a.r.values[a.at..].iter().map(|&i| i as u32).collect(); self.inside(ty, &way)?; (Op::SetField(v, x, way), Some(ty)) }
            29 => { let ((x, ty), y, (c, _)) = (a.typed()?, a.value()?, a.typed()?); (Op::Select(c, x, y), Some(ty)) }
            34 => {
                a.next()?;
                let how = a.next()?;
                *exact = if how >> 17 & 1 == 1 { !fast(Some(a.next()?)) } else { true };
                let named = if how >> 15 & 1 == 1 { Some(self.get(a.next()?)?) } else { None };
                let (f, fty) = a.typed()?;
                let ty = match (named, a.values.get(f).map(|v| &v.what)) { (Some(t), _) => t, (_, Some(What::Function(n))) => self.functions[*n].ty, _ => self.plain(fty as u64, false)? };
                let Type::Function { result, params } = self.types[ty].clone() else { fail!("a call of something that isn't a function") };
                let mut args = Vec::new();
                for _ in params { args.push(a.value()?); }
                (Op::Call(f, args), Some(result))
            }
            43 => {
                a.next()?;
                let of = self.get(a.next()?)?;
                let (base, ty) = a.typed()?;
                let mut steps = Vec::new();
                while a.at < a.r.values.len() { steps.push(a.typed()?.0); }
                let space = self.space(ty)?;
                (Op::Place { of, base, steps }, Some(self.pointer(space)))
            }
            56 => { let (x, ty) = a.typed()?; a.next()?; *exact = !fast(a.r.values.get(a.at).copied()); (Op::Negate(x), Some(ty)) }
            58 => { let (x, ty) = a.typed()?; (Op::Copy(x), Some(ty)) }
            c => fail!("step of kind {c}"),
        })
    }

    /// The type of one part of a vector, or the type itself.
    pub fn part(&self, ty: Ty) -> &Type { match &self.types[ty] { Type::Vector(_, of) => &self.types[*of], t => t } }
    pub fn inside(&self, mut ty: Ty, way: &[u32]) -> Result<Ty> {
        for &i in way { ty = match &self.types[ty] { Type::Struct { fields, .. } if (i as usize) < fields.len() => fields[i as usize], Type::Array(n, of) if (i as u64) < *n => *of, t => fail!("part {i} of {t:?}") }; }
        Ok(ty)
    }

    /// Size and alignment in bytes. Vectors take the next power of 2, as Apple's "datalayout" says.
    pub fn size(&self, ty: Ty) -> Result<(u64, u64)> {
        Ok(match &self.types[ty] {
            Type::Int(w) | Type::Float(w) => { let n = (*w as u64).div_ceil(8).next_power_of_two(); (n, n.min(8)) }
            Type::Pointer(_) => (8, 8),
            Type::Vector(n, of) => { let (Type::Int(w) | Type::Float(w)) = self.types[*of] else { fail!("a vector of {:?}", self.types[*of]) }; let n = (*n as u64 * w as u64).div_ceil(8).next_power_of_two(); (n, n) }
            Type::Array(n, of) => { let (s, a) = self.size(*of)?; match s.checked_mul(*n) { Some(s) if s < 1 << 32 => (s, a), _ => fail!("a list of {n} parts") } }
            Type::Struct { packed, fields } => { let o = self.offsets(*packed, fields)?; (o[fields.len()], if *packed { 1 } else { fields.iter().map(|&f| Ok(self.size(f)?.1)).collect::<Result<Vec<_>>>()?.into_iter().max().unwrap_or(1) }) }
            t => fail!("the size of {t:?}"),
        })
    }
    /// Where each field starts, and the whole length at the end.
    pub fn offsets(&self, packed: bool, fields: &[Ty]) -> Result<Vec<u64>> {
        let (mut at, mut most, mut all) = (0u64, 1, Vec::new());
        for &f in fields { let (s, a) = self.size(f)?; if !packed { at = at.next_multiple_of(a); most = most.max(a); } all.push(at); at += s; if at >= 1 << 32 { fail!("a structure that is too large"); } }
        all.push(at.next_multiple_of(most));
        Ok(all)
    }
}

fn item_is_global(i: &Item) -> bool { matches!(i, Item::Record(r) if r.code == 7) }
fn num(r: &Record, i: usize) -> Result<u64> { r.values.get(i).copied().ok_or_else(|| format!("bitcode: record {} is too short", r.code)) }
/// Written as the logarithm plus 1.
fn align(v: u64) -> Result<u32> { match v & 0x1f { 0 => Ok(1), n if n <= 17 => Ok(1 << (n - 1)), n => fail!("alignment {n}") } }

/// A step's numbers. Values are given by how far back they are from `base`.
struct Args<'a> { r: &'a Record, at: usize, base: usize, types: usize, values: &'a [Value] }
impl Args<'_> {
    fn next(&mut self) -> Result<u64> { self.at += 1; num(self.r, self.at - 1) }
    fn value(&mut self) -> Result<Id> { Ok((self.base as u32).wrapping_sub(self.next()? as u32) as Id) }
    /// With its type, which is only written for a value that comes later.
    fn typed(&mut self) -> Result<(Id, Ty)> {
        let v = self.value()?;
        match self.values.get(v) { Some(x) => Ok((v, x.ty)), None => { let ty = self.next()? as Ty; if ty >= self.types { fail!("bitcode: type {ty} isn't there"); } Ok((v, ty)) } }
    }
}
