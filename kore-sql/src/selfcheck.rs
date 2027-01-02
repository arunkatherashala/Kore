//! Self-checking mode (docs/DIRECTION.md stage S1).
//!
//! `SET verify = 'off' | 'all' | 'sample:<p>'` (or `KqlContext::set_verify`): a read-only query is also run on the
//! reference path (every fast path switched off, `testing::run_reference`) and the two answers are
//! compared: same column count, same row count, same rows (in order only when the statement has an ORDER BY),
//! numbers within a relative tolerance of 1e-9, NULL equal to NULL. On a mismatch the REFERENCE answer is returned
//! and an entry is recorded (`KqlContext::verify_log`, SQL `SELECT * FROM kore_verify_log()`). When the reference
//! path fails (error or panic) the statement FAILS with a "not verified" error: a picked statement is never
//! answered unchecked (docs/VERIFY_EVIDENCE.md).
//!
//! The switches are off for the reference run only (kore-join `switches`): queries running at the same moment are not
//! affected, and verified queries may run at the same time (docs/VERIFY_RACE.md).
//! Sampling is deterministic: query number `n` (counted per context) is checked when
//! `splitmix64(seed ^ n ^ fnv(sql)) / 2^64 < p` (`SET verify_seed = <u64>`, default 0).

use kore_core::{Column, ColumnData, DataBlock, KoreError};
use std::cell::{Cell, RefCell};
use std::sync::Mutex;

/// What the self-checking mode does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VerifyMode {
    Off,
    All,
    /// Check each eligible query with this probability (0..=1), deterministically from the seed.
    Sample(f64),
}

impl Default for VerifyMode {
    fn default() -> Self {
        VerifyMode::Off
    }
}

impl VerifyMode {
    /// `off`, `all`, `sample:<p>` (`p` in 0..=1).
    pub fn parse(s: &str) -> Option<VerifyMode> {
        let s = s.trim().trim_matches(|c| c == '\'' || c == '"' || c == '`').trim().to_ascii_lowercase();
        match s.as_str() {
            "off" | "none" | "false" | "0" => Some(VerifyMode::Off),
            "all" | "on" | "true" | "1" => Some(VerifyMode::All),
            _ => {
                let p: f64 = s.strip_prefix("sample:")?.trim().parse().ok()?;
                if (0.0..=1.0).contains(&p) {
                    Some(VerifyMode::Sample(p))
                } else {
                    None
                }
            }
        }
    }
    pub fn label(&self) -> String {
        match self {
            VerifyMode::Off => "off".into(),
            VerifyMode::All => "all".into(),
            VerifyMode::Sample(p) => format!("sample:{p}"),
        }
    }
}

/// One recorded event of the self-checking mode.
#[derive(Clone, Debug)]
pub struct VerifyEntry {
    /// Number of the query in this context's verified sequence.
    pub seq: u64,
    /// `mismatch` (the reference answer was returned) or `reference_error` (the reference path failed; the
    /// statement returned an error).
    pub kind: String,
    pub query: String,
    /// Plan / switch summary of the fast run.
    pub fast_plan: String,
    /// Plan / switch summary of the reference run.
    pub reference_plan: String,
    pub fast_rows: usize,
    pub reference_rows: usize,
    /// First difference (column names, row count or the first differing row of both answers), or the error.
    pub first_diff: String,
}

#[derive(Default)]
struct Inner {
    mode: VerifyMode,
    seed: u64,
    seen: u64,
    checked: u64,
    mismatches: u64,
    ref_errors: u64,
    log: Vec<VerifyEntry>,
}

/// Per-context state (shared by clones of the context).
pub(crate) struct VerifyState(Mutex<Inner>);

/// `KORE_VERIFY=all|sample:<p>` sets the starting mode of every new context (so whole harnesses and test binaries
/// can run self-checked); `KORE_VERIFY_TRACE=1` prints one `[verify] ..` line per checked query to stderr.
fn env_mode() -> VerifyMode {
    static M: std::sync::OnceLock<VerifyMode> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("KORE_VERIFY").ok().and_then(|v| VerifyMode::parse(&v)).unwrap_or(VerifyMode::Off))
}
fn trace() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("KORE_VERIFY_TRACE").is_some())
}

impl Default for VerifyState {
    fn default() -> Self {
        VerifyState(Mutex::new(Inner { mode: env_mode(), ..Inner::default() }))
    }
}

/// Counters of the self-checking mode.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VerifyStats {
    /// Queries that ran on both paths and were compared.
    pub checked: u64,
    pub mismatches: u64,
    pub reference_errors: u64,
}

const LOG_MAX: usize = 1000;

thread_local! {
    static IN_VERIFY: Cell<bool> = const { Cell::new(false) };
    static OUTCOME: Cell<&'static str> = const { Cell::new("not_verified_off") };
    static FAIL_REFERENCE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// What `run` did with the last statement of this thread (evidence records; an outer statement writes last).
pub(crate) fn last_outcome() -> &'static str {
    OUTCOME.with(Cell::get)
}

/// TEST ONLY: make the reference path of statements run on this thread fail with this message (`"panic"` = panic).
#[doc(hidden)]
pub fn fail_reference_for_test(message: Option<&str>) {
    FAIL_REFERENCE.with(|f| *f.borrow_mut() = message.map(String::from));
}

fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

impl VerifyState {
    pub(crate) fn set_mode(&self, m: VerifyMode) {
        self.0.lock().unwrap().mode = m;
    }
    pub(crate) fn mode(&self) -> VerifyMode {
        self.0.lock().unwrap().mode
    }
    pub(crate) fn set_seed(&self, s: u64) {
        let mut g = self.0.lock().unwrap();
        g.seed = s;
        g.seen = 0;
    }
    pub(crate) fn log(&self) -> Vec<VerifyEntry> {
        self.0.lock().unwrap().log.clone()
    }
    pub(crate) fn clear(&self) {
        let mut g = self.0.lock().unwrap();
        g.log.clear();
        g.checked = 0;
        g.mismatches = 0;
        g.ref_errors = 0;
        g.seen = 0;
    }
    pub(crate) fn stats(&self) -> VerifyStats {
        let g = self.0.lock().unwrap();
        VerifyStats { checked: g.checked, mismatches: g.mismatches, reference_errors: g.ref_errors }
    }
    /// Whether this statement is checked (and its sequence number). Off, nested calls and statements that are
    /// not read-only or not deterministic are never checked.
    fn pick(&self, sql: &str) -> Option<u64> {
        let mode = self.mode();
        if mode == VerifyMode::Off || IN_VERIFY.with(|c| c.get()) || crate::testing::in_reference() || !eligible(sql) {
            return None;
        }
        let mut g = self.0.lock().unwrap();
        let n = g.seen;
        g.seen += 1;
        let take = match mode {
            VerifyMode::Off => false,
            VerifyMode::All => true,
            VerifyMode::Sample(p) => {
                (splitmix64(g.seed ^ n.wrapping_mul(0x9E37_79B9) ^ fnv(sql)) as f64 / 18446744073709551616.0) < p
            }
        };
        if take {
            Some(n)
        } else {
            None
        }
    }
    fn record(&self, e: VerifyEntry) {
        if trace() {
            eprintln!(
                "[verify] {} seq={} fast_rows={} reference_rows={} diff={} query={}",
                e.kind,
                e.seq,
                e.fast_rows,
                e.reference_rows,
                e.first_diff,
                e.query.split_whitespace().collect::<Vec<_>>().join(" ")
            );
        }
        let mut g = self.0.lock().unwrap();
        if e.kind == "mismatch" {
            g.mismatches += 1
        } else {
            g.ref_errors += 1
        }
        if g.log.len() < LOG_MAX {
            g.log.push(e);
        }
    }
}

/// Read-only SELECT / WITH statements without non-deterministic functions.
fn eligible(sql: &str) -> bool {
    let u = sql.trim_start().trim_start_matches('(').trim_start().to_ascii_uppercase();
    if !(u.starts_with("SELECT") || u.starts_with("WITH")) {
        return false;
    }
    // non-deterministic functions, matched as whole words (`p_brand` is not RAND)
    const NONDET: [&str; 16] = [
        "RAND",
        "RANDOM",
        "UUID",
        "UUID_STRING",
        "NOW",
        "CURRENT_TIMESTAMP",
        "CURRENT_TIME",
        "CURRENT_DATE",
        "SYSDATE",
        "GETDATE",
        "LOCALTIMESTAMP",
        "SEQ1",
        "SEQ2",
        "SEQ4",
        "SEQ8",
        "KORE_VERIFY_LOG",
    ];
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let b = u.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if word(b[i]) {
            let j = (i..b.len()).find(|&j| !word(b[j])).unwrap_or(b.len());
            if NONDET.contains(&&u[i..j]) {
                return false;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    // a WITH that ends in DML is not read-only
    !(u.starts_with("WITH") && ["INSERT ", "UPDATE ", "DELETE ", "MERGE "].iter().any(|w| u.contains(w)))
}

/// Whether the result order is part of the answer, and whether a LIMIT without ORDER BY makes the row set
/// itself unspecified (then only the shape is compared).
pub(crate) fn order_shape(sql: &str, ctx: &crate::KqlContext) -> (bool, bool) {
    match crate::executor::parse_for_verify(sql, ctx) {
        Some(q) => {
            let body = q.body.as_ref();
            let ordered =
                !q.order_by.is_empty() || (q.set_ops.is_empty() && body.is_some_and(|b| !b.order_by.is_empty()));
            let limited = q.limit.is_some()
                || q.offset.is_some()
                || (q.set_ops.is_empty() && body.is_some_and(|b| b.limit.is_some() || b.offset.is_some()));
            (ordered, limited && !ordered)
        }
        None => {
            let u = sql.to_ascii_uppercase();
            (false, (u.contains(" LIMIT ") || u.contains(" TOP ")) && !u.contains("ORDER BY"))
        }
    }
}

/// Run `fast` (the normal query), and when this statement is picked, the same query on the reference path;
/// compare and return the reference answer on a mismatch.
pub(crate) fn run(
    ctx: &crate::KqlContext,
    sql: &str,
    fast: impl Fn() -> Result<DataBlock, KoreError> + Sync,
) -> Result<DataBlock, KoreError> {
    let Some(seq) = ctx.verify_state().pick(sql) else {
        let why = match ctx.verify_state().mode() {
            VerifyMode::Off => "not_verified_off",
            _ if !eligible(sql) => "not_verified_ineligible",
            _ => "not_verified_not_sampled",
        };
        let r = fast();
        OUTCOME.with(|o| o.set(why));
        return r;
    };
    IN_VERIFY.with(|c| c.set(true));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_VERIFY.with(|c| c.set(false));
        }
    }
    let _reset = Reset;
    let fres = fast();
    let Ok(fblock) = fres else { return fres };
    // the switches are off for this run only (never process-wide: other queries may be running, docs/VERIFY_RACE.md);
    // a panic on the reference path is a reference failure, not the caller's
    let injected = FAIL_REFERENCE.with(|f| f.borrow().clone());
    let rres = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match injected {
        Some(m) if m == "panic" => panic!("injected reference panic"),
        Some(m) => Ok(Err(KoreError::InvalidArgument(m))),
        None => crate::testing::run_reference(&fast),
    }))
    .unwrap_or_else(|_| Err("reference path panicked".into()))
    .unwrap_or_else(|e| Err(KoreError::InvalidArgument(e)));
    let fast_plan = format!("fast paths on (default switches){}", ctx.plan_summary(sql));
    let reference_plan = format!(
        "reference: all {} fast-path switches off ({})",
        crate::testing::FAST_PATH_SWITCHES.len(),
        crate::testing::FAST_PATH_SWITCHES.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(",")
    );
    let st = ctx.verify_state();
    st.0.lock().unwrap().checked += 1;
    let rblock = match rres {
        Ok(b) => b,
        Err(e) => {
            st.record(VerifyEntry {
                seq,
                kind: "reference_error".into(),
                query: sql.to_string(),
                fast_plan,
                reference_plan,
                fast_rows: fblock.num_rows,
                reference_rows: 0,
                first_diff: format!("reference failed: {e}"),
            });
            return Err(KoreError::InvalidArgument(format!(
                "verify: not verified, the reference path failed, so no answer is returned: {e}"
            )));
        }
    };
    let (ordered, shape_only) = order_shape(sql, ctx);
    match compare(&fblock, &rblock, ordered, shape_only) {
        None => {
            if trace() {
                eprintln!("[verify] ok seq={seq} rows={}", fblock.num_rows);
            }
            OUTCOME.with(|o| o.set(if shape_only { "shape_only" } else { "verified" }));
            Ok(fblock)
        }
        Some(diff) => {
            st.record(VerifyEntry {
                seq,
                kind: "mismatch".into(),
                query: sql.to_string(),
                fast_plan,
                reference_plan,
                fast_rows: fblock.num_rows,
                reference_rows: rblock.num_rows,
                first_diff: diff,
            });
            OUTCOME.with(|o| o.set("mismatch_reference_returned"));
            Ok(rblock)
        }
    }
}

#[derive(Clone, Debug)]
enum V {
    Null,
    I(i64),
    F(f64),
    B(bool),
    S(String),
}

fn cell(c: &ColumnData, r: usize) -> V {
    match c {
        ColumnData::Int64(v) => v[r].map_or(V::Null, V::I),
        ColumnData::Float64(v) => v[r].map_or(V::Null, V::F),
        ColumnData::Bool(v) => v[r].map_or(V::Null, V::B),
        _ => c.get_str(r).map_or(V::Null, |s| V::S(s.to_string())),
    }
}

fn num_eq(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-9 * a.abs().max(b.abs())
}

fn v_eq(a: &V, b: &V) -> bool {
    match (a, b) {
        (V::Null, V::Null) => true,
        (V::I(x), V::I(y)) => x == y,
        (V::I(x), V::F(y)) | (V::F(y), V::I(x)) => num_eq(*x as f64, *y),
        (V::F(x), V::F(y)) => num_eq(*x, *y),
        (V::B(x), V::B(y)) => x == y,
        (V::S(x), V::S(y)) => x == y,
        _ => false,
    }
}

/// Sort key of a cell: numbers rounded to 9 significant digits so values within the tolerance sort together.
fn v_key(v: &V) -> String {
    match v {
        V::Null => "\u{0}N".into(),
        V::I(x) => format!("n{:.8e}", *x as f64),
        V::F(x) if x.is_nan() => "nNaN".into(),
        V::F(x) => format!("n{:.8e}", if *x == 0.0 { 0.0 } else { *x }),
        V::B(x) => format!("b{x}"),
        V::S(s) => format!("s{s}"),
    }
}

fn show(row: &[V]) -> String {
    row.iter()
        .map(|v| match v {
            V::Null => "NULL".into(),
            V::I(x) => x.to_string(),
            V::F(x) => format!("{x:?}"),
            V::B(x) => x.to_string(),
            V::S(s) => format!("'{s}'"),
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// `None` when the answers agree, else a description of the first difference.
fn compare(f: &DataBlock, r: &DataBlock, ordered: bool, shape_only: bool) -> Option<String> {
    let fnames: Vec<&str> = f.columns.iter().map(|c| c.name.as_str()).collect();
    let rnames: Vec<&str> = r.columns.iter().map(|c| c.name.as_str()).collect();
    // Column names are not compared: an unaliased expression is named differently by the paths (`expr` /
    // `nvl(orders.qty, 0)`), and a plain column may come back qualified (`partsupp.ps_partkey`) from one and bare
    // from the other (general.rs `strip_qualifiers`). The count and every value are compared.
    if fnames.len() != rnames.len() {
        return Some(format!("column count differs: fast [{}] reference [{}]", fnames.join(", "), rnames.join(", ")));
    }
    if f.num_rows != r.num_rows {
        return Some(format!("row count differs: fast {} reference {}", f.num_rows, r.num_rows));
    }
    if shape_only {
        return None;
    }
    let rows = |b: &DataBlock| -> Vec<Vec<V>> {
        (0..b.num_rows).map(|i| b.columns.iter().map(|c| cell(&c.data, i)).collect()).collect()
    };
    let (mut fr, mut rr) = (rows(f), rows(r));
    if !ordered {
        let sort = |v: &mut Vec<Vec<V>>| v.sort_by_cached_key(|row| row.iter().map(v_key).collect::<Vec<_>>());
        sort(&mut fr);
        sort(&mut rr);
    }
    for (i, (a, b)) in fr.iter().zip(&rr).enumerate() {
        if !a.iter().zip(b).all(|(x, y)| v_eq(x, y)) {
            return Some(format!(
                "{} row {i} differs: fast [{}] reference [{}]",
                if ordered { "ordered" } else { "sorted" },
                show(a),
                show(b)
            ));
        }
    }
    None
}

/// Test-only fault injection (`testing::set_break_fast_path`): change the first numeric cell of a result.
pub(crate) fn corrupt(b: &mut DataBlock) {
    for c in &mut b.columns {
        match &mut c.data {
            ColumnData::Int64(v) => {
                if let Some(x) = v.iter_mut().flatten().next() {
                    *x += 1;
                    return;
                }
            }
            ColumnData::Float64(v) => {
                if let Some(x) = v.iter_mut().flatten().next() {
                    *x = *x * 1.5 + 1.0;
                    return;
                }
            }
            _ => {}
        }
    }
}

/// The log as a table (`SELECT * FROM kore_verify_log()`).
pub(crate) fn log_block(log: &[VerifyEntry]) -> Result<DataBlock, KoreError> {
    let s = |f: &dyn Fn(&VerifyEntry) -> String| ColumnData::Str(log.iter().map(|e| Some(f(e))).collect());
    let i = |f: &dyn Fn(&VerifyEntry) -> i64| ColumnData::Int64(log.iter().map(|e| Some(f(e))).collect());
    DataBlock::new(vec![
        Column { name: "seq".into(), data: i(&|e| e.seq as i64) },
        Column { name: "kind".into(), data: s(&|e| e.kind.clone()) },
        Column { name: "query".into(), data: s(&|e| e.query.clone()) },
        Column { name: "fast_plan".into(), data: s(&|e| e.fast_plan.clone()) },
        Column { name: "reference_plan".into(), data: s(&|e| e.reference_plan.clone()) },
        Column { name: "fast_rows".into(), data: i(&|e| e.fast_rows as i64) },
        Column { name: "reference_rows".into(), data: i(&|e| e.reference_rows as i64) },
        Column { name: "first_diff".into(), data: s(&|e| e.first_diff.clone()) },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_modes() {
        assert_eq!(VerifyMode::parse("'all'"), Some(VerifyMode::All));
        assert_eq!(VerifyMode::parse("off"), Some(VerifyMode::Off));
        assert_eq!(VerifyMode::parse("'sample:0.25'"), Some(VerifyMode::Sample(0.25)));
        assert_eq!(VerifyMode::parse("sample:2"), None);
        assert!(v_eq(&V::F(1.0), &V::F(1.0 + 1e-12)) && !v_eq(&V::F(1.0), &V::F(1.0001)) && v_eq(&V::I(3), &V::F(3.0)));
    }
}

#[cfg(test)]
mod race_tests {
    use crate::testing::{
        active_switches, in_reference, run_reference, run_with_switches, ALL_SWITCHES, FAST_PATH_SWITCHES,
    };
    use rayon::prelude::*;

    /// docs/VERIFY_RACE.md E5
    #[test]
    fn reference_overlay_covers_every_switch_and_every_worker() {
        // semantic or test-only switches the reference leaves alone (see FAST_PATH_SWITCHES)
        const KEPT: [&str; 11] = [
            "no_hash_residual",
            "dquote_string",
            "no_bind_check",
            "old_float_order",
            "no_local_recurse",
            "no_sf_syntax",
            "no_merge_v2",
            "no_charindex_start",
            "no_sf_dialect",
            "break_fast_path",
            "",
        ];
        let want: Vec<&str> = ALL_SWITCHES.iter().map(|(n, _)| *n).filter(|n| !KEPT.contains(n)).collect();
        let want = want.join(",");
        let (own, workers) = run_reference(|| {
            (
                active_switches(),
                (0..512)
                    .into_par_iter()
                    .with_max_len(1)
                    .map(|_| (in_reference(), active_switches()))
                    .collect::<Vec<_>>(),
            )
        })
        .unwrap();
        assert_eq!(own, want);
        assert!(workers.iter().all(|(r, w)| *r && *w == want));
        assert!(!in_reference());
        assert_eq!(active_switches(), "");
    }

    /// Two switches sharing a bit would turn each other on.
    #[test]
    fn every_switch_has_its_own_bit() {
        for (n, _) in FAST_PATH_SWITCHES {
            let on = run_with_switches(&[n], active_switches).unwrap();
            match *n {
                "no_plan" | "no_subq" | "no_gap" => assert!(on.contains(','), "{n}: {on}"),
                _ => assert_eq!(on, *n),
            }
        }
        assert_eq!(active_switches(), "");
    }

    #[test]
    fn a_panic_leaves_no_switch_changed() {
        let r = std::panic::catch_unwind(|| run_reference(|| -> () { panic!("on purpose") }));
        assert!(r.is_err());
        assert_eq!(active_switches(), "");
        assert!(run_reference(in_reference).unwrap());
    }
}
