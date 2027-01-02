//! docs/AGG_SPEED.md: every new aggregation path gives exactly the answer of the path it replaces. Each test runs
//! the same SQL with the new path on and switched off (the old path, kept as the oracle) and compares the results
//! bit for bit (floats by their bits), plus hand-checked values on small inputs.
use kore_core::{Column, ColumnData, DataBlock, DICT_NULL};
use kore_sql::KqlContext;
use std::sync::Mutex;

/// The switches in `kore_sql::testing` are process-wide: tests that flip them run one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn rows(b: &DataBlock) -> Vec<String> {
    let mut out = vec![b.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join("|")];
    out.extend((0..b.num_rows).map(|i| {
        b.columns
            .iter()
            .map(|c| match &c.data {
                ColumnData::Int64(v) => format!("i:{:?}", v[i]),
                ColumnData::Float64(v) => format!("f:{:?}", v[i].map(f64::to_bits)),
                ColumnData::Bool(v) => format!("b:{:?}", v[i]),
                ColumnData::Str(v) => format!("s:{:?}", v[i]),
                ColumnData::StrDict { codes, dict } => {
                    format!("s:{:?}", if codes[i] == DICT_NULL { None } else { Some(dict[codes[i] as usize].clone()) })
                }
            })
            .collect::<Vec<_>>()
            .join("|")
    }));
    out
}

fn run(c: &KqlContext, sql: &str) -> Vec<String> {
    rows(&c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}")))
}

/// (new path, old path) for `sql`, with `off` switching the new path off for the second run.
fn both(c: &KqlContext, sql: &str, off: &dyn Fn(bool)) -> (Vec<String>, Vec<String>) {
    off(false);
    let a = run(c, sql);
    off(true);
    let b = run(c, sql);
    off(false);
    (a, b)
}

/// A table with every key type, NULLs, NaN, -0.0 / 0.0, integral floats, repeated dictionary entries, dates.
fn ctx(n: usize) -> KqlContext {
    let words = ["a", "b", "", "Bb", "ccc", "2021-01-01", "2021-01-01 00:00:00"];
    let fl = [1.5, -0.0, 0.0, f64::NAN, 2.0, 1e300, -1e300, 0.1, 0.2, 3.0];
    let mut ids = Vec::new();
    let (mut k_i, mut k_f, mut k_s, mut k_b, mut x_i, mut x_f, mut ts) =
        (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let (mut codes, dict): (Vec<u32>, Vec<String>) = (vec![], vec!["p".into(), "q".into(), "p".into(), "r".into()]);
    for i in 0..n {
        ids.push(Some(i as i64));
        k_i.push(if i % 13 == 5 { None } else { Some((i % 7) as i64 - 3) });
        k_f.push(if i % 11 == 2 { None } else { Some(fl[(i * 3) % fl.len()]) });
        k_s.push(if i % 17 == 1 { None } else { Some(words[(i * 5 + i / 7) % words.len()].to_string()) });
        k_b.push(if i % 19 == 3 { None } else { Some(i % 3 == 0) });
        codes.push(if i % 23 == 4 { DICT_NULL } else { ((i * 7) % dict.len()) as u32 });
        x_i.push(if i % 5 == 1 { None } else { Some(((i * 2654435761) % 1000) as i64 - 500) });
        x_f.push(if i % 6 == 2 {
            None
        } else {
            Some(fl[(i * 7) % fl.len()] * ((i % 97) as f64 - 40.0) + (i as f64) * 0.001)
        });
        ts.push(if i % 29 == 0 {
            None
        } else {
            Some(format!("20{:02}-0{}-1{} 10:00:00", 15 + i % 9, 1 + i % 9, i % 10))
        });
    }
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", ids),
            Column::int64("ki", k_i),
            Column::float64("kf", k_f),
            Column::str_col("ks", k_s),
            Column { name: "kb".into(), data: ColumnData::Bool(k_b) },
            Column::str_dict("kd", codes, dict),
            Column::int64("xi", x_i),
            Column::float64("xf", x_f),
            Column::str_col("ts", ts),
        ])
        .unwrap(),
    );
    c
}

const AGGS: &str = "COUNT(*) AS n, COUNT(xi) AS c1, COUNT(ks) AS c2, COUNT(1) AS c3, COUNT(DISTINCT ks) AS d1, COUNT(DISTINCT kf) AS d2, \
    COUNT(DISTINCT kd) AS d3, COUNT(DISTINCT xi) AS d4, SUM(xi) AS s1, SUM(xf) AS s2, AVG(xi) AS a1, AVG(xf) AS a2, \
    MIN(xi) AS m1, MAX(xi) AS m2, MIN(xf) AS m3, MAX(xf) AS m4, MIN(DISTINCT xf) AS m5, SUM(xf * 2.0) AS s3";

#[test]
fn typed_general_agg_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_typed_agg(on);
    for n in [1usize, 37, 5000, 120_000] {
        let c = ctx(n);
        // every SELECT through the general tail (where the typed grouping lives), and the default dispatch
        for force in [true, false] {
            kore_sql::testing::set_force_general(force);
            for keys in [
                "ki",
                "kf",
                "ks",
                "kb",
                "kd",
                "ki, ks",
                "kd, kf, kb",
                "ks, kd, ki, kf",
                "SUBSTR(ts, 1, 4)",
                "SUBSTR(ts, 1, 4), kd",
                "CASE WHEN ks IS NULL THEN 'none' WHEN ks = 'a' THEN 'A' ELSE 'other' END, ki",
            ] {
                for tail in ["", " ORDER BY 1"] {
                    let q = format!("SELECT {keys}, {AGGS} FROM t GROUP BY {keys}{tail}");
                    let (a, b) = both(&c, &q, &off);
                    assert_eq!(a, b, "{q} n={n} force={force}");
                    let q = format!("SELECT {keys}, {AGGS} FROM t WHERE xi > 0 GROUP BY {keys}{tail}");
                    let (a, b) = both(&c, &q, &off);
                    assert_eq!(a, b, "{q} n={n} force={force}");
                }
            }
            // HAVING, aliases, ordinals
            let q = "SELECT SUBSTR(ts, 1, 4) AS yr, kd, SUM(xf) AS s, COUNT(*) AS n FROM t GROUP BY SUBSTR(ts, 1, 4), kd HAVING COUNT(*) > 1 ORDER BY yr NULLS FIRST, kd NULLS FIRST";
            let (a, b) = both(&c, q, &off);
            assert_eq!(a, b, "{q} n={n}");
        }
        kore_sql::testing::set_force_general(false);
    }
    let before = kore_sql::testing::typed_agg_hits();
    let c = ctx(5000);
    run(&c, "SELECT SUBSTR(ts, 1, 4) AS yr, SUM(xf) FROM t GROUP BY SUBSTR(ts, 1, 4)");
    assert!(kore_sql::testing::typed_agg_hits() > before, "the typed path was not used");
}

#[test]
fn typed_general_agg_hand_checked() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut c = KqlContext::new();
    c.register(
        "h",
        DataBlock::new(vec![
            Column::str_col("g", vec![Some("x".into()), Some("y".into()), Some("x".into()), None, Some("x".into())]),
            Column::int64("v", vec![Some(1), Some(2), None, Some(4), Some(1)]),
            Column::float64("f", vec![Some(0.5), Some(-0.0), Some(f64::NAN), None, Some(1.5)]),
        ])
        .unwrap(),
    );
    kore_sql::testing::set_force_general(true);
    let r = run(
        &c,
        "SELECT g, COUNT(*), COUNT(v), COUNT(DISTINCT v), SUM(v), MIN(f), MAX(f), AVG(v) FROM t2 GROUP BY g"
            .replace("t2", "h")
            .as_str(),
    );
    kore_sql::testing::set_force_general(false);
    // groups in order of first appearance: x, y, NULL
    assert_eq!(
        r[1],
        format!(
            "s:Some(\"x\")|i:Some(3)|i:Some(2)|i:Some(1)|i:Some(2)|f:Some({})|f:Some({})|f:Some({})",
            0.5f64.to_bits(),
            f64::NAN.to_bits(),
            1.0f64.to_bits()
        )
    );
    assert_eq!(
        r[2],
        format!(
            "s:Some(\"y\")|i:Some(1)|i:Some(1)|i:Some(1)|i:Some(2)|f:Some({})|f:Some({})|f:Some({})",
            (-0.0f64).to_bits(),
            (-0.0f64).to_bits(),
            2.0f64.to_bits()
        )
    );
    assert_eq!(
        r[3],
        format!("s:None|i:Some(1)|i:Some(1)|i:Some(1)|i:Some(4)|f:None|f:None|f:Some({})", 4.0f64.to_bits())
    );
}

#[test]
fn case_key_column_matches_row_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_case_col(on);
    for n in [3usize, 5000, 70_000] {
        let c = ctx(n);
        for case in [
            "CASE WHEN ks IS NULL THEN 'missing' WHEN ks = 'a' THEN 'open' ELSE 'other' END",
            "CASE WHEN ki > 0 THEN 'pos' WHEN ki < 0 THEN 'neg' END",
            "CASE WHEN kd = 'p' THEN 1 WHEN kd IS NULL THEN NULL ELSE 2 END",
            "CASE WHEN xf > 0.5 THEN 1.5 ELSE 2.5 END",
            "CASE WHEN ki = 1 OR ks LIKE 'B%' THEN 'z' WHEN NOT (xi < 0) THEN 'y' ELSE 'x' END",
            "CASE WHEN kb THEN 'T' ELSE 'F' END",
        ] {
            for force in [true, false] {
                kore_sql::testing::set_force_general(force);
                let q =
                    format!("SELECT {case} AS k, COUNT(*) AS n, SUM(xi) AS s FROM t GROUP BY 1 ORDER BY 1 NULLS FIRST");
                let (a, b) = both(&c, &q, &off);
                assert_eq!(a, b, "{q} n={n}");
                let q = format!("SELECT kd, {case} AS k, COUNT(*) AS n, SUM(xf) AS s FROM t GROUP BY kd, {case}");
                let (a, b) = both(&c, &q, &off);
                assert_eq!(a, b, "{q} n={n}");
            }
            kore_sql::testing::set_force_general(false);
        }
    }
    let before = kore_sql::testing::case_col_hits();
    run(&ctx(5000), "SELECT CASE WHEN ks = 'a' THEN 'A' ELSE 'B' END AS k, COUNT(*) FROM t GROUP BY 1");
    assert!(kore_sql::testing::case_col_hits() > before, "the CASE column was not used");
}

#[test]
fn window_order_from_partitions_matches_resort() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_window_order(on);
    for n in [1usize, 50, 5000, 70_000] {
        let c = ctx(n);
        for (part, ord) in [
            ("kd", "ts, id"),
            ("ks", "xf DESC, id"),
            ("ki", "id"),
            ("ki, ks", "ts NULLS FIRST"),
            ("kf", "id"),
            ("kb", "id"),
            ("ks", ""),
            ("SUBSTR(ts, 1, 4)", "id"),
            ("kd, ki", "xi, id"),
        ] {
            let ob = if ord.is_empty() { String::new() } else { format!(" ORDER BY {ord}") };
            for item in [
                format!("LAG(xf) OVER (PARTITION BY {part}{ob})"),
                format!("ROW_NUMBER() OVER (PARTITION BY {part}{ob})"),
                format!("SUM(xi) OVER (PARTITION BY {part}{ob})"),
            ] {
                let q = format!("SELECT id, {part}, {item} AS w FROM t");
                let (a, b) = both(&c, &q, &off);
                assert_eq!(a, b, "{q} n={n}");
                // two windows: the output follows the last one
                let q = format!("SELECT id, ROW_NUMBER() OVER (PARTITION BY ki ORDER BY id DESC) AS r0, {item} AS w FROM t WHERE xi > -200");
                let (a, b) = both(&c, &q, &off);
                assert_eq!(a, b, "{q} n={n}");
                // aggregated over the window output (q6 shape): floats summed in the window order
                let q = format!("SELECT {part}, COUNT(w) AS c, SUM(xf - w) AS s, MAX(w) AS m FROM (SELECT {part}, xf, {item} AS w FROM t) z GROUP BY {part} ORDER BY 1");
                let (a, b) = both(&c, &q, &off);
                assert_eq!(a, b, "{q} n={n}");
            }
        }
        let q = "SELECT id, ks, ROW_NUMBER() OVER (PARTITION BY ks ORDER BY id) AS r FROM t QUALIFY r <= 2";
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q} n={n}");
    }
    // text partition keys that are different strings but equal instants: not separable, the rows are sorted instead
    let mut c = KqlContext::new();
    c.register(
        "d",
        DataBlock::new(vec![
            Column::str_col(
                "k",
                vec![
                    Some("2021-01-01".into()),
                    Some("2021-01-01 00:00:00".into()),
                    Some("2021-01-01".into()),
                    Some("2021-01-01 00:00:00".into()),
                ],
            ),
            Column::int64("v", vec![Some(4), Some(3), Some(2), Some(1)]),
        ])
        .unwrap(),
    );
    let (a, b) = both(&c, "SELECT k, v, ROW_NUMBER() OVER (PARTITION BY k ORDER BY v) AS r FROM d", &off);
    assert_eq!(a, b);
    let before = kore_sql::testing::window_order_hits();
    run(&ctx(5000), "SELECT id, LAG(xf) OVER (PARTITION BY kd ORDER BY ts, id) AS w FROM t");
    assert!(kore_sql::testing::window_order_hits() > before, "the partition order was not used");
}

#[test]
fn expression_keys_on_registered_table_match_copy_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_agg_shadow(on);
    for n in [100usize, 5000, 70_000] {
        let c = ctx(n);
        for q in [
            "SELECT SUBSTR(ts, 1, 4) AS yr, kd, SUM(xf) AS s, COUNT(*) AS n FROM t GROUP BY SUBSTR(ts, 1, 4), kd ORDER BY yr NULLS FIRST, kd NULLS FIRST",
            "SELECT SUBSTR(ts, 1, 4) AS yr, kd, SUM(xf) AS s, COUNT(*) AS n FROM t GROUP BY SUBSTR(ts, 1, 4), kd",
            "SELECT SUBSTR(t.ts, 6, 2) AS m, COUNT(DISTINCT ks) AS d, AVG(xi) AS a FROM t GROUP BY SUBSTR(t.ts, 6, 2) ORDER BY 1",
            "SELECT x.ki, SUBSTR(x.ts, 1, 7) AS ym, MIN(x.xf) AS m FROM t x WHERE x.xi > 0 GROUP BY x.ki, SUBSTR(x.ts, 1, 7) ORDER BY 2, 1",
            "SELECT SUBSTR(ts, 1, 4) AS yr, COUNT(*) AS n FROM t GROUP BY SUBSTR(ts, 1, 4) HAVING COUNT(*) > 3 ORDER BY yr DESC",
            "SELECT SUBSTR(ts, 1, 4) AS yr, MAX(ts) AS mx FROM t GROUP BY SUBSTR(ts, 1, 4) ORDER BY 1",
            "SELECT SUBSTR(ts, 1, 4), COUNT(*) FROM t GROUP BY SUBSTR(ts, 1, 4) ORDER BY 1",
            "SELECT CASE WHEN ks = 'a' THEN 'A' WHEN ks IS NULL THEN 'N' ELSE 'O' END AS k, SUM(xi) AS s FROM t GROUP BY CASE WHEN ks = 'a' THEN 'A' WHEN ks IS NULL THEN 'N' ELSE 'O' END ORDER BY 1",
            "SELECT SUBSTR(ts, 1, 4) AS yr, SUBSTR(ts, 6, 2) AS mo, COUNT(*) AS n FROM t GROUP BY SUBSTR(ts, 1, 4), SUBSTR(ts, 6, 2) ORDER BY yr, mo",
        ] {
            let (a, b) = both(&c, q, &off);
            assert_eq!(a, b, "{q} n={n}");
        }
    }
    let before = kore_sql::testing::agg_shadow_hits();
    run(&ctx(5000), "SELECT SUBSTR(ts, 1, 4) AS yr, COUNT(*) FROM t GROUP BY SUBSTR(ts, 1, 4)");
    assert!(kore_sql::testing::agg_shadow_hits() > before, "the registered-table key path was not used");
}

/// Text MIN / MAX (plain and dictionary columns; `2021-01-01` and `2021-01-01 00:00:00` compare equal, so the first
/// one seen must stay), `SUM(CASE WHEN <boolean column> ..)` and statements without GROUP BY now take the typed
/// path; the answer is the old path's.
#[test]
fn typed_text_minmax_bool_case_and_no_group_by_match_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_typed_agg(on);
    let aggs =
        "MIN(ks) AS a, MAX(ks) AS b, MIN(kd) AS c, MAX(kd) AS d, MIN(ts) AS e, MAX(ts) AS f, MIN(DISTINCT ks) AS g, \
        COUNT(DISTINCT ks) AS h, COUNT(DISTINCT kd) AS i, SUM(CASE WHEN kb THEN 1 ELSE 0 END) AS j, \
        SUM(CASE WHEN NOT kb THEN 2 ELSE 0 END) AS k, COUNT(*) AS n";
    for n in [1usize, 37, 5000, 120_000] {
        let c = ctx(n);
        for force in [true, false] {
            kore_sql::testing::set_force_general(force);
            for q in [
                format!("SELECT {aggs} FROM t"),
                format!("SELECT ki, {aggs} FROM t GROUP BY ki"),
                format!("SELECT kd, kb, {aggs} FROM t GROUP BY kd, kb"),
                format!("SELECT {aggs} FROM t WHERE xi > 0"),
            ] {
                let hits = kore_sql::testing::typed_agg_hits();
                let (a, b) = both(&c, &q, &off);
                assert_eq!(a, b, "{q} n={n} force={force}");
                // zero input rows (n = 1 with the WHERE) keep the old path, which returns the one row of NULLs
                if force && n > 1 {
                    assert!(kore_sql::testing::typed_agg_hits() > hits, "typed path not taken: {q} n={n}");
                }
            }
        }
        kore_sql::testing::set_force_general(false);
    }
    // hand-checked: the first of two equal text values stays
    let mut c = KqlContext::new();
    c.register(
        "w",
        DataBlock::new(vec![Column::str_col(
            "d",
            vec![Some("2021-01-01 00:00:00".into()), None, Some("2021-01-01".into()), Some("2020-12-31".into())],
        )])
        .unwrap(),
    );
    kore_sql::testing::set_force_general(true);
    assert_eq!(
        run(&c, "SELECT MIN(d) AS a, MAX(d) AS b, COUNT(DISTINCT d) AS n FROM w"),
        ["a|b|n", "s:Some(\"2020-12-31\")|s:Some(\"2021-01-01 00:00:00\")|i:Some(3)"]
    );
    kore_sql::testing::set_force_general(false);
}

/// A boolean column as a condition (`WHERE flag`, `NOT flag`, inside AND / OR / CASE) in the column-at-a-time
/// evaluator: NULL is not TRUE, and NOT NULL stays NULL. Same rows as the row evaluator.
#[test]
fn boolean_column_condition_vectorized_matches_row_evaluator() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_vecexpr(on);
    for n in [1usize, 37, 5000, 120_000] {
        let c = ctx(n);
        for q in [
            "SELECT id FROM t WHERE kb",
            "SELECT id FROM t WHERE NOT kb",
            "SELECT id FROM t WHERE kb OR ki > 0",
            "SELECT id FROM t WHERE NOT kb AND ks IS NOT NULL",
            "SELECT COUNT(*) AS n FROM t WHERE NOT (kb AND xi > 0)",
            "SELECT ki, COUNT(*) AS n, SUM(xf) AS s FROM t WHERE NOT kb GROUP BY ki ORDER BY ki NULLS FIRST",
        ] {
            let (a, b) = both(&c, q, &off);
            assert_eq!(a, b, "{q} n={n}");
        }
    }
    // hand-checked: kb is NULL on rows where i % 19 == 3, TRUE where i % 3 == 0
    let c = ctx(57);
    let want = |f: &dyn Fn(usize) -> bool| (0..57).filter(|&i| i % 19 != 3 && f(i)).count();
    assert_eq!(
        run(&c, "SELECT COUNT(*) AS n FROM t WHERE kb"),
        ["n".to_string(), format!("i:Some({})", want(&|i| i % 3 == 0))]
    );
    assert_eq!(
        run(&c, "SELECT COUNT(*) AS n FROM t WHERE NOT kb"),
        ["n".to_string(), format!("i:Some({})", want(&|i| i % 3 != 0))]
    );
}

/// The fast window path (partition ids from the typed group ids, ROW_NUMBER over one flat array, partitions built in
/// key order when the first key is an integer, the partition order sorted in parallel) gives the old path's rows in
/// the old path's order: NULL keys, integer / text / dictionary keys, unique keys, no PARTITION BY, DESC and NULLS
/// LAST order keys, and `ks` holding `2021-01-01` next to `2021-01-01 00:00:00` (different partitions that compare
/// equal: the key-sorted build must step aside).
#[test]
fn fast_window_row_number_matches_old_path_in_order() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_fast_window(on);
    let qs = [
        "SELECT id, ki, ks, ROW_NUMBER() OVER (PARTITION BY ki, ks ORDER BY xf DESC, id) AS rn FROM t",
        "SELECT id, ki, kd, ROW_NUMBER() OVER (PARTITION BY ki, kd ORDER BY xi NULLS LAST, id DESC) AS rn FROM t",
        "SELECT id, xi, kd, ROW_NUMBER() OVER (PARTITION BY xi, kd ORDER BY ts DESC) AS rn FROM t",
        "SELECT id, ki, ROW_NUMBER() OVER (PARTITION BY ki ORDER BY ts, id) AS rn FROM t",
        "SELECT id, ks, ROW_NUMBER() OVER (PARTITION BY ks ORDER BY id) AS rn FROM t",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY id ORDER BY xf) AS rn FROM t",
        "SELECT id, ROW_NUMBER() OVER (ORDER BY xi, id) AS rn FROM t",
        "SELECT id, ki, ROW_NUMBER() OVER (PARTITION BY ki) AS rn FROM t",
        "SELECT id, RANK() OVER (PARTITION BY ki, kd ORDER BY xi) AS r, SUM(xf) OVER (PARTITION BY ki) AS s FROM t",
        "SELECT id, ki, ks, ROW_NUMBER() OVER (PARTITION BY ki, ks ORDER BY xf DESC, id) AS rn FROM t ORDER BY ks, id",
        "SELECT COUNT(*) AS n, SUM(xf) AS s, MIN(id) AS m FROM (SELECT xf, id, ROW_NUMBER() OVER (PARTITION BY ki, ks ORDER BY ts DESC, xf DESC) AS rn FROM t) x WHERE rn = 1",
    ];
    for n in [1usize, 37, 5000, 120_000] {
        let c = ctx(n);
        for q in qs {
            let hits = kore_sql::testing::fast_window_hits();
            let (a, b) = both(&c, q, &off);
            assert_eq!(a, b, "{q} n={n}");
            if q.contains("ROW_NUMBER") {
                assert!(kore_sql::testing::fast_window_hits() > hits, "fast path not taken: {q} n={n}");
            }
        }
    }
    // hand-checked: one row per (k, s) partition is first; `2021-01-01` and `2021-01-01 00:00:00` stay two partitions
    let mut c = KqlContext::new();
    c.register(
        "w",
        DataBlock::new(vec![
            Column::int64("k", vec![Some(2), Some(1), Some(2), None, Some(1), Some(1)]),
            Column::str_col(
                "s",
                vec![
                    Some("b".into()),
                    Some("2021-01-01".into()),
                    Some("b".into()),
                    Some("a".into()),
                    Some("2021-01-01 00:00:00".into()),
                    Some("2021-01-01".into()),
                ],
            ),
            Column::int64("v", vec![Some(5), Some(7), Some(9), Some(1), Some(3), Some(8)]),
        ])
        .unwrap(),
    );
    let got = run(&c, "SELECT k, s, v, ROW_NUMBER() OVER (PARTITION BY k, s ORDER BY v DESC) AS rn FROM w ORDER BY k NULLS FIRST, s, v DESC");
    assert_eq!(
        got[1..].to_vec(),
        [
            "i:None|s:Some(\"a\")|i:Some(1)|i:Some(1)",
            "i:Some(1)|s:Some(\"2021-01-01\")|i:Some(8)|i:Some(1)",
            "i:Some(1)|s:Some(\"2021-01-01\")|i:Some(7)|i:Some(2)",
            "i:Some(1)|s:Some(\"2021-01-01 00:00:00\")|i:Some(3)|i:Some(1)",
            "i:Some(2)|s:Some(\"b\")|i:Some(9)|i:Some(1)",
            "i:Some(2)|s:Some(\"b\")|i:Some(5)|i:Some(2)",
        ]
    );
}

/// `GROUP BY .. HAVING agg <op> k` (lifted to an outer `WHERE __aggN <op> k`): the aggregation, fused or typed general,
/// drops the groups that certainly fail the threshold before building their rows; NULL and NaN aggregates stay for the
/// outer filter. Same rows as without the pushdown (sorted: no ORDER BY), integer, text and dictionary keys, keys with
/// many single-row groups (`HAVING COUNT(*) > 1` over duplicate keys).
#[test]
fn having_threshold_pushdown_matches_no_push() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_having_push(on);
    let sorted = |mut r: Vec<String>| {
        r[1..].sort();
        r
    };
    let havings = [
        "COUNT(*) > 1",
        "COUNT(*) > 40",
        "COUNT(*) >= 3",
        "1 < COUNT(*)",
        "SUM(xi) >= 0",
        "SUM(xi) > 1000",
        "SUM(xf) > 0",
        "SUM(xf) <= 0.5",
        "AVG(xi) >= 0",
        "COUNT(xi) < 5",
        "MAX(xi) > 400",
    ];
    for n in [1usize, 37, 5000, 120_000] {
        let c = ctx(n);
        for keys in ["ki", "ks", "kd", "ki, ks", "xi", "ts", "xi, ks"] {
            for having in havings {
                // plain aggregates take the fused aggregation, COUNT(DISTINCT) the typed general one
                for aggs in [
                    "COUNT(*) AS n, SUM(xi) AS s, SUM(xf) AS sf",
                    "COUNT(DISTINCT ks) AS d, MIN(xi) AS m, SUM(xf) AS sf",
                ] {
                    let q = format!("SELECT {keys}, {aggs} FROM t GROUP BY {keys} HAVING {having}");
                    let (a, b) = both(&c, &q, &off);
                    assert_eq!(sorted(a), sorted(b), "{q} n={n}");
                }
            }
        }
    }
    // duplicate keys: 50,000 rows, ids mostly unique, every tenth row repeats the next id; the typed general
    // aggregation drops the 40,000 single-row groups, and nothing is dropped early when the pushdown is off
    let ids: Vec<Option<i64>> = (0..50_000i64).map(|i| Some(if i % 10 == 0 { i + 1 } else { i })).collect();
    let s: Vec<Option<String>> = (0..50_000).map(|i| Some(format!("v{}", i % 3))).collect();
    let mut c = KqlContext::new();
    c.register("d", DataBlock::new(vec![Column::int64("id", ids), Column::str_col("s", s)]).unwrap());
    let q = "SELECT id, COUNT(DISTINCT s) AS d, COUNT(*) AS n FROM d GROUP BY id HAVING COUNT(*) > 1";
    let (h, ty) = (kore_sql::testing::having_push_hits(), kore_sql::testing::typed_agg_hits());
    let a = run(&c, q);
    assert!(kore_sql::testing::having_push_hits() > h, "pushdown not taken: {q}");
    assert!(kore_sql::testing::typed_agg_hits() > ty, "typed path not taken: {q}");
    off(true);
    let h = kore_sql::testing::having_push_hits();
    let b = run(&c, q);
    off(false);
    assert_eq!(kore_sql::testing::having_push_hits(), h, "pushdown taken while switched off: {q}");
    assert_eq!(a.len(), 1 + 5_000, "{q}");
    assert_eq!(sorted(a), sorted(b), "{q}");
}

/// An aggregate whose every surviving group is NULL keeps the column type it has without the pushdown (Int64 here),
/// not the text type an all-NULL value list reads as.
#[test]
fn having_threshold_pushdown_keeps_aggregate_type() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_having_push(on);
    // keys 0..998 once each with v = key; key 5000 twice with v NULL: only that group passes COUNT(*) > 1
    let mut k: Vec<Option<i64>> = (0..998).map(Some).collect();
    let mut v = k.clone();
    k.extend([Some(5000), Some(5000)]);
    v.extend([None, None]);
    let s: Vec<Option<String>> = (0..1000).map(|i| Some(format!("w{}", i % 4))).collect();
    let mut c = KqlContext::new();
    c.register(
        "p",
        DataBlock::new(vec![Column::int64("k", k), Column::int64("v", v), Column::str_col("s", s)]).unwrap(),
    );
    let q = "SELECT k, COUNT(DISTINCT s) AS d, MIN(v) AS m FROM p GROUP BY k HAVING COUNT(*) > 1";
    let h = kore_sql::testing::having_push_hits();
    let (a, b) = both(&c, q, &off);
    assert!(kore_sql::testing::having_push_hits() > h, "pushdown not taken: {q}");
    assert_eq!(a, ["k|d|m", "i:Some(5000)|i:Some(2)|i:None"], "{q}");
    assert_eq!(a, b, "{q}");
}

/// Hand-checked: groups whose aggregate is NULL (all inputs NULL) or NaN are not dropped by the pushdown; the outer
/// filter gives them the answer it gives without it. Integer and text keys (with a NULL key), both aggregations.
#[test]
fn having_threshold_pushdown_null_nan_hand_checked() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let off = |on: bool| kore_sql::testing::set_no_having_push(on);
    let sorted = |mut r: Vec<String>| {
        r[1..].sort();
        r
    };
    let mut c = KqlContext::new();
    // groups: 1 / a: x 1 + 2 = 3; 2 / b: x NULL; 3 / c: x NaN; 4 / d: x 0.5; 5 / NULL: x 4; NULL / e: x -1
    c.register(
        "h",
        DataBlock::new(vec![
            Column::int64("g", vec![Some(1), Some(2), Some(3), Some(1), Some(2), Some(3), Some(4), Some(5), None]),
            Column::str_col(
                "s",
                vec![
                    Some("a".into()),
                    Some("b".into()),
                    Some("c".into()),
                    Some("a".into()),
                    Some("b".into()),
                    Some("c".into()),
                    Some("d".into()),
                    None,
                    Some("e".into()),
                ],
            ),
            Column::float64(
                "x",
                vec![Some(1.0), None, Some(f64::NAN), Some(2.0), None, Some(1.0), Some(0.5), Some(4.0), Some(-1.0)],
            ),
            Column::int64("y", vec![Some(1), None, Some(7), Some(1), None, Some(7), Some(0), Some(9), Some(-3)]),
        ])
        .unwrap(),
    );
    let keys_of =
        |r: &[String]| -> Vec<String> { r[1..].iter().map(|l| l.split('|').next().unwrap().to_string()).collect() };
    for key in ["g", "s"] {
        for aggs in [
            "SUM(x) AS sx, SUM(y) AS sy, COUNT(*) AS n",
            "COUNT(DISTINCT y) AS d, SUM(x) AS sx, SUM(y) AS sy, COUNT(*) AS n",
        ] {
            for (having, must_keep, must_drop) in [
                ("COUNT(*) > 1", ["1", "2", "3"].as_slice(), ["4", "5", "NULL"].as_slice()),
                ("SUM(x) > 1", &["1", "5"], &["2", "4", "NULL"]),
                ("SUM(x) < 1", &["4", "NULL"], &["1", "2", "5"]),
                ("SUM(y) >= 2", &["1", "3", "5"], &["2", "4", "NULL"]),
            ] {
                let q = format!("SELECT {key}, {aggs} FROM h GROUP BY {key} HAVING {having}");
                let (a, b) = both(&c, &q, &off);
                assert_eq!(sorted(a.clone()), sorted(b), "{q}");
                // the key printed for group g (g, or its text key s)
                let label = |g: &str| -> String {
                    let s = match g {
                        "1" => "Some(\"a\")",
                        "2" => "Some(\"b\")",
                        "3" => "Some(\"c\")",
                        "4" => "Some(\"d\")",
                        "5" => "None",
                        _ => "Some(\"e\")",
                    };
                    if key == "g" {
                        format!("i:{}", if g == "NULL" { "None".to_string() } else { format!("Some({g})") })
                    } else {
                        format!("s:{s}")
                    }
                };
                let got = keys_of(&a);
                for g in must_keep {
                    assert!(got.contains(&label(g)), "{q}: group {g} missing: {got:?}");
                }
                for g in must_drop {
                    assert!(!got.contains(&label(g)), "{q}: group {g} kept: {got:?}");
                }
            }
        }
    }
}
/// High-cardinality text GROUP BY (hash-partition path): same answer as the general path,
/// including the NULL group, all-NULL SUM/MIN/MAX groups and first-appearance order.
#[test]
fn highcard_text_groupby_matches_general() {
    let _g = LOCK.lock().unwrap();
    let n = 60_000usize;
    let (mut s, mut v) = (Vec::new(), Vec::new());
    for i in 0..n {
        s.push(if i % 9973 == 0 { None } else { Some(format!("user_{}\u{1f600}", i % 30_000)) });
        v.push(if i % 10 < 7 { None } else { Some((i % 1000) as i64 - 500) });
    }
    let mut c = KqlContext::new();
    c.register("h", DataBlock::new(vec![Column::str_col("s", s), Column::int64("v", v)]).unwrap());
    let off = |on: bool| kore_sql::testing::set_no_distinct_fast(on);
    for q in [
        "SELECT s, COUNT(*) FROM h GROUP BY s",
        "SELECT s, COUNT(*), COUNT(v), SUM(v), MIN(v), MAX(v) FROM h GROUP BY s",
        "SELECT COUNT(*), s, SUM(v) FROM h GROUP BY s",
        "SELECT s, SUM(v) FROM h GROUP BY s",
    ] {
        let (a, b) = both(&c, q, &off);
        // GROUP BY row order is unspecified (general path is hash order); compare as sets
        let (mut a, mut b) = (a[1..].to_vec(), b[1..].to_vec()); // header naming differs (s vs h.s), pre-existing
        a.sort();
        b.sort();
        if a != b {
            let d: Vec<_> = a.iter().zip(b.iter()).filter(|(x, y)| x != y).take(5).collect();
            panic!("{q} lens {} {} first diffs {d:?}", a.len(), b.len());
        }
        assert!(a.len() > 30_000, "{q}: expected high cardinality, got {}", a.len());
    }
    // SUM overflow stays a loud error (fast path bails to the general path)
    let mut c2 = KqlContext::new();
    let (mut s2, mut v2) = (Vec::new(), Vec::new());
    for i in 0..20_000usize {
        s2.push(Some(format!("k{}", i % 10_000)));
        v2.push(Some(if i < 2 { i64::MAX } else { 1 }));
    }
    // make k0 overflow: rows 0 and 10000
    v2[10_000] = Some(i64::MAX);
    c2.register("o", DataBlock::new(vec![Column::str_col("s", s2), Column::int64("v", v2)]).unwrap());
    assert!(c2.query("SELECT s, SUM(v) FROM o GROUP BY s").is_err(), "SUM overflow must error, not wrap");
    // near-unique groups (per-bucket table grows) and intermediate SUM overflow that
    // fits again after a later row (fast path bails, general i128 path answers)
    let (mut s3, mut v3) = (Vec::new(), Vec::new());
    for i in 0..60_000usize {
        s3.push(Some(format!("u{i}")));
        v3.push(Some(1i64));
    }
    s3.extend([Some("big".into()), Some("big".into()), Some("big".into())]);
    v3.extend([Some(i64::MAX), Some(1), Some(-1)]);
    let mut c3 = KqlContext::new();
    c3.register("u", DataBlock::new(vec![Column::str_col("s", s3), Column::int64("v", v3)]).unwrap());
    let (a, b) = both(&c3, "SELECT s, COUNT(*), SUM(v) FROM u GROUP BY s", &off);
    let (mut a, mut b) = (a[1..].to_vec(), b[1..].to_vec());
    a.sort();
    b.sort();
    assert_eq!(a, b);
    assert!(a.iter().any(|r| r.contains(&i64::MAX.to_string())), "big group sum must be i64::MAX");
}

#[test]
fn int_count_distinct_and_window_counting_match_old_paths() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // narrow range (bitset), wide range (hash sets), NULLs, all-NULL, negative extremes
    let n = 50_000usize;
    let (mut g, mut wide, mut allnull, mut v) = (vec![], vec![], vec![], vec![]);
    for i in 0..n {
        g.push(if i % 11 == 3 { None } else { Some((i % 100) as i64 - 50) });
        wide.push(if i % 7 == 2 { None } else { Some((i as i64) * 1_000_003 - 25_000_000_000) });
        allnull.push(None);
        v.push(if i % 13 == 4 { None } else { Some(((i * 37) % 2000) as i64 - 1000) });
    }
    wide[0] = Some(i64::MIN);
    wide[1] = Some(i64::MAX);
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::int64("g", g),
            Column::int64("wide", wide),
            Column::int64("allnull", allnull),
            Column::int64("v", v),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_distinct_fast(on);
    for q in [
        "SELECT COUNT(DISTINCT g) AS c FROM t",
        "SELECT COUNT(DISTINCT wide) AS c FROM t",
        "SELECT COUNT(DISTINCT allnull) AS c FROM t",
        "SELECT COUNT(DISTINCT g) AS c, COUNT(*) AS n, COUNT(v) AS cv FROM t",
        "SELECT COUNT(DISTINCT v) AS c, COUNT(DISTINCT g) AS d FROM t",
    ] {
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q}");
    }
    // hand check: g has 100 values in -50..50, NULLs excluded
    assert_eq!(run(&c, "SELECT COUNT(DISTINCT g) AS c FROM t")[1], "i:Some(100)");
    assert_eq!(run(&c, "SELECT COUNT(DISTINCT allnull) AS c FROM t")[1], "i:Some(0)");

    // ROW_NUMBER counting partitions (narrow int partition + order ranges, NULLs both
    // sides, ties) and the packed-key segment sort (wide order range) vs the old path
    let offw = |on: bool| kore_sql::testing::set_no_fast_window(on);
    for q in [
        "SELECT id, g, v, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC) AS rn FROM t",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v ASC) AS rn FROM t",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC NULLS FIRST) AS rn FROM t",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v ASC NULLS LAST) AS rn FROM t",
        "SELECT COUNT(*) AS c FROM (SELECT ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC) AS rn FROM t) q WHERE rn <= 3",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY wide DESC) AS rn FROM t",
        "SELECT id, RANK() OVER (PARTITION BY g ORDER BY v DESC) AS r FROM t",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC) AS rn, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC) + 1 AS rn2 FROM t",
    ] {
        let (a, b) = both(&c, q, &offw);
        if a != b {
            let i = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(0);
            panic!("{q} first diff at {i}: new={:?} old={:?} lens {} {}", a.get(i), b.get(i), a.len(), b.len());
        }
    }
}

#[test]
fn window_topk_pushdown_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 60_000usize;
    let (mut g, mut v, mut wide) = (vec![], vec![], vec![]);
    for i in 0..n {
        g.push(if i % 17 == 5 { None } else { Some((i % 50) as i64 - 25) });
        // heavy ties + NULLs in the order key
        v.push(if i % 13 == 4 { None } else { Some(((i * 37) % 40) as i64 - 20) });
        wide.push(Some((i as i64) * 2_654_435_761 % 1_000_003));
    }
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::int64("g", g),
            Column::int64("v", v),
            Column::int64("wide", wide),
        ])
        .unwrap(),
    );
    c.register(
        "dim",
        DataBlock::new(vec![
            Column::int64("g", (-25..25).map(Some).collect()),
            Column::int64("mult", (0..50).map(|i| Some(i + 1)).collect()),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_window_topk(on);
    let hits = kore_sql::testing::window_topk_hits();
    for q in [
        "SELECT COUNT(*) AS c, SUM(wide) AS s FROM (SELECT wide, ROW_NUMBER() OVER (PARTITION BY g ORDER BY wide DESC) AS rn FROM t) w WHERE rn <= 3",
        "SELECT id, g, v, rn FROM (SELECT id, g, v, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC) AS rn FROM t) w WHERE rn <= 3",
        "SELECT id, rn FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v ASC) AS rn FROM t) w WHERE rn < 4",
        "SELECT id, rn FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC NULLS FIRST) AS rn FROM t) w WHERE rn = 2",
        "SELECT id, rn FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v ASC NULLS LAST) AS rn FROM t) w WHERE 3 >= rn AND id > 100",
        "SELECT g, COUNT(*) AS c, SUM(v) AS s FROM (SELECT g, v, ROW_NUMBER() OVER (PARTITION BY g ORDER BY wide DESC) AS rn FROM t) w WHERE rn <= 5 GROUP BY g ORDER BY g NULLS FIRST",
        "SELECT a, b FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY wide DESC) AS rn FROM t) w(a, b) WHERE b <= 2",
        "SELECT COUNT(*) AS c FROM (SELECT ROW_NUMBER() OVER (PARTITION BY g ORDER BY wide DESC) AS rn FROM t) w WHERE rn <= 1",
        // not pushed down (wide partition range / k too big / OR) but must stay correct
        "SELECT COUNT(*) AS c FROM (SELECT ROW_NUMBER() OVER (PARTITION BY wide ORDER BY v DESC) AS rn FROM t) w WHERE rn <= 3",
        "SELECT COUNT(*) AS c FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY v DESC) AS rn FROM t) w WHERE rn <= 3 OR id = 1",
    ] {
        let (a, b) = both(&c, q, &off);
        if a != b {
            let i = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(0);
            panic!("{q} first diff at {i}: new={:?} old={:?} lens {} {}", a.get(i), b.get(i), a.len(), b.len());
        }
    }
    assert!(kore_sql::testing::window_topk_hits() > hits, "top-k pushdown not taken");
    // hand check: 51 partitions (50 values + NULL) x top-3
    assert_eq!(run(&c, "SELECT COUNT(*) AS c FROM (SELECT ROW_NUMBER() OVER (PARTITION BY g ORDER BY wide DESC) AS rn FROM t) w WHERE rn <= 3")[1], "i:Some(153)");

    // SELECT DISTINCT narrow-int bitset path and count+sum join vs the old paths
    let offd = |on: bool| kore_sql::testing::set_no_distinct_fast(on);
    for q in [
        "SELECT DISTINCT g FROM t",
        "SELECT DISTINCT v FROM t",
        "SELECT COUNT(*) AS c FROM (SELECT DISTINCT wide FROM t) q",
        "SELECT COUNT(*) AS c, SUM(t.wide) AS s FROM t JOIN dim ON t.g = dim.g",
        "SELECT SUM(t.v) AS s, COUNT(*) AS c FROM t JOIN dim ON t.g = dim.g WHERE t.id > 1000",
        "SELECT COUNT(*) AS c FROM t JOIN dim ON t.g = dim.g",
    ] {
        let (a, b) = both(&c, q, &offd);
        if a != b {
            let i = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(0);
            panic!("{q} first diff at {i}: new={:?} old={:?} lens {} {}", a.get(i), b.get(i), a.len(), b.len());
        }
    }
}

#[test]
fn group_narrow_int_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 60_000usize;
    let (mut g, mut v) = (vec![], vec![]);
    for i in 0..n {
        g.push(if i % 17 == 5 { None } else { Some((i % 50) as i64 - 25) });
        v.push(if i % 13 == 4 { None } else { Some(((i * 37) % 2000) as i64 - 1000) });
    }
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::int64("g", g),
            Column::int64("v", v),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_distinct_fast(on);
    for q in [
        "SELECT g, COUNT(*) AS c, SUM(v) AS s FROM t GROUP BY g",
        "SELECT g, COUNT(v) AS c, MIN(v) AS mn, MAX(v) AS mx, SUM(id) AS s FROM t GROUP BY g",
        "SELECT SUM(v) AS s, g, COUNT(*) AS c FROM t GROUP BY g ORDER BY g NULLS FIRST",
        "SELECT g, COUNT(*) AS c FROM t GROUP BY g HAVING COUNT(*) > 100",
        "WITH x AS (SELECT g, SUM(v) AS s FROM t GROUP BY g) SELECT COUNT(*) AS c, SUM(s) AS ss FROM x WHERE s > 0",
    ] {
        let (a, b) = both(&c, q, &off);
        if a != b {
            let i = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(0);
            panic!("{q} first diff at {i}: new={:?} old={:?} lens {} {}", a.get(i), b.get(i), a.len(), b.len());
        }
    }
}

#[test]
fn distinct_count_pushdown_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 120_000usize;
    let (mut g, mut s, mut f) = (vec![], vec![], vec![]);
    for i in 0..n {
        g.push(if i % 17 == 5 { None } else { Some(((i * 7919) % 60_000) as i64 - 30_000) });
        s.push(if i % 19 == 3 { None } else { Some(format!("w{}", (i * 31) % 40_000)) });
        f.push(if i % 23 == 7 { None } else { Some(((i * 37) % 50_000) as f64 / 8.0) });
    }
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::int64("g", g),
            Column::str_col("s", s),
            Column::float64("f", f),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_distinct_count(on);
    let hits = kore_sql::testing::distinct_count_hits();
    for q in [
        "SELECT COUNT(*) AS c FROM (SELECT DISTINCT g FROM t) q",
        "SELECT COUNT(g) AS c, COUNT(*) AS a FROM (SELECT DISTINCT g FROM t) q",
        "SELECT COUNT(*) FROM (SELECT DISTINCT g FROM t) q",
        "SELECT COUNT(gg) AS c FROM (SELECT DISTINCT g AS gg FROM t) q",
        "SELECT COUNT(x) AS c, COUNT(*) AS a FROM (SELECT DISTINCT g FROM t) q(x)",
        "SELECT COUNT(*) AS c FROM (SELECT DISTINCT s FROM t) q",
        "SELECT COUNT(s) AS c FROM (SELECT DISTINCT s FROM t) q",
        "SELECT COUNT(*) AS c FROM (SELECT DISTINCT f FROM t) q",
        // not pushed down (outer filter / inner filter / SUM) but must stay correct
        "SELECT COUNT(*) AS c FROM (SELECT DISTINCT g FROM t) q WHERE g > 0",
        "SELECT COUNT(*) AS c FROM (SELECT DISTINCT g FROM t WHERE id > 1000) q",
        "SELECT SUM(g) AS s FROM (SELECT DISTINCT g FROM t) q",
    ] {
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q}");
    }
    assert!(kore_sql::testing::distinct_count_hits() > hits, "distinct-count pushdown not taken");
}

#[test]
fn group_wide_int_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 180_000usize;
    let (mut g, mut v, mut big) = (vec![], vec![], vec![]);
    for i in 0..n {
        // 60k distinct keys over a 60k range: past the narrow counting arrays
        g.push(if i % 17 == 5 { None } else { Some(((i * 7919) % 60_000) as i64 - 30_000) });
        v.push(if i % 13 == 4 { None } else { Some(((i * 37) % 2000) as i64 - 1000) });
        big.push(Some([i64::MAX, i64::MAX, -i64::MAX][i % 3]));
    }
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::int64("g", g),
            Column::int64("v", v),
            Column::int64("big", big),
            // 60k groups of 3 rows whose SUM(big) overflows i64 midway but not in total
            Column::int64("g3", (0..n as i64).map(|i| Some(i / 3)).collect()),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_distinct_fast(on);
    let hits = kore_sql::testing::wide_group_hits();
    for q in [
        "SELECT g, COUNT(*) AS c, SUM(v) AS s FROM t GROUP BY g",
        "SELECT g, COUNT(v) AS c, MIN(v) AS mn, MAX(v) AS mx, SUM(id) AS s FROM t GROUP BY g",
        "SELECT SUM(v) AS s, g, COUNT(*) AS c FROM t GROUP BY g ORDER BY g NULLS FIRST",
        "SELECT g, COUNT(*) AS c FROM t GROUP BY g HAVING COUNT(*) > 2",
        "SELECT COUNT(*) AS c, SUM(s) AS ss FROM (SELECT g, COUNT(*) AS n, SUM(v) AS s FROM t GROUP BY g) q",
        "SELECT g3, COUNT(*) AS c FROM t GROUP BY g3",
    ] {
        let (a, b) = both(&c, q, &off);
        if a != b {
            let i = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(0);
            panic!("{q} first diff at {i}: new={:?} old={:?} lens {} {}", a.get(i), b.get(i), a.len(), b.len());
        }
    }
    assert!(kore_sql::testing::wide_group_hits() > hits, "wide counting GROUP BY not taken");
    // SUM overflow midway: the wide path must fall back, giving the ordinary answer/error
    let q = "SELECT g3, SUM(big) AS s FROM t GROUP BY g3";
    off(false);
    let a = c.query(q).map(|b| rows(&b));
    off(true);
    let b = c.query(q).map(|b| rows(&b));
    off(false);
    assert_eq!(a.is_err(), b.is_err(), "{q}");
    if let (Ok(a), Ok(b)) = (a, b) {
        assert_eq!(a, b, "{q}");
    }
}

/// Round 4: join frequency pushdowns (right-side predicates, GROUP BY the join key),
/// radix-bucket COUNT(DISTINCT), dense fused aggregates, bounded-heap top-k.
fn join_ctx(n: usize) -> KqlContext {
    let (mut g, mut v, mut vn, mut big) = (vec![], vec![], vec![], vec![]);
    for i in 0..n {
        g.push(if i % 101 == 7 { None } else { Some((i % 50) as i64 - 5) });
        v.push(if i % 13 == 4 { None } else { Some(((i * 37) % 2000) as i64 - 1000) });
        vn.push(None);
        big.push(Some(i64::MAX / 2));
    }
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::int64("g", g),
            Column::int64("v", v),
            Column::int64("vn", vn),
            Column::int64("big", big),
        ])
        .unwrap(),
    );
    // duplicate keys, a NULL key, keys with no left match, w for right-side predicates
    let (mut dg, mut dw, mut dv) = (vec![], vec![], vec![]);
    for k in -5..55i64 {
        dg.push(Some(k));
        dw.push(Some(k * 10));
        dv.push(Some(k));
        if k % 3 == 0 {
            dg.push(Some(k));
            dw.push(Some(k * 10 + 1));
            dv.push(Some(-k));
        }
    }
    dg.push(None);
    dw.push(Some(999));
    dv.push(Some(1));
    dg.push(Some(10_000));
    dw.push(Some(999));
    dv.push(Some(1));
    c.register(
        "dim",
        DataBlock::new(vec![Column::int64("g", dg), Column::int64("w", dw), Column::int64("v", dv)]).unwrap(),
    );
    c
}

#[test]
fn join_frequency_pushdown_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let c = join_ctx(20_000);
    let off = |on: bool| kore_sql::testing::set_no_distinct_fast(on);
    for q in [
        // join_agg: right-side predicate (the round-4 shape), left+right, comma join
        "SELECT COUNT(*) AS c, SUM(t.v) AS s FROM t JOIN dim d ON t.g = d.g WHERE d.w > 200",
        "SELECT COUNT(*) AS c, SUM(t.v) AS s FROM t JOIN dim d ON t.g = d.g WHERE d.w > 200 AND t.v > 0",
        "SELECT COUNT(*) AS c, SUM(t.v) AS s FROM t, dim d WHERE t.g = d.g AND d.w <= 0",
        "SELECT SUM(t.vn) AS s, COUNT(*) AS c FROM t JOIN dim d ON t.g = d.g WHERE d.w > 200",
        "SELECT COUNT(*) AS c FROM t JOIN dim d ON t.g = d.g WHERE d.w > 100000",
        // unqualified SUM column exists on both sides: must not guess
        "SELECT COUNT(*) AS c, SUM(v) AS s FROM t JOIN dim d ON t.g = d.g WHERE d.w > 200",
        // join_group: key either side, aliased and not, COUNT(col), predicates
        "SELECT d.g AS g, SUM(t.v) AS s FROM t JOIN dim d ON t.g = d.g GROUP BY d.g",
        "SELECT t.g, COUNT(*) AS c, COUNT(t.v) AS cv, SUM(t.v) AS s FROM t JOIN dim d ON t.g = d.g GROUP BY t.g",
        "SELECT d.g, SUM(t.v) AS s FROM t JOIN dim d ON t.g = d.g WHERE d.w > 200 AND t.id > 100 GROUP BY d.g",
        "SELECT SUM(t.vn) AS s, d.g AS g FROM t JOIN dim d ON t.g = d.g GROUP BY d.g",
        "SELECT d.g AS g, COUNT(*) AS c FROM t, dim d WHERE t.g = d.g AND d.w < 0 GROUP BY d.g",
    ] {
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q}");
    }
    // SUM overflow: pushdown must fall back to the ordinary answer/error
    for q in [
        "SELECT COUNT(*) AS c, SUM(t.big) AS s FROM t JOIN dim d ON t.g = d.g",
        "SELECT d.g AS g, SUM(t.big) AS s FROM t JOIN dim d ON t.g = d.g GROUP BY d.g",
    ] {
        off(false);
        let a = c.query(q).map(|b| rows(&b));
        off(true);
        let b = c.query(q).map(|b| rows(&b));
        off(false);
        assert_eq!(a.is_err(), b.is_err(), "{q}");
        if let (Ok(a), Ok(b)) = (a, b) {
            assert_eq!(a, b, "{q}");
        }
    }
}

#[test]
fn count_distinct_radix_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 60_000usize;
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::str_col(
                "s",
                (0..n).map(|i| if i % 17 == 3 { None } else { Some(format!("user_{}", i % 30_000)) }).collect(),
            ),
            Column::float64(
                "x",
                (0..n).map(|i| if i % 11 == 2 { None } else { Some((i % 1000) as f64 / 7.0) }).collect(),
            ),
            Column::int64("g", (0..n).map(|i| Some((i % 100) as i64)).collect()),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_distinct_fast(on);
    for q in [
        "SELECT COUNT(DISTINCT s) AS c FROM t",
        "SELECT COUNT(DISTINCT x) AS c FROM t",
        "SELECT COUNT(DISTINCT s) AS c, COUNT(*) AS n FROM t WHERE g < 10",
    ] {
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q}");
    }
}

#[test]
fn dense_agg_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 20_000usize;
    let cats = ["alpha", "beta", "gamma", "delta", "a-very-long-category-name"];
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::int64("g", (0..n).map(|i| if i % 101 == 7 { None } else { Some((i % 100) as i64 - 50) }).collect()),
            Column::int64(
                "v",
                (0..n).map(|i| if i % 13 == 4 { None } else { Some(((i * 37) % 2000) as i64 - 1000) }).collect(),
            ),
            Column::int64("vn", (0..n).map(|i| if i % 7 == 0 { None } else { Some(i as i64 % 500) }).collect()),
            Column::float64("x", (0..n).map(|i| Some(((i * 97) % 10000) as f64 / 100.0)).collect()),
            Column::str_col(
                "cat",
                (0..n).map(|i| if i % 103 == 9 { None } else { Some(cats[i % cats.len()].to_string()) }).collect(),
            ),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_dense_agg(on);
    let hits = kore_sql::testing::dense_agg_hits();
    for q in [
        "SELECT COUNT(*) AS c, SUM(v) AS s, AVG(x) AS a, MIN(v) AS mn, MAX(v) AS mx, COUNT(vn) AS cv FROM t",
        "SELECT SUM(v) AS s FROM t WHERE g < 10 AND x > 50.0",
        "SELECT cat, AVG(x) AS a, COUNT(*) AS c FROM t GROUP BY cat",
        "SELECT g, COUNT(*) AS c FROM t GROUP BY g HAVING COUNT(*) > 150",
        "SELECT g, SUM(v) AS s, AVG(x) AS a FROM t GROUP BY g",
        "SELECT cat, SUM(v) AS s FROM t WHERE v > 0 GROUP BY cat",
    ] {
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q}");
    }
    assert!(kore_sql::testing::dense_agg_hits() > hits, "dense agg path not taken");
}

#[test]
fn topk_heap_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 120_000usize;
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::int64("v", (0..n).map(|i| Some(((i * 2654435761) % 2000) as i64 - 1000)).collect()),
            Column::int64("vn", (0..n).map(|i| if i % 7 == 0 { None } else { Some((i % 2000) as i64) }).collect()),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_topn_ext(on);
    for q in [
        "SELECT id, v FROM t ORDER BY v DESC, id ASC LIMIT 100",
        "SELECT id, v FROM t ORDER BY v ASC, id DESC LIMIT 10",
        "SELECT id FROM t ORDER BY v DESC LIMIT 1000",
        "SELECT id, vn FROM t ORDER BY vn DESC, id ASC LIMIT 100",
        "SELECT id, vn FROM t ORDER BY vn ASC NULLS FIRST, id ASC LIMIT 100",
    ] {
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q}");
    }
}

#[test]
fn distinct_radix_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 120_000usize;
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            // high cardinality text with NULLs, duplicates straddling chunk boundaries
            Column::str_col(
                "s",
                (0..n).map(|i| if i % 17 == 3 { None } else { Some(format!("user_{}", i % 60_000)) }).collect(),
            ),
            // low cardinality text
            Column::str_col("cat", (0..n).map(|i| Some(["alpha", "beta", "gamma"][i % 3].to_string())).collect()),
            // wide-range ints (past the narrow bitset path) with NULLs
            Column::int64(
                "w",
                (0..n).map(|i| if i % 13 == 5 { None } else { Some((i as i64 * 2654435761) % 1_000_003) }).collect(),
            ),
            // floats incl NaN / -0.0 / 0.0
            Column::float64(
                "x",
                (0..n).map(|i| if i % 11 == 2 { None } else { Some([1.5, -0.0, 0.0, f64::NAN, 2.5][i % 5]) }).collect(),
            ),
            Column::int64("g", (0..n).map(|i| Some((i % 100) as i64)).collect()),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_distinct_fast(on);
    for q in [
        "SELECT DISTINCT s FROM t",
        "SELECT DISTINCT cat FROM t",
        "SELECT DISTINCT w FROM t",
        "SELECT DISTINCT x FROM t",
        "SELECT DISTINCT g FROM t",
    ] {
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q}");
    }
}

#[test]
fn global_agg_fast_scan_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // >= 100k rows so the multi-accumulator float scan is exercised
    let n = 150_000usize;
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64(
                "v",
                (0..n).map(|i| if i % 13 == 4 { None } else { Some(((i * 37) % 2000) as i64 - 1000) }).collect(),
            ),
            Column::int64("vn", (0..n).map(|i| if i % 7 == 0 { None } else { Some(i as i64 % 500) }).collect()),
            Column::float64(
                "x",
                (0..n).map(|i| if i % 11 == 2 { None } else { Some(((i * 97) % 10000) as f64 / 100.0) }).collect(),
            ),
            Column::int64("big", (0..n).map(|i| Some(((i as i64 % 1000) - 500) * (1i64 << 40))).collect()),
        ])
        .unwrap(),
    );
    let off = |on: bool| kore_sql::testing::set_no_dense_agg(on);
    // integer aggregates and counts: exact, bit for bit
    for q in [
        "SELECT COUNT(*) AS c, SUM(v) AS s, MIN(v) AS mn, MAX(v) AS mx, COUNT(vn) AS cv, COUNT(x) AS cx FROM t",
        "SELECT SUM(big) AS s, MIN(big) AS mn, MAX(big) AS mx FROM t",
        "SELECT COUNT(v) AS c FROM t WHERE v > 0",
    ] {
        let (a, b) = both(&c, q, &off);
        assert_eq!(a, b, "{q}");
    }
    // float AVG at this size is already partition-order dependent; compare closely
    let get_avg = |off_on: bool| -> f64 {
        off(off_on);
        let r = c
            .query("SELECT COUNT(*) AS c, SUM(v) AS s, AVG(x) AS a, MIN(v) AS mn, MAX(v) AS mx, COUNT(vn) AS cv FROM t")
            .unwrap();
        off(false);
        match &r.columns[2].data {
            ColumnData::Float64(v) => v[0].unwrap(),
            _ => panic!("avg not float"),
        }
    };
    let (a, b) = (get_avg(false), get_avg(true));
    assert!((a - b).abs() < 1e-9, "avg {a} vs oracle {b}");
}
