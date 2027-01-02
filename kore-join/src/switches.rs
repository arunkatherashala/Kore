//! Fast-path switches with a per-query overlay (docs/VERIFY_RACE.md).
//!
//! A [`Switch`] is on when it was turned on for the whole process (`store`, A/B tests) or when the query on this
//! thread runs under an [`Overlay`] that includes it. An overlay query runs on a thread pool of its own
//! ([`run_with`]) whose threads all carry the overlay, so its parallel loops see it too, and no job of another
//! query can be picked up by (or handed to) those threads.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// A set of switches (one bit each).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Overlay(u128);

thread_local! {
    static CURRENT: Cell<u128> = const { Cell::new(0) };
    /// `Some`: `store(true)` on this thread collects bits instead of changing the process (`capture`).
    static CAPTURE: Cell<Option<u128>> = const { Cell::new(None) };
}

/// One switch. `bit` (0..128) must be unique in the process: 0..=7 are kore-join's, the rest kore-sql's
/// (`testing.rs`; a unit test in kore-sql `selfcheck.rs` finds a bit used twice).
pub struct Switch {
    on: AtomicBool,
    bit: u128,
}

impl Switch {
    pub const fn new(bit: u32) -> Self {
        Switch { on: AtomicBool::new(false), bit: 1u128 << bit }
    }
    #[inline]
    pub fn load(&self, o: Ordering) -> bool {
        self.on.load(o) || CURRENT.with(|c| c.get()) & self.bit != 0
    }
    pub fn store(&self, on: bool, o: Ordering) {
        match CAPTURE.with(|c| c.get()) {
            Some(m) => CAPTURE.with(|c| c.set(Some(if on { m | self.bit } else { m & !self.bit }))),
            None => self.on.store(on, o),
        }
    }
}

/// The switches the setters called by `f` turn on, without turning them on.
pub fn capture(f: impl FnOnce()) -> Overlay {
    struct Restore(Option<u128>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CAPTURE.with(|c| c.set(self.0));
        }
    }
    let _r = Restore(CAPTURE.with(|c| c.replace(Some(0))));
    f();
    Overlay(CAPTURE.with(|c| c.get()).unwrap_or(0))
}

/// The overlay of the query running on this thread (empty = none).
#[inline]
pub fn current() -> Overlay {
    Overlay(CURRENT.with(|c| c.get()))
}

/// Idle pools kept for the next overlay query. A pool serves one query at a time: the thread-local state of a
/// query (errors, UDFs) must not meet another query's jobs.
static IDLE: Mutex<Vec<(Overlay, usize, rayon::ThreadPool)>> = Mutex::new(Vec::new());
const IDLE_MAX: usize = 2;
/// The query moves off its caller's thread, whose stack may be larger than a default worker's.
const STACK: usize = 16 << 20;

/// Run `f` with the switches of `o` on, for `f` only. A panic in `f` reaches the caller; nothing needs restoring.
/// `Err` when the threads cannot be started.
pub fn run_with<R: Send>(o: Overlay, f: impl FnOnce() -> R + Send) -> Result<R, String> {
    let n = rayon::current_num_threads();
    let idle = {
        let mut g = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().position(|(io, k, _)| *io == o && *k == n).map(|i| g.swap_remove(i).2)
    };
    let pool = match idle {
        Some(p) => p,
        None => rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .stack_size(STACK)
            .thread_name(|i| format!("kore-overlay-{i}"))
            .start_handler(move |_| CURRENT.with(|c| c.set(o.0)))
            .build()
            .map_err(|e| format!("cannot start threads: {e}"))?,
    };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.install(f)));
    {
        let mut g = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= IDLE_MAX {
            g.remove(0);
        }
        g.push((o, n, pool));
    }
    r.map_err(|p| std::panic::resume_unwind(p))
}
