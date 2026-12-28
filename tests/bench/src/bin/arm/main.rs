//! Prototype of an ARM processor for macOS 27: what speed can RWSM's own translator reach?
//!   arm <program> [interpret] [direct] [after=<runs before compiling>] [threads=<compilers beside it>] [limit=<instructions>] [quick] [registers=quick]
//! `direct` leaves out the check of each memory access, as if the PC's processor did it.
mod compile;
mod isa;
mod machine;
#[path = "../../../guest/work.rs"] #[allow(dead_code)] mod work;
use compile::{Compiler, Link, Options};
use machine::*;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

/// Loads an ELF program; gives its first address and the place of its results.
fn load(m: &mut Machine, file: &[u8]) -> (u64, u64) {
    let n = |at: usize, bytes: usize| file[at..at + bytes].iter().rev().fold(0u64, |v, &b| v << 8 | b as u64);
    assert!(file.starts_with(b"\x7fELF\x02\x01") && n(18, 2) == 183, "not an ARM64 program");
    for i in 0..n(56, 2) as usize {
        let h = n(32, 8) as usize + i * n(54, 2) as usize;
        if n(h, 4) != 1 { continue; }
        let (from, to, len) = (n(h + 8, 8) as usize, n(h + 24, 8), n(h + 32, 8) as usize);
        assert!(to >= RAM && to + (len as u64) < RAM + RAM_SIZE);
        unsafe { std::ptr::copy_nonoverlapping(file[from..from + len].as_ptr(), m.ram.add((to - RAM) as usize), len); }
    }
    let section = |i: usize| n(40, 8) as usize + i * n(58, 2) as usize;
    let mut results = 0;
    for i in 0..n(60, 2) as usize {
        let h = section(i);
        if n(h + 4, 4) != 2 { continue; }
        let names = n(section(n(h + 40, 4) as usize) + 24, 8) as usize;
        for s in (n(h + 24, 8) as usize..).step_by(24).take(n(h + 32, 8) as usize / 24) {
            if file[names + n(s, 4) as usize..].starts_with(b"RESULTS\0") { results = n(s + 8, 8); }
        }
    }
    assert!(results != 0, "no RESULTS");
    (n(24, 8), results)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |name: &str| args.iter().any(|a| a == name);
    let number = |name: &str, usual: u32| args.iter().find_map(|a| a.strip_prefix(name)?.strip_prefix('=')).map_or(usual, |v| v.parse().unwrap());
    let mut m = Box::new(Machine::new());
    let (start, results) = load(&mut m, &std::fs::read(&args[0]).expect("the program"));
    m.s.pc = start;
    unsafe { compile::MACHINE_BASE = m.base(); }
    let options = Options { checked: !has("direct"), limit: number("limit", 200) as usize, speed: !has("quick"), quick_registers: has("registers=quick") };
    let machine = &raw mut *m as u64;
    let after = if has("interpret") { u32::MAX } else { number("after", 300) };
    let program = Code(m.ram);

    // Compiling here, or on other threads while this one goes on interpreting.
    let mut here = Compiler::new(machine, options);
    let ((ask, asked), (tell, told)) = (mpsc::channel::<u64>(), mpsc::channel::<(u64, u64)>());
    let asked = Arc::new(Mutex::new(asked));
    let threads: Vec<_> = (0..number("threads", 4)).map(|_| {
        let (mut c, asked, tell) = (Compiler::new(machine, options), asked.clone(), tell.clone());
        std::thread::spawn(move || loop {
            let next = asked.lock().unwrap().recv();
            let Ok(pc) = next else { return c };
            let _ = tell.send((pc, c.piece(program, pc)));
        })
    }).collect();

    let words = (RAM_SIZE / 4) as usize;
    let index = |pc: u64| (pc - RAM) as usize / 4;
    // Zeroed memory that is only taken where it is used.
    let (mut runs, mut code) = (vec![0u32; words], vec![0u64; words]);
    let (begin, mut interpreted, mut waiting) = (Instant::now(), 0u64, 0);
    loop {
        let pc = m.s.pc;
        if code[index(pc)] == 0 {
            if waiting > 0 { while let Ok((pc, done)) = told.try_recv() { code[index(pc)] = done; waiting -= 1; } }
            let seen = &mut runs[index(pc)];
            *seen = seen.saturating_add(1);
            if after != u32::MAX && *seen == after + 1 { if threads.is_empty() { code[index(pc)] = here.piece(program, pc); } else { ask.send(pc).unwrap(); waiting += 1; } }
        }
        let now = code[index(pc)];
        if now == 0 {
            let mut on = true;
            loop { let (more, jumped) = interpret(&mut m); interpreted += 1; on &= more; if jumped { break; } }
            if on { continue; } else { break; }
        }
        m.s.jumps[(pc >> 2) as usize % JUMPS] = Jump { pc, code: now };
        if m.s.exit != 0 { unsafe { (*(m.s.exit as *mut Link)).code = now; } }
        (m.s.exit, m.s.fault) = (0, 0);
        (here.enter)(&mut *m.s, now);
        match m.s.fault {
            0 => {}
            2 => if !interpret(&mut m).0 { break; },
            _ => panic!("no memory for the instruction at {:#x}", m.s.pc),
        }
        if m.s.exit != 0 && code[index(m.s.pc)] == 0 { m.s.exit = 0; }
    }
    let total = begin.elapsed();
    drop(ask);
    let mut all = vec![here];
    all.extend(threads.into_iter().map(|t| t.join().unwrap()));
    let sum = |f: fn(&Compiler) -> f64| all.iter().map(f).sum::<f64>();
    for (i, (name, ..)) in work::ALL.iter().enumerate() {
        let at = unsafe { m.ram.add((results - RAM) as usize).cast::<[u64; 2]>().add(i).read() };
        println!("{name}\t{}\t{:016x}", at[0], at[1]);
    }
    let (instructions, ms) = (sum(|c| c.instructions as f64), sum(|c| c.time.as_secs_f64() * 1e3));
    eprintln!("total {:.2} s; interpreted {:.1} M; compiled {} pieces, {instructions} instructions, {:.0} KB in {ms:.0} ms ({:.1} us per instruction); {} page misses",
        total.as_secs_f64(), interpreted as f64 / 1e6, sum(|c| c.pieces as f64), sum(|c| c.used as f64 / 1024.0), ms * 1e3 / instructions.max(1.0), m.misses);
}
