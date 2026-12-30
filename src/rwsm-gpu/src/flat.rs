//! Puts everything that a shader calls into the shader's own function: SPIR-V can't hand pointers into a shader's own memory to a function.
use crate::module::{Constant, Function, Id, Module, Op, Step, Type, Value, What};
use crate::{fail, Result};
use std::collections::HashMap;

/// Most steps and values of one shader. More is a mistake or an attack.
const MOST: usize = 1 << 20;
/// Deepest calls. Metal has no recursion.
const DEEPEST: usize = 64;

struct Flat<'a> { m: &'a Module, values: Vec<Value>, blocks: Vec<Vec<Step>>, steps: usize }

pub fn flatten(m: &Module, main: usize) -> Result<Function> {
    let f = &m.functions[main];
    let mut all = Flat { m, values: f.values.clone(), blocks: vec![], steps: 0 };
    all.paste(f, (0..f.values.len()).collect(), 0)?;
    from_rooms(m, &all.values, &mut all.blocks);
    take_apart(&mut all.blocks);
    Ok(Function { name: f.name.clone(), ty: f.ty, values: all.values, arguments: f.arguments.clone(), blocks: all.blocks })
}

/// Where an address leads: the room and the steps into it. A step that isn't fixed is None.
type Way = (Id, Vec<Option<u64>>);

/// A texture that a shader puts into its own memory and loads again is used directly: SPIR-V can't store one. Only where it is put there once and nothing else can reach it.
fn from_rooms(m: &Module, values: &[Value], blocks: &mut [Vec<Step>]) {
    let made: HashMap<Id, &Op> = blocks.iter().flatten().filter_map(|s| Some((s.result?, &s.op))).collect();
    let fixed = |i: Id| match &values[i].what { What::Constant(Constant::Null) => Some(0), What::Constant(Constant::Bits(b)) if b.len() == 1 => Some(b[0]), _ => None };
    fn way(made: &HashMap<Id, &Op>, fixed: &dyn Fn(Id) -> Option<u64>, i: Id, depth: usize) -> Option<Way> {
        match made.get(&i)? {
            Op::Room { .. } => Some((i, vec![])),
            Op::Place { base, steps, .. } if depth > 0 && steps.first().is_some_and(|&s| fixed(s) == Some(0)) => { let (room, mut w) = way(made, fixed, *base, depth - 1)?; w.extend(steps[1..].iter().map(|&s| fixed(s))); Some((room, w)) }
            _ => None,
        }
    }
    let way = |i: Id| way(&made, &fixed, i, 16);
    let pointer = |i: Id| matches!(m.types[values[i].ty], Type::Pointer(1 | 2));
    let quiet = |f: Id| matches!(values[f].what, What::Function(n) if m.functions[n].name.starts_with("llvm.lifetime."));
    // Each access to a room: its way, what is stored, what is loaded. And the rooms that something else reaches.
    let (mut uses, mut open): (Vec<(Way, Option<Id>, Option<Id>)>, Vec<Id>) = Default::default();
    for s in blocks.iter().flatten() {
        let mut other = match &s.op {
            Op::Load { from, .. } => { if let Some(w) = way(*from) { uses.push((w, None, s.result)); } vec![] }
            Op::Store { to, value, .. } => { if let Some(w) = way(*to) { uses.push((w, Some(*value), None)); } vec![*value] }
            Op::Place { .. } if s.result.is_some_and(|r| way(r).is_some()) => vec![],
            Op::Call(f, _) if quiet(*f) => vec![],
            Op::Phi(from) => from.iter().map(|f| f.0).collect(),
            o => o.uses(),
        };
        other.retain(|&i| way(i).is_some());
        open.extend(other.into_iter().filter_map(|i| Some(way(i)?.0)));
    }
    let mut new: HashMap<Id, Id> = HashMap::new();
    let mut gone: Vec<Way> = vec![];
    for (w, value, _) in &uses {
        let Some(value) = *value else { continue };
        if !pointer(value) || !matches!(values[value].what, What::Argument(_) | What::Global(_)) || open.contains(&w.0) { continue; }
        // Everything that could touch the same place.
        let near: Vec<_> = uses.iter().filter(|(o, ..)| o.0 == w.0 && o.1.iter().zip(&w.1).all(|(a, b)| a.is_none() || b.is_none() || a == b)).collect();
        if near.iter().any(|(o, stored, loaded)| o != w || stored.is_some_and(|v| v != value) || loaded.is_some_and(|l| !pointer(l))) { continue; }
        new.extend(near.iter().filter_map(|u| Some((u.2?, value))));
        gone.push(w.clone());
    }
    if gone.is_empty() { return; }
    let ways: Vec<Vec<bool>> = blocks.iter().map(|b| b.iter().map(|s| match &s.op { Op::Load { from: i, .. } | Op::Store { to: i, .. } => way(*i).is_some_and(|w| gone.contains(&w)), _ => false }).collect()).collect();
    for (b, gone) in blocks.iter_mut().zip(ways) {
        let mut gone = gone.into_iter();
        b.retain(|_| !gone.next().unwrap());
        for s in b { s.op.rename(&|i| new.get(&i).copied().unwrap_or(i)); }
    }
}

/// What is taken out of a struct that was put together here is the value that was put in. CoreImage's shaders hand textures around in structs, which SPIR-V can't.
fn take_apart(blocks: &mut [Vec<Step>]) {
    let packs = |op: &Op| matches!(op, Op::Field(..) | Op::SetField(..) | Op::Copy(_)) || matches!(op, Op::Phi(f) if f.len() == 1);
    let made: HashMap<Id, Op> = blocks.iter().flatten().filter(|s| packs(&s.op)).filter_map(|s| Some((s.result?, s.op.clone()))).collect();
    let source = |i: Id| {
        let (mut v, mut way, mut best) = (i, vec![], i);
        // A real struct isn't that deep.
        for _ in 0..200 {
            v = match made.get(&v) {
                Some(Op::Copy(x)) => *x,
                Some(Op::Phi(from)) => from[0].0,
                Some(Op::Field(of, at)) => { way.splice(0..0, at.iter().copied()); *of }
                Some(Op::SetField(_, x, at)) if way.starts_with(at) => { way.drain(..at.len()); *x }
                Some(Op::SetField(of, _, at)) if !at.starts_with(&way) => *of,
                _ => break,
            };
            if way.is_empty() { best = v; }
        }
        best
    };
    let new: HashMap<Id, Id> = made.keys().map(|&i| (i, source(i))).collect();
    let mut used: HashMap<Id, usize> = HashMap::new();
    let all = |op: &Op| -> Vec<Id> { if let Op::Phi(f) = op { f.iter().map(|f| f.0).collect() } else { op.uses() } };
    for s in blocks.iter_mut().flatten() { s.op.rename(&|i| new.get(&i).copied().unwrap_or(i)); for i in all(&s.op) { *used.entry(i).or_default() += 1; } }
    loop {
        let before = used.len();
        for b in blocks.iter_mut().rev() {
            let mut n = b.len();
            while n > 0 {
                n -= 1;
                if packs(&b[n].op) && b[n].result.is_some_and(|r| !used.contains_key(&r)) { for i in all(&b.remove(n).op) { if let Some(u) = used.get_mut(&i) { *u -= 1; if *u == 0 { used.remove(&i); } } } }
            }
        }
        if used.len() == before { return; }
    }
}

impl<'a> Flat<'a> {
    /// Adds the blocks of a function, whose values have the numbers `new` here. Returns what it returns and from which blocks; those have no last step yet.
    fn paste(&mut self, f: &Function, new: Vec<Id>, depth: usize) -> Result<Vec<(Option<Id>, usize)>> {
        if depth > DEEPEST { fail!("a function that calls itself"); }
        let (first, count, mut returned) = (self.blocks.len(), f.blocks.len(), Vec::new());
        self.blocks.resize(first + count, vec![]);
        // A call splits a block. These are the blocks' last parts.
        let mut last: Vec<usize> = (first..first + count).collect();
        for (b, steps) in f.blocks.iter().enumerate() {
            let mut at = first + b;
            for s in steps {
                self.steps += 1;
                if self.steps > MOST || self.values.len() > MOST { fail!("a shader that is too long"); }
                let mut s = s.clone();
                s.op.rename(&|i| new[i]);
                s.result = s.result.map(|r| new[r]);
                s.op.next_mut().into_iter().for_each(|b| *b += first);
                match &s.op {
                    Op::Call(to, args) if self.content(*to).is_some() => {
                        let Some(inner) = self.content(*to) else { unreachable!() };
                        let names = self.names(inner, args)?;
                        let start = self.blocks.len();
                        self.blocks[at].push(Step { op: Op::Jump(start), result: None, exact: false });
                        let back = self.paste(inner, names, depth + 1)?;
                        at = self.blocks.len();
                        self.blocks.push(vec![]);
                        for (_, b) in &back { self.blocks[*b].push(Step { op: Op::Jump(at), result: None, exact: false }); }
                        if let Some(r) = s.result { self.blocks[at].push(Step { op: Op::Phi(back.iter().filter_map(|(v, b)| Some(((*v)?, *b))).collect()), result: Some(r), exact: false }); }
                    }
                    Op::Return(v) if depth > 0 => returned.push((*v, at)),
                    _ => self.blocks[at].push(s),
                }
            }
            last[b] = at;
        }
        for b in first..first + count { for s in &mut self.blocks[b] { if let Op::Phi(from) = &mut s.op { from.iter_mut().for_each(|f| f.1 = last[f.1]); } } }
        Ok(returned)
    }

    /// The function behind a value, if it isn't only declared.
    fn content(&self, f: Id) -> Option<&'a Function> { let m = self.m; match m.values.get(f)?.what { What::Function(n) => Some(&m.functions[n]).filter(|f| !f.blocks.is_empty()), _ => None } }

    /// The numbers here of a called function's values. The module's own keep theirs.
    fn names(&mut self, f: &Function, args: &[Id]) -> Result<Vec<Id>> {
        let own = self.m.values.len();
        let mut names: Vec<Id> = (0..own).collect();
        let mut next = self.values.len();
        for v in &f.values[own..] {
            if let What::Argument(n) = v.what { let Some(&a) = args.get(n) else { fail!("a call with too few values") }; names.push(a); } else { names.push(next); next += 1; }
        }
        for v in &f.values[own..] {
            let mut v = v.clone();
            match &mut v.what {
                What::Argument(_) => continue,
                What::Constant(Constant::List(l)) => l.iter_mut().for_each(|i| *i = names.get(*i).copied().unwrap_or(0)),
                What::Constant(Constant::Cast(i)) => *i = names.get(*i).copied().unwrap_or(0),
                What::Constant(Constant::Place { base, steps, .. }) => [base].into_iter().chain(steps).for_each(|i| *i = names.get(*i).copied().unwrap_or(0)),
                _ => {}
            }
            self.values.push(v);
        }
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_textures_out_of_rooms() {
        // 0 is a texture, 1 a number's address, 2 to 4 the numbers 0, 1 and one that isn't fixed. 5 is the room: { { texture }, [numbers] }.
        let mut m = Module::default();
        m.types = vec![Type::Pointer(1), Type::Int(32), Type::Pointer(0)];
        let value = |ty, what| Value { ty, what };
        let bits = |n| What::Constant(Constant::Bits(vec![n]));
        let mut v = vec![value(0, What::Argument(0)), value(1, What::Argument(1)), value(1, bits(0)), value(1, bits(1)), value(1, What::Result), value(2, What::Result)];
        v.extend([value(2, What::Result), value(2, What::Result), value(0, What::Result), value(1, What::Result), value(1, What::Result)]);
        let step = |op, r| Step { op, result: r, exact: false };
        let place = |steps: &[Id], r| step(Op::Place { of: 1, base: 5, steps: steps.to_vec() }, Some(r));
        let good = vec![
            step(Op::Room { of: 1, count: 3 }, Some(5)), place(&[2, 2, 2], 6), step(Op::Store { to: 6, value: 0, align: 8 }, None),
            place(&[2, 3, 4], 7), step(Op::Store { to: 7, value: 1, align: 4 }, None), step(Op::Load { from: 6, align: 8 }, Some(8)), step(Op::Call(3, vec![8]), Some(9)),
        ];
        let run = |b: &[Step]| { let mut b = vec![b.to_vec()]; from_rooms(&m, &v, &mut b); b.remove(0) };
        let new = run(&good);
        assert_eq!((new.len(), &new.last().unwrap().op), (5, &Op::Call(3, vec![0])));
        // Not where a step that isn't fixed can lead there, where the room is handed on, or where a second texture is put there.
        let mut bad = [good.clone(), good.clone(), good.clone()];
        bad[0][3] = place(&[2, 4], 7);
        bad[1].push(step(Op::Call(3, vec![5]), Some(10)));
        bad[2].insert(5, step(Op::Store { to: 6, value: 8, align: 8 }, None));
        for b in bad { assert_eq!(run(&b), b); }
    }

    #[test]
    fn takes_structs_apart() {
        let step = |op, r| Step { op, result: Some(r), exact: false };
        // 1 is a texture, 2 a sampler: { { 1 }, { 2 } } comes back from a call, then its first part is taken out in two steps. Field 2 was never set here.
        let mut b = vec![
            vec![step(Op::SetField(0, 1, vec![0, 0]), 10), step(Op::SetField(10, 2, vec![1, 0]), 11), Step { op: Op::Jump(1), result: None, exact: false }],
            vec![step(Op::Phi(vec![(11, 0)]), 12), step(Op::Field(12, vec![0]), 13), step(Op::Field(13, vec![0]), 14), step(Op::Field(12, vec![2]), 15), step(Op::Call(3, vec![14, 15]), 16)],
        ];
        take_apart(&mut b);
        assert_eq!(b[1].last().unwrap().op, Op::Call(3, vec![1, 15]));
        assert!(!b.iter().flatten().any(|s| matches!(s.result, Some(13 | 14))));
        // A part that is a whole struct stays one, and a choice between two values stays a choice.
        let mut c = vec![vec![step(Op::SetField(0, 1, vec![0, 0]), 10), step(Op::Field(10, vec![0]), 11), step(Op::Phi(vec![(11, 0), (5, 1)]), 12), step(Op::Negate(12), 13)]];
        let before = c.clone();
        take_apart(&mut c);
        assert_eq!(c, before);
    }
}
