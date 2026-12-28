//! Turns ARM code into x86 code. A piece of code is what can be reached from one address by direct branches within
//! its page, up to a limit, so loops stay whole and their registers stay in the processor's.
use crate::isa::*;
use crate::machine::*;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{condcodes::*, types::*, AbiParam, AtomicRmwOp, Block, BlockArg, InstBuilder, MemFlagsData, SigRef, Signature, UserFuncName, Value};
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::{ir::Function, Context};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use std::collections::BTreeMap;
use std::mem::offset_of;
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::*;

const FLAGS: MemFlagsData = MemFlagsData::trusted();
/// The program's own memory: any alignment.
const GUEST: MemFlagsData = MemFlagsData::new().with_notrap();
const CODE_SIZE: usize = 512 << 20;

/// Where a direct exit leads: `code` is `leave` until there is something to go to.
#[repr(C)] pub struct Link { pub code: u64, pub pc: u64 }

#[derive(Clone, Copy)]
pub struct Options { pub checked: bool, pub limit: usize, pub speed: bool, pub quick_registers: bool }

pub struct Compiler {
    isa: OwnedTargetIsa,
    context: Context,
    builder: FunctionBuilderContext,
    options: Options,
    memory: *mut u8,
    pub used: usize,
    pub pieces: usize,
    pub instructions: usize,
    pub time: Duration,
    leave: u64,
    miss: u64,
    clock: u64,
    pub enter: extern "system" fn(*mut State, u64),
}

unsafe extern "system" fn slow_miss(m: *mut Machine, at: u64, write: u64) {
    let m = &mut *m;
    match m.miss(at, write != 0) { Some(add) => { m.s.slow[0] = add; m.s.fault = 0; } None => m.s.fault = 1 }
}
unsafe extern "system" fn slow_clock(m: *mut Machine) { let m = &mut *m; m.s.slow[0] = clock(m); }

impl Compiler {
    pub fn new(machine: u64, options: Options) -> Compiler {
        let mut flags = settings::builder();
        flags.set("opt_level", if options.speed { "speed" } else { "none" }).unwrap();
        flags.set("regalloc_algorithm", if options.quick_registers { "single_pass" } else { "backtracking" }).unwrap();
        flags.set("enable_pinned_reg", "true").unwrap();
        flags.set("preserve_frame_pointers", "true").unwrap();   // tail calls need them
        flags.set("enable_verifier", if cfg!(debug_assertions) { "true" } else { "false" }).unwrap();
        flags.set("unwind_info", "false").unwrap();
        let isa = cranelift_native::builder().unwrap().finish(settings::Flags::new(flags)).unwrap();
        let memory = unsafe { VirtualAlloc(std::ptr::null(), CODE_SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }.cast::<u8>();
        assert!(!memory.is_null());
        let mut c = Compiler { isa, context: Context::new(), builder: FunctionBuilderContext::new(), options, memory, used: 0, pieces: 0, instructions: 0, time: Duration::ZERO,
            leave: 0, miss: 0, clock: 0, enter: unsafe { std::mem::transmute(memory) } };

        // Leaving compiled code through a direct exit: notes which one.
        c.leave = c.function(piece_signature(), |b, args| {
            let state = b.ins().get_pinned_reg(I64);
            let pc = b.ins().load(I64, FLAGS, args[0], offset_of!(Link, pc) as i32);
            b.ins().store(FLAGS, pc, state, offset_of!(State, pc) as i32);
            b.ins().store(FLAGS, args[0], state, offset_of!(State, exit) as i32);
            b.ins().return_(&[]);
        });
        // The way in: this program keeps its registers, compiled code uses them all.
        let enter = c.function(signature(CallConv::WindowsFastcall, 2), |b, args| {
            let old = b.ins().get_pinned_reg(I64);
            b.ins().set_pinned_reg(args[0]);
            let sig = b.import_signature(piece_signature());
            let zero = b.ins().iconst(I64, 0);
            b.ins().call_indirect(sig, args[1], &[zero]);
            b.ins().set_pinned_reg(old);
            b.ins().return_(&[]);
        });
        c.enter = unsafe { std::mem::transmute::<u64, extern "system" fn(*mut State, u64)>(enter) };
        // Calls out of compiled code that keep all its registers.
        let mut call = |to: u64, arguments: usize| c.function(signature(CallConv::PreserveAll, arguments), |b, args| {
            let sig = b.import_signature(signature(CallConv::WindowsFastcall, arguments + 1));
            let (to, machine) = (b.ins().iconst(I64, to as i64), b.ins().iconst(I64, machine as i64));
            let all: Vec<Value> = std::iter::once(machine).chain(args.iter().copied()).collect();
            b.ins().call_indirect(sig, to, &all);
            b.ins().return_(&[]);
        });
        let miss = call(slow_miss as *const () as u64, 2);
        let clock = call(slow_clock as *const () as u64, 0);
        (c.miss, c.clock) = (miss, clock);
        c
    }

    fn function(&mut self, signature: Signature, body: impl FnOnce(&mut FunctionBuilder, &[Value])) -> u64 {
        self.context.clear();
        self.context.func = Function::with_name_signature(UserFuncName::default(), signature);
        let mut b = FunctionBuilder::new(&mut self.context.func, &mut self.builder);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let args = b.block_params(entry).to_vec();
        body(&mut b, &args);
        b.seal_all_blocks();
        b.finalize(self.isa.frontend_config());
        self.place()
    }

    fn place(&mut self) -> u64 {
        let code = match self.context.compile(&*self.isa, &mut ControlPlane::default()) { Ok(code) => code, Err(e) => panic!("{:?}\n{}", e.inner, e.func.display()) };
        assert!(code.buffer.relocs().is_empty(), "{:?}", code.buffer.relocs());
        let bytes = code.code_buffer();
        let at = self.used.next_multiple_of(32);
        assert!(at + bytes.len() <= CODE_SIZE);
        self.used = at + bytes.len();
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.memory.add(at), bytes.len()); self.memory.add(at) as u64 }
    }

    pub fn piece(&mut self, m: Code, pc: u64) -> u64 {
        let start = Instant::now();
        let starts = reach(m, pc, self.options.limit);
        let (options, leave, miss, clock) = (self.options, self.leave, self.miss, self.clock);
        let mut count = 0;
        let code = self.function(piece_signature(), |b, _| {
            let preserving = [b.import_signature(signature(CallConv::PreserveAll, 0)), b.import_signature(signature(CallConv::PreserveAll, 2))];
            let state = b.ins().get_pinned_reg(I64);
            let x = std::array::from_fn(|_| b.declare_var(I64));
            let q = std::array::from_fn(|_| b.declare_var(I8X16));
            let flags = std::array::from_fn(|_| b.declare_var(I64));
            // Reads that nothing uses are dropped by the compiler; those that no instruction names aren't made at all.
            let named = named(m, &starts, options.limit);
            for i in 0..32 {
                if named >> i & 1 == 0 && i < 30 { continue; }
                let v = b.ins().load(I64, FLAGS, state, (offset_of!(State, x) + i * 8) as i32);
                b.def_var(x[i], v);
                let v = b.ins().load(I8X16, FLAGS, state, (offset_of!(State, q) + i * 16) as i32);
                b.def_var(q[i], v);
            }
            for (i, f) in flags.iter().enumerate() { let v = b.ins().load(I64, FLAGS, state, (offset_of!(State, flags) + i * 8) as i32); b.def_var(*f, v); }
            let blocks: BTreeMap<u64, Block> = starts.iter().map(|&at| (at, b.create_block())).collect();
            b.ins().jump(blocks[&pc], &[]);
            let mut t = Translator { b, state, x, q, flags, written_x: 0, written_q: 0, written_flags: false, compared: None, pc, options, miss, clock, preserving, exits: vec![], fault: None, checked: vec![] };
            for (&at, &block) in &blocks { count += t.block(m, &blocks, at, block); }
            t.finish(leave);
        });
        self.pieces += 1;
        self.instructions += count;
        self.time += start.elapsed();
        code
    }
}

fn signature(kind: CallConv, arguments: usize) -> Signature {
    let mut s = Signature::new(kind);
    s.params = vec![AbiParam::new(I64); arguments];
    s
}
/// Its argument is the Link it was entered through, or 0.
fn piece_signature() -> Signature { signature(CallConv::Tail, 1) }

enum End { No, Jump(u64), Branch(u64), Leave }

/// How an instruction ends a run of them.
fn end(w: u32, pc: u64) -> End {
    let to = |at: u32, n: u32| pc.wrapping_add(((((w >> at) << (32 - n)) as i32 >> (32 - n)) as i64 * 4) as u64);
    match w >> 24 {
        0x14..=0x17 => End::Jump(to(0, 26)),
        0x54 | 0x34 | 0x35 | 0xb4 | 0xb5 => End::Branch(to(5, 19)),
        0x36 | 0x37 | 0xb6 | 0xb7 => End::Branch(to(5, 14)),
        0x94..=0x97 | 0xd4 | 0xd6 | 0xd7 => End::Leave,
        _ => End::No,
    }
}

/// The starts of the runs of instructions that belong to the piece at `pc`.
fn reach(m: Code, pc: u64, limit: usize) -> Vec<u64> {
    let (mut starts, mut next, mut count) = (vec![pc], 0, 0);
    while next < starts.len() && count < limit {
        let mut at = starts[next];
        next += 1;
        loop {
            count += 1;
            let mut add = |to: u64| if to >> PAGE_BITS == pc >> PAGE_BITS && !starts.contains(&to) && starts.len() < limit / 4 + 1 { starts.push(to); };
            match end(m.word(at), at) {
                End::No => {}
                End::Jump(to) => { add(to); break; }
                End::Branch(to) => { add(at + 4); add(to); break; }
                End::Leave => break,
            }
            at += 4;
            if at >> PAGE_BITS != pc >> PAGE_BITS || count >= limit * 2 { break; }
        }
    }
    starts
}

/// A bit for each register number that any field of the piece's instructions names.
fn named(m: Code, starts: &[u64], limit: usize) -> u32 {
    let mut all = 0;
    for &start in starts {
        let mut at = start;
        for _ in 0..limit * 2 {
            let w = m.word(at);
            for field in [0, 5, 10, 16] { all |= 1 << (w >> field & 31); }
            if !matches!(end(w, at), End::No) { break; }
            at += 4;
            if at >> PAGE_BITS != start >> PAGE_BITS { break; }
        }
    }
    all
}

enum Exit { Direct(u64), Indirect(Value), Stop { pc: u64, fault: u64 }, Fault }

struct Translator<'a, 'b> {
    b: &'a mut FunctionBuilder<'b>,
    state: Value,
    x: [Variable; 32],
    q: [Variable; 32],
    flags: [Variable; 4],
    written_x: u32,
    written_q: u32,
    written_flags: bool,
    /// What set the flags, while that is known.
    compared: Option<(bool, Value, Value)>,
    pc: u64,
    options: Options,
    miss: u64,
    clock: u64,
    preserving: [SigRef; 2],
    exits: Vec<(Block, Exit)>,
    /// The one way out for accesses to memory that isn't there; its argument is the instruction's address.
    fault: Option<Block>,
    checked: Vec<(Value, Value)>,
}

impl Translator<'_, '_> {
    fn exit(&mut self, exit: Exit) -> Block { let block = self.b.create_block(); self.exits.push((block, exit)); block }

    fn block(&mut self, m: Code, blocks: &BTreeMap<u64, Block>, start: u64, block: Block) -> usize {
        self.b.switch_to_block(block);
        self.compared = None;
        self.pc = start;
        let mut count = 0;
        loop {
            let pc = self.pc;
            if count > 0 { if let Some(&next) = blocks.get(&pc) { self.b.ins().jump(next, &[]); return count; } }
            if pc >> PAGE_BITS != start >> PAGE_BITS || count >= self.options.limit * 2 { let out = self.exit(Exit::Direct(pc)); self.b.ins().jump(out, &[]); return count; }
            count += 1;
            match step(self, m.word(pc), pc) {
                Flow::Next => self.pc += 4,
                Flow::Jump(to) => {
                    let to = self.jump_target(blocks, to);
                    self.b.ins().jump(to, &[]);
                    return count;
                }
                Flow::Call(to) => { let out = self.exit(Exit::Direct(to)); self.b.ins().jump(out, &[]); return count; }
                Flow::Branch(taken, to) => {
                    let (yes, no) = (self.b.create_block(), self.b.create_block());
                    self.b.ins().brif(taken, yes, &[], no, &[]);
                    for (block, to) in [(yes, to), (no, pc + 4)] {
                        self.b.switch_to_block(block);
                        let to = self.jump_target(blocks, to);
                        self.b.ins().jump(to, &[]);
                    }
                    return count;
                }
                Flow::Indirect(to) => { let out = self.exit(Exit::Indirect(to)); self.b.ins().jump(out, &[]); return count; }
                Flow::Off | Flow::Unknown => { let out = self.exit(Exit::Stop { pc, fault: 2 }); self.b.ins().jump(out, &[]); return count; }
            }
        }
    }

    /// The block for this address: in this piece, or a way out. Going back also looks for attention, in the current block.
    fn jump_target(&mut self, blocks: &BTreeMap<u64, Block>, to: u64) -> Block {
        let Some(&block) = blocks.get(&to) else { return self.exit(Exit::Direct(to)) };
        if to > self.pc { return block; }
        let (out, on) = (self.exit(Exit::Stop { pc: to, fault: 0 }), self.b.create_block());
        self.b.set_cold_block(out);
        let attention = self.b.ins().load(I64, FLAGS.with_volatile(true), self.state, offset_of!(State, attention) as i32);
        self.b.ins().brif(attention, out, &[], on, &[]);
        self.b.switch_to_block(on);
        block
    }

    /// The ways out, once it is known which registers the piece changes.
    fn finish(mut self, leave: u64) {
        let sig = self.b.import_signature(piece_signature());
        let at = |o: usize| o as i32;
        for (block, exit) in std::mem::take(&mut self.exits) {
            self.b.switch_to_block(block);
            for i in 0..32 {
                if self.written_x >> i & 1 == 1 { let v = self.b.use_var(self.x[i]); self.b.ins().store(FLAGS, v, self.state, at(offset_of!(State, x) + i * 8)); }
                if self.written_q >> i & 1 == 1 { let v = self.b.use_var(self.q[i]); self.b.ins().store(FLAGS, v, self.state, at(offset_of!(State, q) + i * 16)); }
            }
            if self.written_flags { for i in 0..4 { let v = self.b.use_var(self.flags[i]); self.b.ins().store(FLAGS, v, self.state, at(offset_of!(State, flags) + i * 8)); } }
            match exit {
                Exit::Direct(pc) => {
                    let link = Box::leak(Box::new(Link { code: leave, pc })) as *mut Link;
                    let link = self.b.ins().iconst(I64, link as i64);
                    let code = self.b.ins().load(I64, FLAGS, link, at(offset_of!(Link, code)));
                    self.b.ins().return_call_indirect(sig, code, &[link]);
                }
                Exit::Indirect(pc) => {
                    let i = self.b.ins().ushr_imm_s(pc, 2);
                    let i = self.b.ins().band_imm_s(i, JUMPS as i64 - 1);
                    let i = self.b.ins().ishl_imm_s(i, 4);
                    let entry = self.b.ins().iadd(self.state, i);
                    let seen = self.b.ins().load(I64, FLAGS, entry, at(offset_of!(State, jumps)));
                    let same = self.b.ins().icmp(IntCC::Equal, seen, pc);
                    let (go, unknown) = (self.b.create_block(), self.b.create_block());
                    self.b.set_cold_block(unknown);
                    self.b.ins().brif(same, go, &[], unknown, &[]);
                    self.b.switch_to_block(go);
                    let code = self.b.ins().load(I64, FLAGS, entry, at(offset_of!(State, jumps) + 8));
                    let zero = self.b.ins().iconst(I64, 0);
                    self.b.ins().return_call_indirect(sig, code, &[zero]);
                    self.b.switch_to_block(unknown);
                    self.b.ins().store(FLAGS, pc, self.state, at(offset_of!(State, pc)));
                    self.b.ins().return_(&[]);
                }
                Exit::Fault => {   // `fault` is set already
                    let pc = self.b.block_params(block)[0];
                    self.b.ins().store(FLAGS, pc, self.state, at(offset_of!(State, pc)));
                    self.b.ins().return_(&[]);
                }
                Exit::Stop { pc, fault } => {
                    let (pc, fault) = (self.b.ins().iconst(I64, pc as i64), self.b.ins().iconst(I64, fault as i64));
                    self.b.ins().store(FLAGS, pc, self.state, at(offset_of!(State, pc)));
                    self.b.ins().store(FLAGS, fault, self.state, at(offset_of!(State, fault)));
                    self.b.ins().return_(&[]);
                }
            }
        }
    }

    /// This process's address for a guest address: from the table of pages in use, else from the machine.
    fn host(&mut self, at: Value, bytes: u32, write: bool) -> Value {
        if !self.options.checked {
            let base = self.b.ins().iconst(I64, unsafe { MACHINE_BASE } as i64);
            return self.b.ins().iadd(at, base);
        }
        if let Some(i) = self.checked.iter().position(|c| c.0 == at) { return self.checked.swap_remove(i).1; }
        let table = if write { offset_of!(State, write) } else { offset_of!(State, read) } as i32;
        let last = if bytes == 1 { at } else { self.b.ins().iadd_imm_s(at, bytes as i64 - 1) };
        let page = self.b.ins().band_imm_s(last, -1 << PAGE_BITS);
        let i = self.b.ins().ushr_imm_s(at, PAGE_BITS as i64 - 4);
        let i = self.b.ins().band_imm_s(i, (TLB as i64 - 1) << 4);
        let entry = self.b.ins().iadd(self.state, i);
        let tag = self.b.ins().load(I64, FLAGS, entry, table);
        let hit = self.b.ins().icmp(IntCC::Equal, tag, page);
        let (fast, slow, go) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
        let add = self.b.append_block_param(go, I64);
        self.b.set_cold_block(slow);
        self.b.ins().brif(hit, fast, &[], slow, &[]);

        self.b.switch_to_block(slow);
        let (miss, write) = (self.b.ins().iconst(I64, self.miss as i64), self.b.ins().iconst(I64, write as i64));
        self.b.ins().call_indirect(self.preserving[1], miss, &[at, write]);
        let fault = self.b.ins().load(I64, FLAGS, self.state, offset_of!(State, fault) as i32);
        let slow_add = self.b.ins().load(I64, FLAGS, self.state, offset_of!(State, slow) as i32);
        let out = if let Some(out) = self.fault { out } else {
            let out = self.exit(Exit::Fault);
            self.b.append_block_param(out, I64);
            self.b.set_cold_block(out);
            self.fault = Some(out);
            out
        };
        let pc = self.b.ins().iconst(I64, self.pc as i64);
        self.b.ins().brif(fault, out, &[BlockArg::Value(pc)], go, &[BlockArg::Value(slow_add)]);

        self.b.switch_to_block(fast);
        let fast_add = self.b.ins().load(I64, FLAGS, entry, table + 8);
        self.b.ins().jump(go, &[BlockArg::Value(fast_add)]);
        self.b.switch_to_block(go);
        self.b.ins().iadd(at, add)
    }

    fn widen(&mut self, v: Value) -> Value { if self.b.func.dfg.value_type(v) == I64 { v } else { self.b.ins().uextend(I64, v) } }
    fn cut(&mut self, v: Value, bytes: u32) -> Value { if bytes == 8 { v } else { self.b.ins().ireduce(int(bytes), v) } }
    fn scalar(&mut self, double: bool, q: Value) -> Value {
        let v = self.b.ins().bitcast(if double { F64X2 } else { F32X4 }, little(), q);
        self.b.ins().extractlane(v, 0)
    }
    fn vector(&mut self, v: Value) -> Value {
        let to = if self.b.func.dfg.value_type(v) == F64 { F64X2 } else { F32X4 };
        let v = self.b.ins().scalar_to_vector(to, v);
        self.b.ins().bitcast(I8X16, little(), v)
    }
    fn lane(&mut self, q: Value, n: u8) -> Value { let v = self.b.ins().bitcast(I64X2, little(), q); self.b.ins().extractlane(v, n) }
}

unsafe impl Send for Compiler {}

/// Added to guest addresses when nothing is checked. Set once before compiling.
pub static mut MACHINE_BASE: u64 = 0;

fn little() -> MemFlagsData { MemFlagsData::new().with_endianness(cranelift_codegen::ir::Endianness::Little) }
fn int(bytes: u32) -> cranelift_codegen::ir::Type { match bytes { 1 => I8, 2 => I16, 4 => I32, _ => I64 } }

impl Cpu for Translator<'_, '_> {
    type V = Value;
    type Q = Value;
    fn imm(&mut self, n: u64) -> Value { self.b.ins().iconst(I64, n as i64) }
    fn get(&mut self, n: u32) -> Value { self.b.use_var(self.x[n as usize]) }
    fn set(&mut self, n: u32, v: Value) { self.written_x |= 1 << n; self.b.def_var(self.x[n as usize], v); }
    fn getq(&mut self, n: u32) -> Value { self.b.use_var(self.q[n as usize]) }
    fn setq(&mut self, n: u32, v: Value) { self.written_q |= 1 << n; self.b.def_var(self.q[n as usize], v); }
    fn int(&mut self, op: Int, a: Value, b: Value) -> Value {
        match op {
            Int::Add => self.b.ins().iadd(a, b),
            Int::Sub => self.b.ins().isub(a, b),
            Int::And => self.b.ins().band(a, b),
            Int::Or => self.b.ins().bor(a, b),
            Int::Xor => self.b.ins().bxor(a, b),
            Int::Mul => self.b.ins().imul(a, b),
            Int::UMulHi => self.b.ins().umulhi(a, b),
            Int::SMulHi => self.b.ins().smulhi(a, b),
            Int::Shl => self.b.ins().ishl(a, b),
            Int::Shr => self.b.ins().ushr(a, b),
            Int::Sar => self.b.ins().sshr(a, b),
            Int::Ror => self.b.ins().rotr(a, b),
            // ARM gives 0 for a division by 0, and has no overflow.
            Int::UDiv => {
                let (zero, one) = (self.imm(0), self.imm(1));
                let none = self.b.ins().icmp(IntCC::Equal, b, zero);
                let by = self.b.ins().select(none, one, b);
                let r = self.b.ins().udiv(a, by);
                self.b.ins().select(none, zero, r)
            }
            Int::SDiv => {
                let (zero, one, minus) = (self.imm(0), self.imm(1), self.imm(u64::MAX));
                let (none, negate) = (self.b.ins().icmp(IntCC::Equal, b, zero), self.b.ins().icmp(IntCC::Equal, b, minus));
                let special = self.b.ins().bor(none, negate);
                let by = self.b.ins().select(special, one, b);
                let r = self.b.ins().sdiv(a, by);
                let n = self.b.ins().ineg(a);
                let r = self.b.ins().select(negate, n, r);
                self.b.ins().select(none, zero, r)
            }
        }
    }
    fn is(&mut self, op: Is, a: Value, b: Value) -> Value {
        let r = self.b.ins().icmp(match op { Is::Eq => IntCC::Equal, Is::Below => IntCC::UnsignedLessThan }, a, b);
        self.b.ins().uextend(I64, r)
    }
    fn select(&mut self, c: Value, a: Value, b: Value) -> Value { self.b.ins().select(c, a, b) }
    fn extend(&mut self, v: Value, bits: u32, signed: bool) -> Value {
        match (bits, signed) {
            (64, _) => v,
            (8 | 16 | 32, _) => { let v = self.b.ins().ireduce(int(bits / 8), v); if signed { self.b.ins().sextend(I64, v) } else { self.b.ins().uextend(I64, v) } }
            (_, false) => { let mask = self.imm(u64::MAX >> (64 - bits)); self.b.ins().band(v, mask) }
            (_, true) => { let v = self.b.ins().ishl_imm_s(v, 64 - bits as i64); self.b.ins().sshr_imm_s(v, 64 - bits as i64) }
        }
    }
    fn clz(&mut self, v: Value) -> Value { self.b.ins().clz(v) }
    fn reverse_bits(&mut self, v: Value) -> Value { self.b.ins().bitrev(v) }
    fn reverse_bytes(&mut self, v: Value) -> Value { self.b.ins().bswap(v) }
    fn load(&mut self, at: Value, bytes: u32) -> Value { let p = self.host(at, bytes, false); let v = self.b.ins().load(int(bytes), GUEST, p, 0); self.widen(v) }
    fn store(&mut self, at: Value, bytes: u32, v: Value) { let p = self.host(at, bytes, true); let v = self.cut(v, bytes); self.b.ins().store(GUEST, v, p, 0); }
    fn loadq(&mut self, at: Value) -> Value { let p = self.host(at, 16, false); self.b.ins().load(I8X16, GUEST, p, 0) }
    fn storeq(&mut self, at: Value, v: Value) { let p = self.host(at, 16, true); self.b.ins().store(GUEST, v, p, 0); }
    fn load_float(&mut self, at: Value, bytes: u32) -> Value {
        if bytes < 4 { let v = self.load(at, bytes); let z = self.imm(0); return self.q(v, z); }
        let p = self.host(at, bytes, false);
        let v = self.b.ins().load(if bytes == 8 { F64 } else { F32 }, GUEST, p, 0);
        self.vector(v)
    }
    fn store_float(&mut self, at: Value, bytes: u32, q: Value) {
        if bytes < 4 { let v = self.low(q); return self.store(at, bytes, v); }
        let p = self.host(at, bytes, true);
        let v = self.scalar(bytes == 8, q);
        self.b.ins().store(GUEST, v, p, 0);
    }
    fn neighbours(&mut self, at: Value, second: Value, bytes: u32, write: bool) {
        if !self.options.checked { return; }
        let p = self.host(at, bytes * 2, write);
        let next = self.b.ins().iadd_imm_s(p, bytes as i64);
        self.checked = vec![(at, p), (second, next)];
    }
    fn swap(&mut self, op: Swap, at: Value, bytes: u32, v: Value) -> Value {
        let p = self.host(at, bytes, true);
        let v = if op == Swap::Clear { self.b.ins().bnot(v) } else { v };
        let v = self.cut(v, bytes);
        let op = match op { Swap::Add => AtomicRmwOp::Add, Swap::Clear => AtomicRmwOp::And, Swap::Xor => AtomicRmwOp::Xor, Swap::Set => AtomicRmwOp::Or, Swap::Swap => AtomicRmwOp::Xchg };
        let r = self.b.ins().atomic_rmw(int(bytes), FLAGS, op, p, v);
        self.widen(r)
    }
    fn compare_swap(&mut self, at: Value, bytes: u32, old: Value, new: Value) -> Value {
        let p = self.host(at, bytes, true);
        let (old, new) = (self.cut(old, bytes), self.cut(new, bytes));
        let r = self.b.ins().atomic_cas(FLAGS, p, old, new);
        self.widen(r)
    }
    fn reserve(&mut self, at: Value, v: Value) {
        let o = offset_of!(State, reserved) as i32;
        self.b.ins().store(FLAGS, at, self.state, o);
        self.b.ins().store(FLAGS, v, self.state, o + 8);
    }
    fn reserved(&mut self) -> (Value, Value) {
        let o = offset_of!(State, reserved) as i32;
        (self.b.ins().load(I64, FLAGS, self.state, o), self.b.ins().load(I64, FLAGS, self.state, o + 8))
    }
    fn flags(&mut self) -> [Value; 4] { std::array::from_fn(|i| self.b.use_var(self.flags[i])) }
    fn set_flags(&mut self, f: [Value; 4]) {
        self.written_flags = true;
        self.compared = None;
        for (var, v) in self.flags.into_iter().zip(f) { self.b.def_var(var, v); }
    }
    fn compare(&mut self, wide: bool, a: Value, b: Value) {
        let f = sub_flags(self, wide, a, b);
        self.set_flags(f);
        self.compared = Some((wide, a, b));
    }
    fn condition(&mut self, c: u32) -> Value {
        let code = match c { 0 => IntCC::Equal, 1 => IntCC::NotEqual, 2 => IntCC::UnsignedGreaterThanOrEqual, 3 => IntCC::UnsignedLessThan, 8 => IntCC::UnsignedGreaterThan,
            9 => IntCC::UnsignedLessThanOrEqual, 10 => IntCC::SignedGreaterThanOrEqual, 11 => IntCC::SignedLessThan, 12 => IntCC::SignedGreaterThan, _ => IntCC::SignedLessThanOrEqual };
        let Some((wide, a, b)) = self.compared.filter(|_| matches!(c, 0..=3 | 8..=13)) else { let f = self.flags(); return condition(self, c, f) };
        let (a, b) = if wide { (a, b) } else { (self.cut(a, 4), self.cut(b, 4)) };
        let r = self.b.ins().icmp(code, a, b);
        self.b.ins().uextend(I64, r)
    }
    fn q(&mut self, low: Value, high: Value) -> Value {
        let v = self.b.ins().scalar_to_vector(I64X2, low);
        let zero = self.b.func.dfg.value_def(high).inst().is_some_and(|i| matches!(self.b.func.dfg.insts[i], cranelift_codegen::ir::InstructionData::UnaryImm { imm, .. } if imm.bits() == 0));
        let v = if zero { v } else { self.b.ins().insertlane(v, high, 1) };
        self.b.ins().bitcast(I8X16, little(), v)
    }
    fn low(&mut self, q: Value) -> Value { self.lane(q, 0) }
    fn high(&mut self, q: Value) -> Value { self.lane(q, 1) }
    fn float(&mut self, op: Float, double: bool, a: Value, b: Value) -> Value {
        let (a, b) = (self.scalar(double, a), self.scalar(double, b));
        let r = match op {
            Float::Add => self.b.ins().fadd(a, b), Float::Sub => self.b.ins().fsub(a, b), Float::Mul => self.b.ins().fmul(a, b), Float::Div => self.b.ins().fdiv(a, b),
            Float::Sqrt => self.b.ins().sqrt(a), Float::Neg => self.b.ins().fneg(a), Float::Abs => self.b.ins().fabs(a),
        };
        self.vector(r)
    }
    fn fma(&mut self, double: bool, a: Value, b: Value, c: Value) -> Value {
        let (a, b, c) = (self.scalar(double, a), self.scalar(double, b), self.scalar(double, c));
        let r = self.b.ins().fma(a, b, c);
        self.vector(r)
    }
    fn float_compare(&mut self, double: bool, a: Value, b: Value) -> [Value; 3] {
        let (a, b) = (self.scalar(double, a), self.scalar(double, b));
        [FloatCC::LessThan, FloatCC::Equal, FloatCC::Unordered].map(|c| { let r = self.b.ins().fcmp(c, a, b); self.b.ins().uextend(I64, r) })
    }
    fn from_int(&mut self, double: bool, v: Value, signed: bool) -> Value {
        let to = if double { F64 } else { F32 };
        let r = if signed { self.b.ins().fcvt_from_sint(to, v) } else { self.b.ins().fcvt_from_uint(to, v) };
        self.vector(r)
    }
    fn to_int(&mut self, double: bool, q: Value, signed: bool, wide: bool) -> Value {
        let (v, to) = (self.scalar(double, q), if wide { I64 } else { I32 });
        let r = if signed { self.b.ins().fcvt_to_sint_sat(to, v) } else { self.b.ins().fcvt_to_uint_sat(to, v) };
        self.widen(r)
    }
    fn convert(&mut self, to_double: bool, q: Value) -> Value {
        let v = self.scalar(!to_double, q);
        let r = if to_double { self.b.ins().fpromote(F64, v) } else { self.b.ins().fdemote(F32, v) };
        self.vector(r)
    }
    fn clock(&mut self) -> Value {
        let to = self.b.ins().iconst(I64, self.clock as i64);
        self.b.ins().call_indirect(self.preserving[0], to, &[]);
        self.b.ins().load(I64, FLAGS, self.state, offset_of!(State, slow) as i32)
    }
}
