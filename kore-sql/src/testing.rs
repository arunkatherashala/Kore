//! Switches for differential testing: the same query can be run through the fast paths, the general
//! row-based tail only, and without the column-at-a-time predicate evaluation, and the answers compared.

use kore_join::switches::Switch;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) static FORCE_GENERAL: Switch = Switch::new(8);
pub(crate) static NO_VECEXPR: Switch = Switch::new(9);
pub(crate) static NO_FUSED: Switch = Switch::new(10);

/// Run every SELECT through the general tail (general.rs) instead of the specialised executor paths.
pub fn set_force_general(on: bool) {
    FORCE_GENERAL.store(on, Ordering::Relaxed);
}

/// Evaluate predicates and numeric expressions with the row interpreter only.
pub fn set_no_vecexpr(on: bool) {
    NO_VECEXPR.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn force_general() -> bool {
    FORCE_GENERAL.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn no_vecexpr() -> bool {
    NO_VECEXPR.load(Ordering::Relaxed)
}

/// Disable the fused filter+aggregate path (fusedagg.rs) so it can be compared with the ordinary one.
pub fn set_no_fused(on: bool) {
    NO_FUSED.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_fused() -> bool {
    NO_FUSED.load(Ordering::Relaxed)
}

pub(crate) static NO_GS_SHARED: Switch = Switch::new(11);

/// Run ROLLUP / CUBE / GROUPING SETS the old way (every set hashes and aggregates the input rows itself)
/// instead of deriving the coarser sets from the finest one (rollup.rs), so the two can be compared.
pub fn set_no_gs_shared(on: bool) {
    NO_GS_SHARED.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_gs_shared() -> bool {
    NO_GS_SHARED.load(Ordering::Relaxed)
}

pub(crate) static NO_DATE_ACCEL: Switch = Switch::new(12);

/// Disable the ISO-date integer accelerator (dateaccel.rs) so it can be compared with the string path.
pub fn set_no_date_accel(on: bool) {
    NO_DATE_ACCEL.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_date_accel() -> bool {
    // KORE_NO_DATE_ACCEL=1 turns the accelerator off for A/B timing of whole runs
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_DATE_ACCEL.load(Ordering::Relaxed) || *ENV.get_or_init(|| std::env::var_os("KORE_NO_DATE_ACCEL").is_some())
}

/// How many times the date accelerator served a column so far (lets tests assert it was really exercised).
pub fn date_accel_hits() -> usize {
    crate::dateaccel::hits()
}

pub(crate) static NO_HASH_RESIDUAL: AtomicBool = AtomicBool::new(false);

/// Send every explicit join with a complex ON condition through the old row-at-a-time nested loop (A/B oracle).
pub fn set_no_hash_residual(on: bool) {
    NO_HASH_RESIDUAL.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_hash_residual() -> bool {
    NO_HASH_RESIDUAL.load(Ordering::Relaxed)
}
pub(crate) static SLOW_WINDOW: Switch = Switch::new(13);

/// Run window functions through the original (quadratic) reference implementation, for A/B tests.
pub fn set_slow_window(on: bool) {
    SLOW_WINDOW.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn slow_window() -> bool {
    SLOW_WINDOW.load(Ordering::Relaxed)
}

/// How often each new aggregation path served a query (tests assert they were really exercised).
pub(crate) static WIDE_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) static SORTED_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) static SUBSTR_DICT_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// (queries with more than three key columns or float keys, sorted-run aggregations, SUBSTR dictionary columns)
pub fn agg_hits() -> (usize, usize, usize) {
    (WIDE_HITS.load(Ordering::Relaxed), SORTED_HITS.load(Ordering::Relaxed), SUBSTR_DICT_HITS.load(Ordering::Relaxed))
}

pub(crate) static FD_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Aggregations that grouped by the numeric keys only after verifying the text keys follow from them.
pub fn fd_hits() -> usize {
    FD_HITS.load(Ordering::Relaxed)
}

pub(crate) static NO_FD_AGG: Switch = Switch::new(14);

/// Intern every text key column instead of verifying that it follows from the numeric ones.
pub fn set_no_fd_agg(on: bool) {
    NO_FD_AGG.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_fd_agg() -> bool {
    NO_FD_AGG.load(Ordering::Relaxed)
}

pub(crate) static NO_WIDE_AGG: Switch = Switch::new(15);

/// Limit the fused GROUP BY to the old shapes (at most three integer / text columns, serial string interning).
pub fn set_no_wide_agg(on: bool) {
    NO_WIDE_AGG.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_wide_agg() -> bool {
    NO_WIDE_AGG.load(Ordering::Relaxed)
}

pub(crate) static NO_SORTED_AGG: Switch = Switch::new(16);

/// Do not detect sorted key columns in the fused GROUP BY (always hash).
pub fn set_no_sorted_agg(on: bool) {
    NO_SORTED_AGG.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_sorted_agg() -> bool {
    NO_SORTED_AGG.load(Ordering::Relaxed)
}

pub(crate) static NO_SUBSTR_DICT: Switch = Switch::new(17);

/// SUBSTR projections always produce one String per row (no dictionary column for few distinct values).
pub fn set_no_substr_dict(on: bool) {
    NO_SUBSTR_DICT.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_substr_dict() -> bool {
    NO_SUBSTR_DICT.load(Ordering::Relaxed)
}

/// Turn off the parallel join mechanics (partitioned hash build, parallel concatenation / gather / composite
/// key / lazy-join pre-steps) so results can be compared with the original serial code, exactly.
pub fn set_no_par_join(on: bool) {
    kore_join::set_serial_join(on);
}

/// Join text keys through the generic `JoinKey` path (owned Strings, pair list) instead of borrowed keys and
/// row ids (docs/QUERY_SPEED.md); A/B oracle, results are identical.
pub fn set_no_text_join(on: bool) {
    kore_join::set_no_text_join(on);
}

/// Gather plain text from a small join side as plain text again, instead of as dictionary text
/// (docs/QUERY_SPEED.md); A/B oracle, the values are identical.
pub fn set_no_dict_gather(on: bool) {
    kore_join::set_no_dict_gather(on);
}

static NO_EXPR_KEYS: Switch = Switch::new(18);
/// Evaluate GROUP BY expression keys row by row in the general path (the old code) instead of once as a column
/// (docs/QUERY_SPEED.md); A/B oracle.
pub fn set_no_expr_keys(on: bool) {
    NO_EXPR_KEYS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_expr_keys() -> bool {
    NO_EXPR_KEYS.load(Ordering::Relaxed)
}

static NO_TYPED_SORT: Switch = Switch::new(19);
/// Sort window partitions and general-path output with the generic `cmp_keys` comparator on one thread (the
/// old code) instead of typed comparators and the parallel stable sort (docs/QUERY_SPEED.md); A/B oracle.
pub fn set_no_typed_sort(on: bool) {
    NO_TYPED_SORT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_typed_sort() -> bool {
    NO_TYPED_SORT.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn no_par_join() -> bool {
    kore_join::serial_join()
}
pub(crate) static NO_PLAN_SIP: Switch = Switch::new(20);
pub(crate) static NO_PLAN_ORDER: Switch = Switch::new(21);
pub(crate) static NO_STAR_PLAN: Switch = Switch::new(22);
pub(crate) static NO_KEY_INDEX: Switch = Switch::new(23);
pub(crate) static NO_PLAN_LAZY_BASE: Switch = Switch::new(24);
pub(crate) static NO_PLAN_DEFER: Switch = Switch::new(25);
pub(crate) static NO_PLAN_SETS_FIRST: Switch = Switch::new(26);
pub(crate) static PLAN_SETS_FIRST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) static NO_PLAN_PACK: Switch = Switch::new(27);
pub(crate) static PLAN_PACKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Disable the bitmap/hash-set SIP side channel and derived equalities (back to capped `IN (...)` lists), for A/B tests.
pub fn set_no_plan_sip(on: bool) {
    NO_PLAN_SIP.store(on, Ordering::Relaxed);
}
/// Disable the statistics-driven comma-join order (back to lookup-first, then FROM order), for A/B tests.
pub fn set_no_plan_order(on: bool) {
    NO_PLAN_ORDER.store(on, Ordering::Relaxed);
}
/// Copy the whole table for a one-table `SELECT *` before filtering (the old behaviour), for A/B tests.
pub fn set_no_star_plan(on: bool) {
    NO_STAR_PLAN.store(on, Ordering::Relaxed);
}
/// Always scan for `col = int` / `col IN (ints)` instead of using the adaptive key index (keyindex.rs), for A/B tests.
pub fn set_no_key_index(on: bool) {
    NO_KEY_INDEX.store(on, Ordering::Relaxed);
}
/// Load the base table of a comma join eagerly (the old behaviour), for A/B tests.
pub fn set_no_plan_lazy_base(on: bool) {
    NO_PLAN_LAZY_BASE.store(on, Ordering::Relaxed);
}
/// Gather payload columns after every join (the old behaviour) instead of once for the final rows, for A/B tests.
pub fn set_no_plan_defer(on: bool) {
    NO_PLAN_DEFER.store(on, Ordering::Relaxed);
}
/// Hash multi-column join keys instead of packing Int64 key tuples exactly (the old behaviour), for A/B tests.
pub fn set_no_plan_pack(on: bool) {
    NO_PLAN_PACK.store(on, Ordering::Relaxed);
}
/// How many multi-key joins used the exact packed key so far.
pub fn plan_packed_joins() -> usize {
    PLAN_PACKED.load(Ordering::Relaxed)
}
/// Evaluate a table's own predicate before its SIP key sets (the old order), for A/B tests.
pub fn set_no_plan_sets_first(on: bool) {
    NO_PLAN_SETS_FIRST.store(on, Ordering::Relaxed);
}
/// How many table loads ran their key sets before the predicate so far.
pub fn plan_sets_first_loads() -> usize {
    PLAN_SETS_FIRST.load(Ordering::Relaxed)
}
/// Turn every join-planner optimisation off (or on) at once.
pub fn set_no_plan(on: bool) {
    set_no_plan_sets_first(on);
    set_no_plan_sip(on);
    set_no_plan_order(on);
    set_no_plan_lazy_base(on);
    set_no_plan_defer(on);
    set_no_plan_pack(on);
}

fn env_flag(name: &str, cell: &'static std::sync::OnceLock<bool>) -> bool {
    *cell.get_or_init(|| std::env::var_os(name).is_some())
}

#[inline]
pub(crate) fn no_plan_sip() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PLAN_SIP.load(Ordering::Relaxed) || env_flag("KORE_NO_PLAN_SIP", &E)
}
#[inline]
pub(crate) fn no_key_index() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_KEY_INDEX.load(Ordering::Relaxed) || env_flag("KORE_NO_KEY_INDEX", &E)
}
#[inline]
pub(crate) fn no_star_plan() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_STAR_PLAN.load(Ordering::Relaxed) || env_flag("KORE_NO_STAR_PLAN", &E)
}
#[inline]
pub(crate) fn no_plan_order() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PLAN_ORDER.load(Ordering::Relaxed) || env_flag("KORE_NO_PLAN_ORDER", &E)
}
#[inline]
pub(crate) fn no_plan_defer() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PLAN_DEFER.load(Ordering::Relaxed) || env_flag("KORE_NO_PLAN_DEFER", &E)
}
#[inline]
pub(crate) fn no_plan_pack() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PLAN_PACK.load(Ordering::Relaxed) || env_flag("KORE_NO_PLAN_PACK", &E)
}
#[inline]
pub(crate) fn no_plan_sets_first() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PLAN_SETS_FIRST.load(Ordering::Relaxed) || env_flag("KORE_NO_PLAN_SETS_FIRST", &E)
}
#[inline]
pub(crate) fn no_plan_lazy_base() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PLAN_LAZY_BASE.load(Ordering::Relaxed) || env_flag("KORE_NO_PLAN_LAZY_BASE", &E)
}

pub(crate) static PLAN_SIP_SETS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) static PLAN_DERIVED_EQS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many SIP key sets were applied to a table load so far (lets tests assert the planner path was exercised).
pub fn plan_sip_sets() -> usize {
    PLAN_SIP_SETS.load(Ordering::Relaxed)
}
/// How many transitive equalities the planner derived so far.
pub fn plan_derived_equalities() -> usize {
    PLAN_DERIVED_EQS.load(Ordering::Relaxed)
}

pub(crate) static PLAN_DEFERRED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How many tables had their payload columns gathered after the last join (late materialisation) so far.
pub fn plan_deferred_tables() -> usize {
    PLAN_DEFERRED.load(Ordering::Relaxed)
}

pub(crate) static PLAN_ESTIMATED_PICKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How many join steps picked their next table from distinct-key estimates so far.
pub fn plan_estimated_picks() -> usize {
    PLAN_ESTIMATED_PICKS.load(Ordering::Relaxed)
}

pub(crate) static NO_STMT_CACHE: Switch = Switch::new(28);

/// Re-parse every statement instead of reusing the cached AST.
pub fn set_no_stmt_cache(on: bool) {
    NO_STMT_CACHE.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_stmt_cache() -> bool {
    NO_STMT_CACHE.load(Ordering::Relaxed)
}

pub(crate) static DQUOTE_STRING: AtomicBool = AtomicBool::new(false);

/// Process-wide: read `"abc"` as a string literal (the old Spark reading) in every context and in
/// `parse_query`, as if each context had `set_dquote_strings(true)` (docs/DQUOTE_IDENT.md).
pub fn set_dquote_string(on: bool) {
    DQUOTE_STRING.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn dquote_string() -> bool {
    DQUOTE_STRING.load(Ordering::Relaxed)
}

pub(crate) static NO_SERIAL_SMALL: Switch = Switch::new(29);

/// Always take the parallel code path, even for tiny inputs.
pub fn set_no_serial_small(on: bool) {
    NO_SERIAL_SMALL.store(on, Ordering::Relaxed);
}

#[inline]
#[allow(dead_code)]
pub(crate) fn no_serial_small() -> bool {
    NO_SERIAL_SMALL.load(Ordering::Relaxed)
}
pub(crate) static NO_DEFER_GB: Switch = Switch::new(30);
pub(crate) static DEFER_GB_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Gather text/payload group keys before the GROUP BY (the old behaviour) instead of after it, for A/B tests.
pub fn set_no_defer_gb(on: bool) {
    NO_DEFER_GB.store(on, Ordering::Relaxed);
}
/// How many aggregations grouped without the deferred payload keys and gathered them afterwards so far.
pub fn defer_gb_hits() -> usize {
    DEFER_GB_HITS.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn no_defer_gb() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_DEFER_GB.load(Ordering::Relaxed) || *E.get_or_init(|| std::env::var_os("KORE_NO_DEFER_GB").is_some())
}

pub(crate) static NO_HAVING_PUSH: Switch = Switch::new(31);
pub(crate) static HAVING_PUSH_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Keep every group of an aggregate subquery until the outer `WHERE agg > c` runs (the old behaviour), for A/B tests.
pub fn set_no_having_push(on: bool) {
    NO_HAVING_PUSH.store(on, Ordering::Relaxed);
}
/// How many aggregations dropped groups failing the HAVING threshold before building their output so far.
pub fn having_push_hits() -> usize {
    HAVING_PUSH_HITS.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn no_having_push() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_HAVING_PUSH.load(Ordering::Relaxed) || *E.get_or_init(|| std::env::var_os("KORE_NO_HAVING_PUSH").is_some())
}

pub(crate) static NO_TOPN_EXT: Switch = Switch::new(32);
pub(crate) static TOPN_EXT_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Use the bounded top-N only for NULL-free keys without OFFSET / NULLS clauses (the old behaviour), for A/B tests.
pub fn set_no_topn_ext(on: bool) {
    NO_TOPN_EXT.store(on, Ordering::Relaxed);
}
/// How many ORDER BY ... LIMIT queries used the NULL-aware / OFFSET-aware top-N so far.
pub fn topn_ext_hits() -> usize {
    TOPN_EXT_HITS.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn no_topn_ext() -> bool {
    NO_TOPN_EXT.load(Ordering::Relaxed)
}
// ---- phase 2: subquery / outer-join operators ----
pub(crate) static NO_SUBQ_DIRECT: Switch = Switch::new(33);
pub(crate) static SUBQ_DIRECT_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Evaluate a correlated scalar aggregate subquery over a single table straight from the catalog table (filter ids +
/// one parallel pass over per-outer-key slots) instead of materialising the inner rows first, for A/B tests.
pub fn set_no_subq_direct(on: bool) {
    NO_SUBQ_DIRECT.store(on, Ordering::Relaxed);
}
/// How many correlated scalar subqueries took the direct path so far.
pub fn subq_direct_hits() -> usize {
    SUBQ_DIRECT_HITS.load(Ordering::Relaxed)
}
/// Turn every phase-2 subquery optimisation off (or on) at once.
pub fn set_no_subq(on: bool) {
    set_no_subq_direct(on);
    set_no_subq_leftcount(on);
}

#[inline]
pub(crate) fn no_subq_direct() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_SUBQ_DIRECT.load(Ordering::Relaxed) || env_flag("KORE_NO_SUBQ_DIRECT", &E)
}

pub(crate) static NO_SUBQ_LEFTCOUNT: Switch = Switch::new(34);
pub(crate) static SUBQ_LEFTCOUNT_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Evaluate `a LEFT JOIN b ... GROUP BY a.k` with COUNTs through the joined rows (the old way), for A/B tests.
pub fn set_no_subq_leftcount(on: bool) {
    NO_SUBQ_LEFTCOUNT.store(on, Ordering::Relaxed);
}
/// How many statements took the fused left-join count path so far.
pub fn subq_leftcount_hits() -> usize {
    SUBQ_LEFTCOUNT_HITS.load(Ordering::Relaxed)
}
#[inline]
pub(crate) fn no_subq_leftcount() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_SUBQ_LEFTCOUNT.load(Ordering::Relaxed) || env_flag("KORE_NO_SUBQ_LEFTCOUNT", &E)
}

// ---- TPC-DS round ----
pub(crate) static NO_EXISTS_MULTI: Switch = Switch::new(35);
pub(crate) static EXISTS_MULTI_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Run EXISTS / NOT EXISTS over a multi-table (comma join) subquery per outer row (the old way) instead of turning it
/// into an IN list built once, for A/B tests.
pub fn set_no_exists_multi(on: bool) {
    NO_EXISTS_MULTI.store(on, Ordering::Relaxed);
}
/// How many multi-table EXISTS subqueries were turned into IN lists so far.
pub fn exists_multi_hits() -> usize {
    EXISTS_MULTI_HITS.load(Ordering::Relaxed)
}
#[inline]
pub(crate) fn no_exists_multi() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_EXISTS_MULTI.load(Ordering::Relaxed) || env_flag("KORE_NO_EXISTS_MULTI", &E)
}

pub(crate) static NO_INNER_IMPLICIT: Switch = Switch::new(36);
pub(crate) static INNER_IMPLICIT_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Run leading `JOIN .. ON` inner joins as written (left-deep chain) instead of handing them to the comma-join planner,
/// for A/B tests.
pub fn set_no_inner_implicit(on: bool) {
    NO_INNER_IMPLICIT.store(on, Ordering::Relaxed);
}
/// How many statements had explicit inner joins converted to planner joins so far.
pub fn inner_implicit_hits() -> usize {
    INNER_IMPLICIT_HITS.load(Ordering::Relaxed)
}
#[inline]
pub(crate) fn no_inner_implicit() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_INNER_IMPLICIT.load(Ordering::Relaxed) || env_flag("KORE_NO_INNER_IMPLICIT", &E)
}

pub(crate) static NO_PLANNED_TAIL: Switch = Switch::new(37);
/// Do not plan the comma-join prefix of a statement that also has trailing LEFT JOINs (the old behaviour), for A/B tests.
pub fn set_no_planned_tail(on: bool) {
    NO_PLANNED_TAIL.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_planned_tail() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PLANNED_TAIL.load(Ordering::Relaxed) || env_flag("KORE_NO_PLANNED_TAIL", &E)
}
pub(crate) static NO_DEEP_UNCORR: Switch = Switch::new(38);

/// Treat a subquery that contains nested subqueries as correlated whenever any nested column is foreign to its own
/// level (the old, conservative rule), so the scope-aware check can be compared with it.
pub fn set_no_deep_uncorr(on: bool) {
    NO_DEEP_UNCORR.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_deep_uncorr() -> bool {
    NO_DEEP_UNCORR.load(Ordering::Relaxed)
}

/// Master switch for the p3-gap optimisations (each also has its own switch): everything off = the 830475a4 behaviour.
pub fn set_no_gap(on: bool) {
    set_no_deep_uncorr(on);
    set_no_small_dict(on);
    set_no_proj_take(on);
    set_no_sets_accel(on);
    set_no_semi_fuse(on);
    set_no_semi_direct_int(on);
    set_no_lz_substr(on);
    kore_join::set_no_identity_gather(on);
    set_no_fused_sparse(on);
}

pub(crate) static NO_SMALL_DICT: Switch = Switch::new(39);

/// Keep text columns of small tables as plain strings through joins (no dictionary codes), for A/B comparison.
pub fn set_no_small_dict(on: bool) {
    NO_SMALL_DICT.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_small_dict() -> bool {
    NO_SMALL_DICT.load(Ordering::Relaxed)
}

pub(crate) static NO_PROJ_TAKE: Switch = Switch::new(40);

/// Always clone the source column for a plain-column projection that sits beside computed expressions.
pub fn set_no_proj_take(on: bool) {
    NO_PROJ_TAKE.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_proj_take() -> bool {
    NO_PROJ_TAKE.load(Ordering::Relaxed)
}

pub(crate) static NO_SETS_ACCEL: Switch = Switch::new(41);

/// Key-set-first table loads clone the date strings of the candidate rows even when the date accelerator could serve them.
pub fn set_no_sets_accel(on: bool) {
    NO_SETS_ACCEL.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_sets_accel() -> bool {
    NO_SETS_ACCEL.load(Ordering::Relaxed)
}

pub(crate) static NO_SEMI_FUSE: Switch = Switch::new(42);
pub(crate) static SEMI_FUSE_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Build the inner row list of EXISTS / NOT EXISTS filters before the scan instead of filtering inside it.
pub fn set_no_semi_fuse(on: bool) {
    NO_SEMI_FUSE.store(on, Ordering::Relaxed);
}

pub fn semi_fuse_hits() -> usize {
    SEMI_FUSE_HITS.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn no_semi_fuse() -> bool {
    NO_SEMI_FUSE.load(Ordering::Relaxed)
}

pub(crate) static NO_SEMI_DIRECT_INT: Switch = Switch::new(43);

/// Hash the inner keys of EXISTS / NOT EXISTS even when one exact BIGINT key spans a modest range (flat slot table).
pub fn set_no_semi_direct_int(on: bool) {
    NO_SEMI_DIRECT_INT.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_semi_direct_int() -> bool {
    NO_SEMI_DIRECT_INT.load(Ordering::Relaxed)
}

pub(crate) static NO_LZ_SUBSTR: Switch = Switch::new(44);
pub(crate) static LZ_SUBSTR_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Gather payload text columns that are only read through SUBSTR instead of computing the SUBSTR from the source rows.
pub fn set_no_lz_substr(on: bool) {
    NO_LZ_SUBSTR.store(on, Ordering::Relaxed);
}

pub fn lz_substr_hits() -> usize {
    LZ_SUBSTR_HITS.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn no_lz_substr() -> bool {
    NO_LZ_SUBSTR.load(Ordering::Relaxed)
}

pub(crate) static NO_FUSED_SPARSE: Switch = Switch::new(45);

/// Evaluate fused-aggregate input expressions over whole windows even when few rows pass the filter.
pub fn set_no_fused_sparse(on: bool) {
    NO_FUSED_SPARSE.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_fused_sparse() -> bool {
    NO_FUSED_SPARSE.load(Ordering::Relaxed)
}

pub(crate) static NO_BIND_CHECK: AtomicBool = AtomicBool::new(false);

/// Skip the static column-binding check (bind.rs): an unresolvable column then evaluates to NULL as it used to.
/// `KORE_NO_BIND_CHECK=1` does the same for a whole process.
pub fn set_no_bind_check(on: bool) {
    NO_BIND_CHECK.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_bind_check() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_BIND_CHECK.load(Ordering::Relaxed)
        || *ENV.get_or_init(|| std::env::var("KORE_NO_BIND_CHECK").map_or(false, |v| v == "1"))
}

/// Run only the static column-binding check on `sql` against the tables / views registered in `ctx` (nothing is executed).
/// Used by the corpus tests that validate whole benchmark suites against their schemas.
pub fn bind_check(sql: &str, ctx: &crate::executor::KqlContext) -> Result<(), kore_core::KoreError> {
    let q = crate::parser::parse_query_opts(sql.trim(), ctx.dquote_strings())?;
    crate::bind::check_query(&q, ctx, sql)
}

pub(crate) static NO_EXPR_JOIN: Switch = Switch::new(46);

/// Do not turn equalities with an expression on one side (`a.rn = b.rn + 1`) into hash-join keys, and keep the
/// single-key + post-filter shape of `hash_join_with_residual` (A/B oracle for the expression-key joins).
pub fn set_no_expr_join(on: bool) {
    NO_EXPR_JOIN.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_expr_join() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_EXPR_JOIN.load(Ordering::Relaxed) || *ENV.get_or_init(|| std::env::var_os("KORE_NO_EXPR_JOIN").is_some())
}

pub(crate) static EXPR_JOIN_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Joins that used at least one expression key so far (tests assert the path was really exercised).
pub fn expr_join_hits() -> usize {
    EXPR_JOIN_HITS.load(Ordering::Relaxed)
}

pub(crate) static NO_TYPED_GROUPS: Switch = Switch::new(47);

/// Group by value-per-cell key strings in the general aggregation (the original code) instead of typed key codes.
pub fn set_no_typed_groups(on: bool) {
    NO_TYPED_GROUPS.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_typed_groups() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_TYPED_GROUPS.load(Ordering::Relaxed) || *ENV.get_or_init(|| std::env::var_os("KORE_NO_TYPED_GROUPS").is_some())
}

pub(crate) static NO_SEMI_CTE: Switch = Switch::new(48);
pub(crate) static SEMI_CTE_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Keep self-join pair CTEs (`a.k = b.k AND a.x <> b.x`) that are only used as IN key sets as pair
/// materialisations instead of the distinct key set (semicte.rs), for A/B tests.
pub fn set_no_semi_cte(on: bool) {
    NO_SEMI_CTE.store(on, Ordering::Relaxed);
}

#[inline]
pub(crate) fn no_semi_cte() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_SEMI_CTE.load(Ordering::Relaxed) || *ENV.get_or_init(|| std::env::var_os("KORE_NO_SEMI_CTE").is_some())
}

/// How many pair CTEs were replaced by their key sets so far.
pub fn semi_cte_hits() -> usize {
    SEMI_CTE_HITS.load(Ordering::Relaxed)
}

pub(crate) static NO_UNION_COLS: Switch = Switch::new(49);
/// UNION ALL of numeric columns of different types goes through the row-at-a-time path (A/B tests).
pub fn set_no_union_cols(on: bool) {
    NO_UNION_COLS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_union_cols() -> bool {
    NO_UNION_COLS.load(Ordering::Relaxed)
}

pub(crate) static NO_CONJ_SPLIT: Switch = Switch::new(50);
/// Evaluate a WHERE conjunction that the column path does not cover as one row-wise predicate (A/B tests).
pub fn set_no_conj_split(on: bool) {
    NO_CONJ_SPLIT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_conj_split() -> bool {
    NO_CONJ_SPLIT.load(Ordering::Relaxed)
}

pub(crate) static NO_UNCORR_QUAL: Switch = Switch::new(51);
/// Treat a table qualifier inside a join subquery as an unknown column, i.e. judge `from a, b where a.k = b.k`
/// subqueries correlated (the old behaviour, for A/B tests).
pub fn set_no_uncorr_qual(on: bool) {
    NO_UNCORR_QUAL.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_uncorr_qual() -> bool {
    NO_UNCORR_QUAL.load(Ordering::Relaxed)
}

pub(crate) static NO_EARLY_SCALAR: Switch = Switch::new(52);
/// Leave uncorrelated scalar subqueries of comma-join predicates to the late evaluation (A/B tests).
pub fn set_no_early_scalar(on: bool) {
    NO_EARLY_SCALAR.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_early_scalar() -> bool {
    NO_EARLY_SCALAR.load(Ordering::Relaxed)
}

pub(crate) static NO_CAST_FOLD: Switch = Switch::new(53);
/// Do not fold `CAST('literal' AS DATE)` in comma-join predicates (A/B tests).
pub fn set_no_cast_fold(on: bool) {
    NO_CAST_FOLD.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_cast_fold() -> bool {
    NO_CAST_FOLD.load(Ordering::Relaxed)
}

pub(crate) static NO_UNION_PUSH: Switch = Switch::new(54);
/// Do not push join keys of a comma-joined dimension table into the arms of a UNION ALL derived table (A/B tests).
pub fn set_no_union_push(on: bool) {
    NO_UNION_PUSH.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_union_push() -> bool {
    NO_UNION_PUSH.load(Ordering::Relaxed)
}

// ── docs/AGG_SPEED.md ──

/// `KORE_<NAME>` set in the environment also turns a switch on (A/B timing of whole runs).
fn env_on(name: &'static str, cell: &'static std::sync::OnceLock<bool>) -> bool {
    *cell.get_or_init(|| std::env::var_os(name).is_some())
}

pub(crate) static NO_TYPED_AGG: Switch = Switch::new(55);
pub(crate) static TYPED_AGG_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// General-path GROUP BY with Values per row and row lists per group (the old code) instead of typed group ids and
/// typed accumulators (typedagg.rs). Also `KORE_NO_TYPED_AGG`.
pub fn set_no_typed_agg(on: bool) {
    NO_TYPED_AGG.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_typed_agg() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_TYPED_AGG.load(Ordering::Relaxed) || env_on("KORE_NO_TYPED_AGG", &ENV)
}
/// Aggregations the typed general path served so far.
pub fn typed_agg_hits() -> usize {
    TYPED_AGG_HITS.load(Ordering::Relaxed)
}

pub(crate) static NO_CASE_COL: Switch = Switch::new(56);
pub(crate) static CASE_COL_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Evaluate a searched CASE GROUP BY key row by row (the old code) instead of as one column (casecol.rs).
/// Also `KORE_NO_CASE_COL`.
pub fn set_no_case_col(on: bool) {
    NO_CASE_COL.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_case_col() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_CASE_COL.load(Ordering::Relaxed) || env_on("KORE_NO_CASE_COL", &ENV)
}
/// CASE keys computed as a column so far.
pub fn case_col_hits() -> usize {
    CASE_COL_HITS.load(Ordering::Relaxed)
}

pub(crate) static NO_WINDOW_ORDER: Switch = Switch::new(57);
pub(crate) static WINDOW_ORDER_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// A window query without an outer ORDER BY sorts all its rows again by the window's keys (the old code) instead of
/// concatenating the window's already sorted partitions. Also `KORE_NO_WINDOW_ORDER`.
pub fn set_no_window_order(on: bool) {
    NO_WINDOW_ORDER.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_window_order() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_WINDOW_ORDER.load(Ordering::Relaxed) || env_on("KORE_NO_WINDOW_ORDER", &ENV)
}
/// Window outputs ordered from the window's own partitions so far.
pub fn window_order_hits() -> usize {
    WINDOW_ORDER_HITS.load(Ordering::Relaxed)
}

pub(crate) static NO_AGG_SHADOW: Switch = Switch::new(58);
pub(crate) static AGG_SHADOW_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Copy the columns a GROUP BY expression key reads and compute the key on the copy (the old code) instead of
/// computing it on the registered table first (aggshadow.rs). Also `KORE_NO_AGG_SHADOW`.
pub fn set_no_agg_shadow(on: bool) {
    NO_AGG_SHADOW.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_agg_shadow() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_AGG_SHADOW.load(Ordering::Relaxed) || env_on("KORE_NO_AGG_SHADOW", &ENV)
}
/// Statements whose expression keys were computed on the registered table so far.
pub fn agg_shadow_hits() -> usize {
    AGG_SHADOW_HITS.load(Ordering::Relaxed)
}
// ─── join speed (docs/JOIN_SPEED.md) ─────────────────────────────────────────

static NO_JOIN_CHAIN: Switch = Switch::new(59);
/// Run explicit equi-join chains through the join loop again (A/B oracle for `joinchain::try_join_chain`).
pub fn set_no_join_chain(on: bool) {
    NO_JOIN_CHAIN.store(on, Ordering::Relaxed);
}
pub(crate) fn no_join_chain() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_JOIN_CHAIN.load(Ordering::Relaxed) || env_flag("KORE_NO_JOIN_CHAIN", &E)
}
pub(crate) static JOIN_CHAIN_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How many statements ran their explicit joins as a row-id chain.
pub fn join_chain_hits() -> usize {
    JOIN_CHAIN_HITS.load(Ordering::Relaxed)
}
/// Typed key kernels (dictionary codes looked up once per value, keys read through row ids) off: the gathered-key kernels run.
pub fn set_no_typed_keys(on: bool) {
    kore_join::typed_keys::set_no_typed_keys(on);
}
// ─── synthetic-harness speed (docs/SYNTH_SPEED.md) ───────────────────────────

static NO_FAST_TS: Switch = Switch::new(60);
/// Parse every date / timestamp text with the general parser, and compare a text column with a date literal through
/// `scalar::cmp_str` per row (the old code), instead of the fixed-width parser and the literal parsed once.
/// Also `KORE_NO_FAST_TS`.
pub fn set_no_fast_ts(on: bool) {
    NO_FAST_TS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_fast_ts() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_FAST_TS.load(Ordering::Relaxed) || env_on("KORE_NO_FAST_TS", &ENV)
}

static NO_ORDER_KEY_SHADOW: Switch = Switch::new(61);
pub(crate) static ORDER_KEY_SHADOW_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Copy fixed-width text columns that a statement only sorts on (window ORDER BY / PARTITION BY, IS NULL) and sort
/// on the text (the old code), instead of reading them as order-preserving integers from the registered table
/// (ordkey.rs). Also `KORE_NO_ORDER_KEY_SHADOW`.
pub fn set_no_order_key_shadow(on: bool) {
    NO_ORDER_KEY_SHADOW.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_order_key_shadow() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_ORDER_KEY_SHADOW.load(Ordering::Relaxed) || env_on("KORE_NO_ORDER_KEY_SHADOW", &ENV)
}
/// Statements whose text sort keys were replaced by integer keys so far.
pub fn order_key_shadow_hits() -> usize {
    ORDER_KEY_SHADOW_HITS.load(Ordering::Relaxed)
}

static NO_WINDOW_COLS: Switch = Switch::new(62);
pub(crate) static WINDOW_COLS_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// General path with windows, the old code: LAG / LEAD of a numeric column through one value per row, window result
/// columns re-evaluated row by row in the projection, the output gathered on one thread. Off (default): LAG / LEAD
/// moved as typed values, window columns moved as they are, large outputs gathered in parallel. Also
/// `KORE_NO_WINDOW_COLS`.
pub fn set_no_window_cols(on: bool) {
    NO_WINDOW_COLS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_window_cols() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_WINDOW_COLS.load(Ordering::Relaxed) || env_on("KORE_NO_WINDOW_COLS", &ENV)
}
/// Typed LAG / LEAD evaluations so far.
pub fn window_cols_hits() -> usize {
    WINDOW_COLS_HITS.load(Ordering::Relaxed)
}

static OLD_FLOAT_ORDER: AtomicBool = AtomicBool::new(false);
/// ORDER BY compares doubles the old way (docs/BRAIN_NEEDS.md): `f64::total_cmp` (-0.0 before 0.0) in the NULL-aware
/// sort, the top-N / full permutation and the window / general-path sorts, NaN keys kept off the top-N path, and NaN
/// unordered (`partial_cmp`, equal to everything) in the external sort and the NULL-free single-key sort; A/B oracle.
/// Default (off): SQL / DuckDB order, -0.0 = 0.0 (a tie), NaN = NaN after every number.
pub fn set_old_float_order(on: bool) {
    OLD_FLOAT_ORDER.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn old_float_order() -> bool {
    OLD_FLOAT_ORDER.load(Ordering::Relaxed)
}

static NO_FAST_WINDOW: Switch = Switch::new(63);
pub(crate) static FAST_WINDOW_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Window partitions the old way (partition ids from one hash map per key column, a list per partition), ROW_NUMBER
/// through one value per row, partitions of the output ordered on one thread. Off (default): partition ids from the
/// typed group ids, ROW_NUMBER over one flat array of rows, the partition order sorted in parallel. Also
/// `KORE_NO_FAST_WINDOW`.
pub fn set_no_fast_window(on: bool) {
    NO_FAST_WINDOW.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_fast_window() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_FAST_WINDOW.load(Ordering::Relaxed) || env_on("KORE_NO_FAST_WINDOW", &ENV)
}
/// Typed ROW_NUMBER evaluations so far.
pub fn fast_window_hits() -> usize {
    FAST_WINDOW_HITS.load(Ordering::Relaxed)
}

static NO_HIVE_PRUNE: Switch = Switch::new(64);
/// Parquet prefix scans with `hive_partitions` (kore-coord scan.rs) the old way: a filter may not name a `name=value`
/// directory column, and no directory / object is skipped by its directory values. Off (default): the AND-parts of the
/// filter that name only directory columns skip whole directories while listing and objects before any byte is read;
/// the parts that name file columns only are pushed to the file reader (statistics, probe); every part naming a
/// directory column is applied again to the final rows, so the result equals the filter over the full table.
/// Also `KORE_NO_HIVE_PRUNE`.
pub fn set_no_hive_prune(on: bool) {
    NO_HIVE_PRUNE.store(on, Ordering::Relaxed);
}
#[inline]
pub fn no_hive_prune() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_HIVE_PRUNE.load(Ordering::Relaxed) || env_on("KORE_NO_HIVE_PRUNE", &ENV)
}

static NO_LOCAL_RECURSE: AtomicBool = AtomicBool::new(false);
/// A Parquet prefix scan of a local directory lists only the files directly inside it (the old way). Off (default):
/// sub-directories are listed too, as an object-store prefix listing does (Hive layouts such as
/// `bucket=17/year=2025/part-0.parquet`). Also `KORE_NO_LOCAL_RECURSE`.
pub fn set_no_local_recurse(on: bool) {
    NO_LOCAL_RECURSE.store(on, Ordering::Relaxed);
}
#[inline]
pub fn no_local_recurse() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_LOCAL_RECURSE.load(Ordering::Relaxed) || env_on("KORE_NO_LOCAL_RECURSE", &ENV)
}

static NO_JOIN_PREFILTER: Switch = Switch::new(65);
pub(crate) static JOIN_PREFILTER_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Explicit INNER / LEFT join chains the old way: the whole first table is joined and WHERE runs on the joined rows.
/// Off (default): WHERE AND-parts that read only the first table's columns filter it before the joins
/// (joinpre.rs); they are applied again after. Also `KORE_NO_JOIN_PREFILTER`.
pub fn set_no_join_prefilter(on: bool) {
    NO_JOIN_PREFILTER.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_join_prefilter() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_JOIN_PREFILTER.load(Ordering::Relaxed) || env_on("KORE_NO_JOIN_PREFILTER", &ENV)
}
/// Join chains whose first table was filtered before the joins so far.
pub fn join_prefilter_hits() -> usize {
    JOIN_PREFILTER_HITS.load(Ordering::Relaxed)
}

static NO_DATE_LIT_FOLD: Switch = Switch::new(66);
/// The vectorised evaluators (vecexpr.rs) give up on `DATE '..'` literals (a `TO_DATE('..')` call), so predicates and
/// expressions using them run row by row (the old way). Off (default): the call is taken as the ISO text it returns.
/// Also `KORE_NO_DATE_LIT_FOLD`.
pub fn set_no_date_lit_fold(on: bool) {
    NO_DATE_LIT_FOLD.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_date_lit_fold() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_DATE_LIT_FOLD.load(Ordering::Relaxed) || env_on("KORE_NO_DATE_LIT_FOLD", &ENV)
}

static NO_PAR_PROJECT: Switch = Switch::new(67);
pub(crate) static PAR_PROJECT_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Projected expressions without a vectorised form are evaluated row by row on one thread (the old way). Off
/// (default): column / literal / arithmetic / comparison / CASE / COALESCE / CAST expressions over at least 65,536
/// rows run in parallel chunks of the same row interpreter (executor.rs `par_eval_rows`). Also `KORE_NO_PAR_PROJECT`.
pub fn set_no_par_project(on: bool) {
    NO_PAR_PROJECT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_par_project() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PAR_PROJECT.load(Ordering::Relaxed) || env_on("KORE_NO_PAR_PROJECT", &ENV)
}
/// Projections evaluated by `par_eval_rows` so far.
pub fn par_project_hits() -> usize {
    PAR_PROJECT_HITS.load(Ordering::Relaxed)
}

static NO_ASOF: Switch = Switch::new(68);
pub(crate) static ASOF_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// `ASOF [LEFT] JOIN` (asof.rs, docs/DIRECTION.md T1). Off (default): the right side is grouped by its equality keys,
/// each group sorted by the inequality column once, and every left row finds its match by binary search. On: the
/// reference path, each left row scans its whole group (no sort). Same answers. Also `KORE_NO_ASOF`.
pub fn set_no_asof(on: bool) {
    NO_ASOF.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_asof() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_ASOF.load(Ordering::Relaxed) || env_on("KORE_NO_ASOF", &ENV)
}
/// ASOF joins run on the sorted path so far.
pub fn asof_hits() -> usize {
    ASOF_HITS.load(Ordering::Relaxed)
}

static NO_BAND_JOIN: Switch = Switch::new(69);
pub(crate) static BAND_JOIN_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Two join inputs linked only by `x BETWEEN lo AND hi` are joined by their cross product, filtered afterwards (the
/// old way). Off (default): the side holding `x` is sorted and each row of the other side finds its range by binary
/// search (bandjoin.rs; BIGINT or canonical ISO-date text only). Also `KORE_NO_BAND_JOIN`.
pub fn set_no_band_join(on: bool) {
    NO_BAND_JOIN.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_band_join() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_BAND_JOIN.load(Ordering::Relaxed) || env_on("KORE_NO_BAND_JOIN", &ENV)
}
/// Band joins so far.
pub fn band_join_hits() -> usize {
    BAND_JOIN_HITS.load(Ordering::Relaxed)
}

static NO_VEC_MATH: Switch = Switch::new(70);
/// LN / EXP are left to the row interpreter (the old way). Off (default): the vectorised numeric evaluator covers
/// them with the row interpreter's rules (vecexpr.rs). Also `KORE_NO_VEC_MATH`.
pub fn set_no_vec_math(on: bool) {
    NO_VEC_MATH.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_vec_math() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_VEC_MATH.load(Ordering::Relaxed) || env_on("KORE_NO_VEC_MATH", &ENV)
}
// ── SF_COVERAGE (docs/SF_COVERAGE.md) ──────────────────────────────────────────────────────────────────────────

static NO_SF_SYNTAX: AtomicBool = AtomicBool::new(false);
/// Reject the warehouse-dialect syntax added for SF_COVERAGE again, as before: `x::type` (dialect), `IFF`, `ZEROIFNULL`,
/// `NULLIFZERO`, `TRY_TO_NUMBER|DECIMAL|NUMERIC|TIMESTAMP|DATE`, `TO_NUMBER|DECIMAL|NUMERIC`, `SEQ1/2/4/8()`,
/// `TABLE(GENERATOR(ROWCOUNT => n))`, `(WITH .. SELECT ..)` as a set-operation arm / FROM subquery, and
/// `JOIN LATERAL (subquery)` / `, LATERAL (subquery)`. Every one of them was a parse error before.
pub fn set_no_sf_syntax(on: bool) {
    NO_SF_SYNTAX.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_sf_syntax() -> bool {
    NO_SF_SYNTAX.load(Ordering::Relaxed)
}

static NO_MERGE_V2: AtomicBool = AtomicBool::new(false);
/// Run MERGE INTO with the old single-key implementation (one `a = b` key, WHEN MATCHED predicates ignored, SET
/// values taken as literals, no DELETE) instead of the general one in dml.rs (any ON condition, aliases, source
/// subqueries, `WHEN [NOT] MATCHED [AND pred]`, UPDATE SET expressions, DELETE, INSERT column lists).
pub fn set_no_merge_v2(on: bool) {
    NO_MERGE_V2.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_merge_v2() -> bool {
    NO_MERGE_V2.load(Ordering::Relaxed)
}

static NO_CHARINDEX_START: AtomicBool = AtomicBool::new(false);
/// Ignore the third (start position) argument of `CHARINDEX(sub, s, start)` as before.
pub fn set_no_charindex_start(on: bool) {
    NO_CHARINDEX_START.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_charindex_start() -> bool {
    NO_CHARINDEX_START.load(Ordering::Relaxed)
}

static NO_SF_DIALECT: AtomicBool = AtomicBool::new(false);
/// Ignore `KqlContext::set_sf_dialect(true)` / `SET dialect = 'snowflake'` everywhere (Spark semantics throughout).
pub fn set_no_sf_dialect(on: bool) {
    NO_SF_DIALECT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_sf_dialect() -> bool {
    NO_SF_DIALECT.load(Ordering::Relaxed)
}

// ── WORKLOAD round 2 (docs/WORKLOAD_BENCH.md, "Round 2") ───────────────────────────────────────────────────────

static NO_UNION_TEXT: Switch = Switch::new(71);
/// UNION ALL of two arms whose text columns are dictionary / plain text in either arm goes through rows of values (the
/// old way). Off (default): such arms are concatenated column by column like identically typed arms (text with text,
/// dictionaries merged). Also `KORE_NO_UNION_TEXT`.
pub fn set_no_union_text(on: bool) {
    NO_UNION_TEXT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_union_text() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_UNION_TEXT.load(Ordering::Relaxed) || env_on("KORE_NO_UNION_TEXT", &ENV)
}

static NO_TYPED_WINDOW: Switch = Switch::new(72);
pub(crate) static TYPED_WINDOW_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Window functions go through the earlier paths only (one value per row for most functions). Off (default):
/// ROW_NUMBER / RANK / DENSE_RANK, LAG / LEAD, FIRST_VALUE / LAST_VALUE (also IGNORE NULLS) and running SUM / AVG /
/// COUNT / MIN / MAX over typed columns are computed in one pass over typed arrays, and windows with the same
/// PARTITION BY / ORDER BY as the previous one reuse its sorted partitions (window.rs `window_typed`).
/// Also `KORE_NO_TYPED_WINDOW`.
pub fn set_no_typed_window(on: bool) {
    NO_TYPED_WINDOW.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_typed_window() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_TYPED_WINDOW.load(Ordering::Relaxed) || env_on("KORE_NO_TYPED_WINDOW", &ENV)
}
/// Windows computed by `window_typed` so far.
pub fn typed_window_hits() -> usize {
    TYPED_WINDOW_HITS.load(Ordering::Relaxed)
}

static NO_CONST_PROJECT: Switch = Switch::new(73);
/// A projected expression that reads no column (`CAST(NULL AS DOUBLE)`) is evaluated once per row (the old way). Off
/// (default): it is evaluated once and repeated. Also `KORE_NO_CONST_PROJECT`.
pub fn set_no_const_project(on: bool) {
    NO_CONST_PROJECT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_const_project() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_CONST_PROJECT.load(Ordering::Relaxed) || env_on("KORE_NO_CONST_PROJECT", &ENV)
}

static NO_FUSED_CASE: Switch = Switch::new(74);
/// The fused aggregation (fusedagg.rs) evaluates `CASE WHEN .. THEN .. END` and LN / EXP inputs as opaque
/// expressions, each on its own (the old way). Off (default): they are plan nodes, so a sub-expression shared by
/// several aggregates (`LN(1 + r)` under six CASEs) is computed once per window. Also `KORE_NO_FUSED_CASE`.
pub fn set_no_fused_case(on: bool) {
    NO_FUSED_CASE.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_fused_case() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_FUSED_CASE.load(Ordering::Relaxed) || env_on("KORE_NO_FUSED_CASE", &ENV)
}

static NO_VEC_COALESCE: Switch = Switch::new(75);
/// An aggregate over COALESCE / NVL / IFNULL makes the fused aggregation give up (the old way). Off (default): they
/// are plan nodes of fusedagg.rs (the first non-NULL numeric operand), so such aggregates run there.
/// Also `KORE_NO_VEC_COALESCE`.
pub fn set_no_vec_coalesce(on: bool) {
    NO_VEC_COALESCE.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_vec_coalesce() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_VEC_COALESCE.load(Ordering::Relaxed) || env_on("KORE_NO_VEC_COALESCE", &ENV)
}

static NO_KEYED_BAND: Switch = Switch::new(76);
pub(crate) static KEYED_BAND_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// A join on one equality plus `x BETWEEN lo AND hi` across the two sides is a hash join on the equality whose
/// result is filtered by the BETWEEN afterwards (the old way). Off (default): the bounds side is grouped by key and
/// sorted by `lo`, and each row of the other side checks only its key's intervals; non-matching pairs are never
/// materialised (bandjoin.rs `try_keyed_band`; BIGINT keys, BIGINT or canonical ISO-date text bounds). Also
/// `KORE_NO_KEYED_BAND`.
pub fn set_no_keyed_band(on: bool) {
    NO_KEYED_BAND.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_keyed_band() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_KEYED_BAND.load(Ordering::Relaxed) || env_on("KORE_NO_KEYED_BAND", &ENV)
}
/// Keyed band joins so far.
pub fn keyed_band_hits() -> usize {
    KEYED_BAND_HITS.load(Ordering::Relaxed)
}

static NO_BAND_DICT: Switch = Switch::new(77);
/// A band join copies the text of its small side once per output row (the old way). Off (default): a text column
/// of an input of at most 65,536 rows repeated at least 4x in the result comes out dictionary-encoded (bandjoin.rs
/// `take_small`). Also `KORE_NO_BAND_DICT`.
pub fn set_no_band_dict(on: bool) {
    NO_BAND_DICT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_band_dict() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_BAND_DICT.load(Ordering::Relaxed) || env_on("KORE_NO_BAND_DICT", &ENV)
}

static NO_GEN_VEC_PROJECT: Switch = Switch::new(78);
/// General-path projection items are evaluated row by row (the old way). Off (default): DOUBLE arithmetic over
/// numeric columns (`+ - *`, COALESCE, integer literals) is computed column-wise (general.rs `vec_float`). Also
/// `KORE_NO_GEN_VEC_PROJECT`. The same switch keeps LN / EXP operands out of the column-wise DOUBLE projection of
/// the main path (executor.rs `fast_project_expr`).
pub fn set_no_gen_vec_project(on: bool) {
    NO_GEN_VEC_PROJECT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_gen_vec_project() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_GEN_VEC_PROJECT.load(Ordering::Relaxed) || env_on("KORE_NO_GEN_VEC_PROJECT", &ENV)
}

static NO_FUSED_RUN_CACHE: Switch = Switch::new(79);
/// The fused GROUP BY probes its hash table for every row (the old way). Off (default): a row whose key equals the
/// previous selected row's key reuses that group (fusedagg.rs). Also `KORE_NO_FUSED_RUN_CACHE`.
pub fn set_no_fused_run_cache(on: bool) {
    NO_FUSED_RUN_CACHE.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_fused_run_cache() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_FUSED_RUN_CACHE.load(Ordering::Relaxed) || env_on("KORE_NO_FUSED_RUN_CACHE", &ENV)
}

static NO_FUSED_FUNC: Switch = Switch::new(80);
/// A single-table aggregate whose expressions contain a function call (a DATE literal, LN, ..) copies the table
/// before aggregating (the old way). Off (default): it is aggregated straight off the stored table when the fused
/// evaluator covers the call (fusedagg.rs `unq`). Also `KORE_NO_FUSED_FUNC`.
pub fn set_no_fused_func(on: bool) {
    NO_FUSED_FUNC.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_fused_func() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_FUSED_FUNC.load(Ordering::Relaxed) || env_on("KORE_NO_FUSED_FUNC", &ENV)
}

static NO_FUSED_CASE_FAST: Switch = Switch::new(81);
/// The fused aggregate evaluates every CASE's WHEN separately and allocates fresh value buffers per window (the old
/// way). Off (default): a WHEN shared by several CASEs is evaluated once per window and value buffers are reused
/// per thread (fusedagg.rs `eval_nodes`). Also `KORE_NO_FUSED_CASE_FAST`.
pub fn set_no_fused_case_fast(on: bool) {
    NO_FUSED_CASE_FAST.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_fused_case_fast() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_FUSED_CASE_FAST.load(Ordering::Relaxed) || env_on("KORE_NO_FUSED_CASE_FAST", &ENV)
}

static NO_PART_SORT_ORDER: Switch = Switch::new(82);
/// The partitioned fused GROUP BY restores first-appearance order with one slot per input row (the old way). Off
/// (default): when there are far fewer groups than rows, the groups are sorted by their first row instead
/// (fusedagg.rs `run_partitioned`; same order). Also `KORE_NO_PART_SORT_ORDER`.
pub fn set_no_part_sort_order(on: bool) {
    NO_PART_SORT_ORDER.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_part_sort_order() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PART_SORT_ORDER.load(Ordering::Relaxed) || env_on("KORE_NO_PART_SORT_ORDER", &ENV)
}

static NO_QUALIFY_FAST: Switch = Switch::new(83);
/// QUALIFY is evaluated row by row and, without an outer ORDER BY, the kept rows are sorted again by the last
/// window's keys (the old way). Off (default): a vectorised QUALIFY predicate, and the kept rows take their order
/// from the last window's partitions (the same order restricted to the kept rows; general.rs). Also
/// `KORE_NO_QUALIFY_FAST`.
pub fn set_no_qualify_fast(on: bool) {
    NO_QUALIFY_FAST.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_qualify_fast() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_QUALIFY_FAST.load(Ordering::Relaxed) || env_on("KORE_NO_QUALIFY_FAST", &ENV)
}

static NO_BAND_GROUPJOIN: Switch = Switch::new(84);
pub(crate) static BAND_GROUPJOIN_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// A GROUP BY over an equality-plus-BETWEEN join of two stored tables materialises the keyed band join and then
/// groups it (the old way). Off (default): each x row adds itself to partial aggregates per matched bounds row and
/// only those are grouped (bandjoin.rs `try_band_group_join`). Also `KORE_NO_BAND_GROUPJOIN`.
pub fn set_no_band_groupjoin(on: bool) {
    NO_BAND_GROUPJOIN.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_band_groupjoin() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_BAND_GROUPJOIN.load(Ordering::Relaxed) || env_on("KORE_NO_BAND_GROUPJOIN", &ENV)
}
/// Band group joins so far.
pub fn band_groupjoin_hits() -> usize {
    BAND_GROUPJOIN_HITS.load(Ordering::Relaxed)
}

static NO_VEC_TEXT_PROJECT: Switch = Switch::new(85);
/// `COALESCE(text, 'lit')`, CASE with text-literal results, `CAST(BIGINT AS STRING)` and `CAST(<DOUBLE arithmetic>
/// AS DOUBLE)` projections are evaluated one value per row (the old way). Off (default): column-wise
/// (executor.rs `text_project`). Also `KORE_NO_VEC_TEXT_PROJECT`.
pub fn set_no_vec_text_project(on: bool) {
    NO_VEC_TEXT_PROJECT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_vec_text_project() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_VEC_TEXT_PROJECT.load(Ordering::Relaxed) || env_on("KORE_NO_VEC_TEXT_PROJECT", &ENV)
}

static NO_SORTED_MULTI: Switch = Switch::new(86);
/// The fused GROUP BY takes the sorted-run mode only for one integer key column (the old way). Off (default): also
/// for two or three NULL-free integer key columns whose rows are in key order (fusedagg.rs `sorted_multi`). Also
/// `KORE_NO_SORTED_MULTI`.
pub fn set_no_sorted_multi(on: bool) {
    NO_SORTED_MULTI.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_sorted_multi() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_SORTED_MULTI.load(Ordering::Relaxed) || env_on("KORE_NO_SORTED_MULTI", &ENV)
}

// ─── round 5 (docs/WORKLOAD_BENCH.md, "Round 5") ───────────────────────────────────────────────

static NO_FAST_LN: Switch = Switch::new(87);
/// The fused aggregation computes LN with the platform `ln` (the old way). Off (default): with the fdlibm algorithm
/// in plain arithmetic (fusedagg.rs `fast_ln`, within 1 ulp of the exact value). Also `KORE_NO_FAST_LN`.
pub fn set_no_fast_ln(on: bool) {
    NO_FAST_LN.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_fast_ln() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_FAST_LN.load(Ordering::Relaxed) || env_on("KORE_NO_FAST_LN", &ENV)
}

static NO_TYPED_NULL_CAST: Switch = Switch::new(88);
/// A projected `CAST(NULL AS DOUBLE)` / `CAST(NULL AS BIGINT)` column is an untyped (text) all-NULL column (the old
/// way). Off (default): a DOUBLE / BIGINT column of NULLs, filled in parallel (executor.rs projection). Also
/// `KORE_NO_TYPED_NULL_CAST`.
pub fn set_no_typed_null_cast(on: bool) {
    NO_TYPED_NULL_CAST.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_typed_null_cast() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_TYPED_NULL_CAST.load(Ordering::Relaxed) || env_on("KORE_NO_TYPED_NULL_CAST", &ENV)
}

static NO_DICT_RANK_SORT: Switch = Switch::new(89);
/// A dictionary text sort key (window ORDER BY, ORDER BY) is compared as text per row pair (the old way). Off
/// (default): when every dictionary value has the same length (ISO dates), by the rank of its dictionary entry
/// (window.rs `KCol::from_col`). Also `KORE_NO_DICT_RANK_SORT`.
pub fn set_no_dict_rank_sort(on: bool) {
    NO_DICT_RANK_SORT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_dict_rank_sort() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_DICT_RANK_SORT.load(Ordering::Relaxed) || env_on("KORE_NO_DICT_RANK_SORT", &ENV)
}

static NO_PACKED_KEYS: Switch = Switch::new(90);
/// The fused GROUP BY hashes two or three key columns as a tuple (the old way). Off (default): when their value
/// ranges fit in 62 bits, they are packed into one integer key first (fusedagg.rs `pack_parts`). Also
/// `KORE_NO_PACKED_KEYS`.
pub fn set_no_packed_keys(on: bool) {
    NO_PACKED_KEYS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_packed_keys() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PACKED_KEYS.load(Ordering::Relaxed) || env_on("KORE_NO_PACKED_KEYS", &ENV)
}

pub(crate) static PACKED_KEY_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Fused GROUP BYs whose key columns were packed into one integer so far.
pub fn packed_key_hits() -> usize {
    PACKED_KEY_HITS.load(Ordering::Relaxed)
}

static NO_PAR_GROUP_ORDER: Switch = Switch::new(91);
/// The partitioned fused GROUP BY restores first-appearance order with one serial pass (the old way). Off
/// (default): by merging the partitions' (already ordered) group lists per row range in parallel. Also
/// `KORE_NO_PAR_GROUP_ORDER`.
pub fn set_no_par_group_order(on: bool) {
    NO_PAR_GROUP_ORDER.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_par_group_order() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PAR_GROUP_ORDER.load(Ordering::Relaxed) || env_on("KORE_NO_PAR_GROUP_ORDER", &ENV)
}

static NO_COND_ACCUM: Switch = Switch::new(92);
/// The fused GROUP BY builds every `CASE WHEN c THEN v END` aggregate input as a column first (the old way). Off
/// (default): `SUM / COUNT / MIN / MAX / AVG` of a one-branch CASE without ELSE read `v` where `c` holds directly
/// (fusedagg.rs `direct_cases`). Also `KORE_NO_COND_ACCUM`.
pub fn set_no_cond_accum(on: bool) {
    NO_COND_ACCUM.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_cond_accum() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_COND_ACCUM.load(Ordering::Relaxed) || env_on("KORE_NO_COND_ACCUM", &ENV)
}

static NO_POOLED_NODES: Switch = Switch::new(93);
/// The fused GROUP BY allocates a new value buffer for every computed input (arithmetic, LN / EXP, COALESCE, integer
/// column) of every window (the old way). Off (default): those buffers come from the per-thread pool that the
/// finished windows return them to, so a window reuses memory that is already mapped (fusedagg.rs `node_buf`).
/// Also `KORE_NO_POOLED_NODES`.
pub fn set_no_pooled_nodes(on: bool) {
    NO_POOLED_NODES.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_pooled_nodes() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_POOLED_NODES.load(Ordering::Relaxed) || env_on("KORE_NO_POOLED_NODES", &ENV)
}

static NO_BG_DROP: Switch = Switch::new(94);
/// Large intermediate buffers (the partitioned fused GROUP BY's per-window rows and per-partition groups, a GROUP BY
/// input block) are freed on the calling thread (the old way). Off (default): they are handed to one background thread
/// that frees them, so the query does not wait for the memory to go back to the OS (fusedagg.rs `drop_later`).
/// Also `KORE_NO_BG_DROP`.
pub fn set_no_bg_drop(on: bool) {
    NO_BG_DROP.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_bg_drop() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_BG_DROP.load(Ordering::Relaxed) || env_on("KORE_NO_BG_DROP", &ENV)
}

static NO_FUSED_DENSE_FILTER: Switch = Switch::new(95);
/// A single-table GROUP BY whose WHERE has a function call (a DATE literal) always loads the filtered rows first and
/// aggregates the copy (the old way). Off (default): when a sample shows that the filter keeps at least half of the
/// rows and that they fall into many groups, the fused GROUP BY filters and aggregates the table in place instead
/// (fusedagg.rs `dense_filter`).
/// Also `KORE_NO_FUSED_DENSE_FILTER`.
pub fn set_no_fused_dense_filter(on: bool) {
    NO_FUSED_DENSE_FILTER.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_fused_dense_filter() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_FUSED_DENSE_FILTER.load(Ordering::Relaxed) || env_on("KORE_NO_FUSED_DENSE_FILTER", &ENV)
}

static NO_PART_KEYS: Switch = Switch::new(96);
/// The partitioned fused GROUP BY reads each row's group key from the key columns at that row while it aggregates a
/// partition (the old way: one random read per row). Off (default): the window pass that sorts rows into partitions
/// also writes their keys in that order, and the partition pass reads them sequentially (fusedagg.rs `WinOut`).
/// Also `KORE_NO_PART_KEYS`.
pub fn set_no_part_keys(on: bool) {
    NO_PART_KEYS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_part_keys() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_PART_KEYS.load(Ordering::Relaxed) || env_on("KORE_NO_PART_KEYS", &ENV)
}

static NO_LAZY_GROUPS: Switch = Switch::new(97);
/// The partitioned fused GROUP BY copies every aggregate's accumulators into first-appearance order before it builds
/// the output columns (the old way). Off (default): the output columns are built straight from the partitions'
/// accumulators through the group order (fusedagg.rs `Split`); the copy is only made when a HAVING bound edits them.
/// Also `KORE_NO_LAZY_GROUPS`.
pub fn set_no_lazy_groups(on: bool) {
    NO_LAZY_GROUPS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_lazy_groups() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_LAZY_GROUPS.load(Ordering::Relaxed) || env_on("KORE_NO_LAZY_GROUPS", &ENV)
}

static NO_ROW_ACC: Switch = Switch::new(98);
/// The partitioned fused GROUP BY keeps one accumulator array and one count array per aggregate in every partition
/// (the old way: a row touches two cache lines per aggregate). Off (default): a group's (accumulator, count) pairs
/// lie side by side (fusedagg.rs `PartAgg::st`). Same arithmetic in the same order. Also `KORE_NO_ROW_ACC`.
pub fn set_no_row_acc(on: bool) {
    NO_ROW_ACC.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_row_acc() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_ROW_ACC.load(Ordering::Relaxed) || env_on("KORE_NO_ROW_ACC", &ENV)
}

static NO_RUN_ACCUM: Switch = Switch::new(99);
/// The fused GROUP BY adds every row straight into its group's accumulator in memory (the old way: each add waits
/// for the previous store when consecutive rows share a group). Off (default): a run of rows of one group is summed in
/// registers and stored once (fusedagg.rs `accum`), in windows where fewer than one row in eight changes group; same
/// additions in the same order. Also `KORE_NO_RUN_ACCUM`.
pub fn set_no_run_accum(on: bool) {
    NO_RUN_ACCUM.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_run_accum() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_RUN_ACCUM.load(Ordering::Relaxed) || env_on("KORE_NO_RUN_ACCUM", &ENV)
}

static NO_SMALL_WINDOWS: Switch = Switch::new(100);
/// A vectorised numeric projection works in 65,536-row windows whatever the column length (the old way: a
/// 200,000-row column is four windows, so at most four threads). Off (default): columns shorter than two windows per
/// thread are cut into two windows per thread of at least 4,096 rows (vecexpr.rs `windows_spread`).
/// Also `KORE_NO_SMALL_WINDOWS`.
pub fn set_no_small_windows(on: bool) {
    NO_SMALL_WINDOWS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_small_windows() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_SMALL_WINDOWS.load(Ordering::Relaxed) || env_on("KORE_NO_SMALL_WINDOWS", &ENV)
}

pub(crate) static NO_LAWS: Switch = Switch::new(101);
/// Do not let verified data laws (src/laws/) rewrite or short-circuit a statement; A/B oracle, same answers.
pub fn set_no_laws(on: bool) {
    NO_LAWS.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_laws() -> bool {
    NO_LAWS.load(Ordering::Relaxed)
}

pub(crate) static NO_DISTINCT_FAST: Switch = Switch::new(102);
/// Disable the borrowed DISTINCT / COUNT(DISTINCT) / text MIN-MAX path (distinctfast.rs); A/B oracle.
pub fn set_no_distinct_fast(on: bool) {
    NO_DISTINCT_FAST.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_distinct_fast() -> bool {
    NO_DISTINCT_FAST.load(Ordering::Relaxed)
}

pub(crate) static NO_WINDOW_TOPK: Switch = Switch::new(103);
pub(crate) static WINDOW_TOPK_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Do not push an outer `rn <= k` filter into a ROW_NUMBER derived table as a per-partition
/// top-k selection (distinctfast.rs `try_window_topk`); A/B oracle, same answers.
pub fn set_no_window_topk(on: bool) {
    NO_WINDOW_TOPK.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_window_topk() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_WINDOW_TOPK.load(Ordering::Relaxed) || env_on("KORE_NO_WINDOW_TOPK", &ENV)
}
/// Derived tables pruned by the ROW_NUMBER top-k pushdown so far.
pub fn window_topk_hits() -> usize {
    WINDOW_TOPK_HITS.load(Ordering::Relaxed)
}

pub(crate) static NO_DISTINCT_COUNT: Switch = Switch::new(104);
pub(crate) static DISTINCT_COUNT_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) static WIDE_GROUP_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Do not answer COUNT(*) over a SELECT DISTINCT derived table by counting distinct
/// values directly (distinctfast.rs `try_count_distinct_derived`); A/B oracle, same answers.
pub fn set_no_distinct_count(on: bool) {
    NO_DISTINCT_COUNT.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_distinct_count() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_DISTINCT_COUNT.load(Ordering::Relaxed) || env_on("KORE_NO_DISTINCT_COUNT", &ENV)
}
/// Derived DISTINCT tables answered by the count-only pushdown so far.
pub fn distinct_count_hits() -> usize {
    DISTINCT_COUNT_HITS.load(Ordering::Relaxed)
}
/// Wide-range integer GROUP BYs answered by direct counting arrays so far.
pub fn wide_group_hits() -> usize {
    WIDE_GROUP_HITS.load(Ordering::Relaxed)
}

pub(crate) static NO_DENSE_AGG: Switch = Switch::new(105);
pub(crate) static DENSE_AGG_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Do not use the dense fused-agg specialisations (small-distinct string interning, direct-table
/// group ids for interned/dense-integer keys, global aggregates without a gid vector); A/B oracle.
pub fn set_no_dense_agg(on: bool) {
    NO_DENSE_AGG.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn no_dense_agg() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_DENSE_AGG.load(Ordering::Relaxed) || env_on("KORE_NO_DENSE_AGG", &ENV)
}
/// Dense fused-agg specialisations taken so far.
pub fn dense_agg_hits() -> usize {
    DENSE_AGG_HITS.load(Ordering::Relaxed)
}

pub(crate) static BREAK_FAST_PATH: AtomicBool = AtomicBool::new(false);
/// TEST ONLY: deliberately corrupt the result of one fast path (the fused filter + aggregate, fusedagg.rs
/// `try_fused`: the first numeric cell is changed), so the self-checking mode (`SET verify`, selfcheck.rs) can be
/// shown to catch it. The reference path never runs that code (`set_no_fused` is part of it).
pub fn set_break_fast_path(on: bool) {
    BREAK_FAST_PATH.store(on, Ordering::Relaxed);
}
#[inline]
pub(crate) fn break_fast_path() -> bool {
    BREAK_FAST_PATH.load(Ordering::Relaxed)
}

/// Every switch that turns a fast path off without changing the answer: the reference path of the self-checking
/// mode (docs/DIRECTION.md S1). Left out on purpose because they change semantics or parsing, not speed:
/// `dquote_string`, `no_bind_check`, `old_float_order`, `no_local_recurse`, `no_sf_syntax`, `no_merge_v2`,
/// `no_charindex_start`, `no_sf_dialect`; and `break_fast_path` (test only). Also left out: `no_hash_residual`, whose
/// "old" side is a row-at-a-time nested loop, O(n*m): TPC-H SF1 Q13 and workload Q6 do not finish on it (> 25 min);
/// the hash join with a residual predicate stays in the reference (it has its own A/B tests).
pub const FAST_PATH_SWITCHES: &[(&str, fn(bool))] = &[
    ("force_general", set_force_general),
    ("no_vecexpr", set_no_vecexpr),
    ("no_fused", set_no_fused),
    ("no_gs_shared", set_no_gs_shared),
    ("no_date_accel", set_no_date_accel),
    ("slow_window", set_slow_window),
    ("no_fd_agg", set_no_fd_agg),
    ("no_wide_agg", set_no_wide_agg),
    ("no_sorted_agg", set_no_sorted_agg),
    ("no_substr_dict", set_no_substr_dict),
    ("no_par_join", set_no_par_join),
    ("no_text_join", set_no_text_join),
    ("no_dict_gather", set_no_dict_gather),
    ("no_expr_keys", set_no_expr_keys),
    ("no_typed_sort", set_no_typed_sort),
    ("no_plan", set_no_plan),
    ("no_star_plan", set_no_star_plan),
    ("no_key_index", set_no_key_index),
    ("no_stmt_cache", set_no_stmt_cache),
    ("no_serial_small", set_no_serial_small),
    ("no_defer_gb", set_no_defer_gb),
    ("no_having_push", set_no_having_push),
    ("no_topn_ext", set_no_topn_ext),
    ("no_subq", set_no_subq),
    ("no_exists_multi", set_no_exists_multi),
    ("no_inner_implicit", set_no_inner_implicit),
    ("no_planned_tail", set_no_planned_tail),
    ("no_gap", set_no_gap),
    ("no_deep_uncorr", set_no_deep_uncorr),
    ("no_small_dict", set_no_small_dict),
    ("no_proj_take", set_no_proj_take),
    ("no_sets_accel", set_no_sets_accel),
    ("no_semi_fuse", set_no_semi_fuse),
    ("no_semi_direct_int", set_no_semi_direct_int),
    ("no_lz_substr", set_no_lz_substr),
    ("no_fused_sparse", set_no_fused_sparse),
    ("no_expr_join", set_no_expr_join),
    ("no_typed_groups", set_no_typed_groups),
    ("no_semi_cte", set_no_semi_cte),
    ("no_union_cols", set_no_union_cols),
    ("no_conj_split", set_no_conj_split),
    ("no_uncorr_qual", set_no_uncorr_qual),
    ("no_early_scalar", set_no_early_scalar),
    ("no_cast_fold", set_no_cast_fold),
    ("no_union_push", set_no_union_push),
    ("no_typed_agg", set_no_typed_agg),
    ("no_case_col", set_no_case_col),
    ("no_window_order", set_no_window_order),
    ("no_agg_shadow", set_no_agg_shadow),
    ("no_join_chain", set_no_join_chain),
    ("no_typed_keys", set_no_typed_keys),
    ("no_fast_ts", set_no_fast_ts),
    ("no_order_key_shadow", set_no_order_key_shadow),
    ("no_window_cols", set_no_window_cols),
    ("no_fast_window", set_no_fast_window),
    ("no_hive_prune", set_no_hive_prune),
    ("no_join_prefilter", set_no_join_prefilter),
    ("no_date_lit_fold", set_no_date_lit_fold),
    ("no_par_project", set_no_par_project),
    ("no_band_join", set_no_band_join),
    ("no_vec_math", set_no_vec_math),
    ("no_union_text", set_no_union_text),
    ("no_typed_window", set_no_typed_window),
    ("no_const_project", set_no_const_project),
    ("no_fused_case", set_no_fused_case),
    ("no_vec_coalesce", set_no_vec_coalesce),
    ("no_keyed_band", set_no_keyed_band),
    ("no_band_dict", set_no_band_dict),
    ("no_gen_vec_project", set_no_gen_vec_project),
    ("no_fused_run_cache", set_no_fused_run_cache),
    ("no_fused_func", set_no_fused_func),
    ("no_fused_case_fast", set_no_fused_case_fast),
    ("no_part_sort_order", set_no_part_sort_order),
    ("no_qualify_fast", set_no_qualify_fast),
    ("no_band_groupjoin", set_no_band_groupjoin),
    ("no_vec_text_project", set_no_vec_text_project),
    ("no_sorted_multi", set_no_sorted_multi),
    ("no_fast_ln", set_no_fast_ln),
    ("no_typed_null_cast", set_no_typed_null_cast),
    ("no_dict_rank_sort", set_no_dict_rank_sort),
    ("no_packed_keys", set_no_packed_keys),
    ("no_par_group_order", set_no_par_group_order),
    ("no_cond_accum", set_no_cond_accum),
    ("no_pooled_nodes", set_no_pooled_nodes),
    ("no_bg_drop", set_no_bg_drop),
    ("no_fused_dense_filter", set_no_fused_dense_filter),
    ("no_part_keys", set_no_part_keys),
    ("no_lazy_groups", set_no_lazy_groups),
    ("no_row_acc", set_no_row_acc),
    ("no_run_accum", set_no_run_accum),
    ("no_small_windows", set_no_small_windows),
    ("no_laws", set_no_laws),
    ("no_asof", set_no_asof),
    ("no_distinct_fast", set_no_distinct_fast),
    ("no_window_topk", set_no_window_topk),
    ("no_distinct_count", set_no_distinct_count),
    ("no_dense_agg", set_no_dense_agg),
];

/// Turn every fast path off (`true`, the reference path) or back on (`false`) at once (`FAST_PATH_SWITCHES`).
/// Process-wide, for A/B tests; to run one query that way next to others use [`run_with_switches`].
pub fn set_all_fast_paths_off(on: bool) {
    for (_, f) in FAST_PATH_SWITCHES {
        f(on);
    }
}

/// The per-query form of these `FAST_PATH_SWITCHES` setters (no process-wide switch is touched).
fn overlay_of(set: impl Fn(&str) -> bool) -> kore_join::switches::Overlay {
    kore_join::switches::capture(|| {
        for (n, f) in FAST_PATH_SWITCHES {
            if set(n) {
                f(true);
            }
        }
    })
}

/// Run `f` with the `FAST_PATH_SWITCHES` named in `names` on for this call only: other queries of the process
/// never see them (kore-join `switches`). `Err` when the worker threads cannot be started.
pub fn run_with_switches<R: Send>(names: &[&str], f: impl FnOnce() -> R + Send) -> Result<R, String> {
    kore_join::switches::run_with(overlay_of(|n| names.contains(&n)), f)
}

fn reference_overlay() -> kore_join::switches::Overlay {
    static O: std::sync::OnceLock<kore_join::switches::Overlay> = std::sync::OnceLock::new();
    *O.get_or_init(|| overlay_of(|_| true))
}
/// Run `f` on the reference path (every fast path off) for this call only.
pub(crate) fn run_reference<R: Send>(f: impl FnOnce() -> R + Send) -> Result<R, String> {
    kore_join::switches::run_with(reference_overlay(), f)
}
/// This thread is running a reference query (`run_reference`).
pub(crate) fn in_reference() -> bool {
    kore_join::switches::current() == reference_overlay()
}

/// Every boolean switch of this module with its current value reader (evidence records list the ones that are on,
/// docs/DIRECTION.md P1).
pub const ALL_SWITCHES: &[(&str, fn() -> bool)] = &[
    ("no_par_join", || kore_join::hash_join::serial_join()),
    ("no_text_join", || kore_join::hash_join::no_text_join_on()),
    ("no_dict_gather", || kore_join::hash_join::no_dict_gather_on()),
    ("no_identity_gather", || kore_join::hash_join::no_identity_gather_on()),
    ("no_typed_keys", || kore_join::typed_keys::no_typed_keys_on()),
    ("force_general", || FORCE_GENERAL.load(Ordering::Relaxed)),
    ("no_vecexpr", || NO_VECEXPR.load(Ordering::Relaxed)),
    ("no_fused", || NO_FUSED.load(Ordering::Relaxed)),
    ("no_gs_shared", || NO_GS_SHARED.load(Ordering::Relaxed)),
    ("no_date_accel", || NO_DATE_ACCEL.load(Ordering::Relaxed)),
    ("no_hash_residual", || NO_HASH_RESIDUAL.load(Ordering::Relaxed)),
    ("slow_window", || SLOW_WINDOW.load(Ordering::Relaxed)),
    ("no_fd_agg", || NO_FD_AGG.load(Ordering::Relaxed)),
    ("no_wide_agg", || NO_WIDE_AGG.load(Ordering::Relaxed)),
    ("no_sorted_agg", || NO_SORTED_AGG.load(Ordering::Relaxed)),
    ("no_substr_dict", || NO_SUBSTR_DICT.load(Ordering::Relaxed)),
    ("no_expr_keys", || NO_EXPR_KEYS.load(Ordering::Relaxed)),
    ("no_typed_sort", || NO_TYPED_SORT.load(Ordering::Relaxed)),
    ("no_plan_sip", || NO_PLAN_SIP.load(Ordering::Relaxed)),
    ("no_plan_order", || NO_PLAN_ORDER.load(Ordering::Relaxed)),
    ("no_star_plan", || NO_STAR_PLAN.load(Ordering::Relaxed)),
    ("no_key_index", || NO_KEY_INDEX.load(Ordering::Relaxed)),
    ("no_plan_lazy_base", || NO_PLAN_LAZY_BASE.load(Ordering::Relaxed)),
    ("no_plan_defer", || NO_PLAN_DEFER.load(Ordering::Relaxed)),
    ("no_plan_pack", || NO_PLAN_PACK.load(Ordering::Relaxed)),
    ("no_plan_sets_first", || NO_PLAN_SETS_FIRST.load(Ordering::Relaxed)),
    ("no_stmt_cache", || NO_STMT_CACHE.load(Ordering::Relaxed)),
    ("dquote_string", || DQUOTE_STRING.load(Ordering::Relaxed)),
    ("no_serial_small", || NO_SERIAL_SMALL.load(Ordering::Relaxed)),
    ("no_defer_gb", || NO_DEFER_GB.load(Ordering::Relaxed)),
    ("no_having_push", || NO_HAVING_PUSH.load(Ordering::Relaxed)),
    ("no_topn_ext", || NO_TOPN_EXT.load(Ordering::Relaxed)),
    ("no_subq_direct", || NO_SUBQ_DIRECT.load(Ordering::Relaxed)),
    ("no_subq_leftcount", || NO_SUBQ_LEFTCOUNT.load(Ordering::Relaxed)),
    ("no_exists_multi", || NO_EXISTS_MULTI.load(Ordering::Relaxed)),
    ("no_inner_implicit", || NO_INNER_IMPLICIT.load(Ordering::Relaxed)),
    ("no_planned_tail", || NO_PLANNED_TAIL.load(Ordering::Relaxed)),
    ("no_deep_uncorr", || NO_DEEP_UNCORR.load(Ordering::Relaxed)),
    ("no_small_dict", || NO_SMALL_DICT.load(Ordering::Relaxed)),
    ("no_proj_take", || NO_PROJ_TAKE.load(Ordering::Relaxed)),
    ("no_sets_accel", || NO_SETS_ACCEL.load(Ordering::Relaxed)),
    ("no_semi_fuse", || NO_SEMI_FUSE.load(Ordering::Relaxed)),
    ("no_semi_direct_int", || NO_SEMI_DIRECT_INT.load(Ordering::Relaxed)),
    ("no_lz_substr", || NO_LZ_SUBSTR.load(Ordering::Relaxed)),
    ("no_fused_sparse", || NO_FUSED_SPARSE.load(Ordering::Relaxed)),
    ("no_bind_check", || NO_BIND_CHECK.load(Ordering::Relaxed)),
    ("no_expr_join", || NO_EXPR_JOIN.load(Ordering::Relaxed)),
    ("no_typed_groups", || NO_TYPED_GROUPS.load(Ordering::Relaxed)),
    ("no_semi_cte", || NO_SEMI_CTE.load(Ordering::Relaxed)),
    ("no_union_cols", || NO_UNION_COLS.load(Ordering::Relaxed)),
    ("no_conj_split", || NO_CONJ_SPLIT.load(Ordering::Relaxed)),
    ("no_uncorr_qual", || NO_UNCORR_QUAL.load(Ordering::Relaxed)),
    ("no_early_scalar", || NO_EARLY_SCALAR.load(Ordering::Relaxed)),
    ("no_cast_fold", || NO_CAST_FOLD.load(Ordering::Relaxed)),
    ("no_union_push", || NO_UNION_PUSH.load(Ordering::Relaxed)),
    ("no_typed_agg", || NO_TYPED_AGG.load(Ordering::Relaxed)),
    ("no_case_col", || NO_CASE_COL.load(Ordering::Relaxed)),
    ("no_window_order", || NO_WINDOW_ORDER.load(Ordering::Relaxed)),
    ("no_agg_shadow", || NO_AGG_SHADOW.load(Ordering::Relaxed)),
    ("no_join_chain", || NO_JOIN_CHAIN.load(Ordering::Relaxed)),
    ("no_fast_ts", || NO_FAST_TS.load(Ordering::Relaxed)),
    ("no_order_key_shadow", || NO_ORDER_KEY_SHADOW.load(Ordering::Relaxed)),
    ("no_window_cols", || NO_WINDOW_COLS.load(Ordering::Relaxed)),
    ("old_float_order", || OLD_FLOAT_ORDER.load(Ordering::Relaxed)),
    ("no_fast_window", || NO_FAST_WINDOW.load(Ordering::Relaxed)),
    ("no_hive_prune", || NO_HIVE_PRUNE.load(Ordering::Relaxed)),
    ("no_local_recurse", || NO_LOCAL_RECURSE.load(Ordering::Relaxed)),
    ("no_join_prefilter", || NO_JOIN_PREFILTER.load(Ordering::Relaxed)),
    ("no_date_lit_fold", || NO_DATE_LIT_FOLD.load(Ordering::Relaxed)),
    ("no_par_project", || NO_PAR_PROJECT.load(Ordering::Relaxed)),
    ("no_band_join", || NO_BAND_JOIN.load(Ordering::Relaxed)),
    ("no_vec_math", || NO_VEC_MATH.load(Ordering::Relaxed)),
    ("no_sf_syntax", || NO_SF_SYNTAX.load(Ordering::Relaxed)),
    ("no_merge_v2", || NO_MERGE_V2.load(Ordering::Relaxed)),
    ("no_charindex_start", || NO_CHARINDEX_START.load(Ordering::Relaxed)),
    ("no_sf_dialect", || NO_SF_DIALECT.load(Ordering::Relaxed)),
    ("no_union_text", || NO_UNION_TEXT.load(Ordering::Relaxed)),
    ("no_typed_window", || NO_TYPED_WINDOW.load(Ordering::Relaxed)),
    ("no_const_project", || NO_CONST_PROJECT.load(Ordering::Relaxed)),
    ("no_fused_case", || NO_FUSED_CASE.load(Ordering::Relaxed)),
    ("no_vec_coalesce", || NO_VEC_COALESCE.load(Ordering::Relaxed)),
    ("no_keyed_band", || NO_KEYED_BAND.load(Ordering::Relaxed)),
    ("no_band_dict", || NO_BAND_DICT.load(Ordering::Relaxed)),
    ("no_gen_vec_project", || NO_GEN_VEC_PROJECT.load(Ordering::Relaxed)),
    ("no_fused_run_cache", || NO_FUSED_RUN_CACHE.load(Ordering::Relaxed)),
    ("no_fused_func", || NO_FUSED_FUNC.load(Ordering::Relaxed)),
    ("no_fused_case_fast", || NO_FUSED_CASE_FAST.load(Ordering::Relaxed)),
    ("no_part_sort_order", || NO_PART_SORT_ORDER.load(Ordering::Relaxed)),
    ("no_qualify_fast", || NO_QUALIFY_FAST.load(Ordering::Relaxed)),
    ("no_band_groupjoin", || NO_BAND_GROUPJOIN.load(Ordering::Relaxed)),
    ("no_vec_text_project", || NO_VEC_TEXT_PROJECT.load(Ordering::Relaxed)),
    ("no_sorted_multi", || NO_SORTED_MULTI.load(Ordering::Relaxed)),
    ("no_fast_ln", || NO_FAST_LN.load(Ordering::Relaxed)),
    ("no_typed_null_cast", || NO_TYPED_NULL_CAST.load(Ordering::Relaxed)),
    ("no_dict_rank_sort", || NO_DICT_RANK_SORT.load(Ordering::Relaxed)),
    ("no_packed_keys", || NO_PACKED_KEYS.load(Ordering::Relaxed)),
    ("no_par_group_order", || NO_PAR_GROUP_ORDER.load(Ordering::Relaxed)),
    ("no_cond_accum", || NO_COND_ACCUM.load(Ordering::Relaxed)),
    ("no_pooled_nodes", || NO_POOLED_NODES.load(Ordering::Relaxed)),
    ("no_bg_drop", || NO_BG_DROP.load(Ordering::Relaxed)),
    ("no_fused_dense_filter", || NO_FUSED_DENSE_FILTER.load(Ordering::Relaxed)),
    ("no_part_keys", || NO_PART_KEYS.load(Ordering::Relaxed)),
    ("no_lazy_groups", || NO_LAZY_GROUPS.load(Ordering::Relaxed)),
    ("no_row_acc", || NO_ROW_ACC.load(Ordering::Relaxed)),
    ("no_run_accum", || NO_RUN_ACCUM.load(Ordering::Relaxed)),
    ("no_small_windows", || NO_SMALL_WINDOWS.load(Ordering::Relaxed)),
    ("no_laws", || NO_LAWS.load(Ordering::Relaxed)),
    ("no_asof", || NO_ASOF.load(Ordering::Relaxed)),
    ("no_distinct_fast", || NO_DISTINCT_FAST.load(Ordering::Relaxed)),
    ("no_window_topk", || NO_WINDOW_TOPK.load(Ordering::Relaxed)),
    ("no_distinct_count", || NO_DISTINCT_COUNT.load(Ordering::Relaxed)),
    ("no_dense_agg", || NO_DENSE_AGG.load(Ordering::Relaxed)),
    ("break_fast_path", || BREAK_FAST_PATH.load(Ordering::Relaxed)),
];

/// Names of the switches that are on right now (`ALL_SWITCHES`), comma separated; "" = defaults.
pub fn active_switches() -> String {
    ALL_SWITCHES.iter().filter(|(_, f)| f()).map(|(n, _)| *n).collect::<Vec<_>>().join(",")
}
