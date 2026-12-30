//! What Metal's own functions become. They are only declared in a shader, with names such as `air.fast_clamp.v4f32` or `air.sample_texture_2d_array.v4f16`. The numbers for `ext` are those of the public GLSL.std.450 specification.
use crate::memory::Where;
use crate::module::{Constant, Id, Ty, Type, What};
use crate::spirv::{op, place};
use crate::translate::{dim, Binding, Dim, Handle, Numbers, Stage, Texture, Work};
use crate::{fail, Result};

/// Functions of one or more real numbers that SPIR-V has as well.
const SAME: &[(&str, u32)] = &[("rint", 2), ("trunc", 3), ("fabs", 4), ("sign", 6), ("floor", 8), ("ceil", 9), ("sin", 13), ("cos", 14), ("tan", 15), ("asin", 16), ("acos", 17), ("atan", 18), ("sinh", 19), ("cosh", 20), ("tanh", 21), ("asinh", 22), ("acosh", 23), ("atanh", 24), ("atan2", 25), ("exp", 27), ("log", 28), ("exp2", 29), ("log2", 30), ("sqrt", 31), ("rsqrt", 32), ("mix", 46), ("fma", 50), ("ldexp", 53)];
/// The same functions under the names of LLVM.
const LLVM: &[(&str, &str)] = &[("minnum", "fmin"), ("maxnum", "fmax"), ("umin", "min.u"), ("umax", "max.u"), ("smin", "min.s"), ("smax", "max.s"), ("ctpop", "popcount"), ("ctlz", "clz"), ("cttz", "ctz"), ("bitreverse", "reverse_bits"), ("abs", "abs.s"), ("pow", "pow"), ("rint", "rint"), ("roundeven", "rint"), ("round", "round"), ("fabs", "fabs"), ("floor", "floor"), ("ceil", "ceil"), ("trunc", "trunc"), ("sqrt", "sqrt"), ("sin", "sin"), ("cos", "cos"), ("exp", "exp"), ("exp2", "exp2"), ("log", "log"), ("log2", "log2"), ("log10", "log10"), ("fma", "fma"), ("uadd", "add_sat.u"), ("sadd", "add_sat.s"), ("usub", "sub_sat.u"), ("ssub", "sub_sat.s")];

impl Work<'_> {
    /// `ty`: the result's type. Returns the result, if there is one.
    pub fn call(&mut self, to: Id, args: &[Id], ty: Option<Ty>, exact: bool) -> Result<Option<u32>> {
        let Some(name) = self.called(to).map(str::to_string) else { fail!("a call of something that isn't a function") };
        let parts: Vec<&str> = name.split('.').collect();
        let known = match &parts[..] {
            ["llvm", "lifetime" | "assume" | "dbg" | "experimental" | "invariant" | "donothing", ..] => return Ok(None),
            ["llvm", "memcpy" | "memmove", ..] if args.len() >= 4 => { let (a, b) = (self.place(args[0])?, self.place(args[1])?); self.whole_copy(a, Ok(b), args)?; return Ok(None) }
            ["llvm", "memset", ..] if args.len() >= 4 => { let Some(v) = self.number(args[1]) else { fail!("memory filled with something that isn't fixed") }; let a = self.place(args[0])?; self.whole_copy(a, Err(v as u8), args)?; return Ok(None) }
            ["llvm", "fmuladd", ..] => { let [a, b, c] = self.all(args)?[..] else { fail!("{name}") }; let t = self.of(ty)?; let x = self.s.make(op::F_MUL, t, &[a, b]); Some(self.s.make(op::F_ADD, t, &[x, c])) }
            ["llvm", n, ..] => { let Some((_, same)) = LLVM.iter().find(|l| l.0 == *n) else { fail!("{name} isn't known") }; let mut p = same.split('.'); let core = p.next().unwrap(); self.math(core, p.next() == Some("s"), true, args, ty, &name)? }
            ["air", "convert", to, _, from, ..] => Some(self.converted(to, from, args, ty)?),
            ["air", "atomic", "fence", ..] => { self.fence(self.number(args[0]).unwrap_or(7) as u32); return Ok(None) }
            ["air", "atomic", _, what, ..] => return self.atomic(what, &parts, args, ty),
            ["air", kind @ ("wg" | "simdgroup"), "barrier", ..] => {
                let Some(flags) = self.number(args[0]) else { fail!("a barrier that isn't fixed") };
                let (scope, memory, order) = (self.s.u32(if *kind == "wg" { 2 } else { 3 }), self.s.u32(if flags & 5 != 0 && *kind == "wg" { 2 } else { 3 }), order(flags as u32));
                let order = self.s.u32(order);
                if *kind == "simdgroup" { self.s.capabilities.insert(61); }
                self.s.step(op::CONTROL_BARRIER, &[scope, memory, order]);
                return Ok(None);
            }
            ["air", "discard_fragment"] => { self.s.capabilities.insert(5379); self.s.extensions.insert("SPV_EXT_demote_to_helper_invocation"); self.s.step(op::DEMOTE, &[]); return Ok(None) }
            ["air", "pack", kind @ .., _] => { let k = kind.join("."); Some(self.pack(&k, args)?) }
            ["air", "unpack", kind @ .., _] => { let k = kind.join("."); Some(self.unpack(&k, args, ty)?) }
            ["air", n, ..] if n.starts_with("fence_") => { self.fence(4); return Ok(None) }
            ["air", n, ..] if n.starts_with("simd_") => Some(self.simd(&n[5..], &parts, args, ty)?),
            ["air", n, ..] if ["sample_", "gather_", "read_", "write_", "get_", "calculate_"].iter().any(|p| n.starts_with(p)) => return self.textures(n, &parts, args, ty),
            ["air", n, ..] => { let core = n.strip_prefix("fast_"); self.math(core.unwrap_or(n), parts.contains(&"s"), exact || core.is_none(), args, ty, &name)? }
            _ => None,
        };
        if known.is_none() { fail!("{name} isn't known"); }
        Ok(known)
    }

    fn of(&mut self, ty: Option<Ty>) -> Result<u32> { let Some(ty) = ty else { fail!("a function without its result") }; self.ty(ty) }
    fn all(&mut self, args: &[Id]) -> Result<Vec<u32>> { args.iter().map(|&a| self.v(a)).collect() }
    fn make(&mut self, op: u32, t: u32, a: u32, b: u32) -> u32 { self.s.make(op, t, &[a, b]) }
    /// A real or whole number for each part of a vector.
    fn fill(&mut self, v: f32, ty: Ty) -> Result<u32> { let (of, n) = (self.scalar(ty)?, self.lanes(ty)); let x = self.real(v, of); Ok(self.splat(x, n)) }
    fn count(&mut self, v: u64, bits: u32, lanes: u32) -> u32 { let x = self.whole(v, bits); self.splat(x, lanes) }
    fn wholes(&mut self, bits: u32, lanes: u32) -> u32 { let t = self.s.int(bits); self.s.vector(t, lanes) }
    fn yes(&mut self, lanes: u32) -> u32 { let t = self.s.bool(); self.s.vector(t, lanes) }

    fn whole_copy(&mut self, to: Where, from: std::result::Result<Where, u8>, args: &[Id]) -> Result<()> {
        let Some(length) = self.number(args[2]) else { fail!("a copy of a length that isn't fixed") };
        // Older forms say how the bytes lie. Newer ones say it where this isn't read.
        let align = if args.len() > 4 { self.number(args[3]).unwrap_or(1).max(1) } else { 1 };
        self.copy(to, from, length as u64, align as u32)
    }

    fn math(&mut self, core: &str, signed: bool, exact: bool, args: &[Id], ty: Option<Ty>, name: &str) -> Result<Option<u32>> {
        let Some(&first) = args.first() else { return Ok(None) };
        let (of, t) = (self.values[first].ty, self.of(ty)?);
        let Some(ty) = ty else { unreachable!() };
        let lanes = self.lanes(of);
        if matches!(self.m.types[self.values[first].ty], Type::Pointer(_)) { return Ok(None); }
        let x = self.v(first)?;
        // What has to follow the order of the program: a pointer among the values.
        if core == "sincos" && args.len() == 2 { let (a, w) = (self.s.ext(14, t, &[x]), self.place(args[1])?); self.write(w, 0, a, ty, 1 << 20)?; return Ok(Some(self.s.ext(13, t, &[x]))); }
        let all = self.all(args)?;
        let (y, z) = (all.get(1).copied().unwrap_or(0), all.get(2).copied().unwrap_or(0));
        let need = |n: usize| if all.len() < n { fail!("{name} with {} values", all.len()) } else { Ok(()) };
        let real = matches!(self.m.part(of), Type::Float(_));
        if real {
            if let Some((_, n)) = SAME.iter().find(|s| s.0 == core) { return Ok(Some(self.s.ext(*n, t, &all))); }
            let (low, high) = if exact { (79, 80) } else { (37, 40) };
            return Ok(Some(match core {
                "fmin" | "min" => { need(2)?; self.s.ext(low, t, &[x, y]) }
                "fmax" | "max" => { need(2)?; self.s.ext(high, t, &[x, y]) }
                "fmin3" | "min3" => { need(3)?; let a = self.s.ext(low, t, &[x, y]); self.s.ext(low, t, &[a, z]) }
                "fmax3" | "max3" => { need(3)?; let a = self.s.ext(high, t, &[x, y]); self.s.ext(high, t, &[a, z]) }
                "fmedian3" | "median3" => { need(3)?; let (a, b) = (self.s.ext(low, t, &[x, y]), self.s.ext(high, t, &[x, y])); let b = self.s.ext(low, t, &[b, z]); self.s.ext(high, t, &[a, b]) }
                "clamp" => { need(3)?; self.s.ext(if exact { 81 } else { 43 }, t, &[x, y, z]) }
                "saturate" => { let (a, b) = (self.fill(0.0, of)?, self.fill(1.0, of)?); self.s.ext(if exact { 81 } else { 43 }, t, &[x, a, b]) }
                "fract" => { let most = self.fill(if *self.m.part(of) == Type::Float(16) { 0.99951172 } else { 0.99999994 }, of)?; let a = self.s.ext(10, t, &[x]); self.s.ext(37, t, &[a, most]) }
                "dot" => { need(2)?; if lanes == 1 { self.make(op::F_MUL, t, x, y) } else { self.make(op::DOT, t, x, y) } }
                "fmod" => { need(2)?; self.make(op::F_REM, t, x, y) }
                "exp10" => { let k = self.fill(std::f32::consts::LOG2_10, of)?; let a = self.make(op::F_MUL, t, x, k); self.s.ext(29, t, &[a]) }
                "log10" => { let k = self.fill(std::f32::consts::LOG10_2, of)?; let a = self.s.ext(30, t, &[x]); self.make(op::F_MUL, t, a, k) }
                "sinpi" | "cospi" | "tanpi" => {
                    // Without whole turns first, so that large numbers stay exact.
                    let (half, two, pi) = (self.fill(0.5, of)?, self.fill(2.0, of)?, self.fill(std::f32::consts::PI, of)?);
                    let turns = self.make(op::F_MUL, t, x, half);
                    let turns = self.s.ext(2, t, &[turns]);
                    let turns = self.make(op::F_MUL, t, turns, two);
                    let a = self.make(op::F_SUB, t, x, turns);
                    let a = self.make(op::F_MUL, t, a, pi);
                    self.s.ext(match core { "sinpi" => 13, "cospi" => 14, _ => 15 }, t, &[a])
                }
                "round" => {
                    // Halves go away from zero.
                    let (half, zero, b) = (self.fill(0.5, of)?, self.fill(0.0, of)?, self.yes(lanes));
                    let whole = self.s.ext(3, t, &[x]);
                    let rest = self.make(op::F_SUB, t, x, whole);
                    let rest = self.s.ext(4, t, &[rest]);
                    let (up, sign) = (self.make(op::F_ORD_GREATER_EQUAL, b, rest, half), self.s.ext(6, t, &[x]));
                    let more = self.s.make(op::SELECT, t, &[up, sign, zero]);
                    self.make(op::F_ADD, t, whole, more)
                }
                "powr" => { need(2)?; self.s.ext(26, t, &[x, y]) }
                "pow" => {
                    // SPIR-V's needs a positive base. A negative one is only allowed with whole powers.
                    need(2)?;
                    let (zero, one, half, b) = (self.fill(0.0, of)?, self.fill(1.0, of)?, self.fill(0.5, of)?, self.yes(lanes));
                    let a = self.s.ext(4, t, &[x]);
                    let p = self.s.ext(26, t, &[a, y]);
                    let h = self.make(op::F_MUL, t, y, half);
                    let h = self.s.ext(10, t, &[h]);
                    let (odd, minus) = (self.make(op::F_ORD_NOT_EQUAL, b, h, zero), self.make(op::F_ORD_LESS, b, x, zero));
                    let turn = self.make(op::LOGICAL_AND, b, odd, minus);
                    let n = self.s.make(op::F_NEGATE, t, &[p]);
                    let p = self.s.make(op::SELECT, t, &[turn, n, p]);
                    let none = self.make(op::F_ORD_EQUAL, b, y, zero);
                    self.s.make(op::SELECT, t, &[none, one, p])
                }
                "dfdx" | "dfdy" | "fwidth" => {
                    let code = match core { "dfdx" => op::DPDX, "dfdy" => op::DPDY, _ => op::FWIDTH };
                    let wide = self.s.float(32);
                    let wide = self.s.vector(wide, lanes);
                    if wide == t { self.s.make(code, t, &[x]) } else { let a = self.s.make(op::F_CONVERT, wide, &[x]); let a = self.s.make(code, wide, &[a]); self.s.make(op::F_CONVERT, t, &[a]) }
                }
                _ => return Ok(None),
            }));
        }
        let Type::Int(w) = *self.m.part(of) else { return Ok(None) };
        if w == 1 { return Ok(match core { "any" => Some(if lanes == 1 { x } else { self.s.make(op::ANY, t, &[x]) }), "all" => Some(if lanes == 1 { x } else { self.s.make(op::ALL, t, &[x]) }), _ => None }); }
        let (low, high) = if signed { (39, 42) } else { (38, 41) };
        let long = self.wholes(64, lanes);
        let short = self.wholes(32, lanes);
        Ok(Some(match core {
            "min" => { need(2)?; self.s.ext(low, t, &[x, y]) }
            "max" => { need(2)?; self.s.ext(high, t, &[x, y]) }
            "min3" => { need(3)?; let a = self.s.ext(low, t, &[x, y]); self.s.ext(low, t, &[a, z]) }
            "max3" => { need(3)?; let a = self.s.ext(high, t, &[x, y]); self.s.ext(high, t, &[a, z]) }
            "median3" => { need(3)?; let (a, b) = (self.s.ext(low, t, &[x, y]), self.s.ext(high, t, &[x, y])); let b = self.s.ext(low, t, &[b, z]); self.s.ext(high, t, &[a, b]) }
            "clamp" => { need(3)?; self.s.ext(if signed { 45 } else { 44 }, t, &[x, y, z]) }
            "abs" => if signed { self.s.ext(5, t, &[x]) } else { x },
            "abs_diff" => { need(2)?; let (a, b) = (self.s.ext(high, t, &[x, y]), self.s.ext(low, t, &[x, y])); self.make(op::I_SUB, t, a, b) }
            "mad24" | "mul24" => { need(2)?; let a = self.make(op::I_MUL, t, x, y); if core == "mul24" { a } else { need(3)?; self.make(op::I_ADD, t, a, z) } }
            "rotate" => {
                need(2)?;
                let (most, all) = (self.count(w as u64 - 1, w, lanes), self.count(w as u64, w, lanes));
                let by = self.make(op::BIT_AND, t, y, most);
                let back = self.make(op::I_SUB, t, all, by);
                let back = self.make(op::BIT_AND, t, back, most);
                let (a, b) = (self.make(op::SHIFT_LEFT, t, x, by), self.make(op::SHIFT_RIGHT, t, x, back));
                self.make(op::BIT_OR, t, a, b)
            }
            // These need more bits on the way.
            "add_sat" | "sub_sat" | "hadd" | "rhadd" | "mul_hi" | "mad_hi" | "mad_sat" if w <= 32 => {
                need(if core.starts_with("mad") { 3 } else { 2 })?;
                let mut wide = Vec::new();
                for &a in &all { wide.push(self.resize(a, w, 64, signed, lanes)?); }
                let down = if signed { op::S_SHIFT_RIGHT } else { op::SHIFT_RIGHT };
                let (one, bits) = (self.count(1, 64, lanes), self.count(w as u64, 64, lanes));
                let r = match core {
                    "add_sat" => self.make(op::I_ADD, long, wide[0], wide[1]), "sub_sat" => self.make(op::I_SUB, long, wide[0], wide[1]),
                    "mad_sat" => { let a = self.make(op::I_MUL, long, wide[0], wide[1]); self.make(op::I_ADD, long, a, wide[2]) }
                    "hadd" | "rhadd" => { let mut a = self.make(op::I_ADD, long, wide[0], wide[1]); if core == "rhadd" { a = self.make(op::I_ADD, long, a, one); } self.make(down, long, a, one) }
                    _ => { let a = self.make(op::I_MUL, long, wide[0], wide[1]); let a = self.make(down, long, a, bits); if core == "mad_hi" { self.make(op::I_ADD, long, a, wide[2]) } else { a } }
                };
                let r = if core.ends_with("_sat") {
                    let (least, most) = if signed { ((-1i64 << (w - 1)) as u64, (1u64 << (w - 1)) - 1) } else { (0, (1u64 << w) - 1) };
                    let (least, most) = (self.count(least, 64, lanes), self.count(most, 64, lanes));
                    // A product of two numbers without a sign can use the highest bit, a difference can be below zero.
                    if core == "mad_sat" && !signed { self.s.ext(38, long, &[r, most]) } else { self.s.ext(45, long, &[r, least, most]) }
                } else { r };
                self.resize(r, 64, w, false, lanes)?
            }
            "extract_bits" | "insert_bits" if w <= 32 => {
                need(if core == "extract_bits" { 3 } else { 4 })?;
                let mut wide = Vec::new();
                for (&a, &i) in all.iter().zip(args) { let Type::Int(from) = *self.m.part(self.values[i].ty) else { return Ok(None) }; let n = self.lanes(self.values[i].ty); wide.push(self.resize(a, from, 32, false, n)?); }
                let r = if core == "insert_bits" { self.s.make(op::BIT_INSERT, short, &wide) } else { self.s.make(if signed { op::S_BIT_EXTRACT } else { op::U_BIT_EXTRACT }, short, &wide) };
                self.resize(r, 32, w, false, lanes)?
            }
            "popcount" | "clz" | "ctz" | "reverse_bits" => {
                let one = |s: &mut Self, x: u32, core: &str| {
                    let most = s.count(31, 32, lanes);
                    match core { "popcount" => s.s.make(op::BIT_COUNT, short, &[x]), "reverse_bits" => s.s.make(op::BIT_REVERSE, short, &[x]), "clz" => { let a = s.s.ext(75, short, &[x]); s.make(op::I_SUB, short, most, a) } _ => s.s.ext(73, short, &[x]) }
                };
                let (thirty_two, zero, b) = (self.count(32, 32, lanes), self.count(0, 32, lanes), self.yes(lanes));
                if w == 64 {
                    let by = self.count(32, 64, lanes);
                    let high = self.make(op::SHIFT_RIGHT, long, x, by);
                    let (high, low) = (self.resize(high, 64, 32, false, lanes)?, self.resize(x, 64, 32, false, lanes)?);
                    let (h, l) = (one(self, high, core), one(self, low, core));
                    let r = match core {
                        "popcount" => self.make(op::I_ADD, short, h, l),
                        "reverse_bits" => { let (h, l) = (self.resize(h, 32, 64, false, lanes)?, self.resize(l, 32, 64, false, lanes)?); let l = self.make(op::SHIFT_LEFT, long, l, by); return Ok(Some(self.make(op::BIT_OR, long, l, h))); }
                        "clz" => { let (none, l) = (self.make(op::I_EQUAL, b, high, zero), self.make(op::I_ADD, short, l, thirty_two)); self.s.make(op::SELECT, short, &[none, l, h]) }
                        _ => {
                            let (none, h) = (self.make(op::I_EQUAL, b, low, zero), self.make(op::I_ADD, short, h, thirty_two));
                            let (nothing, all) = (self.make(op::I_EQUAL, b, high, zero), self.count(64, 32, lanes));
                            let h = self.s.make(op::SELECT, short, &[nothing, all, h]);
                            self.s.make(op::SELECT, short, &[none, h, l])
                        }
                    };
                    return Ok(Some(self.resize(r, 32, 64, false, lanes)?));
                }
                let (wide, rest) = (self.resize(x, w, 32, false, lanes)?, self.count(32 - w as u64, 32, lanes));
                let r = one(self, wide, core);
                let r = match core { "clz" if w < 32 => self.make(op::I_SUB, short, r, rest), "reverse_bits" if w < 32 => self.make(op::SHIFT_RIGHT, short, r, rest), "ctz" => { let (none, all) = (self.make(op::I_EQUAL, b, wide, zero), self.count(w as u64, 32, lanes)); self.s.make(op::SELECT, short, &[none, all, r]) } _ => r };
                self.resize(r, 32, w, false, lanes)?
            }
            _ => return Ok(None),
        }))
    }

    /// A layer, a side or a level, which can have 16 bits.
    fn index(&mut self, i: Id) -> Result<u32> { let Type::Int(w) = self.m.types[self.values[i].ty] else { fail!("a place in a texture that isn't whole") }; let x = self.v(i)?; self.resize(x, w, 32, false, 1) }

    /// `f`, `s`, `u`: real, with a sign, without.
    fn converted(&mut self, to: &str, from: &str, args: &[Id], ty: Option<Ty>) -> Result<u32> {
        let (x, t) = (self.v(args[0])?, self.of(ty)?);
        let Some(ty) = ty else { unreachable!() };
        let of = self.m.part(self.values[args[0]].ty).clone();
        Ok(match (to, from) {
            ("f", "f") => if self.s.type_of(x) == t { x } else { self.s.make(op::F_CONVERT, t, &[x]) },
            ("f", _) => self.to_real(x, of, ty, from == "s")?,
            (_, "f") => self.from_real(x, ty, to == "s")?,
            _ => { let (Type::Int(a), Type::Int(b)) = (of, self.m.part(ty).clone()) else { fail!("a conversion of something else") }; self.resize(x, a, b, from == "s", self.lanes(ty))? }
        })
    }

    fn fence(&mut self, flags: u32) { let (device, order) = (self.s.u32(1), self.s.u32(order(flags))); self.s.step(op::MEMORY_BARRIER, &[device, order]); }

    fn atomic(&mut self, what: &str, parts: &[&str], args: &[Id], ty: Option<Ty>) -> Result<Option<u32>> {
        let (signed, real) = (parts.contains(&"s"), parts.last().is_some_and(|t| t.starts_with('f')));
        let bits = match parts.last() { Some(&("i32" | "f32")) => 32, Some(&"i64") => { self.s.capabilities.insert(12); 64 } t => fail!("an atomic step on {t:?}") };
        let t = self.s.int(bits);
        let w = self.place(args[0])?;
        if let Where::Near(top, _) = w { if self.unit(top) * 8 != bits { fail!("group memory with atomic and smaller numbers"); } }
        let p = self.pointer(w, 0, t)?;
        let (scope, none) = (self.s.u32(if let Where::Near(..) = w { 2 } else { 1 }), self.s.u32(0));
        if what == "cmpxchg" {
            // The old value also goes where the expected one came from.
            let (e, new) = (self.place(args[1])?, self.v(args[2])?);
            let kind = self.m.intern(Type::Int(bits));
            let expected = self.read(e, 0, kind, bits / 8)?;
            let old = self.s.make(op::ATOMIC_COMPARE_EXCHANGE, t, &[p, scope, none, none, new, expected]);
            self.write(e, 0, old, kind, bits / 8)?;
            return Ok(Some(old));
        }
        if what == "load" { let x = self.s.make(op::ATOMIC_LOAD, t, &[p, scope, none]); let of = self.of(ty)?; return Ok(Some(self.cast(x, of))); }
        let x = self.v(args[1])?;
        let x = self.cast(x, t);
        if what == "store" { self.s.step(op::ATOMIC_STORE, &[p, scope, none, x]); return Ok(None); }
        let code = match (what, signed) {
            ("xchg" | "exchange", _) => op::ATOMIC_EXCHANGE,
            _ if real => fail!("{} isn't known", parts.join(".")),
            ("add", _) => op::ATOMIC_ADD, ("sub", _) => op::ATOMIC_SUB, ("and", _) => op::ATOMIC_AND, ("or", _) => op::ATOMIC_OR, ("xor", _) => op::ATOMIC_XOR,
            ("min", true) => op::ATOMIC_S_MIN, ("min", false) => op::ATOMIC_U_MIN, ("max", true) => op::ATOMIC_S_MAX, ("max", false) => op::ATOMIC_U_MAX,
            _ => fail!("{} isn't known", parts.join(".")),
        };
        let r = self.s.make(code, t, &[p, scope, none, x]);
        Ok(Some(match ty { Some(ty) => { let of = self.ty(ty)?; self.cast(r, of) } None => r }))
    }

    /// The threads that run together.
    fn simd(&mut self, what: &str, parts: &[&str], args: &[Id], ty: Option<Ty>) -> Result<u32> {
        let (t, all, scope) = (self.of(ty)?, self.all(args)?, self.s.u32(3));
        let signed = parts.contains(&"s");
        let real = args.first().is_some_and(|&a| matches!(self.m.part(self.values[a].ty), Type::Float(_)));
        self.s.capabilities.insert(61);
        let (how, core) = match what.strip_prefix("prefix_exclusive_") { Some(c) => (2, c), None => match what.strip_prefix("prefix_inclusive_") { Some(c) => (1, c), None => (0, what) } };
        let pick = |r: u32, s: u32, u: u32| if real { r } else if signed { s } else { u };
        let sum = match core { "sum" => pick(350, 349, 349), "product" => pick(352, 351, 351), "min" => pick(355, 353, 354), "max" => pick(358, 356, 357), "and" => 359, "or" => 360, "xor" => 361, _ => 0 };
        if sum != 0 { self.s.capabilities.insert(63); return Ok(self.s.make(sum, t, &[scope, how, all[0]])); }
        let code = match what {
            "is_first" => 333, "all" | "any" => { self.s.capabilities.insert(62); if what == "all" { 334 } else { 335 } }
            "broadcast_first" => { self.s.capabilities.insert(64); 338 }
            "broadcast" | "shuffle" => { self.s.capabilities.insert(65); 345 }
            "shuffle_up" => { self.s.capabilities.insert(66); 347 } "shuffle_down" => { self.s.capabilities.insert(66); 348 }
            "active_threads_mask" => {
                self.s.capabilities.insert(64);
                let (b, two, four) = (self.s.bool(), self.wholes(32, 2), self.wholes(32, 4));
                let yes = self.s.constant(op::TRUE, b, &[]);
                let m = self.s.make(339, four, &[scope, yes]);
                let m = self.s.make(op::SHUFFLE, two, &[m, m, 0, 1]);
                return Ok(self.cast(m, t));
            }
            _ => fail!("air.simd_{what} isn't known"),
        };
        let mut words = vec![scope];
        words.extend(&all);
        // The number of a thread has 16 bits in Metal.
        if let (345 | 347 | 348, Some(&n)) = (code, args.get(1)) { let Type::Int(w) = self.m.types[self.values[n].ty] else { fail!("a thread that isn't a number") }; words[2] = self.resize(all[1], w, 32, false, 1)?; }
        Ok(self.s.make(code, t, &words))
    }

    fn pack(&mut self, kind: &str, args: &[Id]) -> Result<u32> {
        let (ty, x) = (self.values[args[0]].ty, self.v(args[0])?);
        let (n, whole, real) = (self.lanes(ty), self.s.int(32), self.s.float(32));
        let wide = self.s.vector(real, n);
        let x = if self.s.type_of(x) == wide { x } else { self.s.make(op::F_CONVERT, wide, &[x]) };
        let same = match kind { "unorm4x8" => 55, "snorm4x8" => 54, "unorm2x16" => 57, "snorm2x16" => 56, _ => 0 };
        if same != 0 { return Ok(self.s.ext(same, whole, &[x])); }
        if kind == "unorm4x8.srgb" { let x = self.srgb(x, true); return Ok(self.s.ext(55, whole, &[x])); }
        if kind != "unorm.rgb10a2" { fail!("air.pack.{kind} isn't known"); }
        let (zero, one) = (self.s.f32(0.0), self.s.f32(1.0));
        let mut r = 0;
        for (i, bits) in [10u32, 10, 10, 2].into_iter().enumerate() {
            let c = self.s.make(op::EXTRACT, real, &[x, i as u32]);
            let c = self.s.ext(43, real, &[c, zero, one]);
            let most = self.s.f32(((1 << bits) - 1) as f32);
            let c = self.make(op::F_MUL, real, c, most);
            let c = self.s.ext(2, real, &[c]);
            let c = self.s.make(op::F_TO_U, whole, &[c]);
            let by = self.s.u32(i as u32 * 10);
            let c = self.make(op::SHIFT_LEFT, whole, c, by);
            r = if i == 0 { c } else { self.make(op::BIT_OR, whole, r, c) };
        }
        Ok(r)
    }
    fn unpack(&mut self, kind: &str, args: &[Id], ty: Option<Ty>) -> Result<u32> {
        let (x, t, whole, real) = (self.v(args[0])?, self.of(ty)?, self.s.int(32), self.s.float(32));
        let four = self.s.vector(real, 4);
        let two = self.s.vector(real, 2);
        let r = match kind {
            "unorm4x8" | "unorm4x8.srgb" => { let r = self.s.ext(64, four, &[x]); if kind.ends_with("srgb") { self.srgb(r, false) } else { r } }
            "snorm4x8" => self.s.ext(63, four, &[x]), "unorm2x16" => self.s.ext(61, two, &[x]), "snorm2x16" => self.s.ext(60, two, &[x]),
            "unorm.rgb10a2" => {
                let mut all = Vec::new();
                for (i, bits) in [10u32, 10, 10, 2].into_iter().enumerate() {
                    let (at, n) = (self.s.u32(i as u32 * 10), self.s.u32(bits));
                    let c = self.s.make(op::U_BIT_EXTRACT, whole, &[x, at, n]);
                    let c = self.s.make(op::U_TO_F, real, &[c]);
                    let most = self.s.f32(((1 << bits) - 1) as f32);
                    all.push(self.make(op::F_DIV, real, c, most));
                }
                self.s.make(op::COMPOSITE, four, &all)
            }
            _ => fail!("air.unpack.{kind} isn't known"),
        };
        Ok(if self.s.type_of(r) == t { r } else { self.s.make(op::F_CONVERT, t, &[r]) })
    }
    /// The curve of sRGB for the first three of four numbers, there or back.
    fn srgb(&mut self, x: u32, there: bool) -> u32 {
        let (real, b) = (self.s.float(32), self.yes(3));
        let (three, four) = (self.s.vector(real, 3), self.s.vector(real, 4));
        let mut k = |v: f32| { let c = self.s.f32(v); self.splat(c, 3) };
        let (edge, line, power, a, c) = if there { (k(0.0031308), k(12.92), k(1.0 / 2.4), k(1.055), k(0.055)) } else { (k(0.04045), k(1.0 / 12.92), k(2.4), k(1.055), k(0.055)) };
        let v = self.s.make(op::SHUFFLE, three, &[x, x, 0, 1, 2]);
        let straight = self.make(op::F_MUL, three, v, line);
        let curve = if there { let p = self.s.ext(26, three, &[v, power]); let p = self.make(op::F_MUL, three, p, a); self.make(op::F_SUB, three, p, c) } else { let p = self.make(op::F_ADD, three, v, c); let p = self.make(op::F_DIV, three, p, a); self.s.ext(26, three, &[p, power]) };
        let small = self.make(op::F_ORD_LESS_EQUAL, b, v, edge);
        let r = self.s.make(op::SELECT, three, &[small, straight, curve]);
        self.s.make(op::SHUFFLE, four, &[r, x, 0, 1, 2, 6])
    }

    // --- Textures ---

    fn image_type(&mut self, t: Texture) -> u32 {
        let of = match t.numbers { Numbers::Float => self.s.float(32), Numbers::Uint => self.s.int(32), Numbers::Int => self.s.ty(op::TYPE_INT, &[32, 1]) };
        let (dim, sampled, storage) = match t.dim { Dim::Line => (0, 43, 44), Dim::Flat => (1, 1, 1), Dim::Solid => (2, 1, 1), Dim::Cube => (3, if t.layers { 45 } else { 1 }, if t.layers { 34 } else { 1 }), Dim::Buffer => (5, 46, 47) };
        self.s.capabilities.insert(if t.storage { storage } else { sampled });
        if t.storage { self.s.capabilities.extend([55, 56]); if t.samples { self.s.capabilities.insert(27); } }
        self.s.ty(op::TYPE_IMAGE, &[of, dim, 0, t.layers as u32, t.samples as u32, 1 + t.storage as u32, 0])
    }
    /// A texture or sampler from a binding or, without one, by its number in an argument buffer.
    fn bound(&mut self, i: Id, binding: Option<Binding>, ty: u32, kind: u32) -> Result<u32> {
        let Some(b) = binding else {
            let (number, whole) = (self.v(i)?, self.s.int(32));
            if self.s.type_of(number) == whole { fail!("a texture that isn't one"); }
            let list = match self.bound.get(&(u32::MAX, ty)) { Some(&v) => v, None => {
                let list = self.s.ty(op::TYPE_RUNTIME_ARRAY, &[ty]);
                let v = self.s.global(place::CONSTANT, list);
                self.found.listed = true;
                self.s.decorate(v, 34, &[2]); self.s.decorate(v, 33, &[kind]);
                self.bound.insert((u32::MAX, ty), v);
                v
            } };
            self.s.capabilities.extend([5301, 5302, if kind == 1 { 5309 } else { 5307 }]);
            let n = self.s.make(op::U_CONVERT, whole, &[number]);
            self.s.decorate(n, 5300, &[]);
            let p = self.s.pointer(place::CONSTANT, ty);
            let p = self.s.make(op::ACCESS_CHAIN, p, &[list, n]);
            self.s.decorate(p, 5300, &[]);
            let x = self.s.make(op::LOAD, ty, &[p]);
            self.s.decorate(x, 5300, &[]);
            return Ok(x);
        };
        let n = self.binding(b);
        let v = match self.bound.get(&(n, 0)) { Some(&v) => v, None => {
            let v = self.s.global(place::CONSTANT, ty);
            self.bind(v, n);
            // Other threads and later steps have to see what is written.
            if kind == 1 { self.s.decorate(v, 23, &[]); }
            self.bound.insert((n, 0), v);
            v
        } };
        Ok(self.s.load(v))
    }
    fn image(&mut self, i: Id, guess: Texture) -> Result<(u32, u32, Texture)> {
        let (binding, t) = match self.handles.get(&i) { Some(&Handle::Texture(slot, texture)) => (Some(Binding::Texture { slot, texture }), texture), None => (None, guess), Some(h) => fail!("{h:?} as a texture") };
        let ty = self.image_type(t);
        Ok((self.bound(i, binding, ty, t.storage as u32)?, ty, t))
    }
    /// The bits of a sampler that is written in the shader.
    fn fixed(&self, i: Id) -> Option<u64> {
        match &self.values.get(i)?.what {
            What::Global(n) if self.samplers.contains(n) => { let mut c = self.m.globals[*n].start?; loop { match &self.m.values.get(c)?.what { What::Constant(Constant::Bits(b) | Constant::Data(b)) => return b.first().copied(), What::Constant(Constant::List(l)) => c = *l.first()?, _ => return None } } }
            What::Constant(Constant::Cast(b) | Constant::Place { base: b, .. }) => self.fixed(*b),
            _ => None,
        }
    }

    /// The names say what to do and with which shape of texture. The values: texture, sampler, 1 for depth, coordinates, layer, value to compare with, then the ways to choose the level, or an offset.
    fn textures(&mut self, name: &str, parts: &[&str], args: &[Id], ty: Option<Ty>) -> Result<Option<u32>> {
        let Some((what, shape)) = name.split_once("_texture").or_else(|| name.split_once("_depth")) else { fail!("air.{name} isn't known") };
        let depth = !name.contains("_texture");
        let (shape, slopes) = match shape.strip_suffix("_grad") { Some(s) => (s, true), None => (shape, false) };
        let numbers = if parts.contains(&"s") { Numbers::Int } else if parts.contains(&"u") { Numbers::Uint } else { Numbers::Float };
        let (image, kind, t) = self.image(args[0], dim(shape, numbers, what == "write")?)?;
        let (real, whole) = (self.s.float(32), self.s.int(32));
        let mut rest = args[1..].iter().copied();
        let mut next = || rest.next().ok_or_else(|| format!("air.{name} with too few values"));
        let of = match t.numbers { Numbers::Float => real, Numbers::Uint => whole, Numbers::Int => self.s.ty(op::TYPE_INT, &[32, 1]) };
        let four = self.s.vector(of, 4);
        let cube = t.dim == Dim::Cube;
        if let Some(size) = what.strip_prefix("get_") {
            self.s.capabilities.insert(50);
            let t32 = self.of(ty)?;
            if size == "num_samples" { return Ok(Some(self.s.make(op::QUERY_SAMPLES, t32, &[image]))); }
            if size == "num_mip_levels" { return Ok(Some(if t.storage { self.s.u32(1) } else { self.s.make(op::QUERY_LEVELS, t32, &[image]) })); }
            let n = match t.dim { Dim::Line | Dim::Buffer => 1, Dim::Flat | Dim::Cube => 2, Dim::Solid => 3 };
            let part = match size { "width" => 0, "height" => 1, "depth" => 2, "array_size" => n, _ => fail!("air.{name} isn't known") };
            let count = n + t.layers as u32;
            if part >= count { fail!("air.{name} of {t:?}"); }
            let level = match rest.next() { Some(l) => self.index(l)?, None => self.s.u32(0) };
            let all = self.wholes(32, count);
            let all = if t.storage || t.samples || t.dim == Dim::Buffer { self.s.make(op::QUERY_SIZE, all, &[image]) } else { self.s.make(op::QUERY_SIZE_LOD, all, &[image, level]) };
            return Ok(Some(if count == 1 { all } else { self.s.make(op::EXTRACT, t32, &[all, part]) }));
        }
        if what == "read" || what == "write" {
            if depth { next()?; }
            let i = next()?;
            let (n, Type::Int(w)) = (self.lanes(self.values[i].ty), self.m.part(self.values[i].ty).clone()) else { fail!("air.{name} at a place that isn't whole") };
            let at = self.v(i)?;
            let mut at = self.resize(at, w, 32, false, n)?;
            let mut more = Vec::new();
            if cube { let f = next()?; more.push(self.index(f)?); }
            if t.layers { let l = next()?; let l = self.index(l)?; if cube { let six = self.s.u32(6); let l = self.make(op::I_MUL, whole, l, six); let f = more[0]; more[0] = self.make(op::I_ADD, whole, f, l); } else { more.push(l); } }
            if !more.is_empty() { let v = self.wholes(32, n + 1); at = self.s.make(op::COMPOSITE, v, &[at, more[0]]); }
            if what == "write" {
                let i = next()?;
                let x = self.v(i)?;
                let x = match self.m.part(self.values[i].ty).clone() { Type::Float(32) => x, Type::Float(_) => self.s.make(op::F_CONVERT, four, &[x]), Type::Int(w) => { let x = self.resize(x, w, 32, t.numbers == Numbers::Int, 4)?; self.cast(x, four) } x => fail!("a texture with {x:?}") };
                if t.dim != Dim::Buffer { let l = next()?; if self.number(l) != Some(0) { fail!("writing into a smaller level of a texture"); } }
                if !t.storage { fail!("writing into a texture that is only read"); }
                self.s.step(op::IMAGE_WRITE, &[image, at, x]);
                return Ok(None);
            }
            let x = if t.storage { if t.samples { let s = next()?; let s = self.index(s)?; self.s.make(op::IMAGE_READ, four, &[image, at, 0x40, s]) } else { self.s.make(op::IMAGE_READ, four, &[image, at]) } }
                else if cube { fail!("reading single points of a cube") }
                else if t.dim == Dim::Buffer { self.s.make(op::FETCH, four, &[image, at]) }
                else { let l = next()?; let l = self.index(l)?; self.s.make(op::FETCH, four, &[image, at, if t.samples { 0x40 } else { 2 }, l]) };
            return self.texel(x, four, ty).map(Some);
        }

        let compare = what.contains("compare");
        let sampler = next()?;
        let handle = self.handles.get(&sampler).copied();
        let bits = self.fixed(sampler);
        let binding = match (handle, bits) { (_, Some(bits)) => Some(Binding::Fixed { bits, compare }), (Some(Handle::Sampler(slot)), _) => Some(Binding::Sampler { slot, compare }), (None, _) => None, (Some(h), _) => fail!("{h:?} as a sampler") };
        let st = self.s.ty(op::TYPE_SAMPLER, &[]);
        let s = self.bound(sampler, binding, st, 2)?;
        let joined = self.s.ty(op::TYPE_SAMPLED_IMAGE, &[kind]);
        if depth { next()?; }
        let i = next()?;
        let n = self.lanes(self.values[i].ty);
        let flat = self.s.vector(real, n);
        let mut at = self.v(i)?;
        if bits.is_some_and(|b| b & 0x8000 != 0) {
            // Coordinates in pixels: Vulkan's own way for them allows hardly anything else.
            self.s.capabilities.insert(50);
            let count = n + t.layers as u32;
            let (all, zero) = (self.wholes(32, count), self.s.u32(0));
            let size = self.s.make(op::QUERY_SIZE_LOD, all, &[image, zero]);
            let size = if count == n { size } else if n == 1 { self.s.make(op::EXTRACT, whole, &[size, 0]) } else { let v = self.wholes(32, n); self.s.make(op::SHUFFLE, v, &[&[size, size], &[0, 1, 2][..n as usize]].concat()) };
            let size = self.s.make(op::U_TO_F, flat, &[size]);
            at = self.make(op::F_DIV, flat, at, size);
        }
        if t.layers { let l = next()?; let l = self.index(l)?; let l = self.s.make(op::U_TO_F, real, &[l]); let v = self.s.vector(real, n + 1); at = self.s.make(op::COMPOSITE, v, &[at, l]); }
        let both = self.s.make(op::SAMPLED_IMAGE, joined, &[image, s]);
        if handle.is_none() && bits.is_none() || !self.handles.contains_key(&args[0]) { self.s.decorate(both, 5300, &[]); }
        if what.starts_with("calculate_") {
            if self.found.stage != Stage::Fragment { fail!("air.{name} outside of a fragment shader"); }
            self.s.capabilities.insert(50);
            let two = self.s.vector(real, 2);
            let flat = if t.layers { self.v(i)? } else { at };
            let r = self.s.make(op::QUERY_LOD, two, &[both, flat]);
            return Ok(Some(self.s.make(op::EXTRACT, real, &[r, what.contains("unclamped") as u32])));
        }
        let reference = if compare { let r = next()?; Some(self.v(r)?) } else { None };
        // Each choice has a bit, and their values follow in the order of the bits.
        let mut choices: Vec<(u32, Vec<u32>)> = Vec::new();
        let slopes = if slopes { let (x, y, least) = (next()?, next()?, next()?); Some((self.v(x)?, self.v(y)?, least)) } else { None };
        if !cube {
            let (is, by) = (next()?, next()?);
            let none = self.number(is) == Some(0) || matches!(self.values[by].what, What::Constant(Constant::Null | Constant::Undefined));
            if !none {
                if self.number(is).is_none() { fail!("an offset that isn't always used"); }
                let fixed: Option<Vec<i64>> = match &self.values[by].what { What::Constant(Constant::Data(d)) => Some(d.iter().map(|&k| k as i64).collect()), What::Constant(Constant::List(l)) => l.iter().map(|&i| self.number(i)).collect(), _ => self.number(by).map(|k| vec![k]) };
                // With a sign, or -1 would be a step of 4294967295.
                if let Some(by) = fixed {
                    let one = self.s.ty(op::TYPE_INT, &[32, 1]);
                    let all: Vec<u32> = by.iter().map(|&k| self.s.constant(op::CONSTANT, one, &[k as u32])).collect();
                    let two = self.s.vector(one, all.len() as u32);
                    choices.push((8, vec![if all.len() == 1 { all[0] } else { self.s.constant(op::COMPOSITE_CONSTANT, two, &all) }]));
                }
                else if what.starts_with("gather") { self.s.capabilities.insert(25); let x = self.v(by)?; choices.push((0x10, vec![x])); }
                else { fail!("an offset that isn't fixed"); }
            }
        }
        let gather = what.starts_with("gather");
        let mut explicit = slopes.is_some();
        let mut part = 0;
        if gather {
            let left: Vec<Id> = rest.collect();
            if left.len() > 1 { let Some(c) = self.number(left[0]) else { fail!("a part of a texture that isn't fixed") }; part = c as u32; }
        } else {
            let least = if let Some((x, y, least)) = slopes { choices.push((4, vec![x, y])); least } else {
                let (is, level, least) = (next()?, next()?, next()?);
                let zero = matches!(self.values[level].what, What::Constant(Constant::Null));
                match self.number(is) {
                    Some(0) if self.found.stage == Stage::Fragment => if !zero { let x = self.v(level)?; choices.push((1, vec![x])); },
                    Some(_) => { explicit = true; let x = if self.number(is) == Some(0) && zero { self.s.f32(0.0) } else { self.v(level)? }; choices.push((2, vec![x])); }
                    None => fail!("a level that isn't always given"),
                }
                least
            };
            // shortcut: Vulkan can't limit the level where it is given, so Metal's limit is left out there. Add it if a program shows textures that are too sharp.
            if !matches!(self.values[least].what, What::Constant(Constant::Null)) && (!explicit || slopes.is_some()) { self.s.capabilities.insert(42); let x = self.v(least)?; choices.push((0x80, vec![x])); }
        }
        choices.sort();
        let mut words = vec![both, at];
        if let Some(r) = reference { words.push(r); } else if gather { words.push(self.s.u32(part)); }
        if !choices.is_empty() { words.push(choices.iter().map(|c| c.0).sum()); words.extend(choices.iter().flat_map(|c| &c.1)); }
        let code = match (gather, compare, explicit) { (true, false, _) => op::GATHER, (true, true, _) => op::DREF_GATHER, (_, false, false) => op::SAMPLE, (_, false, true) => op::SAMPLE_LOD, (_, true, false) => op::SAMPLE_DREF, (_, true, true) => op::SAMPLE_DREF_LOD };
        let of = if compare && !gather { real } else { four };
        let x = self.s.make(code, of, &words);
        self.texel(x, of, ty).map(Some)
    }

    /// What Metal gets from a texture: the numbers, and a byte that says whether they are there.
    fn texel(&mut self, x: u32, of: u32, ty: Option<Ty>) -> Result<u32> {
        let Some(ty) = ty else { fail!("a texture without a result") };
        let Type::Struct { fields, .. } = self.m.types[ty].clone() else { fail!("a texture's result as {:?}", self.m.types[ty]) };
        let (Some(&want), 2) = (fields.first(), fields.len()) else { fail!("a texture's result with {} parts", fields.len()) };
        let (real, t) = (self.s.float(32), self.ty(want)?);
        let x = if self.lanes(want) == 1 && of != real { self.s.make(op::EXTRACT, real, &[x, 0]) } else { x };
        let x = match *self.m.part(want) { Type::Float(32) => x, Type::Float(_) => self.s.make(op::F_CONVERT, t, &[x]), Type::Int(32) => self.cast(x, t), Type::Int(8 | 16) => self.s.make(op::S_CONVERT, t, &[x]), _ => fail!("a texture's result as {:?}", self.m.types[want]) };
        let (there, whole) = (self.ty(fields[1])?, self.ty(ty)?);
        let one = self.s.constant(op::CONSTANT, there, &[1]);
        Ok(self.s.make(op::COMPOSITE, whole, &[x, one]))
    }
}

/// Metal's flags for a barrier (1 buffers, 2 group memory, 4 textures) as SPIR-V's: everything before is seen by everything after.
fn order(flags: u32) -> u32 { let what = (flags & 1) * 0x40 | (flags >> 1 & 1) * 0x100 | (flags >> 2 & 1) * 0x800; if what == 0 { 0 } else { what | 8 } }
