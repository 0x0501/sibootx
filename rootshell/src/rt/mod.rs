//! The runtime (BariStore's): async tasks on the one thread rootshell gives a
//! WebAssembly program, in place of tokio's (which needs threads, or a
//! poll the program does not have).
//!
//! * Tasks (`spawn`, `JoinHandle`, `block_on`) run in turn; timers
//!   (`time`) wake them; sockets (`io`) wake them when rootshell brings
//!   bytes or a connection.
//! * While every task waits, the runtime waits in rootshell: on the socket a
//!   task reads (with a receive time limit, so a timer is never late), or on
//!   a socket nothing is sent to. Never in WASI's own sleep, which asks the
//!   app nothing: WebKit could then stop the web view the program runs in
//!   (`crate::rootshell::nudge`).
//! * Long computations (signing, hashing, packing) call `check_in`, which
//!   lets the other tasks run meanwhile (the page keeps answering) and keeps
//!   WebKit going.

#[cfg(feature = "ish")]
pub mod cpu;
pub mod io;
pub mod time;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

type Task = Pin<Box<dyn Future<Output = ()>>>;

/// Woken tasks, by (slot, generation).
type Ready = Arc<Mutex<VecDeque<(usize, u64)>>>;

struct Flag {
    id: usize,
    generation: u64,
    queued: AtomicBool,
    ready: Ready,
}

impl Wake for Flag {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.queued.swap(true, Ordering::SeqCst) {
            lock(&self.ready).push_back((self.id, self.generation));
        }
    }
}

struct Slot {
    /// None while the task is being polled.
    future: Option<Task>,
    generation: u64,
    running: bool,
    /// Woken while it was being polled: poll it again.
    rewake: bool,
    aborted: bool,
    flag: Arc<Flag>,
}

#[derive(Default)]
struct Executor {
    slots: RefCell<Vec<Option<Slot>>>,
    free: RefCell<Vec<usize>>,
    ready: Ready,
    generation: Cell<u64>,
    last_io: Cell<Option<Instant>>,
}

thread_local! {
    static EXECUTOR: Executor = Executor::default();
    static LAST_CHECK_IN: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Executor {
    fn insert(&self, future: Task) -> (usize, u64) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let mut slots = self.slots.borrow_mut();
        let id = self.free.borrow_mut().pop().unwrap_or_else(|| {
            slots.push(None);
            slots.len() - 1
        });
        let flag = Arc::new(Flag { id, generation, queued: AtomicBool::new(true), ready: self.ready.clone() });
        slots[id] = Some(Slot { future: Some(future), generation, running: false, rewake: false, aborted: false, flag });
        lock(&self.ready).push_back((id, generation));
        (id, generation)
    }

    fn pop(&self) -> Option<(usize, u64)> {
        lock(&self.ready).pop_front()
    }

    fn has_ready(&self) -> bool {
        !lock(&self.ready).is_empty()
    }

    fn poll(&self, id: usize, generation: u64) {
        let (mut future, flag) = {
            let mut slots = self.slots.borrow_mut();
            let Some(slot) = slots.get_mut(id).and_then(Option::as_mut).filter(|s| s.generation == generation) else {
                return;
            };
            if slot.running {
                slot.rewake = true;
                return;
            }
            let Some(future) = slot.future.take() else { return };
            slot.running = true;
            slot.flag.queued.store(false, Ordering::SeqCst);
            (future, slot.flag.clone())
        };
        let waker = Waker::from(flag);
        let done = future.as_mut().poll(&mut Context::from_waker(&waker)).is_ready();
        let finished = {
            let mut slots = self.slots.borrow_mut();
            let slot = slots[id].as_mut().expect("a running task's slot");
            slot.running = false;
            if done || slot.aborted {
                slots[id] = None;
                self.free.borrow_mut().push(id);
                Some(future)
            } else {
                slot.future = Some(future);
                if std::mem::take(&mut slot.rewake) {
                    slot.flag.queued.store(true, Ordering::SeqCst);
                    lock(&self.ready).push_back((id, generation));
                }
                None
            }
        };
        // Outside the borrow: dropping a future runs its destructors.
        drop(finished);
    }

    fn abort(&self, id: usize, generation: u64) {
        let future = {
            let mut slots = self.slots.borrow_mut();
            match slots.get_mut(id).and_then(Option::as_mut) {
                Some(slot) if slot.generation == generation => {
                    if slot.running {
                        slot.aborted = true;
                        None
                    } else {
                        let future = slot.future.take();
                        slots[id] = None;
                        self.free.borrow_mut().push(id);
                        future
                    }
                }
                _ => None,
            }
        };
        drop(future);
    }

    /// Drops every task left (once the main future ended, as a runtime
    /// that shuts down does), while the timers they may hold still exist.
    fn clear(&self) {
        loop {
            let left: Vec<Task> = self.slots.borrow_mut().iter_mut().filter_map(|s| s.take()?.future).collect();
            if left.is_empty() {
                break;
            }
            drop(left);
        }
        self.free.borrow_mut().clear();
        lock(&self.ready).clear();
    }

    /// Runs up to `budget` woken tasks.
    fn run(&self, budget: usize) {
        for _ in 0..budget {
            let Some((id, generation)) = self.pop() else { return };
            self.poll(id, generation);
        }
    }

    /// One round: woken tasks, due timers, then a wait in rootshell until
    /// something happens or the next timer is due (only a short look while
    /// tasks are still woken, every 10 ms at most).
    fn round(&self, main_woken: &AtomicBool) {
        self.run(128);
        time::fire();
        let now = Instant::now();
        if self.has_ready() || main_woken.load(Ordering::SeqCst) {
            if self.last_io.get().is_none_or(|t| now.duration_since(t) >= Duration::from_millis(10)) {
                io::turn(Some(now));
                self.last_io.set(Some(Instant::now()));
            }
            return;
        }
        io::turn(time::next());
        self.last_io.set(Some(Instant::now()));
        time::fire();
    }
}

struct MainFlag(AtomicBool);

impl Wake for MainFlag {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Runs `future` and every task it spawns until `future` ends.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let main = Arc::new(MainFlag(AtomicBool::new(true)));
    let waker = Waker::from(main.clone());
    loop {
        if main.0.swap(false, Ordering::SeqCst) {
            if let Poll::Ready(out) = future.as_mut().poll(&mut Context::from_waker(&waker)) {
                EXECUTOR.with(Executor::clear);
                return out;
            }
        }
        EXECUTOR.with(|ex| ex.round(&main.0));
    }
}

/// The task was aborted before it ended.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the task was stopped")
    }
}

struct Joined<T> {
    result: Option<T>,
    finished: bool,
    waker: Option<Waker>,
}

/// A spawned task: awaited for its result, or aborted. Dropping it lets the
/// task go on.
pub struct JoinHandle<T> {
    joined: Arc<Mutex<Joined<T>>>,
    id: usize,
    generation: u64,
}

impl<T> JoinHandle<T> {
    pub fn abort(&self) {
        EXECUTOR.with(|ex| ex.abort(self.id, self.generation));
        let waker = {
            let mut j = lock(&self.joined);
            j.finished = true;
            j.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = Result<T, Cancelled>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut j = lock(&self.joined);
        if j.finished {
            return Poll::Ready(j.result.take().ok_or(Cancelled));
        }
        j.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Starts `future` as a task of its own.
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where F: Future + 'static, F::Output: 'static
{
    let joined = Arc::new(Mutex::new(Joined { result: None, finished: false, waker: None }));
    let mine = joined.clone();
    let task = async move {
        let out = future.await;
        let waker = {
            let mut j = lock(&mine);
            if !j.finished {
                j.result = Some(out);
                j.finished = true;
            }
            j.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    };
    let (id, generation) = EXECUTOR.with(|ex| ex.insert(Box::pin(task)));
    JoinHandle { joined, id, generation }
}

/// Lets the other woken tasks run first.
#[cfg(test)]
pub async fn yield_now() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut yielded, true) {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }).await
}

/// Runs a computation in place (there is one thread): it calls `check_in`
/// as it goes, so the page keeps answering meanwhile.
pub fn block_in_place<R>(work: impl FnOnce() -> R) -> R {
    work()
}

/// How many threads share long work in iSH: an iPhone has two fast cores and
/// four more; the page, the tunnel and iSH's own need some.
#[cfg(feature = "ish")]
const BESIDE: usize = 3;

#[cfg(feature = "ish")]
thread_local! {
    /// This thread is one of `side_by_side`'s.
    static HELPS: Cell<bool> = const { Cell::new(false) };
}

/// `f` over `items`, in iSH `BESIDE` at a time on threads of their own, the
/// earlier ones first; this one lets the page answer meanwhile and calls
/// `tick`. In turn elsewhere, for a single item, and in one of those threads.
#[cfg(feature = "ish")]
pub fn side_by_side<T: Sync, R: Send>(items: &[T], tick: &dyn Fn(), f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if items.len() < 2 || HELPS.with(Cell::get) {
        return in_turn(items, tick, f);
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    let work = || {
        while let Some(i) = Some(next.fetch_add(1, Ordering::SeqCst)).filter(|i| *i < items.len()) {
            let out = f(&items[i]);
            *lock(&done[i]) = Some(out);
        }
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..BESIDE.min(items.len())).filter_map(|_| {
            std::thread::Builder::new().name("beside".into()).stack_size(1 << 20).spawn_scoped(scope, || {
                HELPS.with(|h| h.set(true));
                work();
                cpu::note();
            }).ok()
        }).collect();
        if handles.is_empty() {
            work(); // no thread to be had
        }
        while handles.iter().any(|h| !h.is_finished()) {
            check_in();
            tick();
            crate::rootshell::nap(Duration::from_millis(5));
        }
        for h in handles {
            if let Err(e) = h.join() {
                std::panic::resume_unwind(e);
            }
        }
    });
    tick();
    done.into_iter().map(|d| d.into_inner().unwrap_or_else(|e| e.into_inner()).expect("every item done")).collect()
}

#[cfg(not(feature = "ish"))]
pub fn side_by_side<T, R>(items: &[T], tick: &dyn Fn(), f: impl Fn(&T) -> R) -> Vec<R> {
    in_turn(items, tick, f)
}

fn in_turn<T, R>(items: &[T], tick: &dyn Fn(), f: impl Fn(&T) -> R) -> Vec<R> {
    items.iter().map(|item| {
        check_in();
        let out = f(item);
        tick();
        out
    }).collect()
}

/// Work that blocks (a connection and its TLS handshake, an mDNS question,
/// an RSA key), on a thread of its own in iSH, which runs each thread on
/// one of the iPhone's cores: awaited without holding up the page and the
/// tunnel, and in parallel with them. Elsewhere (rootshell has no threads)
/// in place. A panic in it is the awaiting task's.
pub async fn off_thread<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> R {
    #[cfg(feature = "ish")]
    match beside(work) {
        Ok(handle) => {
            let mut wait = Duration::from_millis(1);
            while !handle.is_finished() {
                time::sleep(wait).await;
                wait = (wait * 2).min(Duration::from_millis(20));
            }
            handle.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
        }
        Err(work) => work(),
    }
    #[cfg(not(feature = "ish"))]
    work()
}

/// `off_thread` for a function that isn't async: the thread is waited for
/// with `check_in`, so the page and the tunnel keep going meanwhile.
pub fn wait_beside<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> R {
    #[cfg(feature = "ish")]
    {
        match beside(work) {
            Ok(handle) => {
                while !handle.is_finished() {
                    check_in();
                    crate::rootshell::nap(Duration::from_millis(5));
                }
                handle.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
            }
            Err(work) => work(),
        }
    }
    #[cfg(not(feature = "ish"))]
    work()
}

/// A thread for `work`, or `work` back when none can start.
#[cfg(feature = "ish")]
fn beside<R: Send + 'static, F: FnOnce() -> R + Send + 'static>(work: F)
    -> Result<std::thread::JoinHandle<R>, F>
{
    let kept = Arc::new(Mutex::new(Some(work)));
    let taken = kept.clone();
    match std::thread::Builder::new().name("beside".into()).spawn(move || {
        let work = lock(&taken).take().expect("the work, given once");
        let out = work();
        cpu::note();
        out
    }) {
        Ok(handle) => Ok(handle),
        Err(_) => Err(lock(&kept).take().expect("the work, not started")),
    }
}

/// What the threads used of the CPU since `Used::now`, for the log: in iSH
/// alone, where it's what iOS may hold against an app in the background.
pub struct Used {
    #[cfg(feature = "ish")]
    from: Duration,
}

impl Used {
    pub fn now() -> Used {
        Used {
            #[cfg(feature = "ish")]
            from: cpu::spent(),
        }
    }

    /// ", 12.3 s of CPU"; nothing elsewhere.
    pub fn said(&self) -> String {
        #[cfg(feature = "ish")]
        return format!(", {:.1} s of CPU", cpu::spent().saturating_sub(self.from).as_secs_f64());
        #[cfg(not(feature = "ish"))]
        String::new()
    }
}

/// From inside a long computation, every 50 ms at most: due timers, a
/// short look at the sockets, and up to 32 woken tasks (never the one
/// computing: it is the one being polled). This keeps WebKit going too.
pub fn check_in() {
    let now = Instant::now();
    if LAST_CHECK_IN.with(|l| l.get()).is_some_and(|t| now.duration_since(t) < Duration::from_millis(50)) {
        return;
    }
    LAST_CHECK_IN.with(|l| l.set(Some(now)));
    #[cfg(feature = "ish")]
    {
        let helps = HELPS.with(Cell::get);
        cpu::pace(!helps);
        if helps {
            return; // the tasks are the main thread's
        }
    }
    EXECUTOR.with(|ex| {
        time::fire();
        io::turn(Some(now));
        ex.run(32);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn tasks_timers_and_results() {
        let order = Rc::new(RefCell::new(Vec::new()));
        let o = order.clone();
        let out = block_on(async move {
            let a = { let o = o.clone(); spawn(async move { time::sleep(Duration::from_millis(30)).await; o.borrow_mut().push("a"); 1 }) };
            let b = { let o = o.clone(); spawn(async move { time::sleep(Duration::from_millis(5)).await; o.borrow_mut().push("b"); 2 }) };
            let never = spawn(async { time::sleep(Duration::from_secs(60)).await; 3 });
            never.abort();
            (a.await.unwrap() + b.await.unwrap(), never.await.is_err())
        });
        assert_eq!(out, (3, true));
        assert_eq!(*order.borrow(), ["b", "a"]);
    }

    #[test]
    fn timeouts_end_waits() {
        block_on(async {
            let started = Instant::now();
            let r = time::timeout(Duration::from_millis(20), time::sleep(Duration::from_secs(5))).await;
            assert!(r.is_err() && started.elapsed() < Duration::from_secs(2));
            assert_eq!(time::timeout(Duration::from_secs(5), async { 7 }).await.unwrap(), 7);
        });
    }

    #[test]
    fn check_in_runs_other_tasks_during_a_computation() {
        let ticks = Rc::new(Cell::new(0));
        let t = ticks.clone();
        block_on(async move {
            let counter = spawn(async move {
                loop {
                    time::sleep(Duration::from_millis(10)).await;
                    t.set(t.get() + 1);
                }
            });
            yield_now().await;
            let started = Instant::now();
            block_in_place(|| while started.elapsed() < Duration::from_millis(400) { check_in(); });
            counter.abort();
        });
        assert!(ticks.get() >= 3, "{} ticks", ticks.get());
    }
}
