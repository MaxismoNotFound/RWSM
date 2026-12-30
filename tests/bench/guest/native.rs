//! work.rs on this PC's own processor.
#[path = "work.rs"] mod work;
fn main() {
    let mut heap = vec![1u64; work::HEAP / 8];
    for (name, work, once) in work::ALL {
        let (mut best, mut result) = (u128::MAX, 0);
        for _ in 0..if once { 1 } else { work::ROUNDS } { let start = std::time::Instant::now(); result = work(&mut heap); best = best.min(start.elapsed().as_nanos()); }
        println!("{name}\t{best}\t{result:016x}");
    }
}
