//! Row-based aggregate functions over ExprVal columns (used by the general aggregation and window paths).
//! Semantics follow Spark SQL: NULL inputs are skipped, SUM/AVG/MIN/MAX of nothing is NULL, COUNT of nothing is 0.

use std::cmp::Ordering;

use kore_core::KoreError;

use crate::ast::{AggFunc, Expr};
use crate::executor::ExprVal;
use crate::scalar::{cmp_vals, exact_sum_avg, num, to_str, ExactDec};

type V = ExprVal;

/// Argument values of one aggregate call evaluated for every row of the input block.
pub struct AggInput {
    pub name: String,
    /// `args[k][row]`
    pub args: Vec<Vec<V>>,
    pub filter: Option<Vec<bool>>,
    pub distinct: bool,
    /// `COUNT(*)`
    pub star: bool,
    /// Scale of a decimal-typed first argument (CAST AS DECIMAL, decimal
    /// literal): SUM/AVG over it aggregates exactly, not through f64.
    pub decimal_scale: Option<i64>,
    /// A first-argument value is decimal text (a DECIMAL column): SUM/AVG
    /// over it aggregates exactly; partial-merge plans must not take it.
    pub decimal_text: bool,
    /// That text has no common scale: a VARCHAR of numbers, not a DECIMAL column.
    pub free_text: bool,
}

/// Canonical text key of a value for grouping / DISTINCT (integral floats equal ints, NULLs equal each other).
pub fn key_of(v: &V, out: &mut String) {
    match v {
        V::Null => out.push('n'),
        V::Int(i) => {
            out.push('i');
            out.push_str(&i.to_string());
        }
        V::Float(f) => {
            if f.is_nan() {
                out.push_str("fnan");
            } else if f.fract() == 0.0 && f.abs() < 9.0e15 {
                out.push('i');
                out.push_str(&(*f as i64).to_string());
            } else {
                out.push('f');
                out.push_str(&format!("{:?}", f));
            }
        }
        V::Str(s) => {
            out.push('s');
            out.push_str(&s.len().to_string());
            out.push(':');
            out.push_str(s);
        }
        V::Bool(b) => out.push(if *b { 't' } else { 'F' }),
    }
    out.push('\u{1}');
}

pub fn row_key(vals: &[V]) -> String {
    let mut s = String::new();
    for v in vals {
        key_of(v, &mut s);
    }
    s
}

/// Borrowed DISTINCT key with the same equality as `key_of` (integral floats equal ints, NaN equals NaN),
/// so DISTINCT does not build a text key per row.
#[derive(PartialEq, Eq, Hash)]
enum DKey<'a> {
    Null,
    Int(i64),
    Float(u64),
    NaN,
    Str(&'a str),
    Bool(bool),
}

fn dkey(v: &V) -> DKey<'_> {
    match v {
        V::Null => DKey::Null,
        V::Int(i) => DKey::Int(*i),
        V::Float(f) if f.is_nan() => DKey::NaN,
        V::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => DKey::Int(*f as i64),
        V::Float(f) => DKey::Float(f.to_bits()),
        V::Str(s) => DKey::Str(s),
        V::Bool(b) => DKey::Bool(*b),
    }
}

type DSet<K> = std::collections::HashSet<K, kore_core::dict::StrBuildHasher>;

/// Ordering used by MIN / MAX / sorting for non-NULL values; NaN sorts above all numbers.
pub fn total_cmp(a: &V, b: &V) -> Ordering {
    if let (V::Float(x), V::Float(y)) = (a, b) {
        return crate::scalar::f64_cmp(*x, *y);
    }
    cmp_vals(a, b).unwrap_or_else(|| {
        // incomparable kinds (string vs number that does not parse): order by type then text
        let rank = |v: &V| match v {
            V::Bool(_) => 0,
            V::Int(_) | V::Float(_) => 1,
            V::Str(_) => 2,
            V::Null => 3,
        };
        rank(a).cmp(&rank(b)).then_with(|| to_str(a).cmp(&to_str(b)))
    })
}

/// ORDER BY order of two doubles, as SQL / DuckDB compare them: -0.0 = 0.0 (a tie, so a stable sort keeps input
/// order and the next key decides), NaN = NaN, NaN after every number (docs/BRAIN_NEEDS.md). With
/// `testing::set_old_float_order` it is `f64::total_cmp` again (-0.0 before 0.0).
#[inline]
pub fn order_cmp_f64(a: f64, b: f64) -> Ordering {
    if crate::testing::old_float_order() {
        return a.total_cmp(&b);
    }
    match a.partial_cmp(&b) {
        Some(o) => o,
        None => a.is_nan().cmp(&b.is_nan()),
    }
}

/// `total_cmp` for ORDER BY keys: two doubles compare with `order_cmp_f64`, everything else as `total_cmp`.
/// (MIN / MAX keep `total_cmp`.)
#[inline]
pub fn order_cmp(a: &V, b: &V) -> Ordering {
    if let (V::Float(x), V::Float(y)) = (a, b) {
        return order_cmp_f64(*x, *y);
    }
    total_cmp(a, b)
}

pub fn percentile_interp(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() || !(0.0..=1.0).contains(&p) {
        return None;
    }
    let pos = (sorted.len() - 1) as f64 * p;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    Some(sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64))
}

fn moments(xs: &[f64]) -> (f64, f64) {
    let n = xs.len() as f64;
    let mean = xs.iter().sum::<f64>() / n;
    let m2 = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>();
    (mean, m2)
}

/// Aggregate `rows` (indices into the argument vectors).
pub fn aggregate(inp: &AggInput, rows: &[usize]) -> Result<V, KoreError> {
    let name = inp.name.as_str();
    // rows that pass the FILTER clause
    let rows: Vec<usize> = match &inp.filter {
        Some(m) => rows.iter().copied().filter(|&r| m[r]).collect(),
        None => rows.to_vec(),
    };
    let arg = |k: usize, r: usize| -> &V { &inp.args[k][r] };
    let nargs = inp.args.len();

    if name == "COUNT" {
        if inp.star || nargs == 0 {
            return Ok(V::Int(rows.len() as i64));
        }
        // COUNT(a, b): rows where every argument is non-NULL
        let live = rows.iter().copied().filter(|&r| (0..nargs).all(|k| !matches!(arg(k, r), V::Null)));
        return Ok(V::Int(if inp.distinct {
            if nargs == 1 {
                let mut seen: DSet<DKey> = DSet::default();
                live.filter(|&r| seen.insert(dkey(arg(0, r)))).count() as i64
            } else {
                let mut seen: DSet<Vec<DKey>> = DSet::default();
                live.filter(|&r| seen.insert((0..nargs).map(|k| dkey(arg(k, r))).collect())).count() as i64
            }
        } else {
            live.count() as i64
        }));
    }
    if nargs == 0 {
        return Err(KoreError::InvalidArgument(format!("{name}() needs an argument")));
    }

    // rows with a non-NULL first argument, DISTINCT applied on it
    let mut live: Vec<usize> = rows.iter().copied().filter(|&r| !matches!(arg(0, r), V::Null)).collect();
    if inp.distinct {
        let mut seen: DSet<DKey> = DSet::default();
        live.retain(|&r| seen.insert(dkey(arg(0, r))));
    }
    let floats = |live: &[usize]| -> Vec<f64> { live.iter().filter_map(|&r| num(arg(0, r))).collect() };

    // exact decimal SUM/AVG (decimal-typed argument or decimal-text values)
    if (name == "SUM" || name == "AVG") && !live.is_empty() {
        let vals: Vec<&V> = live.iter().map(|&r| arg(0, r)).collect();
        if let Some(r) = exact_sum_avg(name, &vals, inp.decimal_scale, inp.free_text) {
            return r.map_err(KoreError::InvalidArgument);
        }
    }

    Ok(match name {
        "SUM" => {
            if live.is_empty() {
                return Ok(V::Null);
            }
            if live.iter().all(|&r| matches!(arg(0, r), V::Int(_))) {
                let total: i128 = live.iter().map(|&r| if let V::Int(i) = arg(0, r) { *i as i128 } else { 0 }).sum();
                match i64::try_from(total) {
                    Ok(v) => V::Int(v),
                    Err(_) => {
                        return Err(KoreError::InvalidArgument(format!(
                            "SUM overflow: integer sum {total} exceeds BIGINT range"
                        )))
                    }
                }
            } else {
                let xs = floats(&live);
                if xs.is_empty() {
                    V::Null
                } else {
                    V::Float(xs.iter().sum())
                }
            }
        }
        "AVG" if !live.is_empty() && live.iter().all(|&r| matches!(arg(0, r), V::Int(_))) => {
            // exact integer total, rounded once
            let total: i128 = live.iter().map(|&r| if let V::Int(i) = arg(0, r) { *i as i128 } else { 0 }).sum();
            V::Float(total as f64 / live.len() as f64)
        }
        "AVG" => {
            let xs = floats(&live);
            if xs.is_empty() {
                V::Null
            } else {
                V::Float(xs.iter().sum::<f64>() / xs.len() as f64)
            }
        }
        "MIN" | "MAX" => {
            // exact decimals too wide for a double are text, but compare as numbers
            if live.iter().any(|&r| matches!(arg(0, r), V::Str(s) if crate::scalar::may_be_wide_decimal(s))) {
                let col = kore_core::ColumnData::Str(live.iter().map(|&r| to_str(arg(0, r))).collect());
                if let Some(kore_core::ColumnData::Int64(rank)) = crate::scalar::wide_decimal_ranks(&col) {
                    let it = live.iter().zip(&rank);
                    let best = if name == "MIN" { it.min_by_key(|(_, k)| **k) } else { it.max_by_key(|(_, k)| **k) };
                    return Ok(best.map_or(V::Null, |(&r, _)| arg(0, r).clone()));
                }
            }
            let mut best: Option<&V> = None;
            for &r in &live {
                let v = arg(0, r);
                best = match best {
                    None => Some(v),
                    Some(b) => {
                        let o = total_cmp(v, b);
                        if (name == "MIN" && o == Ordering::Less) || (name == "MAX" && o == Ordering::Greater) {
                            Some(v)
                        } else {
                            Some(b)
                        }
                    }
                };
            }
            best.cloned().unwrap_or(V::Null)
        }
        "STDDEV" | "STDDEV_POP" | "VARIANCE" | "VAR_POP" => {
            let xs = floats(&live);
            let pop = name.ends_with("_POP");
            if xs.is_empty() || (!pop && xs.len() < 2) {
                return Ok(V::Null);
            }
            let (_, m2) = moments(&xs);
            let var = m2 / if pop { xs.len() as f64 } else { (xs.len() - 1) as f64 };
            V::Float(if name.starts_with("STD") { var.sqrt() } else { var })
        }
        "MEDIAN" | "PERCENTILE" | "PERCENTILE_CONT" | "PERCENTILE_DISC" | "PERCENTILE_APPROX" => {
            let p = if name == "MEDIAN" {
                0.5
            } else {
                match inp.args.get(1).and_then(|a| a.first()).and_then(num) {
                    Some(p) => p,
                    None => return Err(KoreError::InvalidArgument(format!("{name} needs a percentage"))),
                }
            };
            if !(0.0..=1.0).contains(&p) {
                return Err(KoreError::InvalidArgument(format!("{name}: percentage must be between 0 and 1")));
            }
            let mut xs = floats(&live);
            if xs.is_empty() {
                return Ok(V::Null);
            }
            xs.sort_by(|a, b| crate::scalar::f64_cmp(*a, *b));
            match name {
                "PERCENTILE_DISC" | "PERCENTILE_APPROX" => {
                    // smallest value whose cumulative share reaches p
                    let idx = ((p * xs.len() as f64).ceil() as usize).clamp(1, xs.len()) - 1;
                    let v = xs[idx];
                    // keep integers integral
                    if live.iter().all(|&r| matches!(arg(0, r), V::Int(_))) {
                        V::Int(v as i64)
                    } else {
                        V::Float(v)
                    }
                }
                _ => V::Float(percentile_interp(&xs, p).unwrap_or(f64::NAN)),
            }
        }
        "STRING_AGG" => {
            if live.is_empty() {
                return Ok(V::Null);
            }
            let sep = inp.args.get(1).and_then(|a| a.first()).and_then(to_str).unwrap_or_else(|| ",".into());
            V::Str(live.iter().filter_map(|&r| to_str(arg(0, r))).collect::<Vec<_>>().join(&sep))
        }
        "COLLECT_LIST" | "COLLECT_SET" => {
            let mut items: Vec<V> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for &r in &live {
                if name == "COLLECT_SET" && !seen.insert(row_key(&[arg(0, r).clone()])) {
                    continue;
                }
                items.push(arg(0, r).clone());
            }
            crate::arrays::encode(&items)
        }
        "FIRST" | "ANY_VALUE" => {
            let ignore = name == "ANY_VALUE"
                || inp.args.get(1).and_then(|a| a.first()).is_some_and(|v| matches!(v, V::Bool(true)));
            let pool: Vec<usize> = if ignore { live.clone() } else { rows.clone() };
            pool.first().map(|&r| arg(0, r).clone()).unwrap_or(V::Null)
        }
        "LAST" => {
            let ignore = inp.args.get(1).and_then(|a| a.first()).is_some_and(|v| matches!(v, V::Bool(true)));
            let pool: &Vec<usize> = if ignore { &live } else { &rows };
            pool.last().map(|&r| arg(0, r).clone()).unwrap_or(V::Null)
        }
        "MODE" => {
            // most frequent value; ties go to the one seen first
            let mut counts: Vec<(V, usize)> = Vec::new();
            let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            for &r in &live {
                let k = row_key(&[arg(0, r).clone()]);
                match index.get(&k) {
                    Some(&i) => counts[i].1 += 1,
                    None => {
                        index.insert(k, counts.len());
                        counts.push((arg(0, r).clone(), 1));
                    }
                }
            }
            // MODE() WITHIN GROUP (ORDER BY x [DESC]) passes a desc flag: ties go to the first
            // value in that ordering (smallest asc / largest desc), as in Postgres. Plain MODE(x)
            // keeps first-seen tie-breaking.
            let ordered_desc = inp.args.get(1).and_then(|a| a.first()).map(|v| matches!(v, V::Bool(true)));
            let mut best: Option<&(V, usize)> = None;
            for c in &counts {
                let better = match best {
                    None => true,
                    Some(b) if c.1 != b.1 => c.1 > b.1,
                    Some(b) => match ordered_desc {
                        Some(desc) => {
                            let o = total_cmp(&c.0, &b.0);
                            if desc {
                                o == Ordering::Greater
                            } else {
                                o == Ordering::Less
                            }
                        }
                        None => false,
                    },
                };
                if better {
                    best = Some(c);
                }
            }
            best.map(|b| b.0.clone()).unwrap_or(V::Null)
        }
        "COUNT_IF" => V::Int(rows.iter().filter(|&&r| matches!(arg(0, r), V::Bool(true))).count() as i64),
        "BOOL_AND" | "BOOL_OR" => {
            let bs: Vec<bool> = live
                .iter()
                .filter_map(|&r| match arg(0, r) {
                    V::Bool(b) => Some(*b),
                    V::Int(i) => Some(*i != 0),
                    _ => None,
                })
                .collect();
            if bs.is_empty() {
                V::Null
            } else if name == "BOOL_AND" {
                V::Bool(bs.iter().all(|b| *b))
            } else {
                V::Bool(bs.iter().any(|b| *b))
            }
        }
        "MAX_BY" | "MIN_BY" => {
            let mut best: Option<usize> = None;
            for &r in &rows {
                if matches!(arg(1, r), V::Null) {
                    continue;
                }
                best = match best {
                    None => Some(r),
                    Some(b) => {
                        let o = total_cmp(arg(1, r), arg(1, b));
                        if (name == "MAX_BY" && o == Ordering::Greater) || (name == "MIN_BY" && o == Ordering::Less) {
                            Some(r)
                        } else {
                            Some(b)
                        }
                    }
                };
            }
            best.map(|r| arg(0, r).clone()).unwrap_or(V::Null)
        }
        "APPROX_COUNT_DISTINCT" => {
            let mut seen = std::collections::HashSet::new();
            V::Int(live.iter().filter(|&&r| seen.insert(row_key(&[arg(0, r).clone()]))).count() as i64)
        }
        "CORR" | "COVAR_POP" | "COVAR_SAMP" => {
            if nargs < 2 {
                return Err(KoreError::InvalidArgument(format!("{name} needs two arguments")));
            }
            let pairs: Vec<(f64, f64)> =
                rows.iter().filter_map(|&r| Some((num(arg(0, r))?, num(arg(1, r))?))).collect();
            let n = pairs.len() as f64;
            if pairs.is_empty() || (name == "COVAR_SAMP" && pairs.len() < 2) {
                return Ok(V::Null);
            }
            let (mx, my) = (pairs.iter().map(|p| p.0).sum::<f64>() / n, pairs.iter().map(|p| p.1).sum::<f64>() / n);
            let cov = pairs.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>();
            match name {
                "COVAR_POP" => V::Float(cov / n),
                "COVAR_SAMP" => V::Float(cov / (n - 1.0)),
                _ => {
                    let (sx, sy) = (
                        pairs.iter().map(|p| (p.0 - mx).powi(2)).sum::<f64>(),
                        pairs.iter().map(|p| (p.1 - my).powi(2)).sum::<f64>(),
                    );
                    if sx == 0.0 || sy == 0.0 {
                        V::Null
                    } else {
                        V::Float(cov / (sx * sy).sqrt())
                    }
                }
            }
        }
        "SKEWNESS" | "KURTOSIS" => {
            let xs = floats(&live);
            if xs.is_empty() {
                return Ok(V::Null);
            }
            let n = xs.len() as f64;
            let (mean, m2s) = moments(&xs);
            let m2 = m2s / n;
            if m2 == 0.0 {
                return Ok(V::Null);
            }
            if name == "SKEWNESS" {
                let m3 = xs.iter().map(|x| (x - mean).powi(3)).sum::<f64>() / n;
                V::Float(m3 / m2.powf(1.5))
            } else {
                let m4 = xs.iter().map(|x| (x - mean).powi(4)).sum::<f64>() / n;
                V::Float(m4 / (m2 * m2) - 3.0)
            }
        }
        "BIT_AND" | "BIT_OR" | "BIT_XOR" => {
            let mut acc: Option<i64> = None;
            for &r in &live {
                let x = match arg(0, r) {
                    V::Int(i) => *i,
                    V::Float(f) if f.fract() == 0.0 => *f as i64,
                    V::Bool(b) => *b as i64,
                    _ => return Err(KoreError::InvalidArgument(format!("{name} needs an integer argument"))),
                };
                acc = Some(match (acc, name) {
                    (None, _) => x,
                    (Some(a), "BIT_AND") => a & x,
                    (Some(a), "BIT_OR") => a | x,
                    (Some(a), _) => a ^ x,
                });
            }
            acc.map(V::Int).unwrap_or(V::Null)
        }
        "REGR_COUNT" | "REGR_AVGX" | "REGR_AVGY" | "REGR_R2" | "REGR_SLOPE" | "REGR_INTERCEPT" | "REGR_SXX"
        | "REGR_SYY" | "REGR_SXY" => {
            if nargs < 2 {
                return Err(KoreError::InvalidArgument(format!("{name} needs two arguments (y, x)")));
            }
            // Spark: arguments are (y, x); only rows where both are non-NULL count
            let pairs: Vec<(f64, f64)> =
                rows.iter().filter_map(|&r| Some((num(arg(0, r))?, num(arg(1, r))?))).collect();
            let n = pairs.len() as f64;
            if name == "REGR_COUNT" {
                return Ok(V::Int(pairs.len() as i64));
            }
            if pairs.is_empty() {
                return Ok(V::Null);
            }
            let (my, mx) = (pairs.iter().map(|p| p.0).sum::<f64>() / n, pairs.iter().map(|p| p.1).sum::<f64>() / n);
            let sxx = pairs.iter().map(|p| (p.1 - mx).powi(2)).sum::<f64>();
            let syy = pairs.iter().map(|p| (p.0 - my).powi(2)).sum::<f64>();
            let sxy = pairs.iter().map(|p| (p.1 - mx) * (p.0 - my)).sum::<f64>();
            match name {
                "REGR_AVGX" => V::Float(mx),
                "REGR_AVGY" => V::Float(my),
                "REGR_SXX" => V::Float(sxx),
                "REGR_SYY" => V::Float(syy),
                "REGR_SXY" => V::Float(sxy),
                "REGR_SLOPE" => {
                    if sxx == 0.0 {
                        V::Null
                    } else {
                        V::Float(sxy / sxx)
                    }
                }
                "REGR_INTERCEPT" => {
                    if sxx == 0.0 {
                        V::Null
                    } else {
                        V::Float(my - sxy / sxx * mx)
                    }
                }
                _ => {
                    if sxx == 0.0 {
                        V::Null
                    } else if syy == 0.0 {
                        V::Float(1.0)
                    } else {
                        V::Float(sxy * sxy / (sxx * syy))
                    }
                }
            }
        }
        "FFT_MAG" | "DOMINANT_FREQ" | "SPECTRAL_ENERGY" => return signal_agg(inp, &rows),
        "HISTOGRAM_NUMERIC" => {
            let nb = match inp.args.get(1).and_then(|a| a.first()) {
                Some(V::Int(n)) if *n >= 1 => *n as usize,
                _ => {
                    return Err(KoreError::InvalidArgument("histogram_numeric needs a positive number of bins".into()))
                }
            };
            // Ben-Haim / Tom-Tov online histogram, as in Hive's NumericHistogram (which Spark uses)
            let mut bins: Vec<(f64, f64)> = Vec::new();
            for &r in &live {
                let Some(v) = num(arg(0, r)) else { continue };
                match bins.binary_search_by(|b| b.0.partial_cmp(&v).unwrap_or(Ordering::Equal)) {
                    Ok(i) => bins[i].1 += 1.0,
                    Err(i) => {
                        bins.insert(i, (v, 1.0));
                        while bins.len() > nb {
                            let mut best = 0;
                            let mut diff = bins[1].0 - bins[0].0;
                            for j in 1..bins.len() - 1 {
                                let d = bins[j + 1].0 - bins[j].0;
                                if d < diff {
                                    diff = d;
                                    best = j;
                                }
                            }
                            let (a, b) = (bins[best], bins[best + 1]);
                            let tot = a.1 + b.1;
                            bins[best] = (a.0 * (a.1 / tot) + b.0 / tot * b.1, tot);
                            bins.remove(best + 1);
                        }
                    }
                }
            }
            if bins.is_empty() {
                return Ok(V::Null);
            }
            crate::arrays::encode(
                &bins
                    .iter()
                    .map(|(x, y)| {
                        crate::structs::encode(&[("x".to_string(), V::Float(*x)), ("y".to_string(), V::Float(*y))])
                    })
                    .collect::<Vec<_>>(),
            )
        }
        other => return Err(KoreError::InvalidArgument(format!("unsupported aggregate function: {other}"))),
    })
}

/// Name an aggregate expression is known by (classic aggregates map onto the same implementations).
pub fn agg_parts(e: &Expr) -> Option<(String, Vec<Expr>, bool, Option<Expr>)> {
    match e {
        Expr::AggX { name, args, distinct, filter } => {
            Some((name.clone(), args.clone(), *distinct, filter.as_deref().cloned()))
        }
        Expr::Agg { func, expr } => {
            let (name, distinct) = match func {
                AggFunc::Count => ("COUNT", false),
                AggFunc::CountDistinct => ("COUNT", true),
                AggFunc::Sum => ("SUM", false),
                AggFunc::Avg => ("AVG", false),
                AggFunc::Min => ("MIN", false),
                AggFunc::Max => ("MAX", false),
                AggFunc::Stddev => ("STDDEV", false),
                AggFunc::Variance => ("VARIANCE", false),
                AggFunc::Median => ("MEDIAN", false),
                AggFunc::StringAgg { .. } => ("STRING_AGG", false),
                AggFunc::Percentile { .. } => ("PERCENTILE", false),
            };
            let mut args = vec![expr.as_ref().clone()];
            match func {
                AggFunc::StringAgg { sep } => args.push(Expr::Str(sep.clone())),
                AggFunc::Percentile { p } => args.push(Expr::Float(p.parse().unwrap_or(0.5))),
                _ => {}
            }
            Some((name.to_string(), args, distinct, None))
        }
        _ => None,
    }
}

/// Evaluate the argument and FILTER expressions of an aggregate for every row of the input.
pub fn prepare(e: &Expr, n: usize, ev: &mut dyn FnMut(&Expr, usize) -> V) -> Option<AggInput> {
    prepare_cols(e, n, ev, &|_| None)
}

/// Like `prepare`, but `col_of` may supply the values of an argument expression directly (a plain input column)
/// instead of evaluating it row by row.
pub fn prepare_cols(
    e: &Expr,
    n: usize,
    ev: &mut dyn FnMut(&Expr, usize) -> V,
    col_of: &dyn Fn(&Expr) -> Option<Vec<V>>,
) -> Option<AggInput> {
    let (name, args, distinct, filter) = agg_parts(e)?;
    let star = args.first().is_some_and(|a| matches!(a, Expr::Col(c) if c == "*") || matches!(a, Expr::Star));
    let mut vals: Vec<Vec<V>> = Vec::new();
    if !star {
        for a in &args {
            // constant arguments (percentage, separator) are evaluated once and repeated cheaply
            if matches!(a, Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null) {
                let v = ev(a, 0);
                vals.push(vec![v; n.max(1)]);
            } else if let Some(v) = col_of(a) {
                vals.push(v);
            } else {
                // SUM / AVG take decimal arithmetic as exact text (a DECIMAL expression), not as its double
                let exact =
                    matches!(name.as_str(), "SUM" | "AVG") && matches!(a, Expr::BinOp { .. } | Expr::Case { .. });
                let was = crate::executor::keep_decimal_text(exact);
                vals.push((0..n).map(|r| ev(a, r)).collect());
                crate::executor::keep_decimal_text(was);
            }
        }
    }
    let filter = filter.map(|f| (0..n).map(|r| matches!(ev(&f, r), V::Bool(true))).collect());
    let decimal_scale = if name == "SUM" || name == "AVG" {
        args.first().and_then(crate::scalar::decimal_expr_scale).filter(|(_, d)| *d).map(|(s, _)| s)
    } else {
        None
    };
    let decimal_text = (name == "SUM" || name == "AVG")
        && vals.first().is_some_and(|col| col.iter().any(|v| matches!(v, V::Str(s) if ExactDec::looks_decimal(s))));
    let free_text = decimal_text
        && decimal_scale.is_none()
        && vals.first().is_some_and(|col| {
            crate::scalar::fixed_scale(col.iter().filter_map(|v| match v {
                V::Str(s) => Some(s.as_str()),
                _ => None,
            }))
            .is_none()
        });
    Some(AggInput { name, args: vals, filter, distinct, star, decimal_scale, decimal_text, free_text })
}

/// FFT_MAG / DOMINANT_FREQ / SPECTRAL_ENERGY: args are `[x, t, extra?]`; see docs/FFT_SQL.md.
fn signal_agg(inp: &AggInput, rows: &[usize]) -> Result<V, KoreError> {
    use crate::fft::{mag, rfft};
    let name = inp.name.as_str();
    if inp.args.len() < 2 {
        return Err(KoreError::InvalidArgument(format!("{name} needs x ORDER BY t")));
    }
    let (xa, ta) = (&inp.args[0], &inp.args[1]);
    let extra = inp.args.get(2).and_then(|a| a.first());
    // parameter checks first, so errors do not depend on the data
    let k_req: usize = match (name, extra) {
        ("FFT_MAG", Some(v)) => match v {
            V::Int(i) if *i >= 0 => *i as usize,
            V::Float(f) if f.fract() == 0.0 && *f >= 0.0 && *f < 9.0e15 => *f as usize,
            _ => return Err(KoreError::InvalidArgument("FFT_MAG: k must be a non-negative integer constant".into())),
        },
        _ => 0,
    };
    let rate: f64 = match (name, extra) {
        ("DOMINANT_FREQ", Some(v)) => match num(v) {
            Some(r) if r.is_finite() && r > 0.0 => r,
            _ => {
                return Err(KoreError::InvalidArgument("DOMINANT_FREQ: sample_rate must be a finite number > 0".into()))
            }
        },
        _ => 1.0,
    };
    if (name == "SPECTRAL_ENERGY" && inp.args.len() > 2)
        || (name == "DOMINANT_FREQ" && inp.args.len() > 3)
        || (name == "FFT_MAG" && inp.args.len() > 3)
    {
        return Err(KoreError::InvalidArgument(format!("{name}: too many arguments")));
    }
    let mut pts: Vec<(usize, f64)> = Vec::with_capacity(rows.len());
    for &r in rows {
        if matches!(xa[r], V::Null) || matches!(ta[r], V::Null) {
            continue;
        }
        let x = match &xa[r] {
            V::Str(_) => None,
            v => num(v),
        };
        match x {
            Some(x) => pts.push((r, x)),
            None => return Err(KoreError::InvalidArgument(format!("{name}: x must be numeric"))),
        }
    }
    if pts.is_empty() {
        return Ok(V::Null);
    }
    // order by t (stable); already-ordered input skips the sort
    let ordered = pts.windows(2).all(|w| total_cmp(&ta[w[0].0], &ta[w[1].0]) != Ordering::Greater);
    if !ordered {
        pts.sort_by(|a, b| total_cmp(&ta[a.0], &ta[b.0]));
    }
    let x: Vec<f64> = pts.iter().map(|p| p.1).collect();
    let n = x.len();
    if name == "DOMINANT_FREQ" && n < 2 {
        return Ok(V::Null);
    }
    if name == "FFT_MAG" && k_req > n / 2 {
        return Ok(V::Null);
    }
    let f = rfft(&x);
    Ok(match name {
        "FFT_MAG" => V::Float(mag(f[k_req])),
        "DOMINANT_FREQ" => {
            let (mut best, mut bm) = (1usize, -1.0f64);
            for k in 1..f.len() {
                let m = mag(f[k]);
                if m > bm {
                    bm = m;
                    best = k;
                }
            }
            let scale: f64 = x.iter().map(|v| v.abs()).sum();
            if bm <= 1e-12 * scale {
                V::Null
            } else {
                V::Float(best as f64 * rate / n as f64)
            }
        }
        _ => {
            let mut e = mag(f[0]).powi(2);
            for k in 1..f.len() {
                let w = if n.is_multiple_of(2) && k == n / 2 { 1.0 } else { 2.0 };
                e += w * mag(f[k]).powi(2);
            }
            V::Float(e / n as f64)
        }
    })
}
