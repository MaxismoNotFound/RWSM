//! Time since the VM started, and alarms.
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Counts at a fixed rate from the VM's start.
#[derive(Clone, Copy)]
pub struct Counter { start: Instant, hz: u64 }
impl Counter {
    pub fn new(hz: u64) -> Counter { Counter { start: Instant::now(), hz } }
    pub fn now(&self) -> u64 { (self.start.elapsed().as_nanos() * self.hz as u128 / 1_000_000_000) as u64 }
    pub fn until(&self, ticks: u64) -> Duration { Duration::from_nanos((ticks as u128 * 1_000_000_000 / self.hz as u128).min(u64::MAX as u128) as u64) }
}

/// Calls back once at the time it was last set to. Its thread ends with it.
pub struct Alarm(Arc<(Mutex<(Option<Instant>, bool)>, Condvar)>);

impl Alarm {
    pub fn new(ring: impl Fn() + Send + 'static) -> Alarm {
        let shared = Arc::new((Mutex::new((None::<Instant>, false)), Condvar::new()));
        let mine = shared.clone();
        std::thread::spawn(move || {
            let mut state = mine.0.lock().unwrap();
            while !state.1 {
                let now = Instant::now();
                state = match state.0 {
                    None => mine.1.wait(state).unwrap(),
                    Some(at) if at > now => mine.1.wait_timeout(state, at - now).unwrap().0,
                    Some(_) => { state.0 = None; drop(state); ring(); mine.0.lock().unwrap() }
                };
            }
        });
        Alarm(shared)
    }
    pub fn set(&self, at: Option<Instant>) { self.0.0.lock().unwrap().0 = at; self.0.1.notify_one(); }
}
impl Drop for Alarm { fn drop(&mut self) { self.0.0.lock().unwrap().1 = true; self.0.1.notify_one(); } }
