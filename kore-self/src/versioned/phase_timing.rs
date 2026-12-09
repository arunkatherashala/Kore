//! S1: commit phase timers (cargo feature `commit-phase-timing`, default off).
//!
//! `ph!(PHASE, expr)` evaluates `expr` and, only with the feature on, adds its wall time to the phase.
//! Use only inside `versioned/mod.rs` (the path `phase_timing::add` resolves there). With the feature off the macro is the bare expression, so a normal build runs the same code and
//! writes the same bytes. The timers only read `Instant::now()`; they never look at the data.

#[cfg(feature = "commit-phase-timing")]
macro_rules! ph {
    ($p:expr, $e:expr) => {{
        let t0 = std::time::Instant::now();
        let r = $e;
        phase_timing::add($p, t0);
        r
    }};
}
#[cfg(not(feature = "commit-phase-timing"))]
macro_rules! ph {
    ($p:expr, $e:expr) => {
        $e
    };
}

pub const RECOVER: usize = 0;
pub const CONFLICT: usize = 1;
pub const STAGE: usize = 2;
pub const DICT: usize = 3;
pub const ENCODE: usize = 4;
pub const SEG_WRITE: usize = 5;
pub const SEG_FSYNC: usize = 6;
pub const SEG_RENAME: usize = 7;
pub const DIR_FSYNC: usize = 8;
pub const MANIFEST_WRITE: usize = 9;
pub const MANIFEST_FSYNC: usize = 10;
pub const N: usize = 11;
pub const NAMES: [&str; N] = ["recover", "conflict", "stage", "dict", "encode", "segment write", "segment fsync", "segment rename", "directory fsync", "MANIFEST write", "MANIFEST fsync"];

#[cfg(feature = "commit-phase-timing")]
static NS: [std::sync::atomic::AtomicU64; N] = [const { std::sync::atomic::AtomicU64::new(0) }; N];

#[cfg(feature = "commit-phase-timing")]
pub fn add(p: usize, t0: std::time::Instant) {
    NS[p].fetch_add(t0.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Nanoseconds per phase since the last call, and reset to zero.
#[cfg(feature = "commit-phase-timing")]
pub fn take() -> [u64; N] {
    let mut out = [0u64; N];
    for (o, a) in out.iter_mut().zip(NS.iter()) {
        *o = a.swap(0, std::sync::atomic::Ordering::Relaxed);
    }
    out
}
