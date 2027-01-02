//! docs/SYNTH_SPEED.md: every new path gives exactly the answer of the path it replaces. Each test runs the same SQL
//! with the new path on and switched off (the old path, kept as the oracle) and compares names, column types, row
//! order and values (floats by their bits); plus hand-checked values for the date / timestamp parser.
use kore_core::{Column, ColumnData, DataBlock, DICT_NULL};
use kore_sql::KqlContext;
use std::sync::Mutex;

/// The switches in `kore_sql::testing` are process-wide: tests that flip them run one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn rows(b: &DataBlock) -> Vec<String> {
    let mut out = vec![b
        .columns
        .iter()
        .map(|c| {
            format!(
                "{}:{}",
                c.name,
                match &c.data {
                    ColumnData::Int64(_) => "i",
                    ColumnData::Float64(_) => "f",
                    ColumnData::Bool(_) => "b",
                    ColumnData::Str(_) => "s",
                    ColumnData::StrDict { .. } => "d",
                }
            )
        })
        .collect::<Vec<_>>()
        .join("|")];
    out.extend((0..b.num_rows).map(|i| {
        b.columns
            .iter()
            .map(|c| match &c.data {
                ColumnData::Int64(v) => format!("{:?}", v[i]),
                ColumnData::Float64(v) => format!("{:?}", v[i].map(f64::to_bits)),
                ColumnData::Bool(v) => format!("{:?}", v[i]),
                ColumnData::Str(v) => format!("{:?}", v[i]),
                ColumnData::StrDict { codes, dict } => {
                    format!("{:?}", if codes[i] == DICT_NULL { None } else { Some(dict[codes[i] as usize].clone()) })
                }
            })
            .collect::<Vec<_>>()
            .join("|")
    }));
    out
}

/// Rows, the error, or "panic": `mix` holds dates in mixed shapes, for which `scalar::cmp_str` is not a total order and
/// the standard sort may panic (pre-existing, see docs/SYNTH_SPEED.md); old and new path must then fail alike.
fn run(c: &KqlContext, sql: &str) -> Result<Vec<String>, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.query(sql))) {
        Ok(r) => r.map(|b| rows(&b)).map_err(|e| e.to_string()),
        Err(_) => Err("panic".to_string()),
    }
}

/// (new path, old path) for `sql`, with `off` switching the new paths off for the second run.
fn both(c: &KqlContext, sql: &str, off: &dyn Fn(bool)) -> (Result<Vec<String>, String>, Result<Vec<String>, String>) {
    off(false);
    let a = run(c, sql);
    off(true);
    let b = run(c, sql);
    off(false);
    (a, b)
}

fn all_off(on: bool) {
    kore_sql::testing::set_no_fast_ts(on);
    kore_sql::testing::set_no_order_key_shadow(on);
    kore_sql::testing::set_no_window_cols(on);
}

/// Timestamps of one width (with NULLs and repeats), dates, mixed widths and odd shapes, keys with NULLs.
fn ctx(n: usize) -> KqlContext {
    let odd = [
        "2021-03-21",
        "2021-3-5",
        "2021-03-21 00:00:00",
        "2021-03-21T10:00:00",
        "2021-02-31 10:00:00.000",
        "2021-03-21 25:00:00.000",
        " 2021-03-21",
        "2021-03-21 10:00:00.1234567891",
        "abc",
        "2022-06-30 00:00:00.000",
        "2022-06-30",
        "2022-06-30 00:00:00",
        "2022-06-30 00:00:01.000",
        "9999-12-31 23:59:59.999",
        "",
    ];
    let dict: Vec<String> = vec!["p".into(), "q".into(), "p".into(), "r".into(), "s".into()];
    let (mut id, mut ts, mut dt, mut mix, mut fx, mut codes, mut amt, mut qty, mut ki) =
        (vec![], vec![], vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    for i in 0..n {
        let h = (i as u64).wrapping_mul(2654435761) % 1_000_003;
        id.push(if i % 97 == 7 { None } else { Some((h % 50_000) as i64 - 1000) });
        ts.push(if i % 31 == 3 {
            None
        } else {
            Some(format!(
                "20{:02}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
                15 + h % 11,
                1 + h % 12,
                1 + h % 28,
                h % 24,
                h % 60,
                (h / 7) % 60,
                h % 1000
            ))
        });
        dt.push(if i % 37 == 1 {
            None
        } else {
            Some(format!("20{:02}-{:02}-{:02}", 15 + h % 11, 1 + h % 12, 1 + h % 28))
        });
        mix.push(if i % 41 == 2 {
            None
        } else if i % 5 == 0 {
            Some(odd[(h % odd.len() as u64) as usize].to_string())
        } else {
            Some(format!("2022-06-{:02} {:02}:00:00.000", 25 + h % 6, h % 3))
        });
        // fixed width, non-digit varying positions (at most 8)
        fx.push(if i % 43 == 4 {
            None
        } else {
            Some(format!("K-{}{}", ["ab", "Zz", "b_", "AA"][(h % 4) as usize], h % 10))
        });
        codes.push(if i % 23 == 4 { DICT_NULL } else { (h % dict.len() as u64) as u32 });
        amt.push(if i % 13 == 6 {
            None
        } else if i % 101 == 0 {
            Some(f64::NAN)
        } else {
            Some((h % 10_000) as f64 * 0.37 - 1500.0)
        });
        qty.push(if i % 17 == 2 { None } else { Some((h % 5000) as i64) });
        ki.push(if i % 19 == 5 { None } else { Some((h % 7) as i64) });
    }
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", id),
            Column::str_col("ts", ts),
            Column::str_col("dt", dt),
            Column::str_col("mix", mix),
            Column::str_col("fx", fx),
            Column::str_dict("kd", codes, dict),
            Column::float64("amount", amt),
            Column::int64("qty", qty),
            Column::int64("ki", ki),
        ])
        .unwrap(),
    );
    c
}

#[test]
fn fixed_width_parser_matches_general_parser() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cases = [
        "2021-03-21",
        "2021-03-21 15:55:08",
        "2021-03-21T15:55:08",
        "2021-03-21 15:55:08.000",
        "2021-03-21 15:55:08.5",
        "2021-03-21 15:55:08.1234567891",
        "2021-02-29",
        "2020-02-29",
        "2021-02-31 10:00:00",
        "2021-13-01",
        "0000-01-01",
        "2021-03-21 24:00:00",
        "2021-03-21 23:60:00",
        "2021-03-21 23:59:60",
        "2021-03-21 15:55:08.",
        "2021-03-21 15:55",
        " 2021-03-21",
        "2021-03-21 ",
        "2021-3-5",
        "2021-03-21 15:55:08Z",
        "2021-03-21 15:55:08.12a",
        "2021-03-21X15:55:08",
        "abcd-ef-gh",
        "2021-03-21 15:55:08.000 ",
        "9999-12-31 23:59:59.999999999",
        "1970-01-01 00:00:00.000",
    ];
    let q = |s: &str| {
        format!(
            "SELECT CAST('{s}' AS TIMESTAMP) AS a, CAST('{s}' AS DATE) AS b, '{s}' < '2021-03-21 15:55:08.100' AS c, \
        '{s}' = '2021-03-21' AS d, DATEDIFF('{s}', '2020-01-01') AS e"
        )
    };
    for s in cases {
        let (a, b) = both(&ctx(1), &q(s), &all_off);
        assert_eq!(a, b, "{s}");
    }
    // hand-checked: fixed-width values compare as instants against a date literal
    let c = KqlContext::new();
    let r = run(
        &c,
        "SELECT '2022-06-30 00:00:00.000' <= '2022-06-30' AS a, '2022-06-30 00:00:00.001' <= '2022-06-30' AS b, \
        '2022-06-29 23:59:59.999' < '2022-06-30' AS c",
    )
    .unwrap();
    assert_eq!(r[1], "Some(true)|Some(false)|Some(true)");
}

#[test]
fn text_vs_literal_filter_matches_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for n in [50usize, 9000, 70_000] {
        let c = ctx(n);
        for col in ["ts", "dt", "mix", "fx"] {
            for lit in [
                "2022-06-30",
                "2022-06-30 00:00:00",
                "2022-06-30 00:00:00.000",
                "2021-3-5",
                "abc",
                "2022",
                "",
                "2019-01-01 12:00:00.000",
            ] {
                for op in ["<", "<=", ">", ">=", "=", "<>"] {
                    for q in [
                        format!("SELECT kd, COUNT(*) AS n, SUM(amount) AS s, SUM(amount * (1 - 0.5)) AS s2, AVG(qty) AS a FROM t WHERE {col} {op} '{lit}' GROUP BY kd ORDER BY kd NULLS FIRST"),
                        format!("SELECT COUNT(*) AS n FROM t WHERE '{lit}' {op} {col}"),
                        format!("SELECT id, {col} FROM t WHERE {col} {op} '{lit}' AND qty > 2500 ORDER BY id NULLS FIRST, {col} NULLS FIRST LIMIT 50"),
                    ] {
                let (a, b) = both(&c, &q, &all_off);
                        assert_eq!(a, b, "{q} n={n}");
                    }
                }
            }
        }
    }
}

#[test]
fn window_paths_match_old_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let h0 = kore_sql::testing::order_key_shadow_hits();
    let w0 = kore_sql::testing::window_cols_hits();
    for n in [300usize, 5000, 40_000] {
        let c = ctx(n);
        let windows = [
            "LAG(amount) OVER (PARTITION BY kd ORDER BY ts, id)",
            "LEAD(amount, 2) OVER (PARTITION BY kd ORDER BY ts DESC, id)",
            "LAG(qty, 3) OVER (PARTITION BY ki ORDER BY ts NULLS FIRST)",
            "LAG(qty) OVER (ORDER BY fx, id DESC NULLS LAST)",
            "LAG(amount, 0) OVER (PARTITION BY kd, ki ORDER BY dt, ts)",
            "LEAD(qty) OVER (PARTITION BY ts ORDER BY id)",
            "LAG(amount) OVER (PARTITION BY kd ORDER BY mix, id)",
            "ROW_NUMBER() OVER (PARTITION BY kd ORDER BY ts, id)",
            "RANK() OVER (PARTITION BY ki ORDER BY dt)",
            "DENSE_RANK() OVER (ORDER BY fx DESC)",
            "SUM(amount) OVER (PARTITION BY kd ORDER BY ts, id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW)",
            "SUM(qty) OVER (PARTITION BY kd ORDER BY dt)",
            "COUNT(*) OVER (PARTITION BY kd ORDER BY ts RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)",
            "LAG(amount, 1, 0.0) OVER (PARTITION BY kd ORDER BY ts, id)",
            "LAG(ts) OVER (PARTITION BY kd ORDER BY ts, id)",
            "FIRST_VALUE(amount) OVER (PARTITION BY kd ORDER BY ts, id)",
        ];
        for w in windows {
            for q in [
                format!("SELECT kd, amount, {w} AS x FROM t WHERE ts IS NOT NULL AND id IS NOT NULL"),
                format!("SELECT kd, amount, {w} AS x FROM t"),
                format!("SELECT kd, COUNT(x) AS n, SUM(amount - x) AS s, MAX(x) AS mx FROM (SELECT kd, amount, {w} AS x FROM t WHERE ts IS NOT NULL) w GROUP BY kd ORDER BY kd NULLS FIRST"),
                format!("SELECT id, ts, {w} AS x FROM t ORDER BY id NULLS FIRST, ts NULLS FIRST, x NULLS FIRST LIMIT 100"),
                format!("SELECT {w} AS x, qty FROM t WHERE dt IS NULL OR qty > 100"),
                format!("SELECT kd, {w} AS x FROM t WHERE ts IS NOT NULL ORDER BY kd NULLS LAST"),
            ] {
                let (a, b) = both(&c, &q, &all_off);
                assert_eq!(a, b, "{q} n={n}");
            }
        }
    }
    assert!(kore_sql::testing::order_key_shadow_hits() > h0, "the integer sort keys were never used");
    assert!(kore_sql::testing::window_cols_hits() > w0, "the typed LAG / LEAD was never used");
}
