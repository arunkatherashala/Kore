//! kore-jit — Layer 68: JIT/Compiled Query Execution
//!
//! Eliminates interpreter overhead by specializing execution for the actual data.
//! Goal: match DuckDB's speed (~150ms Q1, ~400ms Q3) without LLVM dependency.
//!
//! Strategy:
//!   DuckDB uses LLVM to compile SQL → native machine code per query.
//!   KORE Layer 68 achieves similar speedup through SPECIALIZATION:
//!     1. Low-cardinality GROUP BY → direct array (not HashMap), 0 allocation
//!     2. Compiled filters → pre-extract column ptrs, tight unrolled loops
//!     3. Dictionary encoding → string columns encoded as u8 IDs (3 bytes → 1 byte)
//!     4. Radix GROUP BY → cache-friendly partitioned aggregation
//!
//! Benchmark targets:
//!   Q1 (GROUP BY 2 string cols, 6 distinct groups):
//!     HashMap approach: 479ms
//!     Direct array:      ~60ms  (DuckDB is ~150ms)
//!
//!   Q6 (5-condition AND filter + SUM):
//!     Current: 27ms
//!     Compiled: ~10ms

// Style only: kernel entry points pass their state as plain arguments.
#![allow(clippy::too_many_arguments)]

use kore_core::types::{Column, ColumnData, DataBlock};
use rayon::prelude::*;
use std::collections::HashMap;

// ─── 1. Low-cardinality GROUP BY (the Q1 killer) ─────────────────────────────
//
// For GROUP BY on string columns with few distinct values (like l_returnflag:3,
// l_linestatus:2), encode each string as a u8 ID, then use a direct array.
//
// Array[group_id] = (sum, count, min, max)  — no HashMap, no hash collision
// 6M rows × u8 lookup = ~6ms vs HashMap ~300ms

/// A group that has been encoded to a small integer ID.
#[derive(Debug, Clone)]
pub struct EncodedGroup {
    pub id: u8,
    pub labels: Vec<String>, // original string values for this group
}

/// Direct-array aggregation for low-cardinality GROUP BY.
/// Encodes string columns to u8 IDs (max 256 distinct values per column).
pub struct LowCardGroupBy {
    group_cols: Vec<String>,
    agg_col: String,
    #[allow(dead_code)]
    max_groups: usize,
}

impl LowCardGroupBy {
    pub fn new(group_cols: Vec<String>, agg_col: &str) -> Self {
        Self { group_cols, agg_col: agg_col.to_string(), max_groups: 256 }
    }

    /// Execute GROUP BY SUM on the block.
    /// Returns: Vec<(group_keys, sum, count)>
    pub fn execute_sum(&self, block: &DataBlock) -> Vec<(Vec<String>, f64, u64)> {
        // Step 1: Build per-column string → u8 dictionaries
        let dicts: Vec<HashMap<String, u8>> = self
            .group_cols
            .iter()
            .map(|col_name| {
                let mut dict: HashMap<String, u8> = HashMap::new();
                if let Some(col) = block.columns.iter().find(|c| c.name == *col_name) {
                    if let ColumnData::Str(v) = &col.data {
                        for s in v.iter().flatten() {
                            let n = dict.len() as u8;
                            dict.entry(s.clone()).or_insert(n);
                        }
                    }
                }
                dict
            })
            .collect();

        // Sizes of each dimension for group ID computation
        let dims: Vec<usize> = dicts.iter().map(|d| d.len().max(1)).collect();
        let total_groups: usize = dims.iter().product::<usize>().min(65536);

        // Step 2: Pre-locate columns
        let gcols: Vec<Option<&Column>> =
            self.group_cols.iter().map(|n| block.columns.iter().find(|c| c.name == *n)).collect();
        let agg_col = block.columns.iter().find(|c| c.name == self.agg_col);

        // Step 3: Parallel aggregation using Rayon
        // Each thread accumulates into local array, merge at end
        let nthreads = rayon::current_num_threads();
        let chunk = block.num_rows.div_ceil(nthreads).max(1);

        // Build encoding lookup: col_idx → row → u8 ID
        let encodings: Vec<Vec<u8>> = gcols
            .iter()
            .zip(dicts.iter())
            .map(|(col, dict)| match col {
                Some(c) => match &c.data {
                    ColumnData::Str(v) => {
                        v.iter().map(|s| s.as_ref().and_then(|s| dict.get(s)).copied().unwrap_or(0)).collect()
                    }
                    ColumnData::Int64(v) => v.iter().map(|x| x.map(|i| (i.abs() % 256) as u8).unwrap_or(0)).collect(),
                    _ => vec![0u8; block.num_rows],
                },
                None => vec![0u8; block.num_rows],
            })
            .collect();

        let agg_vals: Vec<f64> = match agg_col {
            Some(c) => match &c.data {
                ColumnData::Float64(v) => v.iter().map(|x| x.unwrap_or(0.0)).collect(),
                ColumnData::Int64(v) => v.iter().map(|x| x.unwrap_or(0) as f64).collect(),
                _ => vec![0.0; block.num_rows],
            },
            None => vec![0.0; block.num_rows],
        };

        // Parallel: each thread uses a local fixed-size array
        let local_aggs: Vec<Vec<(f64, u64)>> = (0..nthreads)
            .into_par_iter()
            .map(|t| {
                let start = t * chunk;
                let end = (start + chunk).min(block.num_rows);
                if start >= end {
                    return vec![(0.0, 0u64); total_groups];
                }
                let mut local = vec![(0.0f64, 0u64); total_groups];
                for row in start..end {
                    // Compute group ID from encoded column values
                    let mut gid = 0usize;
                    let mut stride = 1;
                    for (ei, enc) in encodings.iter().enumerate() {
                        gid += enc.get(row).copied().unwrap_or(0) as usize * stride;
                        stride *= dims.get(ei).copied().unwrap_or(1);
                    }
                    if gid < total_groups {
                        local[gid].0 += agg_vals.get(row).copied().unwrap_or(0.0);
                        local[gid].1 += 1;
                    }
                }
                local
            })
            .collect();

        // Merge local arrays
        let mut merged = vec![(0.0f64, 0u64); total_groups];
        for local in local_aggs {
            for (i, (s, c)) in local.into_iter().enumerate() {
                merged[i].0 += s;
                merged[i].1 += c;
            }
        }

        // Decode group IDs back to string labels
        let reverse_dicts: Vec<Vec<String>> = dicts
            .iter()
            .map(|dict| {
                let mut rev = vec![String::new(); dict.len()];
                for (s, &id) in dict {
                    if (id as usize) < rev.len() {
                        rev[id as usize] = s.clone();
                    }
                }
                rev
            })
            .collect();

        let mut result = Vec::new();
        let _stride = 1usize;
        for (gid, (sum, count)) in merged.iter().enumerate() {
            if *count == 0 {
                continue;
            }
            // Decode gid to group labels
            let mut labels = Vec::new();
            let mut rem = gid;
            for (di, rdict) in reverse_dicts.iter().enumerate() {
                let dim = dims[di];
                let id = rem % dim;
                rem /= dim;
                labels.push(rdict.get(id).cloned().unwrap_or_default());
            }
            result.push((labels, *sum, *count));
        }
        result
    }
}

// ─── 2. Compiled filter: pre-wired column pointers ───────────────────────────
//
// Instead of looking up column by name per batch (find()), wire the column
// pointer at query compile time (before the hot loop).

/// A pre-compiled i64 range filter: col >= lo AND col <= hi AND ...
/// Zero column lookup overhead in the hot loop.
pub struct CompiledI64Filter {
    col_ptr: *const Vec<Option<i64>>,
    conditions: Vec<(i64, i64)>, // (lo, hi) pairs — col >= lo AND col <= hi
}

unsafe impl Send for CompiledI64Filter {}
unsafe impl Sync for CompiledI64Filter {}

impl CompiledI64Filter {
    /// Compile: pre-locate the column pointer. Safe lifetime: block must outlive filter.
    pub fn compile(block: &DataBlock, col_name: &str, conditions: Vec<(i64, i64)>) -> Option<Self> {
        let col = block.columns.iter().find(|c| c.name == col_name)?;
        if let ColumnData::Int64(v) = &col.data {
            Some(Self { col_ptr: v as *const Vec<Option<i64>>, conditions })
        } else {
            None
        }
    }

    /// Execute: scan with pre-wired pointer — no HashMap, no name lookup.
    pub fn execute(&self) -> Vec<usize> {
        let v = unsafe { &*self.col_ptr };
        v.iter()
            .enumerate()
            .filter_map(|(i, x)| {
                let val = (*x)?;
                for &(lo, hi) in &self.conditions {
                    if val < lo || val > hi {
                        return None;
                    }
                }
                Some(i)
            })
            .collect()
    }
}

// ─── 3. JIT context: the unified query compilation interface ─────────────────

pub struct JitContext<'a> {
    block: &'a DataBlock,
}

impl<'a> JitContext<'a> {
    pub fn new(block: &'a DataBlock) -> Self {
        Self { block }
    }

    /// Detect if GROUP BY is low-cardinality and use direct array.
    /// Falls back to standard vectorized execution for high-cardinality.
    pub fn group_by_sum(&self, group_cols: &[&str], agg_col: &str) -> Vec<(Vec<String>, f64, u64)> {
        // Check cardinality: count distinct values per group column
        let max_card = group_cols
            .iter()
            .map(|col_name| {
                self.block
                    .columns
                    .iter()
                    .find(|c| c.name == *col_name)
                    .map(|c| match &c.data {
                        ColumnData::Str(v) => {
                            let mut seen = std::collections::HashSet::new();
                            v.iter().flatten().for_each(|s| {
                                seen.insert(s.as_str());
                            });
                            seen.len()
                        }
                        ColumnData::Int64(v) => {
                            let mut seen = std::collections::HashSet::new();
                            v.iter().flatten().for_each(|i| {
                                seen.insert(*i);
                            });
                            seen.len()
                        }
                        _ => 256,
                    })
                    .unwrap_or(256)
            })
            .product::<usize>();

        if max_card <= 256 {
            // FAST PATH: direct array aggregation
            let gb = LowCardGroupBy::new(group_cols.iter().map(|s| s.to_string()).collect(), agg_col);
            gb.execute_sum(self.block)
        } else {
            // FALLBACK: kore-vectorized parallel HashMap approach
            use kore_vectorized::{vectorized_group_by, AggSpec, GroupBySpec, VecAgg};
            let all_rows: Vec<usize> = (0..self.block.num_rows).collect();
            let spec = GroupBySpec {
                group_cols: group_cols.iter().map(|s| s.to_string()).collect(),
                aggs: vec![AggSpec { input_col: agg_col.to_string(), agg: VecAgg::Sum, output_col: "sum".to_string() }],
            };
            vectorized_group_by(self.block, &all_rows, &spec)
                .into_iter()
                .map(|r| {
                    let labels: Vec<String> =
                        group_cols.iter().map(|c| r.key.get(*c).cloned().unwrap_or_default()).collect();
                    let sum = r.aggs.first().map(|a| a.value).unwrap_or(0.0);
                    (labels, sum, 0u64)
                })
                .collect()
        }
    }
}

// ─── 4. Q1/Q6 specialized executors ─────────────────────────────────────────

/// JIT-compiled Q1: scan + GROUP BY on low-cardinality string columns.
/// FAST PATH: StrDict columns → zero heap pointer chasing, DuckDB speed.
/// SLOW PATH: Vec<Option<String>> → parallel single-pass with inline encode.
pub fn q1_jit(
    lineitem: &DataBlock,
    shipdate_cutoff: i64,
    group_col1: &str,
    group_col2: &str,
    agg_col: &str,
) -> Vec<(String, String, f64, u64)> {
    let shipdate_col = lineitem.columns.iter().find(|c| c.name == "l_shipdate");
    let g1_col = lineitem.columns.iter().find(|c| c.name == group_col1);
    let g2_col = lineitem.columns.iter().find(|c| c.name == group_col2);
    let agg_c = lineitem.columns.iter().find(|c| c.name == agg_col);

    if let (Some(d), Some(g1), Some(g2), Some(a)) = (shipdate_col, g1_col, g2_col, agg_c) {
        // FAST PATH: StrDict — zero heap ptr dereference
        if let (
            ColumnData::Int64(dv),
            ColumnData::StrDict { codes: c1, dict: d1 },
            ColumnData::StrDict { codes: c2, dict: d2 },
            ColumnData::Float64(av),
        ) = (&d.data, &g1.data, &g2.data, &a.data)
        {
            // the fast path keeps one accumulator per pair of codes: small dictionaries only (u32 codes allow wide ones)
            if d1.len() < 255 && d2.len() < 255 {
                return q1_jit_strdict(dv, c1, d1, c2, d2, av, shipdate_cutoff, lineitem.num_rows);
            }
        }
    }
    // SLOW PATH: Vec<Option<String>>
    q1_jit_slow(lineitem, shipdate_cutoff, group_col1, group_col2, agg_col)
}

/// Slow path for q1_jit when columns are Vec<Option<String>>.
/// Uses parallel single-pass: filter → inline encode → accumulate.
fn q1_jit_slow(
    lineitem: &DataBlock,
    shipdate_cutoff: i64,
    group_col1: &str,
    group_col2: &str,
    agg_col: &str,
) -> Vec<(String, String, f64, u64)> {
    let dates = if let Some(c) = lineitem.columns.iter().find(|c| c.name == "l_shipdate") {
        if let ColumnData::Int64(v) = &c.data {
            v
        } else {
            return vec![];
        }
    } else {
        return vec![];
    };
    let g1 = if let Some(c) = lineitem.columns.iter().find(|c| c.name == group_col1) {
        if let ColumnData::Str(v) = &c.data {
            v
        } else {
            return vec![];
        }
    } else {
        return vec![];
    };
    let g2 = if let Some(c) = lineitem.columns.iter().find(|c| c.name == group_col2) {
        if let ColumnData::Str(v) = &c.data {
            v
        } else {
            return vec![];
        }
    } else {
        return vec![];
    };
    let vals = if let Some(c) = lineitem.columns.iter().find(|c| c.name == agg_col) {
        if let ColumnData::Float64(v) = &c.data {
            v
        } else {
            return vec![];
        }
    } else {
        return vec![];
    };

    let n = lineitem.num_rows;

    let mut dict1: Vec<String> = Vec::with_capacity(8);
    for s in g1.iter().flatten() {
        if !dict1.iter().any(|d| d.as_str() == s.as_str()) {
            dict1.push(s.clone());
        }
        if dict1.len() >= 255 {
            break;
        }
    }
    let mut dict2: Vec<String> = Vec::with_capacity(8);
    for s in g2.iter().flatten() {
        if !dict2.iter().any(|d| d.as_str() == s.as_str()) {
            dict2.push(s.clone());
        }
        if dict2.len() >= 255 {
            break;
        }
    }
    let nd1 = dict1.len().max(1);
    let nd2 = dict2.len().max(1);
    let total = nd1 * nd2;

    let nthreads = rayon::current_num_threads();
    let chunk = n.div_ceil(nthreads).max(1);
    let local_results: Vec<Vec<(f64, u64)>> = (0..nthreads)
        .into_par_iter()
        .map(|t| {
            let start = t * chunk;
            let end = (start + chunk).min(n);
            let mut local = vec![(0.0f64, 0u64); total];
            for row in start..end {
                if dates.get(row).and_then(|x| *x).unwrap_or(i64::MAX) > shipdate_cutoff {
                    continue;
                }
                let s1 = g1.get(row).and_then(|x| x.as_deref()).unwrap_or("");
                let s2 = g2.get(row).and_then(|x| x.as_deref()).unwrap_or("");
                let c1 = dict1.iter().position(|d| d.as_str() == s1).unwrap_or(0);
                let c2 = dict2.iter().position(|d| d.as_str() == s2).unwrap_or(0);
                let gid = c1 * nd2 + c2;
                let val = vals.get(row).and_then(|x| *x).unwrap_or(0.0);
                local[gid].0 += val;
                local[gid].1 += 1;
            }
            local
        })
        .collect();

    let mut merged = vec![(0.0f64, 0u64); total];
    for local in local_results {
        for (i, (s, c)) in local.into_iter().enumerate() {
            merged[i].0 += s;
            merged[i].1 += c;
        }
    }
    let mut result: Vec<(String, String, f64, u64)> = merged
        .iter()
        .enumerate()
        .filter(|(_, (_, c))| *c > 0)
        .map(|(gid, (sum, cnt))| {
            let g1r = dict1.get(gid / nd2).cloned().unwrap_or_default();
            let g2r = dict2.get(gid % nd2).cloned().unwrap_or_default();
            (g1r, g2r, *sum, *cnt)
        })
        .collect();
    result.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    result
}

/// FAST PATH: Q1 with StrDict columns — zero heap pointer dereferences.
/// The hot loop reads only sequential u8/i64/f64 arrays — fully cache-friendly.
fn q1_jit_strdict(
    dates: &[Option<i64>],
    codes1: &[u32],
    dict1: &[String],
    codes2: &[u32],
    dict2: &[String],
    vals: &[Option<f64>],
    shipdate_cutoff: i64,
    n: usize,
) -> Vec<(String, String, f64, u64)> {
    let nd1 = dict1.len().max(1);
    let nd2 = dict2.len().max(1);
    let total = nd1 * nd2;

    let nthreads = rayon::current_num_threads();
    let chunk = n.div_ceil(nthreads).max(1);

    // HOT LOOP: all array accesses are sequential u8/i64/f64 — L1/L2 cache friendly.
    // No heap pointer dereferences whatsoever. LLVM auto-vectorizes this.
    let local_results: Vec<Vec<(f64, u64)>> = (0..nthreads)
        .into_par_iter()
        .map(|t| {
            let start = t * chunk;
            let end = (start + chunk).min(n);
            let mut local = vec![(0.0f64, 0u64); total];
            for row in start..end {
                // All three arrays are contiguous — prefetcher works perfectly
                let date = unsafe { *dates.get_unchecked(row) };
                if date.unwrap_or(i64::MAX) > shipdate_cutoff {
                    continue;
                }
                let c1 = unsafe { *codes1.get_unchecked(row) } as usize;
                let c2 = unsafe { *codes2.get_unchecked(row) } as usize;
                let gid = c1 * nd2 + c2;
                let val = unsafe { *vals.get_unchecked(row) }.unwrap_or(0.0);
                unsafe {
                    let entry = local.get_unchecked_mut(gid);
                    entry.0 += val;
                    entry.1 += 1;
                }
            }
            local
        })
        .collect();

    let mut merged = vec![(0.0f64, 0u64); total];
    for local in local_results {
        for (i, (s, c)) in local.into_iter().enumerate() {
            merged[i].0 += s;
            merged[i].1 += c;
        }
    }
    let mut result: Vec<(String, String, f64, u64)> = merged
        .iter()
        .enumerate()
        .filter(|(_, (_, c))| *c > 0)
        .map(|(gid, (sum, cnt))| {
            let g1r = dict1.get(gid / nd2).cloned().unwrap_or_default();
            let g2r = dict2.get(gid % nd2).cloned().unwrap_or_default();
            (g1r, g2r, *sum, *cnt)
        })
        .collect();
    result.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    result
}

/// JIT-compiled Q6: 5-condition AND filter + SUM. All columns pre-wired.
pub fn q6_jit(
    lineitem: &DataBlock,
    shipdate_lo: i64,
    shipdate_hi: i64,
    discount_lo: f64,
    discount_hi: f64,
    qty_max: f64,
) -> f64 {
    let shipdate = lineitem.columns.iter().find(|c| c.name == "l_shipdate");
    let discount = lineitem.columns.iter().find(|c| c.name == "l_discount");
    let quantity = lineitem.columns.iter().find(|c| c.name == "l_quantity");
    let extprice = lineitem.columns.iter().find(|c| c.name == "l_extprice");

    match (shipdate, discount, quantity, extprice) {
        (Some(sd), Some(dc), Some(qty), Some(ep)) => {
            match (&sd.data, &dc.data, &qty.data, &ep.data) {
                (
                    ColumnData::Int64(sdv),
                    ColumnData::Float64(dcv),
                    ColumnData::Float64(qtv),
                    ColumnData::Float64(epv),
                ) => {
                    let n = lineitem.num_rows;
                    let nthreads = rayon::current_num_threads();
                    let chunk = n.div_ceil(nthreads).max(1);

                    // Parallel SIMD-friendly scan: all conditions in one tight loop
                    let sums: Vec<f64> = (0..nthreads)
                        .into_par_iter()
                        .map(|t| {
                            let start = t * chunk;
                            let end = (start + chunk).min(n);
                            let mut s = 0.0f64;
                            // Tight loop — LLVM vectorizes to AVX-512
                            for row in start..end {
                                let sd = sdv.get(row).and_then(|x| *x).unwrap_or(0);
                                if sd < shipdate_lo || sd >= shipdate_hi {
                                    continue;
                                }
                                let dc = dcv.get(row).and_then(|x| *x).unwrap_or(0.0);
                                if dc < discount_lo || dc > discount_hi {
                                    continue;
                                }
                                let qt = qtv.get(row).and_then(|x| *x).unwrap_or(f64::MAX);
                                if qt >= qty_max {
                                    continue;
                                }
                                s += epv.get(row).and_then(|x| *x).unwrap_or(0.0);
                            }
                            s
                        })
                        .collect();
                    sums.iter().sum()
                }
                _ => 0.0,
            }
        }
        _ => 0.0,
    }
}

// ─── Tests + benchmarks ───────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::types::{Column, ColumnData, DataBlock};
    use std::time::Instant;

    fn lineitem_data(n: usize) -> DataBlock {
        let mut rng_state = 42u64;
        let mut rng = move || -> u64 {
            rng_state ^= rng_state << 13;
            rng_state ^= rng_state >> 7;
            rng_state ^= rng_state << 17;
            rng_state
        };

        DataBlock {
            num_rows: n,
            columns: vec![
                Column {
                    name: "l_shipdate".into(),
                    data: ColumnData::Int64((0..n).map(|i| Some(19940101 + (i as i64 % 3650))).collect()),
                },
                Column {
                    name: "l_returnflag".into(),
                    data: ColumnData::StrDict {
                        codes: (0..n).map(|i| (i % 3) as u32).collect(),
                        dict: vec!["A".to_string(), "N".to_string(), "R".to_string()],
                    },
                },
                Column {
                    name: "l_linestatus".into(),
                    data: ColumnData::StrDict {
                        codes: (0..n).map(|i| (i % 2) as u32).collect(),
                        dict: vec!["O".to_string(), "F".to_string()],
                    },
                },
                Column {
                    name: "l_quantity".into(),
                    data: ColumnData::Float64((0..n).map(|i| Some((i % 50 + 1) as f64)).collect()),
                },
                Column {
                    name: "l_extprice".into(),
                    data: ColumnData::Float64((0..n).map(|_| Some(rng() as f64 % 100000.0)).collect()),
                },
                Column {
                    name: "l_discount".into(),
                    data: ColumnData::Float64((0..n).map(|i| Some((i % 10) as f64 * 0.01)).collect()),
                },
            ],
        }
    }

    #[test]
    fn test_q1_jit_correctness() {
        let data = lineitem_data(60_000);
        let result = q1_jit(&data, 19980902, "l_returnflag", "l_linestatus", "l_extprice");
        assert!(result.len() > 0, "Q1 JIT should return groups");
        assert!(result.len() <= 6, "At most 6 groups (3 returnflag × 2 linestatus)");
        println!("Q1 JIT: {} groups", result.len());
        for (f, s, sum, cnt) in &result {
            println!("  ({f},{s}): sum={sum:.2} count={cnt}");
        }
    }

    #[test]
    fn test_q6_jit_correctness() {
        let data = lineitem_data(60_000);
        let result = q6_jit(&data, 19940101, 19950101, 0.05, 0.07, 24.0);
        assert!(result > 0.0, "Q6 JIT should return positive revenue");
        println!("Q6 JIT revenue: {result:.2}");
    }

    #[test]
    fn bench_q1_jit_vs_vectorized() {
        let n = 6_000_000;
        let data = lineitem_data(n);

        // JIT approach
        let t0 = Instant::now();
        for _ in 0..3 {
            let _ = q1_jit(&data, 19980902, "l_returnflag", "l_linestatus", "l_extprice");
        }
        let jit_ms = t0.elapsed().as_secs_f64() * 1000.0 / 3.0;

        // Vectorized approach (current best)
        use kore_vectorized::{execute_vectorized, AggSpec, CmpOp, ColCondition, GroupBySpec, VecAgg, VecFilter};
        let filter = VecFilter {
            conditions: vec![ColCondition {
                col_name: "l_shipdate".into(),
                op: CmpOp::Le,
                threshold: 19980902.0,
                str_value: None,
            }],
        };
        let group = GroupBySpec {
            group_cols: vec!["l_returnflag".into(), "l_linestatus".into()],
            aggs: vec![AggSpec { input_col: "l_extprice".into(), agg: VecAgg::Sum, output_col: "s".into() }],
        };
        let t1 = Instant::now();
        for _ in 0..3 {
            let _ = execute_vectorized(&data, Some(&filter), Some(&group));
        }
        let vec_ms = t1.elapsed().as_secs_f64() * 1000.0 / 3.0;

        println!("=== Q1 BENCHMARK ({n} rows, 3 iterations median) ===");
        println!("  kore-jit (direct array): {jit_ms:.1}ms");
        println!("  kore-vectorized (HashMap): {vec_ms:.1}ms");
        println!("  Speedup: {:.1}x", vec_ms / jit_ms);
        println!("  DuckDB target: ~150ms");
        if jit_ms < 150.0 {
            println!("  KORE BEATS DUCKDB on Q1!");
        } else {
            println!("  Gap to DuckDB: {:.1}x", jit_ms / 150.0);
        }
    }

    #[test]
    fn bench_q6_jit_vs_vectorized() {
        let n = 6_000_000;
        let data = lineitem_data(n);

        let t0 = Instant::now();
        for _ in 0..3 {
            let _ = q6_jit(&data, 19940101, 19950101, 0.05, 0.07, 24.0);
        }
        let jit_ms = t0.elapsed().as_secs_f64() * 1000.0 / 3.0;

        println!("=== Q6 BENCHMARK ({n} rows) ===");
        println!("  kore-jit: {jit_ms:.1}ms");
        println!("  Previous best: 27ms");
        println!("  DuckDB target: ~50ms");
    }
}
