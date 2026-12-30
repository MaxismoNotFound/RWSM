//! Turns a function's blocks, which can jump anywhere, into nested ifs, switches and loops: SPIR-V only has those.
//! The nesting comes from which block every way to another one leads through (Ramsey, "Beyond Relooper", 2022): a block that several ways lead to is placed after everything that can lead to it, and reaching it means leaving what is around.
//! SPIR-V only lets a jump leave the innermost construct, or everything up to the innermost switch or loop. So each place to leave to gets the weakest construct that its jumps can leave; a jump out of several loops sets a flag and is continued behind each.
use crate::{fail, Result};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// A block's steps without its last one.
    Steps(usize),
    /// Goes from one block to another that follows here directly: only the values for its phis.
    Enter(usize, usize),
    /// Goes from one block to the start of a loop around this or to the end of an `Until` around this. Nothing follows a jump.
    Jump(usize, usize),
    /// The block's last step: it leaves the shader.
    End(usize),
    /// Two ways on, by the block's last step.
    If(usize, Vec<Node>, Vec<Node>),
    /// The ways of the block's last step, each with the block it leads to.
    Switch(usize, Vec<(usize, Vec<Node>)>),
    /// Everything that can lead to the block, which follows behind it.
    Until(usize, Kind, Vec<Node>),
    /// The loop that starts with the block. `out`: jumps that leave it to somewhere else than the `Until` right around it.
    Loop(usize, Vec<usize>, Vec<Node>),
}
/// How an `Until` is made: by the if, switch or loop at its end, whose own end is the same place; by a switch with one way; by a loop that runs once (with the jumps that leave further).
#[derive(Clone, Debug, PartialEq)]
pub enum Kind { Joined, Switch, Once(Vec<usize>) }

pub struct Tree { pub nodes: Vec<Node>, /// Some jump leaves several loops: a block's values can then reach blocks that it isn't on every way to.
    pub flags: bool }

/// Most blocks. The nesting can be as deep as their number, and so are the calls in here.
const MOST: usize = 20_000;

struct Flow { next: Vec<Vec<usize>>, order: Vec<usize>, /// For each block the blocks to place behind it, and behind the loop that it starts.
    behind: Vec<Vec<usize>>, outside: Vec<Vec<usize>>, starts: Vec<bool>, placed: Vec<bool> }

/// `next`: where each block can go to. The first block is 0.
pub fn build(next: Vec<Vec<usize>>) -> Result<Tree> {
    let n = next.len();
    if n > MOST { fail!("{n} blocks"); }
    // The order in which each block comes after all that lead to it, except for the ways back in loops.
    let (mut seen, mut last, mut stack) = (vec![false; n], Vec::new(), vec![(0, 0)]);
    seen[0] = true;
    while let Some((b, i)) = stack.pop() {
        if let Some(&to) = next[b].get(i) { stack.push((b, i + 1)); if !seen[to] { seen[to] = true; stack.push((to, 0)); } } else { last.push(b); }
    }
    last.reverse();
    let mut order = vec![usize::MAX; n];
    for (i, &b) in last.iter().enumerate() { order[b] = i; }
    let mut from = vec![Vec::new(); n];
    for &b in &last { for &to in &next[b] { if !from[to].contains(&b) { from[to].push(b); } } }

    // For each block the last one that every way to it leads through (Cooper, Harvey, Kennedy).
    let mut above = vec![usize::MAX; n];
    above[0] = 0;
    let common = |above: &[usize], mut a: usize, mut b: usize| { while a != b { while order[a] > order[b] { a = above[a]; } while order[b] > order[a] { b = above[b]; } } a };
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &last[1..] {
            let new = from[b].iter().copied().filter(|&p| above[p] != usize::MAX).reduce(|x, y| common(&above, x, y)).unwrap_or(0);
            if above[b] != new { above[b] = new; changed = true; }
        }
    }
    let through = |top: usize, mut b: usize| { while order[b] > order[top] { b = above[b]; } b == top };

    // Loops: the blocks from which a way leads back to the start without leaving through it.
    let mut loops: Vec<(usize, BTreeSet<usize>)> = Vec::new();
    for &start in &last {
        let back: Vec<usize> = from[start].iter().copied().filter(|&b| order[b] >= order[start]).collect();
        if back.is_empty() { continue; }
        if back.iter().any(|&b| !through(start, b)) { fail!("a loop with several starts"); }
        let (mut inside, mut todo) = (BTreeSet::from([start]), back);
        while let Some(b) = todo.pop() { if inside.insert(b) { todo.extend(&from[b]); } }
        loops.push((start, inside));   // outer loops first
    }

    let mut f = Flow { order, behind: vec![vec![]; n], outside: vec![vec![]; n], starts: vec![false; n], placed: vec![false; n], next };
    for l in &loops { f.starts[l.0] = true; }
    for &b in &last[1..] {
        let forward = from[b].iter().filter(|&&p| f.order[p] < f.order[b]).count();
        // What is behind a loop comes after it, also when only one way leads there.
        let near = above[b];
        if let Some((start, _)) = loops.iter().find(|l| l.1.contains(&near) && !l.1.contains(&b)) { f.outside[*start].push(b); f.placed[b] = true; }
        else if forward > 1 { f.behind[near].push(b); f.placed[b] = true; }
    }
    let mut nodes = f.tree(0);
    decide(&mut nodes);
    Ok(Tree { flags: flags(&nodes, false), nodes })
}

impl Flow {
    fn tree(&self, b: usize) -> Vec<Node> {
        let mut nodes = self.within(b, &self.behind[b]);
        if self.starts[b] { nodes = vec![Node::Loop(b, vec![], nodes)]; }
        self.wrap(nodes, &self.outside[b])
    }
    /// The blocks behind follow in their order, so the last one is outermost.
    fn wrap(&self, mut nodes: Vec<Node>, behind: &[usize]) -> Vec<Node> {
        for &b in behind { nodes = [Node::Until(b, Kind::Joined, nodes)].into_iter().chain(self.tree(b)).collect(); }
        nodes
    }
    fn within(&self, b: usize, behind: &[usize]) -> Vec<Node> {
        let mut nodes = vec![Node::Steps(b)];
        match &self.next[b][..] {
            [] => nodes.push(Node::End(b)),
            [to] => nodes.extend(self.way(b, *to)),
            [yes, no] if yes == no => nodes.extend(self.way(b, *yes)),
            [yes, no] => nodes.push(Node::If(b, self.way(b, *yes), self.way(b, *no))),
            all => { let mut ways: Vec<usize> = Vec::new(); for &w in all { if !ways.contains(&w) { ways.push(w); } } nodes.push(Node::Switch(b, ways.into_iter().map(|w| (w, self.way(b, w))).collect())); }
        }
        self.wrap(nodes, behind)
    }
    fn way(&self, from: usize, to: usize) -> Vec<Node> {
        if self.order[to] <= self.order[from] || self.placed[to] { return vec![Node::Jump(from, to)]; }
        [Node::Enter(from, to)].into_iter().chain(self.tree(to)).collect()
    }
}

/// What a jump has to leave before it reaches its goal, by the strongest: nothing, an if, a switch.
type Leaves = HashMap<usize, u8>;
const IF: u8 = 1;
const SWITCH: u8 = 2;

fn join(a: &mut Leaves, b: Leaves, through: u8) { for (to, by) in b { let e = a.entry(to).or_default(); *e = (*e).max(by).max(through); } }

/// Whether an if needs no construct of its own: one side only jumps, so the other one just goes on.
pub fn guard(yes: &[Node], no: &[Node]) -> bool { matches!(yes, [Node::Jump(..)]) || matches!(no, [Node::Jump(..)]) }

/// Chooses the kind of each `Until` and fills in what leaves loops. Returns the goals outside of `nodes`.
fn decide(nodes: &mut [Node]) -> Leaves {
    let mut all = Leaves::new();
    for n in nodes {
        match n {
            Node::Steps(_) | Node::Enter(..) | Node::End(_) => {}
            Node::Jump(_, to) => { all.entry(*to).or_default(); }
            Node::If(_, yes, no) => { let by = if guard(yes, no) { 0 } else { IF }; for side in [yes, no] { let l = decide(side); join(&mut all, l, by); } }
            Node::Switch(_, ways) => for w in ways { let l = decide(&mut w.1); join(&mut all, l, SWITCH); },
            Node::Loop(start, out, body) => { let mut l = decide(body); l.remove(start); *out = goals(&l); join(&mut all, l.into_keys().map(|to| (to, 0)).collect(), 0); }
            Node::Until(goal, kind, body) => {
                let end = body.len() - 1;
                let (before, last) = body.split_at_mut(end);
                let mut l = decide(before);
                let early = l.get(goal).copied();
                // The construct at the end can be this one if everything that jumps here is inside it. Then its own ifs and switches aren't left.
                let (inner, own) = match &mut last[0] {
                    Node::If(_, yes, no) => { let mut i = decide(yes); join(&mut i, decide(no), 0); (i, IF) }
                    Node::Switch(_, ways) => { let mut i = Leaves::new(); for w in ways { join(&mut i, decide(&mut w.1), 0); } (i, SWITCH) }
                    n => (decide(std::slice::from_mut(n)), 0),
                };
                let by = inner.get(goal).copied().unwrap_or(0);
                if let (Node::Loop(_, out, _), None) = (&mut last[0], early) { out.retain(|to| to != goal); *kind = Kind::Joined; join(&mut l, inner, 0); }
                else if early.is_none() && own != 0 && by < own { *kind = Kind::Joined; join(&mut l, inner, own); }
                else {
                    // An if with a side that only jumps isn't a construct, so it isn't left either.
                    let own = match &last[0] { Node::If(_, yes, no) if guard(yes, no) => 0, _ => own };
                    join(&mut l, inner, own);
                    if l[goal] < SWITCH { *kind = Kind::Switch; l.values_mut().for_each(|by| *by = SWITCH); }
                    else { let mut out = goals(&l); out.retain(|to| to != goal); *kind = Kind::Once(out); l.values_mut().for_each(|by| *by = 0); }
                }
                l.remove(goal);
                join(&mut all, l, 0);
            }
        }
    }
    all
}

/// Whether some loop is left to more than one place. `joined`: the last of these nodes has its end in common with an `Until`.
fn flags(nodes: &[Node], joined: bool) -> bool {
    nodes.iter().enumerate().any(|(i, n)| match n {
        Node::If(_, a, b) => flags(a, false) || flags(b, false),
        Node::Switch(_, ways) => ways.iter().any(|w| flags(&w.1, false)),
        Node::Until(_, kind, body) => matches!(kind, Kind::Once(out) if !out.is_empty()) || flags(body, *kind == Kind::Joined),
        Node::Loop(_, out, body) => out.len() + (joined && i + 1 == nodes.len()) as usize > 1 || flags(body, false),
        _ => false,
    })
}

fn goals(l: &Leaves) -> Vec<usize> { let mut g: Vec<usize> = l.keys().copied().collect(); g.sort(); g }

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the nodes as SPIR-V would, with `choose` deciding at each fork, and returns the blocks in order. Checks that each jump leaves only what it may.
    fn run(tree: &Tree, next: &[Vec<usize>], mut choose: impl FnMut() -> usize) -> Vec<usize> {
        #[derive(Clone, Copy, PartialEq, Debug)] enum Around { If(usize), Switch(usize), Loop(usize, usize) }
        const NO: usize = usize::MAX;
        enum Out { End, To(usize) }
        fn go(nodes: &[Node], joined: Option<usize>, around: &mut Vec<Around>, next: &[Vec<usize>], choose: &mut dyn FnMut() -> usize, way: &mut Vec<usize>) -> Out {
            let inside = |a: Around, nodes: &[Node], around: &mut Vec<Around>, choose: &mut dyn FnMut() -> usize, way: &mut Vec<usize>| { around.push(a); let o = go(nodes, None, around, next, choose, way); around.pop(); o };
            for (i, n) in nodes.iter().enumerate() {
                let end = if i + 1 == nodes.len() { joined } else { None };
                if way.len() > 300 { return Out::End; }
                match n {
                    Node::Steps(b) => way.push(*b),
                    Node::Enter(a, b) => { assert_eq!(way.last(), Some(a)); assert!(next[*a].contains(b)); }
                    Node::End(b) => { assert!(next[*b].is_empty()); return Out::End; }
                    Node::Jump(_, to) => {
                        let mut left = 0;
                        for a in around.iter().rev() {
                            match *a {
                                Around::If(e) => { if e == *to { assert_eq!(left, 0, "to {to} out of {around:?}"); break; } left = left.max(1); }
                                Around::Switch(e) => { if e == *to { assert!(left < 2, "to {to} out of {around:?}"); break; } left = 2; }
                                Around::Loop(..) => break,   // reached directly or with a flag
                            }
                        }
                        return Out::To(*to);
                    }
                    Node::If(b, yes, no) => {
                        let (side, pick) = (choose() % 2, next[*b].len());
                        assert_eq!(pick, 2);
                        let nodes = if side == 0 { yes } else { no };
                        return if end.is_none() && guard(yes, no) { go(nodes, None, around, next, choose, way) } else { inside(Around::If(end.unwrap_or(NO)), nodes, around, choose, way) };
                    }
                    Node::Switch(_, ways) => { let w = choose() % ways.len(); return inside(Around::Switch(end.unwrap_or(NO)), &ways[w].1, around, choose, way); }
                    Node::Loop(start, out, body) => loop {
                        match inside(Around::Loop(end.unwrap_or(NO), *start), body, around, choose, way) {
                            Out::To(to) if to == *start => {}
                            Out::To(to) => { assert!(Some(to) == end || out.contains(&to), "{to} isn't in {out:?}"); let o = go(&[Node::Jump(NO, to)], None, around, next, choose, way); if Some(to) == end { return Out::To(to); } return o; }
                            o => return o,
                        }
                        if way.len() > 300 { return Out::End; }
                    },
                    Node::Until(goal, kind, body) => {
                        let o = match kind {
                            Kind::Joined => go(body, Some(*goal), around, next, choose, way),
                            Kind::Switch => inside(Around::Switch(*goal), body, around, choose, way),
                            Kind::Once(_) => inside(Around::Loop(*goal, NO), body, around, choose, way),
                        };
                        match (o, kind) { (Out::To(to), _) if to == *goal => {} (Out::To(to), Kind::Once(out)) => { assert!(out.contains(&to)); return go(&[Node::Jump(NO, to)], None, around, next, choose, way); } (o, _) => return o }
                    }
                }
            }
            panic!("the nodes end without a jump");
        }
        let mut way = Vec::new();
        // A jump right to the end of a joined loop is checked where the loop is; without anything around it's free.
        go(&tree.nodes, None, &mut Vec::new(), next, &mut choose, &mut way);
        way
    }

    #[test]
    fn keeps_every_way_through() {
        let mut seed = 7u64;
        let mut random = move |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 20) as usize % n };
        let (mut made, mut flagged) = (0, 0);
        for round in 0..30_000 {
            let n = 3 + random(if round % 10 == 0 { 24 } else { 9 });
            let next: Vec<Vec<usize>> = (0..n).map(|b| (0..[1, 2, 2, 2, 0, 1, 3, 1][random(8)]).map(|_| if random(4) == 0 { 1 + random(n - 1) } else { (b + 1 + random(3)).min(n - 1).max(1) }).collect()).collect();
            let next: Vec<Vec<usize>> = next.into_iter().enumerate().map(|(b, l)| if b == n - 1 { vec![] } else if l.len() == 2 && l[0] == l[1] { vec![l[0]] } else { l }).collect();
            let Ok(tree) = build(next.clone()) else { continue };
            made += 1; flagged += tree.flags as usize;
            for _ in 0..8 {
                let way = run(&tree, &next, || random(60));
                assert_eq!(way[0], 0);
                for w in way.windows(2) { assert!(next[w[0]].contains(&w[1]), "{w:?} in {next:?}\n{:?}", tree.nodes); }
                assert!(way.len() > 300 || next[way[way.len() - 1]].is_empty(), "{way:?} in {next:?}\n{:?}", tree.nodes);
            }
        }
        assert!(made > 15_000 && flagged > 1000, "{made} {flagged}");
    }

    #[test]
    fn refuses_a_loop_with_two_starts() { assert!(build(vec![vec![1, 2], vec![2, 3], vec![1, 3], vec![]]).is_err()); }
}
