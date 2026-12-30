//! Keeping siboot X running behind Safari and Settings in iSH: iOS lets iSH
//! run in the background while a program reads iSH's `/dev/location` (iSH's
//! one background mode is location). rootshell has its Location Diary Mode
//! for the same.
//!
//! What iSH does with it (app/LocationDevice.m), and what siboot X does so
//! that it lasts:
//!
//! * The first open asks iOS for iSH's Location permission. When it's
//!   refused the read never ends and gives nothing: only a position that
//!   came says that iSH keeps running, so the page and the terminal say it's
//!   off until then, and how to turn it on.
//! * iSH leaves `pausesLocationUpdatesAutomatically` on: iOS pauses the
//!   updates of an iPhone that lies still, and starts them again only when
//!   the app asks. iSH never does, and iOS then stops it. Closing the file
//!   (iSH lets go of its location manager) and opening it again asks: siboot
//!   X does as soon as the positions stop coming, and each time iOS let iSH
//!   run again. In the background iOS allows it with Location on Always.
//! * A second that took five or more, in which nothing else of siboot X ran
//!   either (`beat`): iOS stopped iSH meanwhile (the wall clock goes on). The
//!   log, the page and a task that failed say so. Where siboot X's work went
//!   on, only this thread waited for its turn: iSH ran.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const DEVICE: &str = "/dev/location";

/// Positions come each second or so; quiet for this long after a steady
/// run, iOS has paused them.
const QUIET_STEADY: Duration = Duration::from_secs(5);
/// The same when they came now and then (indoors, Precise Location off). iOS
/// takes an app without them out of the background within some 10 seconds:
/// asked again before that (15 seconds were too many).
const QUIET: Duration = Duration::from_secs(6);
/// The most between two tries that brought nothing.
const QUIET_MOST: Duration = Duration::from_secs(60);
/// Positions this close together, `STEADY_RUN` times: a steady run.
const STEADY_GAP: Duration = Duration::from_secs(2);
const STEADY_RUN: u32 = 8;
/// Without a position for this long, siboot X no longer says that iSH keeps
/// running.
const FRESH: Duration = Duration::from_secs(90);
/// A second that took this much longer: iOS stopped iSH.
const HELD: Duration = Duration::from_secs(5);

/// How long iOS stopped iSH, the last time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hold {
    pub number: u32,
    pub secs: u64,
    /// When iSH ran again.
    pub at: SystemTime,
}

static STARTED: AtomicBool = AtomicBool::new(false);
/// No `/dev/location` here (an iSH that lacks it).
static MISSING: AtomicBool = AtomicBool::new(false);
static LAST_FIX: Mutex<Option<Instant>> = Mutex::new(None);
static LAST_HOLD: Mutex<Option<Hold>> = Mutex::new(None);
/// When siboot X was last seen running, and the longest it wasn't since
/// `second` began.
static BEATS: Mutex<Option<(SystemTime, Duration)>> = Mutex::new(None);

/// siboot X runs: its event loop, its signing, a position that came.
pub fn beat() {
    let now = SystemTime::now();
    let mut beats = lock(&BEATS);
    if let Some((last, longest)) = beats.as_mut() {
        *longest = (*longest).max(now.duration_since(*last).unwrap_or_default());
        *last = now;
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What one open of the file has brought.
#[derive(Default)]
struct Reader {
    thread: AtomicU64,
    stop: AtomicBool,
    ended: AtomicBool,
    fixes: AtomicU32,
    /// Positions in a row `STEADY_GAP` apart at most.
    steady: AtomicU32,
}

mod sys {
    use std::os::raw::{c_int, c_ulong};
    pub const SIGUSR2: c_int = 12;
    extern "C" {
        pub fn signal(signum: c_int, handler: extern "C" fn(c_int)) -> usize;
        pub fn siginterrupt(signum: c_int, flag: c_int) -> c_int;
        pub fn pthread_self() -> c_ulong;
        pub fn pthread_kill(thread: c_ulong, signum: c_int) -> c_int;
    }
    /// Only there to end a read that waits.
    pub extern "C" fn nothing(_: c_int) {}
}

/// Reads `path` until it's told to stop, in a thread of its own that ends
/// with it: iSH lets go of its location manager when the file is closed and
/// the thread is gone.
fn read(path: &'static str) -> std::io::Result<(std::sync::Arc<Reader>, std::thread::JoinHandle<()>)> {
    let reader = std::sync::Arc::new(Reader::default());
    let r = reader.clone();
    let handle = std::thread::Builder::new().name("location".into()).stack_size(64 * 1024).spawn(move || {
        // SAFETY: the calling thread's own id.
        r.thread.store(unsafe { sys::pthread_self() } as u64, Ordering::SeqCst);
        read_all(path, &r);
        r.ended.store(true, Ordering::SeqCst);
    })?;
    Ok((reader, handle))
}

fn read_all(path: &str, r: &Reader) {
    use std::io::Read;
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            if !MISSING.swap(true, Ordering::SeqCst) {
                crate::logf!("keepalive: {path}: {e}");
            }
            return;
        }
    };
    MISSING.store(false, Ordering::SeqCst);
    let mut buf = [0u8; 128];
    let mut last: Option<Instant> = None;
    while !r.stop.load(Ordering::SeqCst) {
        match file.read(&mut buf) {
            Ok(0) => return,
            // A line a position; its text is no one's business, the log's neither.
            Ok(n) if buf[..n].contains(&b'\n') => {
                let now = Instant::now();
                match last {
                    Some(l) if now - l <= STEADY_GAP => { r.steady.fetch_add(1, Ordering::SeqCst); }
                    _ => r.steady.store(0, Ordering::SeqCst),
                }
                last = Some(now);
                *lock(&LAST_FIX) = Some(now);
                beat();
                r.fixes.fetch_add(1, Ordering::SeqCst);
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Ends the read and its thread. Whether it did, in two seconds.
fn stop(reader: &Reader, handle: std::thread::JoinHandle<()>) -> bool {
    reader.stop.store(true, Ordering::SeqCst);
    for _ in 0..20 {
        if reader.ended.load(Ordering::SeqCst) {
            let _ = handle.join();
            return true;
        }
        let id = reader.thread.load(Ordering::SeqCst);
        if id != 0 {
            // SAFETY: `handle` isn't joined, so the thread's id is still its own.
            unsafe { sys::pthread_kill(id as _, sys::SIGUSR2) };
        }
        super::nap(Duration::from_millis(100));
    }
    false
}

/// How long to wait for a position before opening the file again: `tries`
/// opens in a row brought none.
fn patience(steady: bool, tries: u32) -> Duration {
    if steady { QUIET_STEADY } else { (QUIET * 2u32.pow(tries.min(4))).min(QUIET_MOST) }
}

pub fn start() {
    // Background execution is managed by Swipterm, not iSH's /dev/location.
    if cfg!(feature = "swipterm") { return; }
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    // SAFETY: a handler that does nothing, for a signal siboot X doesn't use.
    unsafe {
        sys::signal(sys::SIGUSR2, sys::nothing);
        sys::siginterrupt(sys::SIGUSR2, 1);
    }
    let spawned = std::thread::Builder::new().name("keepalive".into()).stack_size(64 * 1024).spawn(|| watch(DEVICE));
    if spawned.is_err() {
        MISSING.store(true, Ordering::SeqCst);
    }
}

/// Keeps `path` read for as long as siboot X runs, and notices when iOS
/// stopped iSH.
fn watch(path: &'static str) {
    let mut ever = false; // a position has come
    let mut tries = 0; // opens in a row without one
    let mut renewed = 0u32;
    let mut lost = false; // the log has said that they stopped
    loop {
        let opened = Instant::now();
        let Ok((reader, handle)) = read(path) else {
            MISSING.store(true, Ordering::SeqCst);
            super::nap(QUIET_MOST);
            continue;
        };
        loop {
            let held = second();
            let fixes = reader.fixes.load(Ordering::SeqCst);
            if fixes > 0 {
                tries = 0;
                if !ever {
                    ever = true;
                    crate::logf!("keepalive: iSH's location is on: siboot X keeps running in the background");
                } else if lost {
                    lost = false;
                    crate::logf!("keepalive: positions come again");
                }
            }
            if held || reader.ended.load(Ordering::SeqCst) {
                break;
            }
            let since = lock(&LAST_FIX).filter(|_| fixes > 0).unwrap_or(opened);
            // Never one yet: iOS may be asking, and starts them itself once it's allowed.
            let wait = if ever { patience(reader.steady.load(Ordering::SeqCst) >= STEADY_RUN, tries) } else { QUIET_MOST };
            if since.elapsed() >= wait {
                break;
            }
        }
        if reader.fixes.load(Ordering::SeqCst) == 0 {
            tries += 1;
            if tries == 3 && ever && !lost {
                lost = true;
                crate::logf!("keepalive: no more positions (Location for iSH not on Always?)");
            }
        }
        renewed += 1;
        if ever && (renewed <= 3 || renewed % 50 == 0) {
            crate::logf!("keepalive: asking iOS for positions again ({renewed})");
        }
        let gone = stop(&reader, handle);
        if !gone {
            crate::logf!("keepalive: the last read didn't end");
        }
        // iSH's manager goes with the thread, a moment after it. A file that can't be opened is tried now and then.
        let pause = if reader.ended.load(Ordering::SeqCst) && MISSING.load(Ordering::SeqCst) { QUIET } else { Duration::from_millis(200) };
        super::nap(pause);
    }
}

/// Waits a second. Whether iOS stopped iSH in it.
fn second() -> bool {
    let fix = lock(&LAST_FIX).map(|t| t.elapsed().as_secs());
    let busy = crate::rt::cpu::lately().as_secs();
    let before = SystemTime::now();
    *lock(&BEATS) = Some((before, Duration::ZERO));
    super::nap(Duration::from_secs(1));
    let Some(secs) = held_for(before, SystemTime::now()) else { return false };
    beat();
    let still = lock(&BEATS).map_or(Duration::ZERO, |(_, longest)| longest);
    if still < HELD {
        crate::logf!("keepalive: waited {secs} s for its turn; iSH kept running");
        return false;
    }
    let mut last = lock(&LAST_HOLD);
    let number = last.map_or(0, |h| h.number) + 1;
    *last = Some(Hold { number, secs, at: SystemTime::now() });
    drop(last);
    let fix = fix.map_or("no position yet".to_string(), |s| format!("the last position {s} s before"));
    crate::logf!("keepalive: iOS stopped iSH for {secs} s ({fix}; siboot X had used {busy} s of CPU in a minute)");
    true
}

fn held_for(before: SystemTime, now: SystemTime) -> Option<u64> {
    let gap = now.duration_since(before).ok()?.checked_sub(Duration::from_secs(1))?;
    (gap >= HELD).then(|| gap.as_secs_f64().round() as u64)
}

/// Whether iSH keeps running in the background: positions come.
pub fn working() -> bool {
    lock(&LAST_FIX).is_some_and(|t| t.elapsed() < FRESH)
}

/// Whether this iSH has no `/dev/location`: siboot X then runs only while
/// iSH is in front.
pub fn missing() -> bool {
    MISSING.load(Ordering::SeqCst)
}

/// The last time iOS stopped iSH.
pub fn last_hold() -> Option<Hold> {
    *lock(&LAST_HOLD)
}

/// What to do about it, for a task that failed since `started`.
pub fn cut_short(started: SystemTime) -> Option<String> {
    let hold = last_hold().filter(|h| h.at > started)?;
    Some(format!("iOS stopped iSH for {} s meanwhile. {}", hold.secs, WHY))
}

pub const WHY: &str = "Set Settings › Privacy & Security › Location Services › iSH to Always, with Precise Location on.";

#[cfg(test)]
mod tests {
    use super::*;

    /// `BEATS` is one for the tests that look at it.
    static ONE: Mutex<()> = Mutex::new(());

    #[test]
    fn waits() {
        assert_eq!(patience(true, 0), QUIET_STEADY);
        assert_eq!(patience(false, 0), QUIET);
        assert_eq!(patience(false, 1), QUIET * 2);
        assert_eq!(patience(false, 9), QUIET_MOST);
    }

    /// Work that went on in the gap: iSH wasn't stopped.
    #[test]
    fn beats() {
        let ago = |s| SystemTime::now() - Duration::from_secs(s);
        let _one = lock(&ONE);
        *lock(&BEATS) = Some((ago(20), Duration::ZERO));
        beat();
        assert!(lock(&BEATS).unwrap().1 >= Duration::from_secs(19));
        *lock(&BEATS) = Some((ago(3), Duration::from_secs(2)));
        beat();
        beat();
        let longest = lock(&BEATS).unwrap().1;
        assert!(longest >= Duration::from_secs(3) && longest < HELD, "{longest:?}");
        *lock(&BEATS) = None;
        beat(); // nothing watches: nothing kept
        assert!(lock(&BEATS).is_none());
    }

    #[test]
    fn stopped() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        assert_eq!(held_for(t, t + Duration::from_millis(1100)), None);
        assert_eq!(held_for(t, t + Duration::from_millis(5900)), None);
        assert_eq!(held_for(t, t + Duration::from_secs(41)), Some(40));
        assert_eq!(held_for(t, t - Duration::from_secs(41)), None); // the clock was set back
    }

    /// A read that waits for ever ends when it's told to (a FIFO in place of the device).
    #[test]
    fn a_waiting_read_ends() {
        let _one = lock(&ONE);
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("sibootx-location-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
        unsafe {
            sys::signal(sys::SIGUSR2, sys::nothing);
            sys::siginterrupt(sys::SIGUSR2, 1);
        }
        let kept = path.clone();
        let (reader, handle) = read(Box::leak(path.to_str().unwrap().to_string().into_boxed_str())).unwrap();
        let mut w = std::fs::OpenOptions::new().write(true).open(&kept).unwrap();
        w.write_all(b"+1.000000,+2.000000\n").unwrap();
        for _ in 0..50 {
            if reader.fixes.load(Ordering::SeqCst) == 1 { break; }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(reader.fixes.load(Ordering::SeqCst), 1);
        assert!(working());
        assert!(stop(&reader, handle)); // `w` is still open: nothing else ends the read
        let _ = std::fs::remove_file(&kept);
    }
}
