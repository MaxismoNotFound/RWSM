//! Puts a SPIR-V module together. The numbers of instructions, capabilities and so on are those of the public SPIR-V specification.
use std::collections::{BTreeSet, HashMap};

pub mod op {
    pub const UNDEF: u32 = 1; pub const EXTENSION: u32 = 10; pub const EXT_IMPORT: u32 = 11; pub const EXT: u32 = 12; pub const MEMORY_MODEL: u32 = 14; pub const ENTRY_POINT: u32 = 15; pub const EXECUTION_MODE: u32 = 16; pub const CAPABILITY: u32 = 17;
    pub const TYPE_VOID: u32 = 19; pub const TYPE_BOOL: u32 = 20; pub const TYPE_INT: u32 = 21; pub const TYPE_FLOAT: u32 = 22; pub const TYPE_VECTOR: u32 = 23; pub const TYPE_IMAGE: u32 = 25; pub const TYPE_SAMPLER: u32 = 26; pub const TYPE_SAMPLED_IMAGE: u32 = 27;
    pub const TYPE_ARRAY: u32 = 28; pub const TYPE_RUNTIME_ARRAY: u32 = 29; pub const TYPE_STRUCT: u32 = 30; pub const TYPE_POINTER: u32 = 32; pub const TYPE_FUNCTION: u32 = 33;
    pub const TRUE: u32 = 41; pub const FALSE: u32 = 42; pub const CONSTANT: u32 = 43; pub const COMPOSITE_CONSTANT: u32 = 44; pub const NULL: u32 = 46; pub const SPEC_CONSTANT: u32 = 50; pub const SPEC_COMPOSITE: u32 = 51;
    pub const FUNCTION: u32 = 54; pub const FUNCTION_END: u32 = 56; pub const VARIABLE: u32 = 59; pub const LOAD: u32 = 61; pub const STORE: u32 = 62; pub const ACCESS_CHAIN: u32 = 65; pub const DECORATE: u32 = 71; pub const MEMBER_DECORATE: u32 = 72;
    pub const VECTOR_EXTRACT: u32 = 77; pub const VECTOR_INSERT: u32 = 78; pub const SHUFFLE: u32 = 79; pub const COMPOSITE: u32 = 80; pub const EXTRACT: u32 = 81; pub const INSERT: u32 = 82;
    pub const SAMPLED_IMAGE: u32 = 86; pub const SAMPLE: u32 = 87; pub const SAMPLE_LOD: u32 = 88; pub const SAMPLE_DREF: u32 = 89; pub const SAMPLE_DREF_LOD: u32 = 90; pub const FETCH: u32 = 95; pub const GATHER: u32 = 96; pub const DREF_GATHER: u32 = 97; pub const IMAGE_READ: u32 = 98; pub const IMAGE_WRITE: u32 = 99;
    pub const QUERY_SIZE_LOD: u32 = 103; pub const QUERY_SIZE: u32 = 104; pub const QUERY_LOD: u32 = 105; pub const QUERY_LEVELS: u32 = 106; pub const QUERY_SAMPLES: u32 = 107;
    pub const F_TO_U: u32 = 109; pub const F_TO_S: u32 = 110; pub const S_TO_F: u32 = 111; pub const U_TO_F: u32 = 112; pub const U_CONVERT: u32 = 113; pub const S_CONVERT: u32 = 114; pub const F_CONVERT: u32 = 115; pub const U_TO_POINTER: u32 = 120; pub const BITCAST: u32 = 124;
    pub const F_NEGATE: u32 = 127; pub const I_ADD: u32 = 128; pub const F_ADD: u32 = 129; pub const I_SUB: u32 = 130; pub const F_SUB: u32 = 131; pub const I_MUL: u32 = 132; pub const F_MUL: u32 = 133; pub const U_DIV: u32 = 134; pub const S_DIV: u32 = 135; pub const F_DIV: u32 = 136; pub const U_MOD: u32 = 137; pub const F_REM: u32 = 140;
    pub const DOT: u32 = 148; pub const ANY: u32 = 154; pub const ALL: u32 = 155; pub const IS_NAN: u32 = 156;
    pub const LOGICAL_EQUAL: u32 = 164; pub const LOGICAL_NOT_EQUAL: u32 = 165; pub const LOGICAL_OR: u32 = 166; pub const LOGICAL_AND: u32 = 167; pub const LOGICAL_NOT: u32 = 168; pub const SELECT: u32 = 169; pub const I_EQUAL: u32 = 170; pub const I_NOT_EQUAL: u32 = 171; pub const U_GREATER: u32 = 172; pub const S_GREATER: u32 = 173; pub const U_GREATER_EQUAL: u32 = 174; pub const S_GREATER_EQUAL: u32 = 175; pub const U_LESS: u32 = 176; pub const S_LESS: u32 = 177; pub const U_LESS_EQUAL: u32 = 178; pub const S_LESS_EQUAL: u32 = 179;
    pub const F_ORD_EQUAL: u32 = 180; pub const F_UNORD_EQUAL: u32 = 181; pub const F_ORD_NOT_EQUAL: u32 = 182; pub const F_UNORD_NOT_EQUAL: u32 = 183; pub const F_ORD_LESS: u32 = 184; pub const F_UNORD_LESS: u32 = 185; pub const F_ORD_GREATER: u32 = 186; pub const F_UNORD_GREATER: u32 = 187; pub const F_ORD_LESS_EQUAL: u32 = 188; pub const F_UNORD_LESS_EQUAL: u32 = 189; pub const F_ORD_GREATER_EQUAL: u32 = 190; pub const F_UNORD_GREATER_EQUAL: u32 = 191;
    pub const SHIFT_RIGHT: u32 = 194; pub const S_SHIFT_RIGHT: u32 = 195; pub const SHIFT_LEFT: u32 = 196; pub const BIT_OR: u32 = 197; pub const BIT_XOR: u32 = 198; pub const BIT_AND: u32 = 199; pub const BIT_INSERT: u32 = 201; pub const S_BIT_EXTRACT: u32 = 202; pub const U_BIT_EXTRACT: u32 = 203; pub const BIT_REVERSE: u32 = 204; pub const BIT_COUNT: u32 = 205;
    pub const DPDX: u32 = 207; pub const DPDY: u32 = 208; pub const FWIDTH: u32 = 209; pub const CONTROL_BARRIER: u32 = 224; pub const MEMORY_BARRIER: u32 = 225;
    pub const ATOMIC_LOAD: u32 = 227; pub const ATOMIC_STORE: u32 = 228; pub const ATOMIC_EXCHANGE: u32 = 229; pub const ATOMIC_COMPARE_EXCHANGE: u32 = 230; pub const ATOMIC_ADD: u32 = 234; pub const ATOMIC_SUB: u32 = 235; pub const ATOMIC_S_MIN: u32 = 236; pub const ATOMIC_U_MIN: u32 = 237; pub const ATOMIC_S_MAX: u32 = 238; pub const ATOMIC_U_MAX: u32 = 239; pub const ATOMIC_AND: u32 = 240; pub const ATOMIC_OR: u32 = 241; pub const ATOMIC_XOR: u32 = 242;
    pub const LOOP_MERGE: u32 = 246; pub const SELECTION_MERGE: u32 = 247; pub const LABEL: u32 = 248; pub const BRANCH: u32 = 249; pub const BRANCH_CONDITIONAL: u32 = 250; pub const SWITCH: u32 = 251; pub const RETURN: u32 = 253; pub const UNREACHABLE: u32 = 255;
    pub const DEMOTE: u32 = 5380;
}

/// Where a variable is.
pub mod place { pub const INPUT: u32 = 1; pub const UNIFORM: u32 = 2; pub const OUTPUT: u32 = 3; pub const WORKGROUP: u32 = 4; pub const FUNCTION: u32 = 7; pub const CONSTANT: u32 = 0; pub const ADDRESS: u32 = 5349; }

#[derive(Default)]
pub struct Module { last: u32, pub capabilities: BTreeSet<u32>, pub extensions: BTreeSet<&'static str>, pub modes: Vec<Vec<u32>>, decorations: Vec<u32>, globals: Vec<u32>, known: HashMap<Vec<u32>, u32>, interface: Vec<u32>, pub locals: Vec<u32>, pub code: Vec<u32>, types: HashMap<u32, u32>, numbers: HashMap<u32, u32> }

fn put(to: &mut Vec<u32>, op: u32, words: &[u32]) { to.push((words.len() as u32 + 1) << 16 | op); to.extend(words); }
fn text(s: &str) -> Vec<u32> { let mut b = s.as_bytes().to_vec(); b.resize(b.len() / 4 * 4 + 4, 0); b.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect() }

impl Module {
    pub fn id(&mut self) -> u32 { self.last += 1; self.last }
    /// A type, made once.
    pub fn ty(&mut self, op: u32, words: &[u32]) -> u32 {
        let key = [&[op], words].concat();
        if let Some(&id) = self.known.get(&key) { return id; }
        let id = self.id();
        put(&mut self.globals, op, &[&[id], words].concat());
        self.known.insert(key, id);
        id
    }
    /// A type of its own, to give it decorations.
    pub fn own_ty(&mut self, op: u32, words: &[u32]) -> u32 { let id = self.id(); put(&mut self.globals, op, &[&[id], words].concat()); id }
    /// A constant, made once.
    pub fn constant(&mut self, op: u32, ty: u32, words: &[u32]) -> u32 {
        let key = [&[op, ty, u32::MAX], words].concat();
        if let Some(&id) = self.known.get(&key) { return id; }
        let id = self.id();
        put(&mut self.globals, op, &[&[ty, id], words].concat());
        self.known.insert(key, id); self.types.insert(id, ty);
        id
    }
    /// A constant that Vulkan sets when it makes the pipeline.
    pub fn chosen(&mut self, ty: u32, number: u32, value: u32) -> u32 {
        let key = vec![op::SPEC_CONSTANT, number];
        if let Some(&id) = self.known.get(&key) { return id; }
        let id = self.id();
        put(&mut self.globals, op::SPEC_CONSTANT, &[ty, id, value]);
        self.decorate(id, 1, &[number]);
        self.known.insert(key, id); self.types.insert(id, ty);
        id
    }
    pub fn int(&mut self, bits: u32) -> u32 {
        match bits { 8 => { self.capabilities.insert(39); } 16 => { self.capabilities.insert(22); } 64 => { self.capabilities.insert(11); } _ => {} }
        self.ty(op::TYPE_INT, &[bits, 0])
    }
    pub fn float(&mut self, bits: u32) -> u32 { if bits == 16 { self.capabilities.insert(9); } self.ty(op::TYPE_FLOAT, &[bits]) }
    /// The type `float` made, if it did.
    pub fn known_float(&self, bits: u32) -> Option<u32> { self.known.get(&vec![op::TYPE_FLOAT, bits]).copied() }
    pub fn bool(&mut self) -> u32 { self.ty(op::TYPE_BOOL, &[]) }
    pub fn vector(&mut self, of: u32, n: u32) -> u32 { if n == 1 { of } else { self.ty(op::TYPE_VECTOR, &[of, n]) } }
    pub fn pointer(&mut self, place: u32, to: u32) -> u32 { self.ty(op::TYPE_POINTER, &[place, to]) }
    /// The number as an int of 32 bits.
    pub fn u32(&mut self, v: u32) -> u32 { let t = self.int(32); let id = self.constant(op::CONSTANT, t, &[v]); self.numbers.insert(id, v); id }
    /// What `u32` made it from.
    pub fn number(&self, id: u32) -> Option<u32> { self.numbers.get(&id).copied() }
    pub fn u64(&mut self, v: u64) -> u32 { let t = self.int(64); self.constant(op::CONSTANT, t, &[v as u32, (v >> 32) as u32]) }
    pub fn f32(&mut self, v: f32) -> u32 { let t = self.float(32); self.constant(op::CONSTANT, t, &[v.to_bits()]) }

    pub fn decorate(&mut self, id: u32, what: u32, words: &[u32]) { put(&mut self.decorations, op::DECORATE, &[&[id, what], words].concat()); }
    pub fn decorate_member(&mut self, id: u32, member: u32, what: u32, words: &[u32]) { put(&mut self.decorations, op::MEMBER_DECORATE, &[&[id, member, what], words].concat()); }

    /// A variable outside of functions.
    pub fn global(&mut self, place: u32, to: u32) -> u32 {
        let (t, id) = (self.pointer(place, to), self.id());
        put(&mut self.globals, op::VARIABLE, &[t, id, place]);
        self.interface.push(id); self.types.insert(id, to);
        id
    }
    pub fn local(&mut self, to: u32) -> u32 {
        let (t, id) = (self.pointer(place::FUNCTION, to), self.id());
        put(&mut self.locals, op::VARIABLE, &[t, id, place::FUNCTION]);
        self.types.insert(id, to);
        id
    }
    /// The type of a value; of a variable what it holds.
    pub fn type_of(&self, id: u32) -> u32 { self.types.get(&id).copied().unwrap_or(0) }

    /// A step with a result.
    pub fn make(&mut self, op: u32, ty: u32, words: &[u32]) -> u32 { let id = self.id(); put(&mut self.code, op, &[&[ty, id], words].concat()); self.types.insert(id, ty); id }
    pub fn step(&mut self, op: u32, words: &[u32]) { put(&mut self.code, op, words); }
    /// A function of GLSL.std.450.
    pub fn ext(&mut self, what: u32, ty: u32, words: &[u32]) -> u32 { let set = self.glsl(); self.make(op::EXT, ty, &[&[set, what], words].concat()) }
    /// Its number is fixed, as it has to stand before everything else: `finish` puts it there.
    fn glsl(&mut self) -> u32 { if let Some(&id) = self.known.get(&vec![op::EXT_IMPORT]) { return id; } let id = self.id(); self.known.insert(vec![op::EXT_IMPORT], id); id }

    pub fn load(&mut self, variable: u32) -> u32 { let t = self.type_of(variable); self.make(op::LOAD, t, &[variable]) }
    pub fn store(&mut self, variable: u32, value: u32) { self.step(op::STORE, &[variable, value]); }

    /// The whole module, with the code as its only function. `model`: 0 vertex, 4 fragment, 5 compute.
    pub fn finish(mut self, model: u32) -> Vec<u32> {
        let (void, main, start) = (self.ty(op::TYPE_VOID, &[]), self.id(), self.id());
        let kind = self.ty(op::TYPE_FUNCTION, &[void]);
        let mut m = vec![0x0723_0203, 0x0001_0500, 0, self.last + 1, 0];   // SPIR-V 1.5, which Vulkan 1.2 has
        for c in &self.capabilities { put(&mut m, op::CAPABILITY, &[*c]); }
        for e in &self.extensions { put(&mut m, op::EXTENSION, &text(e)); }
        if let Some(&id) = self.known.get(&vec![op::EXT_IMPORT]) { put(&mut m, op::EXT_IMPORT, &[vec![id], text("GLSL.std.450")].concat()); }
        put(&mut m, op::MEMORY_MODEL, &[5348, 1]);   // addresses in buffers, GLSL's rules
        put(&mut m, op::ENTRY_POINT, &[vec![model, main], text("main"), self.interface.clone()].concat());
        for x in &self.modes { put(&mut m, op::EXECUTION_MODE, &[&[main], &x[..]].concat()); }
        m.extend(&self.decorations); m.extend(&self.globals);
        put(&mut m, op::FUNCTION, &[void, main, 0, kind]);
        put(&mut m, op::LABEL, &[start]);
        m.extend(&self.locals); m.extend(&self.code);
        put(&mut m, op::FUNCTION_END, &[]);
        m
    }
}
