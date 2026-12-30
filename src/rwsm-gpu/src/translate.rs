//! From LLVM's program to a SPIR-V module, and what Vulkan has to know to run it.
use crate::memory::Rooms;
use crate::module::{Binary, Cast, Constant, Function, Id, Module, Note, Op, Step, Ty, Type, Value, What};
use crate::spirv::{self, op, place};
use crate::tree::{self, Kind, Node};
use crate::{fail, flat, Result};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Stage { #[default] Vertex, Fragment, Compute }
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Numbers { Float, Int, Uint }
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dim { Line, Flat, Solid, Cube, Buffer }
/// `storage`: the shader writes into it, or both reads and writes. Otherwise it is sampled or fetched from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Texture { pub dim: Dim, pub layers: bool, pub samples: bool, pub numbers: Numbers, pub storage: bool }

/// What stands at each place of the shader's descriptor set, in the order of `Shader::bindings`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Binding {
    /// A uniform buffer of `TABLE` bytes: the addresses of the buffers 0 to 30 (8 bytes each), at 248 that of `Shader::constants`. Then for compute, each three numbers and an empty one: the threads of the whole grid, the threads that a group has (all groups but the last ones), the groups; and where this dispatch starts, in threads and in groups.
    Table,
    Texture { slot: u32, texture: Texture },
    /// `compare`: used to compare. A sampler that is used both ways is there twice.
    Sampler { slot: u32, compare: bool },
    /// A sampler that is written in the shader: Apple's bits for it, see docs/rust-vm-engine-gpu.md. The shader itself does the pixel coordinates.
    Fixed { bits: u64, compare: bool },
}
pub const TABLE: u32 = 336;
const CONSTANTS: u32 = 248;

/// A translated shader. Its descriptor set is 0, for a fragment shader 1. Compute shaders get the size of their groups by the specialization constants 0 to 2.
/// Argument buffers: a texture or sampler in one is a number of 64 bits, whose lower half is the place in set 2: binding 0 sampled textures, 1 storage textures, 2 samplers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shader {
    pub stage: Stage, pub code: Vec<u32>, pub bindings: Vec<Binding>,
    /// Bytes that the renderer puts into a buffer, if there are any. They have to start at a multiple of 16.
    pub constants: Vec<u8>,
    /// Vertex: the names of what it hands on, by location. To be given to the translation of the fragment shader.
    pub varyings: Vec<String>,
    /// Vertex: the attributes that it reads. Fragment: the attachments that it writes.
    pub locations: Vec<(u32, Numbers)>,
    /// Group memory by the program: number and the size of one part in bytes. The specialization constant 3 + number is the count of parts.
    pub room: Vec<(u32, u32)>,
    /// Bytes of group memory that the shader has itself.
    pub group_memory: u32,
    /// It takes addresses, textures or samplers out of buffers (argument buffers).
    pub listed: bool,
}

/// The parts of a note.
#[derive(Clone, Debug, PartialEq)]
enum Word { Text(String), Number(u64), Other }
struct Words(Vec<Word>);
impl Words {
    fn text(&self, n: usize) -> &str { if let Some(Word::Text(t)) = self.0.get(n) { t } else { "" } }
    fn has(&self, name: &str) -> bool { self.0.iter().any(|w| matches!(w, Word::Text(t) if t == name)) }
    fn after(&self, name: &str) -> &[Word] { self.0.iter().position(|w| matches!(w, Word::Text(t) if t == name)).map_or(&[], |n| &self.0[n + 1..]) }
    /// The number that follows a name, or the one after that.
    fn number(&self, name: &str, n: usize) -> Option<u32> { if let Some(Word::Number(x)) = self.after(name).get(n) { Some(*x as u32) } else { None } }
}

/// A texture or sampler: one of the bindings, or from an argument buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Handle { Texture(u32, Texture), Sampler(u32) }

/// What a jump can go to from here, from the outside inwards.
enum Around { End { goal: usize, label: u32 }, Loop { start: Option<usize>, again: u32, joined: Option<usize>, out: Vec<usize>, label: u32, flag: u32 } }

pub struct Work<'a> {
    pub m: Module, pub s: spirv::Module, pub values: Vec<Value>, pub rooms: Rooms, pub found: Shader, pub handles: HashMap<Id, Handle>,
    /// The globals that are samplers, and the type of the shader's result.
    pub samplers: Vec<usize>, result: Option<Ty>,
    set: u32, varyings: &'a [String],
    /// SPIR-V's numbers of values. `homes`: variables of those that can't be used everywhere they are needed. `loaded`: values that were read from there for this block only.
    ids: HashMap<Id, u32>, homes: HashMap<Id, u32>, loaded: Vec<Id>,
    phis: HashMap<Id, u32>, types: HashMap<Ty, u32>, around: Vec<Around>,
    outputs: Vec<Output>, pub bound: HashMap<(u32, u32), u32>, table: u32, constants: u32, starts: HashMap<usize, u64>, builtins: HashMap<u32, u32>,
}
/// Where one part of the result goes. `list`: the variable is a list with one number.
struct Output { variable: u32, list: bool }

pub fn translate(m: Module, varyings: &[String]) -> Result<Shader> {
    let stages = [("air.vertex", Stage::Vertex), ("air.fragment", Stage::Fragment), ("air.kernel", Stage::Compute)];
    let Some((stage, note)) = stages.iter().find_map(|(name, stage)| Some((*stage, *m.named.get(*name)?.first()?))) else { fail!("neither a vertex, a fragment nor a compute shader") };
    let list = |n: Option<usize>| if let Some(Note::List(l)) = n.and_then(|n| m.notes.get(n)) { &l[..] } else { &[] };
    let words = |n: &Option<usize>| Words(list(*n).iter().map(|&n| match n.and_then(|n| m.notes.get(n)) {
        Some(Note::Text(t)) => Word::Text(t.clone()),
        Some(Note::Value(v)) => match m.values.get(*v).map(|v| &v.what) { Some(What::Constant(Constant::Bits(b))) if b.len() == 1 => Word::Number(b[0]), Some(What::Constant(Constant::Null)) => Word::Number(0), _ => Word::Other },
        _ => Word::Other,
    }).collect());
    let top = list(Some(note));
    let Some(Some(Note::Value(main))) = top.first().map(|n| n.and_then(|n| m.notes.get(n))) else { fail!("a shader without a function") };
    let Some(&What::Function(main)) = m.values.get(*main).map(|v| &v.what) else { fail!("a shader without a function") };
    let outputs: Vec<Words> = list(top.get(1).copied().flatten()).iter().map(words).collect();
    let arguments: Vec<Words> = list(top.get(2).copied().flatten()).iter().map(words).collect();
    let options: Vec<Words> = m.named.get("air.compile_options").into_iter().flatten().map(|&n| words(&Some(n))).collect();
    let strict = options.iter().any(|w| w.has("air.compile.fast_math_disable"));
    let early = top.iter().skip(3).any(|&n| matches!(n.and_then(|n| m.notes.get(n)), Some(Note::Text(t)) if t == "early_fragment_tests")) || top.iter().skip(3).any(|n| words(n).has("early_fragment_tests"));
    let mut samplers = Vec::new();
    for &n in m.named.get("air.sampler_states").into_iter().flatten() { for n in list(Some(n)).iter().flatten() { if let Some(Note::Value(v)) = m.notes.get(*n) { if let Some(What::Global(g)) = m.values.get(*v).map(|v| &v.what) { samplers.push(*g); } } } }
    let mut f = flat::flatten(&m, main)?;
    let result = if let Type::Function { result, .. } = m.types[f.ty] { Some(result) } else { None };

    let mut w = Work { m, s: Default::default(), values: std::mem::take(&mut f.values), rooms: Default::default(), found: Shader { stage, ..Default::default() }, handles: HashMap::new(), samplers, result, set: (stage == Stage::Fragment) as u32, varyings, ids: HashMap::new(), homes: HashMap::new(), loaded: vec![], phis: HashMap::new(), types: HashMap::new(), around: vec![], outputs: vec![], bound: HashMap::new(), table: 0, constants: 0, starts: HashMap::new(), builtins: HashMap::new() };
    w.s.capabilities.extend([1, 5347]);
    if strict { w.s.capabilities.insert(4466); w.s.modes.push(vec![4461, 32]); }
    if early { w.s.modes.push(vec![9]); }
    match stage {
        Stage::Fragment => w.s.modes.push(vec![7]),
        Stage::Compute => {
            let whole = w.s.int(32);
            let size = [0, 1, 2].map(|n| w.s.chosen(whole, n, 1));
            let three = w.s.vector(whole, 3);
            let size = w.s.constant(op::SPEC_COMPOSITE, three, &size);
            w.s.decorate(size, 11, &[25]);
            w.builtins.insert(25, size);
        }
        Stage::Vertex => {}
    }
    w.lay_constants()?;
    w.make_outputs(&outputs)?;
    w.arguments(&f, &arguments)?;
    let blocks = std::mem::take(&mut f.blocks);
    let tree = tree::build(blocks.iter().map(|b| b.last().map(|s| s.op.next()).unwrap_or_default()).collect())?;
    if tree.flags { w.give_homes(&blocks)?; }
    for s in blocks.iter().flatten() { if let (Op::Phi(_), Some(r)) = (&s.op, s.result) { let t = w.ty(w.values[r].ty)?; let v = w.s.local(t); w.phis.insert(r, v); } }
    w.nodes(&tree.nodes, &blocks, None)?;
    let mut found = w.found;
    found.code = w.s.finish(match stage { Stage::Vertex => 0, Stage::Fragment => 4, Stage::Compute => 5 });
    Ok(found)
}

impl Work<'_> {
    // --- Types and constants ---

    /// The SPIR-V type of a value. Pointers are numbers, see memory.rs.
    pub fn ty(&mut self, ty: Ty) -> Result<u32> {
        if let Some(&t) = self.types.get(&ty) { return Ok(t); }
        let t = match self.m.types[ty].clone() {
            Type::Void => self.s.ty(op::TYPE_VOID, &[]),
            Type::Int(1) => self.s.bool(),
            Type::Int(w @ (8 | 16 | 32 | 64)) => self.s.int(w), Type::Float(w @ (16 | 32)) => self.s.float(w),
            Type::Pointer(0 | 3) => self.s.int(32), Type::Pointer(1 | 2) => self.s.int(64),
            Type::Vector(n @ 1..=4, of) => { let of = self.ty(of)?; self.s.vector(of, n) }
            Type::Array(n, of) if n > 0 => { let (of, n) = (self.ty(of)?, self.s.u32(n as u32)); self.s.ty(op::TYPE_ARRAY, &[of, n]) }
            Type::Struct { fields, .. } => { let mut all = Vec::new(); for f in fields { all.push(self.ty(f)?); } self.s.ty(op::TYPE_STRUCT, &all) }
            t => fail!("values of type {t:?}"),
        };
        self.types.insert(ty, t);
        Ok(t)
    }
    /// The type of a vector's parts.
    pub fn scalar(&mut self, ty: Ty) -> Result<u32> { let ty = match self.m.types[ty] { Type::Vector(_, of) => of, _ => ty }; self.ty(ty) }
    pub fn lanes(&self, ty: Ty) -> u32 { match self.m.types[ty] { Type::Vector(n, _) => n, _ => 1 } }
    /// A whole number of 8, 16, 32 or 64 bits.
    pub fn whole(&mut self, v: u64, bits: u32) -> u32 {
        match bits { 64 => self.s.u64(v), 32 => self.s.u32(v as u32), _ => { let t = self.s.int(bits); self.s.constant(op::CONSTANT, t, &[v as u32 & ((1 << bits) - 1)]) } }
    }
    /// A fixed whole number of the program, with its sign.
    pub fn number(&self, i: Id) -> Option<i64> {
        match (&self.values.get(i)?.what, &self.m.types[self.values[i].ty]) { (What::Constant(Constant::Bits(b)), Type::Int(_)) if b.len() == 1 => Some(b[0] as i64), (What::Constant(Constant::Null), Type::Int(_)) => Some(0), _ => None }
    }
    /// The name of a function that is only declared.
    pub fn called(&self, i: Id) -> Option<&str> { match self.values.get(i)?.what { What::Function(n) => Some(&self.m.functions[n].name), _ => None } }

    /// The same bits as another type, which can be the same.
    pub fn cast(&mut self, x: u32, ty: u32) -> u32 { if self.s.type_of(x) == ty { x } else { self.s.make(op::BITCAST, ty, &[x]) } }
    pub fn resize(&mut self, x: u32, from: u32, to: u32, signed: bool, lanes: u32) -> Result<u32> {
        if from == to { return Ok(x); }
        if from == 1 || to == 1 { fail!("a yes or no as a number"); }
        let t = self.s.int(to);
        let t = self.s.vector(t, lanes);
        Ok(self.s.make(if signed { op::S_CONVERT } else { op::U_CONVERT }, t, &[x]))
    }

    fn bits(&mut self, ty: Ty, v: u64) -> Result<u32> {
        let t = self.ty(ty)?;
        Ok(match self.m.types[ty] { Type::Int(1) => self.s.constant(if v & 1 == 1 { op::TRUE } else { op::FALSE }, t, &[]), Type::Int(w) => self.whole(v, w), Type::Float(_) => self.s.constant(op::CONSTANT, t, &[v as u32]), _ => fail!("a number as {:?}", self.m.types[ty]) })
    }
    fn constant(&mut self, i: Id) -> Result<u32> {
        let (ty, What::Constant(c)) = (self.values[i].ty, self.values[i].what.clone()) else { unreachable!() };
        let t = self.ty(ty)?;
        let all = match c {
            Constant::Undefined => return Ok(self.s.constant(op::UNDEF, t, &[])),
            Constant::Null => return Ok(self.s.constant(op::NULL, t, &[])),
            Constant::Bits(b) => return self.bits(ty, b[0]),
            Constant::Cast(b) => { if !matches!((&self.m.types[ty], &self.m.types[self.values[b].ty]), (Type::Pointer(_), Type::Pointer(_))) { fail!("a fixed conversion"); } return self.v(b); }
            Constant::Place { of, base, steps } => { let b = self.v(base)?; return self.moved(b, self.near(base), of, &steps); }
            Constant::Data(d) => { let of = match self.m.types[ty] { Type::Vector(_, of) | Type::Array(_, of) => of, _ => fail!("a list as {:?}", self.m.types[ty]) }; d.into_iter().map(|v| self.bits(of, v)).collect::<Result<Vec<_>>>()? }
            Constant::List(l) => { let mut all = Vec::new(); for i in l { all.push(self.v(i)?); } all }
        };
        Ok(if all.len() == 1 && self.lanes(ty) == 1 && matches!(self.m.types[ty], Type::Vector(..)) { all[0] } else { self.s.constant(op::COMPOSITE_CONSTANT, t, &all) })
    }
    /// The SPIR-V number of a value.
    pub fn v(&mut self, i: Id) -> Result<u32> {
        if let Some(&x) = self.ids.get(&i) { return Ok(x); }
        if self.handles.contains_key(&i) { fail!("a texture or sampler that is used as a number"); }
        match &self.values[i].what {
            // A place inside the constants has to be worked out where it is used.
            What::Constant(c) => { let keep = !matches!(c, Constant::Place { .. } | Constant::Cast(_)); let x = self.constant(i)?; if keep { self.ids.insert(i, x); } Ok(x) }
            What::Global(n) => match (self.m.globals[*n].space, self.starts.get(n).copied()) { (3, _) => self.room_start(i), (_, Some(at)) => { let t = self.s.int(64); let (base, at) = (self.constants, self.whole(at, 64)); Ok(self.s.make(op::I_ADD, t, &[base, at])) } _ => fail!("a global value without content") },
            _ => {
                let Some(&home) = self.homes.get(&i) else { fail!("a value that isn't there yet") };
                let x = self.s.load(home);
                self.ids.insert(i, x);
                self.loaded.push(i);
                Ok(x)
            }
        }
    }
    fn define(&mut self, i: Id, x: u32) {
        self.ids.insert(i, x);
        if let Some(&home) = self.homes.get(&i) { self.s.store(home, x); self.loaded.push(i); }
    }

    /// Puts the shader's constants one after the other.
    fn lay_constants(&mut self) -> Result<()> {
        for n in 0..self.m.globals.len() {
            let g = self.m.globals[n].clone();
            let Some(start) = g.start.filter(|_| g.space == 2 && !self.samplers.contains(&n)) else { continue };
            let at = self.found.constants.len().next_multiple_of(16);
            self.found.constants.resize(at, 0);
            self.starts.insert(n, at as u64);
            self.lay(start, g.ty)?;
        }
        Ok(())
    }
    fn lay(&mut self, i: Id, ty: Ty) -> Result<()> {
        let (size, start) = (self.m.size(ty)?.0 as usize, self.found.constants.len());
        if start + size > 1 << 26 { fail!("{} bytes of constants", start + size); }
        let Some(What::Constant(c)) = self.m.values.get(i).map(|v| v.what.clone()) else { fail!("a constant that isn't one") };
        let parts: Vec<(Ty, u64)> = match &self.m.types[ty] {
            Type::Struct { packed, fields } => fields.iter().copied().zip(self.m.offsets(*packed, fields)?).collect(),
            Type::Array(n, of) => { let s = self.m.size(*of)?.0; (0..*n).map(|k| (*of, k * s)).collect() }
            Type::Vector(n, of) => { let s = self.m.size(*of)?.0; (0..*n as u64).map(|k| (*of, k * s)).collect() }
            _ => vec![],
        };
        match c {
            Constant::Null | Constant::Undefined => {}
            Constant::Bits(b) => self.found.constants.extend(&b[0].to_le_bytes()[..size.min(8)]),
            Constant::Data(d) => for ((t, at), v) in parts.into_iter().zip(d) { let n = self.m.size(t)?.0 as usize; self.found.constants.resize(start + at as usize, 0); self.found.constants.extend(&v.to_le_bytes()[..n.min(8)]); },
            Constant::List(l) => for ((t, at), i) in parts.into_iter().zip(l) { self.found.constants.resize(start + at as usize, 0); self.lay(i, t)?; },
            c => fail!("{c:?} among the constants"),
        }
        self.found.constants.resize(start + size, 0);
        Ok(())
    }

    // --- What comes in and goes out ---

    /// The number of a binding, which is made with the first use.
    pub fn binding(&mut self, b: Binding) -> u32 { self.found.bindings.iter().position(|x| *x == b).unwrap_or_else(|| { self.found.bindings.push(b); self.found.bindings.len() - 1 }) as u32 }
    pub fn bind(&mut self, variable: u32, binding: u32) { self.s.decorate(variable, 34, &[self.set]); self.s.decorate(variable, 33, &[binding]); }

    /// A number from the table of addresses and sizes: 64 bits or three of 32 bits.
    fn table(&mut self, at: u32) -> u32 {
        let (whole, long) = (self.s.int(32), self.s.int(64));
        let three = self.s.vector(whole, 3);
        if self.table == 0 {
            let fields: Vec<u32> = (0..32).map(|_| long).chain([three; 5]).collect();
            let t = self.s.own_ty(op::TYPE_STRUCT, &fields);
            self.s.decorate(t, 2, &[]);
            for n in 0..37 { self.s.decorate_member(t, n, 35, &[if n < 32 { n * 8 } else { 256 + (n - 32) * 16 }]); }
            self.table = self.s.global(place::UNIFORM, t);
            let b = self.binding(Binding::Table);
            self.bind(self.table, b);
        }
        let (t, n) = if at < 256 { (long, at / 8) } else { (three, 32 + (at - 256) / 16) };
        let (p, n) = (self.s.pointer(place::UNIFORM, t), self.s.u32(n));
        let p = self.s.make(op::ACCESS_CHAIN, p, &[self.table, n]);
        self.s.make(op::LOAD, t, &[p])
    }

    /// One of the values that Vulkan gives a shader.
    fn builtin(&mut self, number: u32, ty: u32, needs: &[u32]) -> u32 {
        self.s.capabilities.extend(needs);
        let v = match self.builtins.get(&number) { Some(&v) => v, None => {
            let v = self.s.global(place::INPUT, ty);
            self.s.decorate(v, 11, &[number]);
            // Whole numbers can't be mixed between the corners of a triangle.
            if self.found.stage == Stage::Fragment && ![15, 16, 17].contains(&number) { self.s.decorate(v, 14, &[]); }
            self.builtins.insert(number, v);
            v
        } };
        self.s.load(v)
    }

    /// The type that goes from one stage to the next: numbers of 32 bits only. Returns the type of its parts as well.
    fn wide(&mut self, ty: Ty) -> Result<(u32, u32, Numbers)> {
        let (of, n) = match self.m.part(ty) { Type::Float(_) => (self.s.float(32), Numbers::Float), Type::Int(w) if *w <= 32 => (self.s.int(32), Numbers::Uint), t => fail!("{t:?} between the stages") };
        Ok((self.s.vector(of, self.lanes(ty)), of, n))
    }
    fn widen(&mut self, x: u32, ty: Ty) -> Result<u32> {
        let (t, ..) = self.wide(ty)?;
        Ok(match self.m.part(ty) { Type::Float(16) => self.s.make(op::F_CONVERT, t, &[x]), Type::Int(1) => { let (one, zero) = (self.s.u32(1), self.s.u32(0)); let n = self.lanes(ty); let (one, zero) = (self.splat(one, n), self.splat(zero, n)); self.s.make(op::SELECT, t, &[x, one, zero]) } Type::Int(8 | 16) => self.s.make(op::U_CONVERT, t, &[x]), _ => x })
    }
    fn narrow(&mut self, x: u32, ty: Ty) -> Result<u32> {
        let t = self.ty(ty)?;
        Ok(match self.m.part(ty) { Type::Float(16) => self.s.make(op::F_CONVERT, t, &[x]), Type::Int(1) => { let zero = self.s.u32(0); let zero = self.splat(zero, self.lanes(ty)); self.s.make(op::I_NOT_EQUAL, t, &[x, zero]) } Type::Int(8 | 16) => self.s.make(op::U_CONVERT, t, &[x]), _ => x })
    }
    pub fn splat(&mut self, x: u32, lanes: u32) -> u32 { if lanes == 1 { return x; } let t = self.s.type_of(x); let t = self.s.vector(t, lanes); self.s.make(op::COMPOSITE, t, &vec![x; lanes as usize]) }

    fn make_outputs(&mut self, outputs: &[Words]) -> Result<()> {
        let Some(&main) = self.main_types().first() else { return Ok(()) };
        if outputs.is_empty() { return Ok(()); }
        let types = match &self.m.types[main] { Type::Struct { fields, .. } => fields.clone(), _ => vec![main] };
        if types.len() != outputs.len() { fail!("{} results with {} notes", types.len(), outputs.len()); }
        let vertex = self.found.stage == Stage::Vertex;
        for (o, ty) in outputs.iter().zip(types) {
            let kind = o.text(0);
            let list = matches!(self.m.types[ty], Type::Array(..));
            let (t, _, numbers) = if list { (self.ty(ty)?, 0, Numbers::Float) } else { self.wide(ty)? };
            let mut single = false;
            let variable = match (kind, vertex) {
                ("air.position", true) => { let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[0]); if o.has("air.invariant") { self.s.decorate(v, 18, &[]); } v }
                ("air.point_size", true) => { let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[1]); v }
                ("air.clip_distance", true) => { self.s.capabilities.insert(32); let t = if list { t } else { single = true; let one = self.s.u32(1); self.s.ty(op::TYPE_ARRAY, &[t, one]) }; let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[3]); v }
                ("air.render_target_array_index", true) => { self.s.capabilities.insert(69); let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[9]); v }
                ("air.viewport_array_index", true) => { self.s.capabilities.insert(70); let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[10]); v }
                ("air.vertex_output", true) if !list => {
                    let v = self.s.global(place::OUTPUT, t);
                    self.s.decorate(v, 30, &[self.found.varyings.len() as u32]);
                    self.found.varyings.push(o.text(1).to_string());
                    v
                }
                ("air.render_target", false) if !list => {
                    let (Some(n), index) = (o.number(kind, 0), o.number(kind, 1).unwrap_or(0)) else { fail!("a result without an attachment") };
                    let v = self.s.global(place::OUTPUT, t);
                    self.s.decorate(v, 30, &[n]);
                    if index > 0 || outputs.iter().any(|o| o.number(kind, 1).unwrap_or(0) > 0) { self.s.decorate(v, 32, &[index]); }
                    let signed = o.after("air.arg_type_name").first().is_some_and(|t| matches!(t, Word::Text(t) if t.starts_with("int") || t.starts_with("short") || t.starts_with("char")));
                    self.found.locations.push((n, if numbers == Numbers::Uint && signed { Numbers::Int } else { numbers }));
                    v
                }
                ("air.depth", false) => {
                    self.s.modes.push(vec![12]);
                    if o.has("air.greater") { self.s.modes.push(vec![14]); } else if o.has("air.less") { self.s.modes.push(vec![15]); }
                    let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[22]); v
                }
                ("air.sample_mask", false) => { single = true; let one = self.s.u32(1); let t = self.s.ty(op::TYPE_ARRAY, &[t, one]); let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[20]); v }
                ("air.stencil", false) => { self.s.capabilities.insert(5013); self.s.extensions.insert("SPV_EXT_shader_stencil_export"); self.s.modes.push(vec![5027]); let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[5014]); v }
                _ => fail!("a result of kind {kind}"),
            };
            self.outputs.push(Output { variable, list: single });
        }
        // Vulkan wants to be told the size of points, and only uses it for them.
        if vertex && !outputs.iter().any(|o| o.text(0) == "air.point_size") { let (t, one) = (self.s.float(32), self.s.f32(1.0)); let v = self.s.global(place::OUTPUT, t); self.s.decorate(v, 11, &[1]); self.s.store(v, one); }
        Ok(())
    }
    /// The type of the main function's result, unless it has none.
    fn main_types(&self) -> Vec<Ty> { self.result.into_iter().filter(|&t| self.m.types[t] != Type::Void).collect() }

    fn arguments(&mut self, f: &Function, notes: &[Words]) -> Result<()> {
        let mut used = vec![false; self.values.len()];
        for s in f.blocks.iter().flatten() { if let Op::Phi(from) = &s.op { from.iter().for_each(|x| used[x.0] = true); } s.op.uses().into_iter().for_each(|i| used[i] = true); }
        if self.values.iter().enumerate().any(|(i, v)| used[i] && matches!(v.what, What::Constant(_) | What::Global(_))) && !self.starts.is_empty() { self.constants = self.table(CONSTANTS); }
        let mut slots = HashMap::new();
        for a in notes {
            let Some(Word::Number(n)) = a.0.first() else { fail!("an argument without a number") };
            let Some(&i) = f.arguments.get(*n as usize) else { fail!("an argument that isn't there") };
            if used[i] { self.argument(i, a, &mut slots)?; }
        }
        self.find_rooms(f, &slots)?;
        for &i in slots.keys() { let at = self.room_start(i)?; self.ids.insert(i, at); }
        Ok(())
    }

    fn argument(&mut self, i: Id, a: &Words, slots: &mut HashMap<Id, u32>) -> Result<()> {
        let (kind, ty) = (a.text(1).to_string(), self.values[i].ty);
        let slot = a.number("air.location_index", 0);
        let (whole, real) = (self.s.int(32), self.s.float(32));
        let (two, three, four) = (self.s.vector(real, 2), self.s.vector(whole, 3), self.s.vector(real, 4));
        let x = match (&*kind, slot) {
            ("air.buffer" | "air.indirect_buffer", Some(n)) => {
                if n > 30 { fail!("buffer {n}"); }
                if self.m.types[ty] == Type::Pointer(3) { slots.insert(i, n); return Ok(()); }
                self.table(n * 8)
            }
            ("air.texture", Some(slot)) => {
                if a.number("air.location_index", 1) != Some(1) { fail!("a list of textures"); }
                let name = match a.after("air.arg_type_name").first() { Some(Word::Text(t)) => t.clone(), _ => fail!("a texture without a type") };
                self.handles.insert(i, Handle::Texture(slot, texture(&name)?));
                return Ok(());
            }
            ("air.sampler", Some(slot)) => { if a.number("air.location_index", 1) != Some(1) { fail!("a list of samplers"); } self.handles.insert(i, Handle::Sampler(slot)); return Ok(()); }
            ("air.vertex_input", Some(n)) => {
                let (t, _, mut numbers) = self.wide(ty)?;
                if numbers == Numbers::Uint && matches!(a.after("air.arg_type_name").first(), Some(Word::Text(t)) if t.starts_with("int") || t.starts_with("short") || t.starts_with("char")) { numbers = Numbers::Int; }
                let v = self.s.global(place::INPUT, t);
                self.s.decorate(v, 30, &[n]);
                self.found.locations.push((n, numbers));
                self.s.load(v)
            }
            ("air.fragment_input", _) => {
                let (t, _, numbers) = self.wide(ty)?;
                let Some(n) = self.varyings.iter().position(|v| v == a.text(2)) else {
                    // The vertex shader doesn't have it. Metal refuses such pipelines, except for values that aren't used.
                    let t = self.ty(ty)?; let zero = self.s.constant(op::NULL, t, &[]); self.ids.insert(i, zero); return Ok(());
                };
                let v = self.s.global(place::INPUT, t);
                self.s.decorate(v, 30, &[n as u32]);
                if numbers == Numbers::Uint || a.has("air.flat") { self.s.decorate(v, 14, &[]); }
                else {
                    if a.has("air.no_perspective") { self.s.decorate(v, 13, &[]); }
                    if a.has("air.centroid") { self.s.decorate(v, 16, &[]); }
                    if a.has("air.sample") { self.s.capabilities.insert(35); self.s.decorate(v, 17, &[]); }
                }
                self.s.load(v)
            }
            ("air.position", _) => self.builtin(15, four, &[]),
            ("air.point_coord", _) => self.builtin(16, two, &[]),
            ("air.front_facing", _) => { let t = self.s.bool(); let x = self.builtin(17, t, &[]); let (one, zero) = (self.s.u32(1), self.s.u32(0)); self.s.make(op::SELECT, whole, &[x, one, zero]) }
            ("air.primitive_id", _) => self.builtin(7, whole, &[2]),
            ("air.sample_id", _) => self.builtin(18, whole, &[35]),
            ("air.sample_mask_in" | "air.sample_mask", _) => { let one = self.s.u32(1); let t = self.s.ty(op::TYPE_ARRAY, &[whole, one]); let x = self.builtin(20, t, &[]); self.s.make(op::EXTRACT, whole, &[x, 0]) }
            ("air.render_target_array_index", _) => self.builtin(9, whole, &[2]),
            ("air.viewport_array_index", _) => self.builtin(10, whole, &[57]),
            ("air.vertex_id", _) => self.builtin(42, whole, &[]),
            ("air.instance_id", _) => self.builtin(43, whole, &[]),
            ("air.base_vertex", _) => self.builtin(4424, whole, &[4427]),
            ("air.base_instance", _) => self.builtin(4425, whole, &[4427]),
            ("air.thread_position_in_grid", _) => { let (at, by) = (self.builtin(28, three, &[]), self.table(304)); self.s.make(op::I_ADD, three, &[at, by]) }
            ("air.threadgroup_position_in_grid", _) => { let (at, by) = (self.builtin(26, three, &[]), self.table(320)); self.s.make(op::I_ADD, three, &[at, by]) }
            ("air.thread_position_in_threadgroup", _) => self.builtin(27, three, &[]),
            ("air.thread_index_in_threadgroup", _) => self.builtin(29, whole, &[]),
            ("air.threads_per_grid", _) => self.table(256),
            ("air.dispatch_threads_per_threadgroup", _) => self.table(272),
            ("air.threadgroups_per_grid", _) => self.table(288),
            ("air.threads_per_threadgroup", _) => self.builtins[&25],
            ("air.threads_per_simdgroup" | "air.thread_execution_width", _) => self.builtin(36, whole, &[61]),
            ("air.simdgroups_per_threadgroup", _) => self.builtin(38, whole, &[61]),
            ("air.simdgroup_index_in_threadgroup", _) => self.builtin(40, whole, &[61]),
            ("air.thread_index_in_simdgroup", _) => self.builtin(41, whole, &[61]),
            _ => fail!("an argument of kind {kind}"),
        };
        // Metal lets the shader have fewer or smaller numbers.
        let x = match self.s.type_of(x) {
            t if t == three => { let n = self.lanes(ty); if n == 1 { self.s.make(op::EXTRACT, whole, &[x, 0]) } else if n == 3 { x } else { let t = self.s.vector(whole, n); self.s.make(op::SHUFFLE, t, &[&[x, x], &[0, 1, 2][..n as usize]].concat()) } }
            _ => x,
        };
        let x = if matches!(self.m.types[ty], Type::Pointer(_)) { x } else { self.narrow(x, ty)? };
        self.ids.insert(i, x);
        Ok(())
    }

    // --- The order of the steps ---

    /// Variables for the values that are used in other blocks than their own.
    fn give_homes(&mut self, blocks: &[Vec<Step>]) -> Result<()> {
        let mut from = HashMap::new();
        for (b, steps) in blocks.iter().enumerate() { for s in steps { if let Some(r) = s.result { from.insert(r, b); } } }
        for (b, steps) in blocks.iter().enumerate() {
            for s in steps {
                let uses: Vec<(Id, usize)> = match &s.op { Op::Phi(f) => f.iter().map(|&(i, _)| (i, usize::MAX)).collect(), o => o.uses().into_iter().map(|i| (i, b)).collect() };
                for (i, at) in uses { if from.get(&i).is_some_and(|&f| f != at) && !self.homes.contains_key(&i) { let t = self.ty(self.values[i].ty)?; let v = self.s.local(t); self.homes.insert(i, v); } }
            }
        }
        Ok(())
    }

    fn label(&mut self, l: u32) { self.s.step(op::LABEL, &[l]); }
    fn branch(&mut self, l: u32) { self.s.step(op::BRANCH, &[l]); }

    /// Sets the values that a block starts with when it is reached from another one.
    fn enter(&mut self, from: usize, to: usize, blocks: &[Vec<Step>]) -> Result<()> {
        let mut all = Vec::new();
        for s in &blocks[to] {
            let (Op::Phi(f), Some(r)) = (&s.op, s.result) else { break };
            let Some(&(i, _)) = f.iter().find(|x| x.1 == from) else { fail!("a way that a value doesn't know") };
            if self.values[i].what == What::Constant(Constant::Undefined) { continue; }
            // Not what another block has read from there: that may be on a way beside this one.
            let x = match self.homes.get(&i) { Some(&home) => self.s.load(home), None => self.v(i)? };
            all.push((self.phis[&r], x));
        }
        for (v, x) in all { self.s.store(v, x); }
        Ok(())
    }
    /// The label that leads to a block from here. If more has to be left than SPIR-V allows at once, the flags say where it goes on.
    fn way(&mut self, to: usize) -> Result<u32> {
        let mut store = None;
        let mut found = None;
        for a in self.around.iter().rev() {
            match a {
                Around::End { goal, label } => if *goal == to { found = Some(*label); break; },
                Around::Loop { start, again, joined, out, label, flag } => {
                    if *start == Some(to) { found = Some(*again); break; }
                    let n = if *joined == Some(to) { 0 } else if let Some(n) = out.iter().position(|o| *o == to) { n as u32 + 1 } else { fail!("a jump that no loop knows") };
                    if *flag != 0 { store = Some((*flag, n)); }
                    found = Some(*label);
                    break;
                }
            }
        }
        if let Some((flag, n)) = store { let n = self.s.u32(n); self.s.store(flag, n); }
        found.ok_or_else(|| "a jump to nowhere".into())
    }
    fn jump(&mut self, from: usize, to: usize, blocks: &[Vec<Step>]) -> Result<u32> { self.enter(from, to, blocks)?; self.way(to) }

    /// `merge`: the end of the construct at the end of these nodes, if something else waits there.
    fn nodes(&mut self, nodes: &[Node], blocks: &[Vec<Step>], merge: Option<u32>) -> Result<()> {
        for n in nodes {
            match n {
                Node::Steps(b) => {
                    for i in std::mem::take(&mut self.loaded) { self.ids.remove(&i); }
                    // All of them before the first use, as they can use each other's old values.
                    for s in &blocks[*b] { if let (Op::Phi(_), Some(r)) = (&s.op, s.result) { let x = self.s.load(self.phis[&r]); self.define(r, x); } }
                    for s in &blocks[*b] { if !s.op.ends() && !matches!(s.op, Op::Phi(_)) { self.step(s)?; } }
                }
                Node::Enter(from, to) => self.enter(*from, *to, blocks)?,
                Node::Jump(from, to) => { let l = self.jump(*from, *to, blocks)?; self.branch(l); }
                Node::End(b) => match &blocks[*b].last().unwrap().op { Op::Return(v) => { self.finish(*v)?; self.s.step(op::RETURN, &[]); } _ => self.s.step(op::UNREACHABLE, &[]) },
                Node::If(b, yes, no) => {
                    let Op::Branch(on, ..) = blocks[*b].last().unwrap().op else { fail!("an if without a choice") };
                    let on = self.v(on)?;
                    if merge.is_none() && tree::guard(yes, no) {
                        // Not a construct of its own: one side leaves, the other one goes on.
                        let (leaves, goes) = if let [Node::Jump(from, to)] = yes[..] { ((from, to), no) } else if let [Node::Jump(from, to)] = no[..] { ((from, to), yes) } else { unreachable!() };
                        let (l, next) = (self.jump(leaves.0, leaves.1, blocks)?, self.s.id());
                        let first = matches!(yes[..], [Node::Jump(..)]);
                        self.s.step(op::BRANCH_CONDITIONAL, &if first { [on, l, next] } else { [on, next, l] });
                        self.label(next);
                        self.nodes(goes, blocks, None)?;
                        continue;
                    }
                    let (end, a, b) = (merge.unwrap_or_else(|| self.s.id()), self.s.id(), self.s.id());
                    self.s.step(op::SELECTION_MERGE, &[end, 0]);
                    self.s.step(op::BRANCH_CONDITIONAL, &[on, a, b]);
                    self.label(a); self.nodes(yes, blocks, None)?;
                    self.label(b); self.nodes(no, blocks, None)?;
                    if merge.is_none() { self.label(end); self.s.step(op::UNREACHABLE, &[]); }
                }
                Node::Switch(b, ways) => {
                    let Op::Switch { on, other, cases } = &blocks[*b].last().unwrap().op else { fail!("a switch without a choice") };
                    let Type::Int(bits @ (8 | 16 | 32 | 64)) = self.m.types[self.values[*on].ty] else { fail!("a switch on {:?}", self.m.types[self.values[*on].ty]) };
                    let on = self.v(*on)?;
                    let labels: HashMap<usize, u32> = ways.iter().map(|w| (w.0, self.s.id())).collect();
                    let mut words = vec![on, labels[other]];
                    for (v, to) in cases { if bits == 64 { words.extend([*v as u32, (*v >> 32) as u32]); } else { words.push(*v as u32 & (u32::MAX >> (32 - bits))); } words.push(labels[to]); }
                    let end = merge.unwrap_or_else(|| self.s.id());
                    self.s.step(op::SELECTION_MERGE, &[end, 0]);
                    self.s.step(op::SWITCH, &words);
                    for (to, nodes) in ways { self.label(labels[to]); self.nodes(nodes, blocks, None)?; }
                    if merge.is_none() { self.label(end); self.s.step(op::UNREACHABLE, &[]); }
                }
                Node::Until(goal, kind, body) => {
                    let label = self.s.id();
                    match kind {
                        Kind::Joined | Kind::Switch => {
                            self.around.push(Around::End { goal: *goal, label });
                            if *kind == Kind::Switch {
                                let (zero, start) = (self.s.u32(0), self.s.id());
                                self.s.step(op::SELECTION_MERGE, &[label, 0]);
                                self.s.step(op::SWITCH, &[zero, start]);
                                self.label(start);
                                self.nodes(body, blocks, None)?;
                            } else if let Some((Node::Loop(start, out, inner), before)) = body.split_last() {
                                self.nodes(before, blocks, None)?;
                                self.round(Some(*start), Some(*goal), out, inner, label, blocks)?;
                            } else { self.nodes(body, blocks, Some(label))?; }
                            self.around.pop();
                            if !matches!((kind, body.last()), (Kind::Joined, Some(Node::Loop(..)))) { self.label(label); }
                        }
                        Kind::Once(out) => self.round(None, Some(*goal), out, body, label, blocks)?,
                    }
                }
                Node::Loop(start, out, body) => { let label = self.s.id(); self.round(Some(*start), None, out, body, label, blocks)?; }
            }
        }
        Ok(())
    }

    /// A loop, and what comes at its end: on with the block `joined`, or further out.
    fn round(&mut self, start: Option<usize>, joined: Option<usize>, out: &[usize], body: &[Node], label: u32, blocks: &[Vec<Step>]) -> Result<()> {
        let (head, first, again) = (self.s.id(), self.s.id(), self.s.id());
        let flag = if out.len() + joined.is_some() as usize > 1 { let t = self.s.int(32); self.s.local(t) } else { 0 };
        self.branch(head);
        self.label(head);
        self.s.step(op::LOOP_MERGE, &[label, again, 0]);
        self.branch(first);
        self.label(first);
        self.around.push(Around::Loop { start, again, joined, out: out.to_vec(), label, flag });
        self.nodes(body, blocks, None)?;
        self.around.pop();
        self.label(again);
        self.branch(head);
        self.label(label);
        // The values for the blocks out there are already set.
        let on = if flag != 0 { self.s.load(flag) } else { 0 };
        for (n, &to) in out.iter().enumerate() {
            let l = self.way(to)?;
            if joined.is_none() && n + 1 == out.len() { self.branch(l); return Ok(()); }
            let (t, k, next) = (self.s.bool(), self.s.u32(n as u32 + 1), self.s.id());
            let is = self.s.make(op::I_EQUAL, t, &[on, k]);
            self.s.step(op::BRANCH_CONDITIONAL, &[is, l, next]);
            self.label(next);
        }
        if joined.is_none() { self.s.step(op::UNREACHABLE, &[]); }
        Ok(())
    }

    /// Hands the result on.
    fn finish(&mut self, v: Option<Id>) -> Result<()> {
        let Some(v) = v.filter(|_| !self.outputs.is_empty()) else { return Ok(()) };
        let (x, ty) = (self.v(v)?, self.values[v].ty);
        let types = match &self.m.types[ty] { Type::Struct { fields, .. } => Some(fields.clone()), _ => None };
        for n in 0..self.outputs.len() {
            let (ty, x) = match &types { Some(f) => { let t = self.ty(f[n])?; (f[n], self.s.make(op::EXTRACT, t, &[x, n as u32])) } None => (ty, x) };
            let Output { variable, list } = self.outputs[n];
            let x = if matches!(self.m.types[ty], Type::Array(..)) { x } else { self.widen(x, ty)? };
            let x = if list { let t = self.s.type_of(variable); self.s.make(op::COMPOSITE, t, &[x]) } else { x };
            self.s.store(variable, x);
        }
        Ok(())
    }

    // --- Single steps ---

    fn step(&mut self, s: &Step) -> Result<()> {
        let ty = s.result.map(|r| self.values[r].ty);
        let x = match (&s.op, ty) {
            (Op::Store { to, value, align }, _) => { let (w, x) = (self.place(*to)?, self.v(*value)?); return self.write(w, 0, x, self.values[*value].ty, *align); }
            (Op::Call(to, args), _) => { let Some(x) = self.call(*to, args, ty, s.exact)? else { return Ok(()) }; x }
            (Op::Room { .. }, _) => { let Some(r) = s.result else { return Ok(()) }; self.room_start(r)? }
            (_, Some(ty)) => { let x = self.calculate(&s.op, ty)?; if s.exact && matches!(s.op, Op::Binary(..)) { self.s.decorate(x, 42, &[]); } x }
            (o, None) => fail!("{o:?} without a result"),
        };
        if let Some(r) = s.result { self.define(r, x); }
        Ok(())
    }

    fn calculate(&mut self, o: &Op, ty: Ty) -> Result<u32> {
        let t = self.ty(ty)?;
        let lanes = self.lanes(ty);
        Ok(match o {
            Op::Binary(b, x, y) => {
                let (x, y) = (self.v(*x)?, self.v(*y)?);
                use Binary::*;
                // Vulkan leaves OpSRem open for numbers below zero.
                if *b == SRem && !matches!(self.m.part(ty), Type::Float(_)) { let n = self.s.make(op::S_DIV, t, &[x, y]); let n = self.s.make(op::I_MUL, t, &[n, y]); return Ok(self.s.make(op::I_SUB, t, &[x, n])); }
                let code = match self.m.part(ty) {
                    Type::Float(_) => match b { Add => op::F_ADD, Sub => op::F_SUB, Mul => op::F_MUL, UDiv | SDiv => op::F_DIV, URem | SRem => op::F_REM, _ => fail!("{b:?} of real numbers") },
                    Type::Int(1) => match b { Add | Sub | Xor => op::LOGICAL_NOT_EQUAL, Mul | And => op::LOGICAL_AND, Or => op::LOGICAL_OR, _ => fail!("{b:?} of yes and no") },
                    _ => match b { Add => op::I_ADD, Sub => op::I_SUB, Mul => op::I_MUL, UDiv => op::U_DIV, SDiv => op::S_DIV, URem => op::U_MOD, SRem => unreachable!(), Shl => op::SHIFT_LEFT, LShr => op::SHIFT_RIGHT, AShr => op::S_SHIFT_RIGHT, And => op::BIT_AND, Or => op::BIT_OR, Xor => op::BIT_XOR },
                };
                self.s.make(code, t, &[x, y])
            }
            Op::Negate(x) => { let x = self.v(*x)?; self.s.make(op::F_NEGATE, t, &[x]) }
            Op::Copy(x) => self.v(*x)?,
            Op::Cast(c, x) => self.convert(*c, *x, ty)?,
            Op::Compare(how, x, y) => { let of = self.values[*x].ty; let (x, y) = (self.v(*x)?, self.v(*y)?); self.compare(*how, x, y, of, t)? }
            Op::Select(on, x, y) => { let (on, x, y) = (self.v(*on)?, self.v(*x)?, self.v(*y)?); self.s.make(op::SELECT, t, &[on, x, y]) }
            Op::Place { of, base, steps } => { let b = self.v(*base)?; self.moved(b, self.near(*base), *of, steps)? }
            Op::Load { from, align } => { let w = self.place(*from)?; self.found.listed |= matches!((w, &self.m.types[ty]), (crate::memory::Where::Far(_), Type::Pointer(1 | 2))); self.read(w, 0, ty, *align)? }
            Op::Element(v, i) => {
                let (n, x) = (self.lanes(self.values[*v].ty), self.v(*v)?);
                match self.number(*i) { _ if n == 1 => x, Some(k) if k >= 0 && k < n as i64 => self.s.make(op::EXTRACT, t, &[x, k as u32]), Some(_) => self.s.constant(op::UNDEF, t, &[]), None => { let i = self.v(*i)?; self.s.make(op::VECTOR_EXTRACT, t, &[x, i]) } }
            }
            Op::SetElement(v, x, i) => {
                let x = self.v(*x)?;
                if lanes == 1 { return Ok(x); }
                let v = self.v(*v)?;
                match self.number(*i) { Some(k) if k >= 0 && k < lanes as i64 => self.s.make(op::INSERT, t, &[x, v, k as u32]), Some(_) => self.s.constant(op::UNDEF, t, &[]), None => { let i = self.v(*i)?; self.s.make(op::VECTOR_INSERT, t, &[v, x, i]) } }
            }
            Op::Shuffle(x, y, mask) => {
                let mask: Vec<Option<u32>> = match self.values[*mask].what.clone() {
                    What::Constant(Constant::Null) => vec![Some(0); lanes as usize], What::Constant(Constant::Undefined) => vec![None; lanes as usize],
                    What::Constant(Constant::Data(d)) => d.iter().map(|&k| Some(k as u32)).collect(),
                    What::Constant(Constant::List(l)) => l.iter().map(|&i| self.number(i).map(|k| k as u32)).collect(),
                    _ => fail!("a shuffle that isn't fixed"),
                };
                let n = self.lanes(self.values[*x].ty);
                if mask.iter().flatten().any(|&k| k >= 2 * n) { fail!("a shuffle of parts that aren't there"); }
                let (x, y, of) = (self.v(*x)?, self.v(*y)?, self.scalar(ty)?);
                if n > 1 && lanes > 1 { return Ok(self.s.make(op::SHUFFLE, t, &[x, y].into_iter().chain(mask.iter().map(|k| k.unwrap_or(u32::MAX))).collect::<Vec<_>>())); }
                let all: Vec<u32> = mask.iter().map(|k| match k { None => self.s.constant(op::UNDEF, of, &[]), Some(k) => { let from = if *k < n { x } else { y }; if n == 1 { from } else { self.s.make(op::EXTRACT, of, &[from, k % n]) } } }).collect();
                if lanes == 1 { all[0] } else { self.s.make(op::COMPOSITE, t, &all) }
            }
            Op::Field(v, way) => { let v = self.v(*v)?; self.s.make(op::EXTRACT, t, &[&[v], &way[..]].concat()) }
            Op::SetField(v, x, way) => { let (v, x) = (self.v(*v)?, self.v(*x)?); self.s.make(op::INSERT, t, &[&[x, v], &way[..]].concat()) }
            o => fail!("{o:?} at this place"),
        })
    }

    /// LLVM's numbers for comparisons: up to 15 for real numbers (1 equal, 2 greater, 4 less, 8 also if one isn't a number), from 32 for whole ones.
    fn compare(&mut self, how: u32, x: u32, y: u32, of: Ty, t: u32) -> Result<u32> {
        if how >= 32 {
            let bit = *self.m.part(of) == Type::Int(1);
            let code = match (how, bit) {
                (32, true) => op::LOGICAL_EQUAL, (33, true) => op::LOGICAL_NOT_EQUAL, (_, true) => fail!("an order of yes and no"),
                (32..=41, _) => [op::I_EQUAL, op::I_NOT_EQUAL, op::U_GREATER, op::U_GREATER_EQUAL, op::U_LESS, op::U_LESS_EQUAL, op::S_GREATER, op::S_GREATER_EQUAL, op::S_LESS, op::S_LESS_EQUAL][how as usize - 32],
                _ => fail!("comparison {how}"),
            };
            return Ok(self.s.make(code, t, &[x, y]));
        }
        let code = match how {
            1 => op::F_ORD_EQUAL, 2 => op::F_ORD_GREATER, 3 => op::F_ORD_GREATER_EQUAL, 4 => op::F_ORD_LESS, 5 => op::F_ORD_LESS_EQUAL, 6 => op::F_ORD_NOT_EQUAL,
            9 => op::F_UNORD_EQUAL, 10 => op::F_UNORD_GREATER, 11 => op::F_UNORD_GREATER_EQUAL, 12 => op::F_UNORD_LESS, 13 => op::F_UNORD_LESS_EQUAL, 14 => op::F_UNORD_NOT_EQUAL,
            7 | 8 => {
                let (a, b) = (self.s.make(op::IS_NAN, t, &[x]), self.s.make(op::IS_NAN, t, &[y]));
                let either = self.s.make(op::LOGICAL_OR, t, &[a, b]);
                return Ok(if how == 8 { either } else { self.s.make(op::LOGICAL_NOT, t, &[either]) });
            }
            _ => { let b = self.s.bool(); let c = self.s.constant(if how == 15 { op::TRUE } else { op::FALSE }, b, &[]); return Ok(self.splat(c, self.lanes(of))); }
        };
        Ok(self.s.make(code, t, &[x, y]))
    }

    fn convert(&mut self, c: Cast, i: Id, ty: Ty) -> Result<u32> {
        let (from, lanes, t) = (self.values[i].ty, self.lanes(ty), self.ty(ty)?);
        let (a, b) = (self.m.part(from).clone(), self.m.part(ty).clone());
        if let (Cast::Bits | Cast::Space, Type::Pointer(_), Type::Pointer(_)) = (c, &a, &b) { if let Some(&h) = self.handles.get(&i) { fail!("{h:?} as another type"); } return self.v(i); }
        let x = self.v(i)?;
        Ok(match (c, a, b) {
            (Cast::Trunc | Cast::ZExt | Cast::SExt, Type::Int(1), Type::Int(w)) => { let (one, zero) = (self.whole(if c == Cast::SExt { u64::MAX } else { 1 }, w), self.whole(0, w)); let (one, zero) = (self.splat(one, lanes), self.splat(zero, lanes)); self.s.make(op::SELECT, t, &[x, one, zero]) }
            (Cast::Trunc, Type::Int(w), Type::Int(1)) => { let (one, zero, ft) = (self.whole(1, w), self.whole(0, w), self.ty(from)?); let (one, zero) = (self.splat(one, lanes), self.splat(zero, lanes)); let x = self.s.make(op::BIT_AND, ft, &[x, one]); self.s.make(op::I_NOT_EQUAL, t, &[x, zero]) }
            (Cast::Trunc | Cast::ZExt | Cast::SExt, Type::Int(a), Type::Int(b)) => self.resize(x, a, b, c == Cast::SExt, lanes)?,
            (Cast::FToU, ..) => self.from_real(x, ty, false)?, (Cast::FToS, ..) => self.from_real(x, ty, true)?,
            (Cast::UToF, a, _) => self.to_real(x, a, ty, false)?, (Cast::SToF, a, _) => self.to_real(x, a, ty, true)?,
            (Cast::FTrunc | Cast::FExt, ..) => self.s.make(op::F_CONVERT, t, &[x]),
            (Cast::PointerToInt, Type::Pointer(s), Type::Int(w)) => self.resize(x, if s == 0 || s == 3 { 32 } else { 64 }, w, false, 1)?,
            (Cast::IntToPointer, Type::Int(w), Type::Pointer(1 | 2)) => self.resize(x, w, 64, false, 1)?,
            (Cast::Bits, a, b) if a != Type::Int(1) && b != Type::Int(1) => self.cast(x, t),
            (c, a, b) => fail!("{c:?} from {a:?} to {b:?}"),
        })
    }
    /// A real number as a whole one. Values that don't fit become the nearest one that does, as on Apple's GPUs.
    pub fn from_real(&mut self, x: u32, ty: Ty, signed: bool) -> Result<u32> {
        let (t, lanes) = (self.ty(ty)?, self.lanes(ty));
        let Type::Int(w) = *self.m.part(ty) else { fail!("a real number as {:?}", self.m.types[ty]) };
        let from = self.s.type_of(x);
        if w == 1 { let zero = self.s.constant(op::NULL, from, &[]); return Ok(self.s.make(op::F_UNORD_NOT_EQUAL, t, &[x, zero])); }
        let code = if signed { op::F_TO_S } else { op::F_TO_U };
        if w >= 32 { return Ok(self.s.make(code, t, &[x])); }
        let real = self.s.float(32);
        let (real, whole) = (self.s.vector(real, lanes), self.s.int(32));
        let whole = self.s.vector(whole, lanes);
        let x = if from == real { x } else { self.s.make(op::F_CONVERT, real, &[x]) };
        let (low, high) = if signed { (-((1u32 << (w - 1)) as f32), ((1u32 << (w - 1)) - 1) as f32) } else { (0.0, ((1u32 << w) - 1) as f32) };
        let (low, high) = (self.s.f32(low), self.s.f32(high));
        let (low, high) = (self.splat(low, lanes), self.splat(high, lanes));
        let x = self.s.ext(43, real, &[x, low, high]);
        let x = self.s.make(code, whole, &[x]);
        Ok(self.s.make(op::U_CONVERT, t, &[x]))
    }
    pub fn to_real(&mut self, x: u32, from: Type, ty: Ty, signed: bool) -> Result<u32> {
        let t = self.ty(ty)?;
        if from == Type::Int(1) { let of = self.scalar(ty)?; let (one, zero) = (self.real(if signed { -1.0 } else { 1.0 }, of), self.s.constant(op::NULL, t, &[])); let one = self.splat(one, self.lanes(ty)); return Ok(self.s.make(op::SELECT, t, &[x, one, zero])); }
        Ok(self.s.make(if signed { op::S_TO_F } else { op::U_TO_F }, t, &[x]))
    }
    /// A fixed real number of 16 or 32 bits.
    pub fn real(&mut self, v: f32, of: u32) -> u32 {
        let short = self.s.known_float(16);
        if Some(of) != short { return self.s.f32(v); }
        // Only for numbers that a half has; smaller ones become zero.
        let b = v.to_bits();
        let e = (b >> 23 & 0xff) as i32 - 112;
        let h = b >> 16 & 0x8000 | if e <= 0 { 0 } else if e > 30 { 0x7c00 } else { (e as u32) << 10 | b >> 13 & 0x3ff };
        self.s.constant(op::CONSTANT, of, &[h])
    }
}

/// Metal's name for a texture's type, such as `texture2d_array<float, sample>`.
fn texture(name: &str) -> Result<Texture> {
    let Some((kind, rest)) = name.trim_end_matches('>').split_once('<') else { fail!("a texture of type {name}") };
    let (numbers, access) = rest.split_once(", ").unwrap_or((rest, "sample"));
    let Some((_, kind)) = kind.split_once("texture").or_else(|| kind.split_once("depth")) else { fail!("a texture of type {name}") };
    let numbers = match numbers { "float" | "half" => Numbers::Float, "int" | "short" => Numbers::Int, "uint" | "ushort" => Numbers::Uint, _ => fail!("a texture of type {name}") };
    dim(kind, numbers, matches!(access, "write" | "read_write"))
}
/// The shape by its name: `2d_ms_array`.
pub fn dim(kind: &str, numbers: Numbers, storage: bool) -> Result<Texture> {
    let dim = match kind.trim_start_matches('_').split('_').next() { Some("1d") => Dim::Line, Some("2d") => Dim::Flat, Some("3d") => Dim::Solid, Some("cube") => Dim::Cube, Some("buffer") => Dim::Buffer, _ => fail!("a texture of kind {kind}") };
    Ok(Texture { dim, layers: kind.ends_with("_array"), samples: kind.contains("_ms"), numbers, storage })
}
