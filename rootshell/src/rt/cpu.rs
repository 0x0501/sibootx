//! What siboot X takes of the iPhone's CPU. iOS lets an app in the
//! background use 80 % of a core over 60 seconds, all its threads together,
//! as its reports of apps that took more say; siboot X once signed and
//! encrypted without a pause, and iOS stopped iSH about a minute into it.
//! Whether that's why isn't certain (iOS leaves an app no way to ask), so
//! the log says how much CPU went where, and long work rests before it gets
//! there.

use std::cell::Cell;
use std::collections::VecDeque;
use std::os::raw::{c_int, c_long};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);
/// The most in `WINDOW`; iOS's own is said to be 48 s. Signing iLoader X
/// for the first time takes an iPhone about as much as this: 40 made
/// it wait 20 seconds and more for the last few.
const MOST: Duration = Duration::from_secs(45);
const REST: Duration = Duration::from_millis(100);

/// Microseconds of CPU, every thread's that has said so (`note`).
static SPENT: AtomicU64 = AtomicU64::new(0);
/// `SPENT` once a second, for as long as `WINDOW`.
static SAMPLES: Mutex<VecDeque<(Instant, u64)>> = Mutex::new(VecDeque::new());

thread_local! {
    static NOTED: Cell<u64> = const { Cell::new(0) };
}

extern "C" {
    fn getrusage(who: c_int, usage: *mut [c_long; 36]) -> c_int;
}

/// This thread's own CPU time. iSH answers `RUSAGE_SELF` with the calling
/// thread's, and knows no `RUSAGE_THREAD`; Linux tells the two apart.
fn mine() -> u64 {
    const THREAD: c_int = 1;
    const SELF: c_int = 0;
    let mut usage = [0 as c_long; 36];
    // SAFETY: `struct rusage` is two times of two longs each and 14 longs; there's room for twice that.
    if unsafe { getrusage(THREAD, &mut usage) } != 0 && unsafe { getrusage(SELF, &mut usage) } != 0 {
        return 0;
    }
    (usage[0] + usage[2]) as u64 * 1_000_000 + (usage[1] + usage[3]) as u64
}

/// Counts what this thread used since the last time.
pub fn note() {
    let now = mine();
    let before = NOTED.with(|n| n.replace(now));
    SPENT.fetch_add(now.saturating_sub(before), Ordering::Relaxed);
}

/// The CPU time of all threads so far.
pub fn spent() -> Duration {
    note();
    Duration::from_micros(SPENT.load(Ordering::Relaxed))
}

/// The CPU time of the last minute.
pub fn lately() -> Duration {
    let total = spent();
    let now = Instant::now();
    let mut samples = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    if samples.back().is_none_or(|s| now - s.0 >= Duration::from_secs(1)) {
        samples.push_back((now, total.as_micros() as u64));
    }
    while samples.len() > 1 && now - samples[1].0 >= WINDOW {
        samples.pop_front();
    }
    total.saturating_sub(Duration::from_micros(samples[0].1))
}

/// Rests, in long work, when the last minute's is as much as it may be. The
/// main thread rests a moment at a time, the page answering in between; a
/// thread beside it until there's room again.
pub fn pace(main: bool) {
    let mut said = false;
    while lately() >= MOST {
        if !said && main {
            said = true;
            static LAST: Mutex<Option<Instant>> = Mutex::new(None);
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_none_or(|t| t.elapsed() >= WINDOW) {
                crate::logf!("cpu: {} s in the last minute: resting in between, for iOS to let {} go on", MOST.as_secs(), crate::rootshell::HOST);
                *last = Some(Instant::now());
            }
        }
        crate::rootshell::nap(REST);
        if main {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_every_thread() {
        let busy = || {
            let until = Instant::now() + Duration::from_millis(150);
            let mut x = 1u64;
            while Instant::now() < until {
                x = std::hint::black_box(x.wrapping_mul(3));
            }
            note();
        };
        let before = spent();
        busy();
        std::thread::scope(|s| {
            s.spawn(busy);
        });
        let used = spent() - before;
        // Under a busy machine a thread gets less than its 150 ms.
        assert!(used >= Duration::from_millis(60), "{used:?}");
        assert!(lately() <= spent());
    }
}
