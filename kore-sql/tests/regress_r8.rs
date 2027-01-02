//! docs/ENGINE_REGRESS_R8.md: NULL join keys, subqueries in FROM as join inputs, Parquet dates, integer COUNT.
//! Every answer is checked against brute force, with the fast paths on and off.
//! R8_DIR=<dir> also writes the small cases for `tests/oracle/compare.py` (SQLite).
//! Own test binary: the switches are process-wide.

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext};
use std::fmt::Write as _;

static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Run `f` with the default engine and on the reference path.
fn both(mut f: impl FnMut(&str)) {
    let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            testing::set_all_fast_paths_off(false);
        }
    }
    let _r = Reset;
    f("default");
    testing::set_all_fast_paths_off(true);
    f("reference");
}

fn rows(c: &KqlContext, sql: &str) -> Vec<Vec<Option<String>>> {
    let b = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let mut out: Vec<Vec<Option<String>>> = (0..b.num_rows)
        .map(|r| {
            b.columns
                .iter()
                .map(|col| match &col.data {
                    ColumnData::Int64(v) => v[r].map(|x| x.to_string()),
                    ColumnData::Float64(v) => v[r].map(|x| x.to_string()),
                    ColumnData::Bool(v) => v[r].map(|x| x.to_string()),
                    ColumnData::Str(v) => v[r].clone(),
                    ColumnData::StrDict { codes, dict } => dict.get(codes[r] as usize).cloned(),
                })
                .collect()
        })
        .collect();
    out.sort();
    out
}

/// The single value of a COUNT query; it must be an Int64 column.
fn count(c: &KqlContext, sql: &str) -> i64 {
    let b = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert_eq!((b.num_rows, b.columns.len()), (1, 1), "{sql}");
    match &b.columns[0].data {
        ColumnData::Int64(v) => v[0].unwrap(),
        o => panic!("{sql}: COUNT is not Int64: {o:?}"),
    }
}

type K = Option<i64>;

/// `id`, first key in four types (`i`, `f`, `s`, `sd`), second key `j`.
fn table(k1: &[K], k2: &[K]) -> DataBlock {
    let n = k1.len();
    let dict: Vec<String> = (0..1000).map(|x| format!("s{x}")).collect();
    DataBlock::new(vec![
        Column { name: "id".into(), data: ColumnData::Int64((0..n as i64).map(Some).collect()) },
        Column { name: "i".into(), data: ColumnData::Int64(k1.to_vec()) },
        Column { name: "f".into(), data: ColumnData::Float64(k1.iter().map(|k| k.map(|x| x as f64 + 0.5)).collect()) },
        Column { name: "s".into(), data: ColumnData::Str(k1.iter().map(|k| k.map(|x| format!("s{x}"))).collect()) },
        Column {
            name: "sd".into(),
            data: ColumnData::StrDict {
                codes: k1.iter().map(|k| k.map_or(u32::MAX, |x| x as u32)).collect(),
                dict: dict.into(),
            },
        },
        Column { name: "j".into(), data: ColumnData::Int64(k2.to_vec()) },
    ])
    .unwrap()
}

fn keys(n: usize, salt: i64, distinct: i64, nulls: bool) -> (Vec<K>, Vec<K>) {
    let v = |m: i64, d: i64, z: i64| {
        (0..n as i64).map(|r| if nulls && (r * m + salt) % z == 0 { None } else { Some((r * m + salt) % d) }).collect()
    };
    (v(7, distinct, 4), v(11, 3, 5))
}

#[test]
fn x1_null_keys_never_match() {
    let dump = std::env::var("R8_DIR").ok();
    let mut checks = 0;
    both(|path| {
        for (n, m, distinct) in [(5usize, 4usize, 3i64), (60, 45, 9), (5000, 4500, 600)] {
            for (ln, rn) in [(false, false), (true, false), (false, true), (true, true)] {
                let (l1, l2) = keys(n, 0, distinct, ln);
                let (r1, r2) = keys(m, 3, distinct, rn);
                let mut c = KqlContext::new();
                c.register("l", table(&l1, &l2));
                c.register("r", table(&r1, &r2));
                let mut qs: Vec<String> = Vec::new();
                let mut ask = |q: String| {
                    let r = rows(&c, &q);
                    qs.push(q);
                    r
                };
                for two in [false, true] {
                    let mut pairs: Vec<(usize, usize)> = Vec::new();
                    for a in 0..n {
                        for b in 0..m {
                            if l1[a].is_some() && l1[a] == r1[b] && (!two || (l2[a].is_some() && l2[a] == r2[b])) {
                                pairs.push((a, b));
                            }
                        }
                    }
                    let (mut lhit, mut rhit) = (vec![false; n], vec![false; m]);
                    for &(a, b) in &pairs {
                        lhit[a] = true;
                        rhit[b] = true;
                    }
                    let s = |x: usize| Some(x.to_string());
                    let inner: Vec<Vec<Option<String>>> = pairs.iter().map(|&(a, b)| vec![s(a), s(b)]).collect();
                    let lonly: Vec<_> = (0..n).filter(|&a| !lhit[a]).map(|a| vec![s(a), None]).collect();
                    let ronly: Vec<_> = (0..m).filter(|&b| !rhit[b]).map(|b| vec![None, s(b)]).collect();
                    let sorted = |parts: &[&Vec<Vec<Option<String>>>]| {
                        let mut v: Vec<_> = parts.iter().flat_map(|p| p.iter().cloned()).collect();
                        v.sort();
                        v
                    };
                    for (lk, rk) in [("i", "i"), ("f", "f"), ("s", "s"), ("sd", "sd"), ("s", "sd"), ("sd", "s")] {
                        let on =
                            if two { format!("l.{lk} = r.{rk} AND l.j = r.j") } else { format!("l.{lk} = r.{rk}") };
                        for (kind, want) in [
                            ("JOIN", sorted(&[&inner])),
                            ("LEFT JOIN", sorted(&[&inner, &lonly])),
                            ("RIGHT JOIN", sorted(&[&inner, &ronly])),
                            ("FULL JOIN", sorted(&[&inner, &lonly, &ronly])),
                        ] {
                            let at = format!("{path} n={n} nulls={ln}/{rn} {kind} {on}");
                            assert!(ask(format!("SELECT l.id, r.id AS rid FROM l {kind} r ON {on}")) == want, "{at}");
                            let q = format!("SELECT COUNT(*) FROM l {kind} r ON {on}");
                            assert_eq!(count(&c, &q), want.len() as i64, "{at} COUNT");
                            ask(q);
                            checks += 2;
                        }
                        let q = format!("SELECT COUNT(*) FROM l, r WHERE {on}");
                        assert_eq!(count(&c, &q), pairs.len() as i64, "{path} {q}");
                        ask(q);
                        for (neg, hit) in [("", true), ("NOT ", false)] {
                            let want = sorted(&[&(0..n).filter(|&a| lhit[a] == hit).map(|a| vec![s(a)]).collect()]);
                            assert!(
                                ask(format!("SELECT l.id FROM l WHERE {neg}EXISTS (SELECT 1 FROM r WHERE {on})"))
                                    == want,
                                "{path} n={n} {neg}EXISTS {on}"
                            );
                        }
                        if !two {
                            let want = sorted(&[&(0..n).filter(|&a| lhit[a]).map(|a| vec![s(a)]).collect()]);
                            assert!(
                                ask(format!("SELECT l.id FROM l WHERE l.{lk} IN (SELECT r.{rk} FROM r)")) == want,
                                "{path} n={n} IN {on}"
                            );
                        }
                        checks += 4;
                    }
                }
                if let (Some(dir), true) = (&dump, n < 100) {
                    let d = format!("{dir}/{path}_{n}_{ln}_{rn}");
                    std::fs::create_dir_all(&d).unwrap();
                    for t in ["l", "r"] {
                        let mut out = String::from("id:i,i:i,f:f,s:s,sd:s,j:i\n");
                        for row in rows(&c, &format!("SELECT id, i, f, s, sd, j FROM {t}")) {
                            writeln!(
                                out,
                                "{}",
                                row.iter().map(|v| v.clone().unwrap_or("\\N".into())).collect::<Vec<_>>().join(",")
                            )
                            .unwrap();
                        }
                        std::fs::write(format!("{d}/{t}.csv"), out).unwrap();
                    }
                    let (mut q_txt, mut a_txt) = (String::new(), String::new());
                    for (i, q) in qs.iter().enumerate() {
                        let r = rows(&c, q);
                        writeln!(q_txt, "U\t{q}").unwrap();
                        writeln!(a_txt, "Q {i} {}", r.len()).unwrap();
                        for row in r {
                            writeln!(
                                a_txt,
                                "{}",
                                row.iter().map(|v| v.clone().unwrap_or("NULL".into())).collect::<Vec<_>>().join("\t")
                            )
                            .unwrap();
                        }
                    }
                    std::fs::write(format!("{d}/queries.txt"), q_txt).unwrap();
                    std::fs::write(format!("{d}/kore.txt"), a_txt).unwrap();
                }
            }
        }
    });
    println!("X1: {checks} checks");
}

#[test]
fn x3_subquery_as_a_join_input() {
    both(|path| {
        for n in [6i64, 6000] {
            let mut c = KqlContext::new();
            let xk: Vec<K> = (0..n).map(|r| if r % 5 == 4 { None } else { Some(r % 4) }).collect();
            let col = |name: &str, v: Vec<K>| Column { name: name.into(), data: ColumnData::Int64(v) };
            c.register("x", DataBlock::new(vec![col("k", xk.clone())]).unwrap());
            c.register(
                "v",
                DataBlock::new(vec![
                    col("k", vec![Some(0), Some(1), Some(9), None]),
                    col("w", vec![Some(10), Some(20), Some(30), Some(40)]),
                ])
                .unwrap(),
            );
            let cnt = |k: i64| xk.iter().filter(|x| **x == Some(k)).count() as i64;
            let r = |w: i64, c: Option<i64>| vec![Some(w.to_string()), c.map(|c| c.to_string())];
            let inner = vec![r(10, Some(cnt(0))), r(20, Some(cnt(1)))];
            let left = vec![r(10, Some(cnt(0))), r(20, Some(cnt(1))), r(30, None), r(40, None)];
            let g = "SELECT k, COUNT(*) c FROM x GROUP BY k";
            for (q, want) in [
                (format!("SELECT v.w, pp.c FROM v JOIN ({g}) pp ON v.k = pp.k"), &inner),
                (format!("SELECT v.w, pp.c FROM v JOIN ({g}) AS pp ON v.k = pp.k"), &inner),
                (format!("SELECT v.w, pp.c FROM ({g}) pp JOIN v ON v.k = pp.k"), &inner),
                (format!("SELECT v.w, pp.c FROM (SELECT * FROM v) v JOIN ({g}) pp ON v.k = pp.k"), &inner),
                (format!("SELECT v.w, pp.c FROM v JOIN (SELECT * FROM ({g}) q) pp ON v.k = pp.k"), &inner),
                (format!("SELECT v.w, pp.c FROM v JOIN ({g} ORDER BY k NULLS LAST LIMIT 2) pp ON v.k = pp.k"), &inner),
                (format!("SELECT v.w, pp.c FROM v JOIN ({g} HAVING COUNT(*) > 0) pp ON v.k = pp.k WHERE v.w < 25"), &inner),
                (format!("SELECT v.w, pp.c FROM v, ({g}) pp WHERE v.k = pp.k"), &inner),
                (format!("SELECT v.w, pp.c FROM v LEFT JOIN ({g}) pp ON v.k = pp.k"), &left),
                ("SELECT v.w, pp.c FROM v JOIN (SELECT k, COUNT(*) c FROM x WHERE k < 2 GROUP BY k) pp ON v.k = pp.k".to_string(), &inner),
            ] { assert_eq!(&rows(&c, &q), want, "{path} n={n} {q}"); }
            assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM v JOIN ({g}) pp ON v.k = pp.k")), 2);
            assert_eq!(
                count(&c, "SELECT COUNT(*) FROM v JOIN (SELECT k FROM x WHERE k IS NOT NULL) pp ON v.k = pp.k"),
                cnt(0) + cnt(1)
            );
        }
    });
}

#[test]
fn x4_parquet_dates() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/regress_r8");
    both(|path| {
        for n in [3i64, 5000] {
            for nulls in [false, true] {
                let file = format!("{dir}/dates_{n}{}.parquet", if nulls { "_null" } else { "" });
                let bytes = std::fs::read(&file).unwrap();
                let fetch = |st: u64, l: usize| Ok(bytes[st as usize..st as usize + l].to_vec());
                for (reader, block) in [
                    ("file", kore_parquet::ParquetReader::new(&file).read().unwrap()),
                    ("bytes", kore_parquet::ParquetReader::from_bytes(bytes.clone()).read().unwrap()),
                    ("ranged", kore_parquet::read_ranged(bytes.len() as u64, fetch, None, None).unwrap().0),
                ] {
                    let at = format!("{path} {reader} n={n} nulls={nulls}");
                    let mut c = KqlContext::new();
                    c.register("t", block);
                    let is_null = |i: i64| nulls && i % 3 == 1;
                    let missing = (0..n).filter(|&i| is_null(i)).count() as i64;
                    for col in ["d", "ts_s", "ts_ms", "ts_us", "ts_ns"] {
                        assert_eq!(
                            count(&c, &format!("SELECT COUNT(*) FROM t WHERE {col} IS NOT NULL")),
                            n - missing,
                            "{at} {col}"
                        );
                        assert_eq!(
                            count(&c, &format!("SELECT COUNT(*) FROM t WHERE {col} IS NULL")),
                            missing,
                            "{at} {col}"
                        );
                        assert_eq!(count(&c, &format!("SELECT COUNT({col}) FROM t")), n - missing, "{at} {col}");
                    }
                    let third = (0..n).filter(|&i| i % 400 == 2 && !is_null(i)).count() as i64;
                    assert_eq!(count(&c, "SELECT COUNT(*) FROM t WHERE d = DATE '2026-01-03'"), third, "{at}");
                    let first = rows(&c, "SELECT d, ts_s FROM t WHERE id = 2");
                    assert_eq!(
                        first,
                        vec![vec![Some("2026-01-03".to_string()), Some("2026-01-03 01:02:03".to_string())]],
                        "{at}"
                    );
                    // the tester's shape: a self join on (id, date)
                    assert_eq!(
                        count(&c, "SELECT COUNT(*) FROM t a JOIN t b ON a.id = b.id AND a.d = b.d"),
                        n - missing,
                        "{at} self join"
                    );
                }
            }
        }
    });
}

#[test]
fn x5_count_is_an_integer() {
    both(|path| {
        for n in [0usize, 7, 5000, 70_000] {
            let (k1, k2) = keys(n, 0, 50, true);
            let mut c = KqlContext::new();
            c.register("t", table(&k1, &k2));
            c.register("e", table(&[], &[]));
            let some = k1.iter().flatten().count() as i64;
            let distinct = k1.iter().flatten().collect::<std::collections::HashSet<_>>().len() as i64;
            assert_eq!(count(&c, "SELECT COUNT(*) FROM t"), n as i64, "{path}");
            assert_eq!(count(&c, "SELECT COUNT(*) FROM t WHERE id < 0"), 0);
            assert_eq!(count(&c, "SELECT COUNT(*) FROM (SELECT id FROM t) q"), n as i64);
            assert_eq!(count(&c, "SELECT COUNT(*) FROM t a JOIN e b ON a.i = b.i"), 0);
            for k in ["i", "f", "s", "sd"] {
                assert_eq!(count(&c, &format!("SELECT COUNT({k}) FROM t")), some, "{path} n={n} {k}");
                assert_eq!(count(&c, &format!("SELECT COUNT(DISTINCT {k}) FROM t")), distinct, "{path} n={n} {k}");
                let b = c.query(&format!("SELECT {k}, COUNT(*) AS c, COUNT(j) AS cj FROM t GROUP BY {k}")).unwrap();
                for col in &b.columns[1..] {
                    assert!(matches!(col.data, ColumnData::Int64(_)), "{path} n={n} GROUP BY {k}: {}", col.name);
                }
            }
        }
    });
}

/// X9: the COUNT join by key frequency (distinctfast.rs) still pays on skewed keys with NULLs, same answer.
/// cargo test --release -p kore-sql --test regress_r8 -- --ignored --nocapture
#[test]
#[ignore]
fn x9_count_join_speed() {
    let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (l1, l2) = keys(300_000, 0, 1000, true);
    let (r1, r2) = keys(50_000, 3, 1000, true);
    let mut c = KqlContext::new();
    c.register("l", table(&l1, &l2));
    c.register("r", table(&r1, &r2));
    for k in ["i", "s"] {
        let q = format!("SELECT COUNT(*) FROM l JOIN r ON l.{k} = r.{k}");
        let (mut best, mut ans) = ([f64::MAX; 2], Vec::new());
        for _ in 0..3 {
            for off in [false, true] {
                testing::set_no_distinct_fast(off);
                let t = std::time::Instant::now();
                ans.push(count(&c, &q));
                best[off as usize] = best[off as usize].min(t.elapsed().as_secs_f64() * 1e3);
            }
        }
        testing::set_no_distinct_fast(false);
        assert!(ans.windows(2).all(|w| w[0] == w[1]), "{q}: {ans:?}");
        println!("X9 fast {:.1} ms, off {:.1} ms: {q}", best[0], best[1]);
    }
}
