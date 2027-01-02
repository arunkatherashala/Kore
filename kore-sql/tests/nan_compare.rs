//! One NaN rule for DOUBLE everywhere in kore-sql (Spark and DuckDB): NaN = NaN is true, NaN is greater than every
//! other value including +Infinity, -0.0 = 0.0, NULL stays unknown. Every expected set below is written by hand from
//! that rule. Each query runs with the fast paths on, with `set_force_general` and with `set_no_vecexpr`, on a small
//! table and on one above the parallel threshold; the special values are the LAST rows of both.

use kore_core::{Column, DataBlock, Value};
use kore_sql::executor::KqlContext;
use kore_sql::testing::{set_force_general, set_no_vecexpr};
use std::sync::Mutex;

/// The mode switches are process wide.
static MODES: Mutex<()> = Mutex::new(());

const NAN: f64 = f64::NAN;
const INF: f64 = f64::INFINITY;
/// The sign-bit NaN that `inf - inf` produces on x86.
fn neg_nan() -> f64 {
    f64::from_bits(0xfff8_0000_0000_0000)
}

/// special row k: (a, b, g)
fn specials() -> Vec<(Option<f64>, Option<f64>, &'static str)> {
    vec![
        (Some(1.0), Some(1.0), "m"),       // 0  a = b
        (Some(NAN), Some(NAN), "n"),       // 1  a = b
        (Some(NAN), Some(INF), "n"),       // 2  a > b
        (Some(INF), Some(NAN), "i"),       // 3  a < b
        (Some(-0.0), Some(0.0), "z"),      // 4  a = b
        (None, Some(NAN), "z"),            // 5  unknown
        (Some(1.0), Some(2.0), "m"),       // 6  a < b
        (Some(neg_nan()), Some(NAN), "i"), // 7  a = b
        (Some(NAN), Some(1.0), "m"),       // 8  a > b
    ]
}

/// `fill` filler rows (a = 1.0, b = 2.0, g = 'f', so a < b) followed by the special rows; id = row number.
fn ctx(fill: usize) -> KqlContext {
    let s = specials();
    let n = fill + s.len();
    let a: Vec<Option<f64>> = (0..fill).map(|_| Some(1.0)).chain(s.iter().map(|r| r.0)).collect();
    let b: Vec<Option<f64>> = (0..fill).map(|_| Some(2.0)).chain(s.iter().map(|r| r.1)).collect();
    let g: Vec<Option<String>> =
        (0..fill).map(|_| "f").chain(s.iter().map(|r| r.2)).map(|x| Some(x.to_string())).collect();
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::float64("a", a),
            Column::float64("b", b),
            Column::str_col("g", g),
        ])
        .unwrap(),
    );
    let one = |name: &str, lo: f64, hi: f64| {
        DataBlock::new(vec![
            Column::float64("v", vec![Some(lo)]),
            Column::float64("lo", vec![Some(lo)]),
            Column::float64(name, vec![Some(hi)]),
        ])
        .unwrap()
    };
    c.register("u1", one("hi", 1.0, NAN));
    c.register("un", one("hi", NAN, NAN));
    c
}

const SIZES: [usize; 2] = [70, 100_000];
const MODE_NAMES: [&str; 3] = ["default", "force_general", "no_vecexpr"];

fn each_mode(mut f: impl FnMut(&KqlContext, usize, &str)) {
    let _g = MODES.lock().unwrap_or_else(|e| e.into_inner());
    for fill in SIZES {
        let c = ctx(fill);
        for (m, name) in MODE_NAMES.iter().enumerate() {
            set_force_general(m == 1);
            set_no_vecexpr(m == 2);
            f(&c, fill, &format!("[fill={fill} {name}]"));
            set_force_general(false);
            set_no_vecexpr(false);
        }
    }
}

fn rows(c: &KqlContext, sql: &str) -> Vec<Vec<Value>> {
    let out = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..out.num_rows).map(|r| out.columns.iter().map(|k| k.data.get_value(r)).collect()).collect()
}

fn int(v: &Value) -> i64 {
    match v {
        Value::Int(i) => *i,
        v => panic!("not an integer: {v:?}"),
    }
}

/// The first column's ids, split into (number of filler ids, sorted special row numbers).
fn split(c: &KqlContext, sql: &str, fill: usize) -> (usize, Vec<i64>) {
    let mut filler = 0;
    let mut special = Vec::new();
    for r in rows(c, sql) {
        let id = int(&r[0]);
        if (id as usize) < fill {
            filler += 1
        } else {
            special.push(id - fill as i64)
        }
    }
    special.sort();
    (filler, special)
}

/// (condition over columns a and b, does it hold for the filler row, special rows where it is TRUE,
/// special rows where it is FALSE); the rest are NULL.
type Case = (String, bool, Vec<i64>);

const N: &str = "CAST('NaN' AS DOUBLE)";
const P: &str = "CAST('Infinity' AS DOUBLE)";

fn cases() -> Vec<Case> {
    let c = |s: &str, f: bool, w: &[i64]| (s.replace("NAN_", N).replace("INF_", P), f, w.to_vec());
    vec![
        // column - column
        c("a = b", false, &[0, 1, 4, 7]),
        c("a <> b", true, &[2, 3, 6, 8]),
        c("a < b", true, &[3, 6]),
        c("a <= b", true, &[0, 1, 3, 4, 6, 7]),
        c("a > b", false, &[2, 8]),
        c("a >= b", false, &[0, 1, 2, 4, 7, 8]),
        c("a <=> b", false, &[0, 1, 4, 7]),
        c("a BETWEEN b AND b", false, &[0, 1, 4, 7]),
        c("a NOT BETWEEN b AND b", true, &[2, 3, 6, 8]),
        c("a IN (b)", false, &[0, 1, 4, 7]),
        c("a NOT IN (b)", true, &[2, 3, 6, 8]),
        c("CASE a WHEN b THEN 1 ELSE 0 END = 1", false, &[0, 1, 4, 7]),
        // column - literal
        c("a = 1.0", true, &[0, 6]),
        c("a <> 1.0", false, &[1, 2, 3, 4, 7, 8]),
        c("a < 1.0", false, &[4]),
        c("a <= 1.0", true, &[0, 4, 6]),
        c("a > 1.0", false, &[1, 2, 3, 7, 8]),
        c("a >= 1.0", true, &[0, 1, 2, 3, 6, 7, 8]),
        c("a <=> 1.0", true, &[0, 6]),
        c("1.0 < a", false, &[1, 2, 3, 7, 8]),
        c("a > 1", false, &[1, 2, 3, 7, 8]),
        c("a = 0.0", false, &[4]),
        c("a = NAN_", false, &[1, 2, 7, 8]),
        c("a <> NAN_", true, &[0, 3, 4, 6]),
        c("a < NAN_", true, &[0, 3, 4, 6]),
        c("a <= NAN_", true, &[0, 1, 2, 3, 4, 6, 7, 8]),
        c("a > NAN_", false, &[]),
        c("a >= NAN_", false, &[1, 2, 7, 8]),
        c("NAN_ <= a", false, &[1, 2, 7, 8]),
        c("a > INF_", false, &[1, 2, 7, 8]),
        c("a >= INF_", false, &[1, 2, 3, 7, 8]),
        c("a < INF_", true, &[0, 4, 6]),
        c("a = INF_", false, &[3]),
        c("a BETWEEN 1.0 AND INF_", true, &[0, 3, 6]),
        c("a NOT BETWEEN 1.0 AND INF_", false, &[1, 2, 4, 7, 8]),
        c("a BETWEEN 1.0 AND NAN_", true, &[0, 1, 2, 3, 6, 7, 8]),
        c("a BETWEEN NAN_ AND NAN_", false, &[1, 2, 7, 8]),
        c("a IN (1.0, 0.0)", true, &[0, 4, 6]),
        c("a NOT IN (1.0, 0.0)", false, &[1, 2, 3, 7, 8]),
        c("a IN (NAN_, 0.0)", false, &[1, 2, 4, 7, 8]),
        c("a NOT IN (NAN_, 0.0)", true, &[0, 3, 6]),
        c("a IN (NAN_, 0.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0)", false, &[1, 2, 4, 7, 8]),
        c("CASE a WHEN NAN_ THEN 1 ELSE 0 END = 1", false, &[1, 2, 7, 8]),
        c("CASE a WHEN 0.0 THEN 1 ELSE 0 END = 1", false, &[4]),
        c("CASE WHEN a > 1.0 THEN 1 ELSE 0 END = 1", false, &[1, 2, 3, 7, 8]),
        // a NaN constant that arrives from a subquery
        c("a >= (SELECT MAX(a) FROM t)", false, &[1, 2, 7, 8]),
        c("a < (SELECT MAX(a) FROM t)", true, &[0, 3, 4, 6]),
        c("a IN (SELECT a FROM t WHERE g = 'n')", false, &[1, 2, 7, 8]),
    ]
}

fn report(bad: Vec<String>) {
    assert!(bad.is_empty(), "{} wrong:\n{}", bad.len(), bad.iter().take(60).cloned().collect::<Vec<_>>().join("\n"));
}

#[test]
fn where_clause() {
    let mut bad = Vec::new();
    each_mode(|c, fill, tag| {
        for (cond, f, want) in cases() {
            for (sql, extra) in [
                (format!("SELECT id FROM t WHERE {cond}"), false),
                // a second conjunct, so the multi-predicate paths run too
                (format!("SELECT id FROM t WHERE id >= 0 AND ({cond})"), true),
            ] {
                let got = split(c, &sql, fill);
                let exp = (if f { fill } else { 0 }, want.clone());
                if got != exp {
                    bad.push(format!("{tag} {cond} (conj={extra}): want {exp:?}, got {got:?}"));
                }
            }
        }
    });
    report(bad);
}

#[test]
fn select_list() {
    let mut bad = Vec::new();
    each_mode(|c, fill, tag| {
        for (cond, f, want) in cases() {
            let mut filler = 0;
            let mut got = Vec::new();
            for r in rows(c, &format!("SELECT id, {cond} FROM t")) {
                let id = int(&r[0]) as usize;
                if r[1] == Value::Bool(true) {
                    if id < fill {
                        filler += 1
                    } else {
                        got.push((id - fill) as i64)
                    }
                }
            }
            got.sort();
            let exp = (if f { fill } else { 0 }, want.clone());
            if (filler, got.clone()) != exp {
                bad.push(format!("{tag} SELECT {cond}: want {exp:?}, got {:?}", (filler, got)));
            }
        }
    });
    report(bad);
}

#[test]
fn having() {
    let mut bad = Vec::new();
    each_mode(|c, fill, tag| {
        // one row per group, so MIN / MAX of the group is the row's own value
        for (cond, f, want) in [
            ("MAX(a) = MAX(b)", false, vec![0, 1, 4, 7]),
            ("MIN(a) < MIN(b)", true, vec![3, 6]),
            ("MAX(a) > MAX(b)", false, vec![2, 8]),
            ("MAX(a) > 1.0", false, vec![1, 2, 3, 7, 8]),
            ("MAX(a) >= 1.0", true, vec![0, 1, 2, 3, 6, 7, 8]),
            ("MIN(a) < 1.0", false, vec![4]),
            ("MIN(a) <= 1.0", true, vec![0, 4, 6]),
            ("MAX(a) > CAST('Infinity' AS DOUBLE)", false, vec![1, 2, 7, 8]),
            ("MAX(a) <= (SELECT MAX(a) FROM t)", true, vec![0, 1, 2, 3, 4, 6, 7, 8]),
            ("MIN(a) < (SELECT MAX(a) FROM t)", true, vec![0, 3, 4, 6]),
        ] {
            let got = split(c, &format!("SELECT id FROM t GROUP BY id HAVING {cond}"), fill);
            let exp = (if f { fill } else { 0 }, want);
            if got != exp {
                bad.push(format!("{tag} HAVING {cond}: want {exp:?}, got {got:?}"));
            }
        }
    });
    report(bad);
}

#[test]
fn join_on() {
    let mut bad = Vec::new();
    each_mode(|c, fill, tag| {
        // same sets as WHERE, with the comparison in the ON clause of an equi join
        for (cond, f, want) in [
            ("x.a = y.b", false, vec![0, 1, 4, 7]),
            ("x.a <> y.b", true, vec![2, 3, 6, 8]),
            ("x.a < y.b", true, vec![3, 6]),
            ("x.a <= y.b", true, vec![0, 1, 3, 4, 6, 7]),
            ("x.a > y.b", false, vec![2, 8]),
            ("x.a >= y.b", false, vec![0, 1, 2, 4, 7, 8]),
        ] {
            let got = split(c, &format!("SELECT x.id FROM t x JOIN t y ON x.id = y.id AND {cond}"), fill);
            let exp = (if f { fill } else { 0 }, want);
            if got != exp {
                bad.push(format!("{tag} ON id AND {cond}: want {exp:?}, got {got:?}"));
            }
        }
        // pure non-equality ON against a one-row table (u1: v = lo = 1.0, hi = NaN; un: all NaN)
        for (join, f, want) in [
            ("u1 u ON t.a > u.v", false, vec![1, 2, 3, 7, 8]),
            ("u1 u ON t.a <= u.v", true, vec![0, 4, 6]),
            ("u1 u ON t.a BETWEEN u.lo AND u.hi", true, vec![0, 1, 2, 3, 6, 7, 8]),
            ("un u ON t.a >= u.v", false, vec![1, 2, 7, 8]),
            ("un u ON t.a < u.v", true, vec![0, 3, 4, 6]),
            ("un u ON t.a <> u.v", true, vec![0, 3, 4, 6]),
        ] {
            let got = split(c, &format!("SELECT t.id FROM t JOIN {join}"), fill);
            let exp = (if f { fill } else { 0 }, want);
            if got != exp {
                bad.push(format!("{tag} JOIN {join}: want {exp:?}, got {got:?}"));
            }
        }
    });
    report(bad);
}

fn show(v: &Value) -> String {
    match v {
        Value::Float(f) if f.is_nan() => "NaN".into(),
        Value::Float(f) => format!("{}", *f + 0.0),
        Value::Int(i) => i.to_string(),
        Value::Str(s) => s.clone(),
        Value::Null => "NULL".into(),
        v => format!("{v:?}"),
    }
}

fn table(c: &KqlContext, sql: &str) -> Vec<String> {
    rows(c, sql).iter().map(|r| r.iter().map(show).collect::<Vec<_>>().join("|")).collect()
}

#[test]
fn min_max() {
    let mut bad = Vec::new();
    each_mode(|c, _fill, tag| {
        let groups = ["f|1|1", "i|inf|NaN", "m|1|NaN", "n|NaN|NaN", "z|0|0"];
        for (sql, want) in [
            ("SELECT MIN(a), MAX(a), MIN(b), MAX(b) FROM t", vec!["0|NaN|0|NaN"]),
            ("SELECT MIN(a), MAX(a) FROM t WHERE g = 'n'", vec!["NaN|NaN"]),
            ("SELECT MIN(a), MAX(a) FROM t WHERE g = 'i'", vec!["inf|NaN"]),
            ("SELECT g, MIN(a), MAX(a) FROM t GROUP BY g ORDER BY g", groups.to_vec()),
            ("SELECT g, MIN(a), MAX(a) FROM t WHERE id >= 0 GROUP BY g ORDER BY g", groups.to_vec()),
            ("SELECT g, MIN(a + 0.0), MAX(a + 0.0) FROM t GROUP BY g ORDER BY g", groups.to_vec()),
            (
                "SELECT g, MIN(a), MAX(a) FROM t GROUP BY g HAVING MAX(a) > 5 ORDER BY g",
                vec!["i|inf|NaN", "m|1|NaN", "n|NaN|NaN"],
            ),
            (
                "SELECT DISTINCT g, MIN(a) OVER (PARTITION BY g), MAX(a) OVER (PARTITION BY g) FROM t ORDER BY g",
                groups.to_vec(),
            ),
            (
                "SELECT t.g, MIN(t.a), MAX(t.a) FROM t JOIN u1 u ON t.a >= u.v GROUP BY t.g ORDER BY t.g",
                vec!["f|1|1", "i|inf|NaN", "m|1|NaN", "n|NaN|NaN"],
            ),
            ("SELECT GREATEST(MAX(a), CAST('Infinity' AS DOUBLE)), LEAST(MAX(a), 5.0) FROM t", vec!["NaN|5"]),
        ] {
            let got = table(c, sql);
            if got != want {
                bad.push(format!("{tag} {sql}: want {want:?}, got {got:?}"));
            }
        }
    });
    report(bad);
}

#[test]
fn order_by() {
    let mut bad = Vec::new();
    each_mode(|c, fill, tag| {
        let f = fill as i64;
        let ids = |sql: &str| -> Vec<i64> { rows(c, sql).iter().map(|r| int(&r[0])).collect() };
        // ascending: NULL first, then -0.0, the 1.0s by id, +inf, the NaNs (either sign) by id
        let mut asc = vec![f + 5, f + 4];
        asc.extend(0..f);
        asc.extend([f, f + 6, f + 3, f + 1, f + 2, f + 7, f + 8]);
        for sql in ["SELECT id FROM t ORDER BY a, id", "SELECT id FROM t ORDER BY a ASC, id LIMIT 2000000"] {
            let got = ids(sql);
            if got != asc {
                bad.push(format!(
                    "{tag} {sql}: tail want {:?}, got {:?}",
                    &asc[asc.len() - 8..],
                    &got[got.len() - 8..]
                ));
            }
        }
        let want = vec![f + 1, f + 2, f + 7, f + 8, f + 3, 0];
        let got = ids("SELECT id FROM t ORDER BY a DESC, id LIMIT 6");
        if got != want {
            bad.push(format!("{tag} DESC LIMIT: want {want:?}, got {got:?}"));
        }
    });
    report(bad);
}

#[test]
fn asof_inequality() {
    let _g = MODES.lock().unwrap_or_else(|e| e.into_inner());
    let mut c = KqlContext::new();
    c.register(
        "l",
        DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(2), Some(3), Some(4)]),
            Column::float64("ts", vec![Some(5.0), Some(neg_nan()), Some(INF), Some(NAN)]),
        ])
        .unwrap(),
    );
    c.register(
        "r",
        DataBlock::new(vec![
            Column::float64("ts", vec![Some(1.0), Some(NAN)]),
            Column::int64("v", vec![Some(10), Some(20)]),
        ])
        .unwrap(),
    );
    let got = table(&c, "SELECT l.id, r.v FROM l ASOF JOIN r ON l.ts >= r.ts ORDER BY l.id");
    assert_eq!(got, ["1|10", "2|20", "3|10", "4|20"]);
}
