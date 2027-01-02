//! How long each stage of the Mac's drawing takes. Only counted when RWSM_TIMES is set, for measuring: the engine then writes a line into its log every 2 s.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::Instant;

/// `Kick`: from macOS's word to the thread that takes the commands. `Ahead`: looking for new pipelines. `Objects`: comparing objects with macOS's descriptions. `Copy`: buffers brought up to date. `Record`: a list of commands, with `Objects` and `Copy`. `Submit`: giving it to Vulkan. `Gpu`: the GPU's own time. `Done`: from `Submit` until macOS is told. `Screen`: from macOS's order to show a picture until it is there for the service. `Gap`: from one picture to the next.
#[derive(Clone, Copy)]
pub enum Stage { Kick, Ahead, Objects, Copy, Record, Submit, Gpu, Done, Screen, Gap }
const NAMES: [&str; 10] = ["kick", "ahead", "objects", "copy", "record", "submit", "gpu", "done", "screen", "gap"];
static TIMES: [[AtomicU64; 3]; 10] = [const { [const { AtomicU64::new(0) }; 3] }; 10];

pub fn on() -> bool { static ON: OnceLock<bool> = OnceLock::new(); *ON.get_or_init(|| std::env::var_os("RWSM_TIMES").is_some()) }
pub fn start() -> Option<Instant> { on().then(Instant::now) }
pub fn end(stage: Stage, start: Option<Instant>) { if let Some(s) = start { add(stage, s.elapsed().as_nanos() as u64); } }
pub fn add(stage: Stage, ns: u64) {
    let t = &TIMES[stage as usize];
    t[0].fetch_add(1, Relaxed); t[1].fetch_add(ns, Relaxed); t[2].fetch_max(ns, Relaxed);
}
/// Since the last time: how often, ms in all, us on average, longest in us.
pub fn take() -> String {
    TIMES.iter().zip(NAMES).filter_map(|(t, name)| {
        let [n, sum, most] = [0, 1, 2].map(|i| t[i].swap(0, Relaxed) as f64 / 1e3);
        (n > 0.0).then(|| format!("{name} {:.0}x {:.1} ms ({:.0} us, most {most:.0})", n * 1e3, sum / 1e3, sum / n / 1e3))
    }).collect::<Vec<_>>().join(", ")
}
