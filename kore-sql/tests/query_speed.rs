//! docs/QUERY_SPEED.md: every fast path added for query speed gives exactly the answer of the path it
//! replaces. Each test runs the same SQL with the fast path on and with it switched off (the old path,
//! kept as the oracle), and checks hand-written values where the shape is small enough.
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;
use std::sync::Mutex;

/// The switches in `kore_sql::testing` are process-wide: tests that flip them run one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn s(v: &[Option<&str>]) -> Vec<Option<String>> {
    v.iter().map(|x| x.map(|y| y.to_string())).collect()
}

/// Render a result block as rows of strings (type tag + value) so two results compare exactly.
fn rows(b: &DataBlock) -> Vec<String> {
    (0..b.num_rows)
        .map(|i| {
            b.columns
                .iter()
                .map(|c| match &c.data {
                    ColumnData::Int64(v) => format!("i:{:?}", v[i]),
                    ColumnData::Float64(v) => format!("f:{:?}", v[i].map(f64::to_bits)),
                    ColumnData::Bool(v) => format!("b:{:?}", v[i]),
                    ColumnData::Str(v) => format!("s:{:?}", v[i]),
                    ColumnData::StrDict { codes, dict } => format!(
                        "s:{:?}",
                        if codes[i] == u32::MAX { None } else { Some(dict[codes[i] as usize].clone()) }
                    ),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

/// Mixed text codes, repeated to `n` rows; as plain text (`t`) and as dictionary text (`td`).
fn codes_ctx(n: usize) -> KqlContext {
    let base = [
        Some("100"),
        Some("0100"),
        Some("100.0"),
        Some("XO"),
        None,
        Some(" 7"),
        Some("7"),
        Some("1e2"),
        Some("2.5"),
        Some(""),
        Some("abc"),
        Some("-3"),
    ];
    let vals: Vec<Option<&str>> = (0..n).map(|i| base[i % base.len()]).collect();
    let mut dict: Vec<String> = Vec::new();
    let codes: Vec<u32> = vals
        .iter()
        .map(|v| match v {
            None => u32::MAX,
            Some(x) => match dict.iter().position(|d| d == x) {
                Some(p) => p as u32,
                None => {
                    dict.push(x.to_string());
                    (dict.len() - 1) as u32
                }
            },
        })
        .collect();
    let mut c = KqlContext::new();
    let ids: Vec<Option<i64>> = (0..n as i64).map(Some).collect();
    c.register("t", DataBlock::new(vec![Column::int64("id", ids.clone()), Column::str_col("code", s(&vals))]).unwrap());
    c.register("td", DataBlock::new(vec![Column::int64("id", ids), Column::str_dict("code", codes, dict)]).unwrap());
    c
}

fn both(c: &KqlContext, sql: &str, off: impl Fn(bool)) -> (Vec<String>, Vec<String>) {
    off(false);
    let fast = rows(&c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}")));
    off(true);
    let slow = rows(&c.query(sql).unwrap_or_else(|e| panic!("{sql} (oracle): {e}")));
    off(false);
    (fast, slow)
}

#[test]
fn qs_in_numbers_against_text_matches_row_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 12 * 10_000 rows: large enough for the parallel and fused paths, small tables use the same code
    for n in [12usize, 120_000] {
        let c = codes_ctx(n);
        for tab in ["t", "td"] {
            for list in ["(100, 7)", "(100, 7, NULL)", "(2.5, -3)", "(100)", "('100', 7)", "(TRUE, 100)"] {
                for neg in ["", "NOT "] {
                    let q = format!("SELECT COUNT(*), MIN(id), MAX(id) FROM {tab} WHERE code {neg}IN {list}");
                    let (f, o) = both(&c, &q, kore_sql::testing::set_no_vecexpr);
                    assert_eq!(f, o, "{q} n={n}");
                    let q = format!(
                        "SELECT code, COUNT(*) FROM {tab} WHERE code {neg}IN {list} GROUP BY code ORDER BY code"
                    );
                    let (f, o) = both(&c, &q, kore_sql::testing::set_no_vecexpr);
                    assert_eq!(f, o, "{q} n={n}");
                }
            }
        }
    }
    // hand-checked: per 12 rows, '100', '0100', '100.0', '1e2' are numerically 100 and '7' is 7 (' 7' is trimmed or not:
    // the row path decides); the oracle comparison above pins the rest
    let c = codes_ctx(12);
    let r = c.query("SELECT code FROM t WHERE code IN (100) ORDER BY id").unwrap();
    let got: Vec<String> = rows(&r);
    assert!(got.contains(&"s:Some(\"100\")".to_string()) && !got.iter().any(|x| x.contains("XO")), "{got:?}");
}

/// Fact table with text keys (plain and dictionary), NULLs, keys missing from the dimension, and a dimension
/// with duplicate keys and NULL keys.
fn join_ctx(n: usize) -> KqlContext {
    let keys = ["a", "b", "c", "d", "e", "zz"];
    let fk: Vec<Option<&str>> =
        (0..n).map(|i| if i % 7 == 3 { None } else { Some(keys[(i * 5 + i / 3) % keys.len()]) }).collect();
    let mut dict: Vec<String> = Vec::new();
    let codes: Vec<u32> = fk
        .iter()
        .map(|v| match v {
            None => u32::MAX,
            Some(x) => match dict.iter().position(|d| d == x) {
                Some(p) => p as u32,
                None => {
                    dict.push(x.to_string());
                    (dict.len() - 1) as u32
                }
            },
        })
        .collect();
    let mut c = KqlContext::new();
    c.register(
        "f",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::str_col("k", s(&fk)),
            Column::str_dict("kd", codes, dict),
            Column::int64("v", (0..n as i64).map(|i| Some(i % 11)).collect()),
        ])
        .unwrap(),
    );
    c.register(
        "dm",
        DataBlock::new(vec![
            Column::str_col("k", s(&[Some("a"), Some("b"), Some("b"), None, Some("c"), Some("q"), Some("a")])),
            Column::str_col(
                "lab",
                s(&[Some("A1"), Some("B1"), Some("B2"), Some("N"), Some("C1"), Some("Q1"), Some("A2")]),
            ),
        ])
        .unwrap(),
    );
    c
}

#[test]
fn qs_text_key_joins_match_generic_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for n in [40usize, 100_000] {
        let c = join_ctx(n);
        for key in ["k", "kd"] {
            for jt in ["JOIN", "LEFT JOIN", "RIGHT JOIN", "FULL JOIN"] {
                // no ORDER BY: the row order of the join output itself must be the same
                let q = format!("SELECT f.id, f.{key}, d.k, d.lab FROM f {jt} dm d ON f.{key} = d.k");
                let (fast, slow) = both(&c, &q, kore_sql::testing::set_no_text_join);
                assert_eq!(fast, slow, "{q} n={n}");
                let q = format!("SELECT d.lab, COUNT(*), SUM(f.v), COUNT(f.id) FROM f {jt} dm d ON f.{key} = d.k GROUP BY d.lab ORDER BY d.lab");
                let (fast, slow) = both(&c, &q, kore_sql::testing::set_no_text_join);
                assert_eq!(fast, slow, "{q} n={n}");
            }
            // dictionary text against dictionary text, and a three-table chain
            let q = format!("SELECT a.id, b.id FROM f a JOIN f b ON a.{key} = b.kd WHERE a.id < 30 AND b.id < 30");
            let (fast, slow) = both(&c, &q, kore_sql::testing::set_no_text_join);
            assert_eq!(fast, slow, "{q} n={n}");
            let q = format!("SELECT d.lab, e.lab, COUNT(*) FROM f LEFT JOIN dm d ON f.{key} = d.k LEFT JOIN dm e ON f.k = e.k GROUP BY d.lab, e.lab ORDER BY 1, 2");
            let (fast, slow) = both(&c, &q, kore_sql::testing::set_no_text_join);
            assert_eq!(fast, slow, "{q} n={n}");
        }
    }
    // hand-checked on 40 rows: every fact row with key 'b' appears twice (B1, B2), NULL keys never match
    let c = join_ctx(40);
    let r = c.query("SELECT COUNT(*) FROM f JOIN dm d ON f.k = d.k").unwrap();
    let fk: Vec<Option<&str>> = (0..40usize)
        .map(|i| if i % 7 == 3 { None } else { Some(["a", "b", "c", "d", "e", "zz"][(i * 5 + i / 3) % 6]) })
        .collect();
    let expect: i64 = fk
        .iter()
        .map(|k| match k {
            Some("a") | Some("b") => 2,
            Some("c") => 1,
            _ => 0,
        })
        .sum();
    assert_eq!(rows(&r), vec![format!("i:Some({expect})")]);
}

/// Text sort keys with ties, NULLs, dates of different lengths (compared as instants) and mixed types.
fn sort_ctx(n: usize) -> KqlContext {
    let ds = [
        Some("2024-03-15"),
        Some("2024-03-15 00:00:00"),
        Some("2024-03-14 23:59:59"),
        None,
        Some("2023-01-01"),
        Some("abc"),
        Some("2024-03-15 00:00:01"),
        Some("Zed"),
        Some(""),
    ];
    let mut c = KqlContext::new();
    c.register(
        "w",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::str_col(
                "g",
                s(&(0..n).map(|i| [Some("x"), Some("y"), None, Some("z")][(i * 7 / 5) % 4]).collect::<Vec<_>>()),
            ),
            Column::str_col("d", s(&(0..n).map(|i| ds[(i * 3 + i / 4) % ds.len()]).collect::<Vec<_>>())),
            Column::int64("v", (0..n as i64).map(|i| if i % 13 == 5 { None } else { Some((i * 37) % 101) }).collect()),
            Column::float64(
                "f",
                (0..n).map(|i| if i % 9 == 2 { None } else { Some(((i * 17) % 23) as f64 / 4.0) }).collect(),
            ),
        ])
        .unwrap(),
    );
    c
}

#[test]
fn qs_typed_sort_matches_generic_sort() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for n in [50usize, 70_000] {
        let c = sort_ctx(n);
        let qs = [
            "SELECT id, g, d FROM w ORDER BY d, g",
            "SELECT id, d FROM w ORDER BY d DESC NULLS FIRST, v",
            "SELECT id, g, d, v FROM w ORDER BY g DESC, d NULLS LAST, f DESC",
            // ties only: the stable sort keeps input order
            "SELECT id FROM w ORDER BY g",
            // window: partition + text order keys, and the output order of a window query without ORDER BY
            "SELECT id, g, LAG(v) OVER (PARTITION BY g ORDER BY d, id) AS p FROM w",
            "SELECT id, ROW_NUMBER() OVER (PARTITION BY g ORDER BY d DESC, v) AS rn, LEAD(f, 2) OVER (PARTITION BY g ORDER BY d DESC, v) AS nx FROM w",
            "SELECT id, SUM(v) OVER (PARTITION BY d ORDER BY g, id) AS s FROM w ORDER BY id",
            "SELECT g, COUNT(*), MAX(d) FROM w GROUP BY g ORDER BY MAX(d), g",
        ];
        for q in qs {
            let (fast, slow) = both(&c, q, kore_sql::testing::set_no_typed_sort);
            assert_eq!(fast, slow, "{q} n={n}");
        }
    }
    // hand-checked: dates of different lengths compare as instants ('2024-03-15' = '2024-03-15 00:00:00')
    let c = sort_ctx(9);
    // rows 0, 3, 6 hold '2024-03-15', '2024-03-15', '2024-03-15 00:00:00' (one instant), row 2 '2024-03-15 00:00:01'
    let r = c.query("SELECT id FROM w WHERE d LIKE '2024%' ORDER BY d, id").unwrap();
    assert_eq!(rows(&r), ["i:Some(0)", "i:Some(3)", "i:Some(6)", "i:Some(2)"].map(String::from).to_vec());
}

#[test]
fn qs_expression_group_keys_match_row_path() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 70_000usize;
    let txt = ["2024-03-15 10:00:00", "2023-12-01", "é2024-x", "ab", "", "Ωmega long text", "2025"];
    let mut c = KqlContext::new();
    c.register(
        "g",
        DataBlock::new(vec![
            Column::int64("id", (0..n as i64).map(Some).collect()),
            Column::str_col(
                "d",
                (0..n)
                    .map(|i| if i % 17 == 4 { None } else { Some(txt[(i * 5 + i / 7) % txt.len()].to_string()) })
                    .collect(),
            ),
            // many distinct values: SUBSTR stays plain text (no dictionary)
            Column::str_col("u", (0..n).map(|i| Some(format!("u{:06}-{}", (i * 7919) % 50_000, i % 3))).collect()),
            Column::str_col("k", (0..n).map(|i| Some(["a", "b", "c"][i % 3].to_string())).collect()),
            Column::float64("f", (0..n).map(|i| if i % 11 == 1 { None } else { Some((i % 9) as f64 * 0.5) }).collect()),
            Column::int64("v", (0..n as i64).map(|i| Some(i % 5)).collect()),
        ])
        .unwrap(),
    );
    let qs = [
        "SELECT SUBSTR(d, 1, 4) AS y, k, SUM(v), COUNT(*) FROM g GROUP BY SUBSTR(d, 1, 4), k ORDER BY y, k",
        // no ORDER BY: groups come out in the same order as before
        "SELECT SUBSTR(d, 1, 4), k, SUM(v), COUNT(*) FROM g GROUP BY SUBSTR(d, 1, 4), k",
        "SELECT SUBSTR(d, 2), COUNT(*), MIN(id) FROM g GROUP BY SUBSTR(d, 2)",
        "SELECT SUBSTR(d, 3, 2), COUNT(DISTINCT k) FROM g GROUP BY SUBSTR(d, 3, 2) ORDER BY 1",
        "SELECT SUBSTR(u, 2, 5), COUNT(*) FROM g GROUP BY SUBSTR(u, 2, 5) ORDER BY 1 LIMIT 50",
        "SELECT f * 2, COUNT(*), SUM(v) FROM g GROUP BY f * 2",
        "SELECT SUBSTR(d, 1, 4) AS y, COUNT(*) FROM g GROUP BY y HAVING COUNT(*) > 10 ORDER BY y DESC",
        "SELECT SUBSTR(d, 1, 4) AS y, k, SUM(v) FROM g GROUP BY ROLLUP(SUBSTR(d, 1, 4), k) ORDER BY 1, 2",
    ];
    for q in qs {
        let (fast, slow) = both(&c, q, kore_sql::testing::set_no_expr_keys);
        assert_eq!(fast, slow, "{q}");
    }
    // hand-checked: the year groups of the 70,000 rows
    let r = c.query("SELECT SUBSTR(d, 1, 4) AS y, COUNT(*) FROM g GROUP BY SUBSTR(d, 1, 4) ORDER BY y").unwrap();
    let mut want: std::collections::BTreeMap<Option<String>, i64> = Default::default();
    for i in 0..n {
        let k =
            if i % 17 == 4 { None } else { Some(txt[(i * 5 + i / 7) % txt.len()].chars().take(4).collect::<String>()) };
        *want.entry(k).or_default() += 1;
    }
    let want: Vec<String> = want.into_iter().map(|(k, v)| format!("s:{k:?}|i:Some({v})")).collect();
    assert_eq!(rows(&r), want);
}

#[test]
fn qs_dictionary_gather_of_small_join_side_matches_plain_text() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let c = join_ctx(100_000);
    let qs = [
        "SELECT f.id, d.lab, d.k FROM f LEFT JOIN dm d ON f.k = d.k",
        "SELECT f.id, d.lab FROM f JOIN dm d ON f.kd = d.k WHERE d.lab LIKE 'B%' ORDER BY f.id DESC LIMIT 20",
        "SELECT d.lab, COUNT(*), COUNT(DISTINCT f.v), MIN(d.lab), MAX(d.k) FROM f LEFT JOIN dm d ON f.k = d.k GROUP BY d.lab ORDER BY d.lab",
        "SELECT x.l, COUNT(*) FROM (SELECT CONCAT(d.lab, '-', f.k) AS l FROM f JOIN dm d ON f.k = d.k) x GROUP BY x.l ORDER BY 1",
        "SELECT SUBSTR(d.lab, 1, 1) AS a, SUM(f.v) FROM f JOIN dm d ON f.k = d.k WHERE d.lab IN ('A1', 'B2', 'zz') GROUP BY SUBSTR(d.lab, 1, 1) ORDER BY a",
        "SELECT COUNT(*) FROM f LEFT JOIN dm d ON f.k = d.k WHERE d.lab IS NULL",
    ];
    for q in qs {
        let (fast, slow) = both(&c, q, kore_sql::testing::set_no_dict_gather);
        assert_eq!(fast, slow, "{q}");
        // and against the generic join path with plain text throughout
        kore_sql::testing::set_no_text_join(true);
        kore_sql::testing::set_no_dict_gather(true);
        let old = c.query(q).map(|b| rows(&b)).map_err(|e| e.to_string());
        kore_sql::testing::set_no_text_join(false);
        kore_sql::testing::set_no_dict_gather(false);
        assert_eq!(Ok(fast), old, "{q}");
    }
}

/// A one-table `SELECT *` filters the borrowed table and copies only the surviving rows (docs/PREFIX_SCAN.md);
/// the result (names, order, values) equals the old copy-then-filter path for every shape below.
#[test]
fn test_star_one_table_plan_equals_copy_first() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 5_000usize;
    let mut c = KqlContext::new();
    let ids: Vec<Option<i64>> = (0..n as i64).map(|i| if i % 97 == 5 { None } else { Some(i % 1_000) }).collect();
    let amt: Vec<Option<f64>> = (0..n).map(|i| if i % 11 == 3 { None } else { Some(i as f64 * 1.5) }).collect();
    let d: Vec<Option<String>> = (0..n).map(|i| Some(format!("2025-12-{:02}", 1 + i % 28))).collect();
    c.register(
        "items",
        DataBlock::new(vec![
            Column::int64("ItemId", ids),
            Column::float64("Amount", amt),
            Column::str_col("EventDate", d),
        ])
        .unwrap(),
    );
    for q in [
        "SELECT * FROM items WHERE ItemId = 42",
        "SELECT * FROM items WHERE ItemId IN (1, 2, 999) ORDER BY EventDate, Amount",
        "SELECT * FROM items AS a WHERE a.EventDate = '2025-12-05' AND a.Amount > 100",
        "SELECT items.* FROM items WHERE ItemId IS NULL",
        "SELECT *, Amount * 2 AS x FROM items WHERE ItemId BETWEEN 10 AND 12 ORDER BY x",
        "SELECT * FROM items WHERE EventDate LIKE '2025-12-1%' AND ItemId < 30 ORDER BY ItemId, EventDate LIMIT 7",
        "SELECT * FROM items WHERE ItemId = 123456",
        "SELECT * FROM items ORDER BY Amount DESC LIMIT 3",
        "SELECT DISTINCT * FROM items WHERE ItemId = 7",
    ] {
        kore_sql::testing::set_no_star_plan(false);
        let fast = c.query(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        kore_sql::testing::set_no_star_plan(true);
        let slow = c.query(q).unwrap_or_else(|e| panic!("{q} (oracle): {e}"));
        kore_sql::testing::set_no_star_plan(false);
        let names = |b: &DataBlock| b.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&fast), names(&slow), "{q}");
        assert_eq!(rows(&fast), rows(&slow), "{q}");
    }
}

/// docs/KEY_INDEX.md: `col = int` / `col IN (ints)` answered from the adaptive key index give exactly the scan's
/// result (names, order, values), the index is really used, and a re-registered table never sees a stale index.
#[test]
fn test_key_index_equals_scan() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let n = 50_000usize;
    let mk = |shift: i64| {
        let ids: Vec<Option<i64>> =
            (0..n as i64).map(|i| if i % 53 == 7 { None } else { Some((i * 7919) % 5_000 - 40 + shift) }).collect();
        let amt: Vec<Option<f64>> = (0..n).map(|i| if i % 13 == 2 { None } else { Some(i as f64 * 0.25) }).collect();
        let d: Vec<Option<String>> =
            (0..n).map(|i| Some(format!("2025-{:02}-{:02}", 1 + i % 12, 1 + i % 28))).collect();
        let g: Vec<Option<i64>> = (0..n as i64).map(|i| Some(i % 3)).collect();
        DataBlock::new(vec![
            Column::int64("ItemId", ids),
            Column::float64("amt", amt),
            Column::str_col("d", d),
            Column::int64("g", g),
        ])
        .unwrap()
    };
    let mut c = KqlContext::new();
    c.register("items", mk(0));
    c.register(
        "dim",
        DataBlock::new(vec![
            Column::int64("ItemId", vec![Some(17), Some(4_900), Some(-3)]),
            Column::str_col("nm", s(&[Some("a"), Some("b"), Some("c")])),
        ])
        .unwrap(),
    );
    let qs = [
        "SELECT * FROM items WHERE ItemId = 17",
        "SELECT ItemId, amt FROM items WHERE 17 = ItemId ORDER BY amt",
        "SELECT * FROM items WHERE ItemId IN (17, 4900, 17, 123456, 0)",
        "SELECT d, amt FROM items WHERE ItemId IN (5, 6) AND amt > 1000 AND d LIKE '2025-0%'",
        "SELECT * FROM items WHERE ItemId = 17 OR ItemId = 18",
        "SELECT * FROM items WHERE ItemId IN (17, NULL)",
        "SELECT * FROM items WHERE ItemId = NULL",
        "SELECT * FROM items WHERE ItemId IS NULL",
        "SELECT * FROM items WHERE ItemId NOT IN (17)",
        "SELECT * FROM items WHERE itemid = 4959",
        "SELECT * FROM items a WHERE a.ItemId = 100 AND a.g = 1",
        "SELECT COUNT(*), SUM(amt) FROM items WHERE ItemId = 17",
        "SELECT ItemId, COUNT(*) FROM items WHERE ItemId IN (1, 2, 3) GROUP BY ItemId ORDER BY ItemId",
        "SELECT a.ItemId, a.amt, dim.nm FROM items a JOIN dim ON a.ItemId = dim.ItemId WHERE a.ItemId = 17",
        "SELECT * FROM items WHERE ItemId = 1 AND amt IS NULL",
        "SELECT * FROM items WHERE g = 1 ORDER BY ItemId LIMIT 5",
        "SELECT * FROM items WHERE ItemId = 999999",
        "SELECT * FROM items WHERE ItemId = -40",
        "SELECT * FROM items WHERE ItemId = 17.0",
        "SELECT * FROM items WHERE ItemId = '17'",
        "SELECT * FROM items WHERE ItemId IN (1, 2) AND g = 0 ORDER BY amt DESC LIMIT 3",
    ];
    let names = |b: &DataBlock| b.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    let check = |c: &KqlContext| {
        for q in qs {
            kore_sql::testing::set_no_key_index(true);
            let slow = c.query(q);
            kore_sql::testing::set_no_key_index(false);
            for round in 0..3 {
                let fast = c.query(q);
                match (&slow, &fast) {
                    (Ok(slow), Ok(fast)) => {
                        assert_eq!(names(fast), names(slow), "{q} round {round}");
                        assert_eq!(rows(fast), rows(slow), "{q} round {round}");
                    }
                    (Err(a), Err(b)) => assert_eq!(format!("{a}"), format!("{b}"), "{q} round {round}"),
                    _ => panic!(
                        "{q} round {round}: scan {:?} vs index {:?}",
                        slow.as_ref().map(|b| b.num_rows),
                        fast.as_ref().map(|b| b.num_rows)
                    ),
                }
            }
        }
    };
    let (b0, h0) = (kore_sql::keyindex::builds(), kore_sql::keyindex::hits());
    check(&c);
    assert!(kore_sql::keyindex::builds() > b0, "index never built");
    assert!(kore_sql::keyindex::hits() > h0 + 10, "index rarely used");
    // new data under the same name: a fresh Arc, so a fresh (unbuilt) index
    c.register("items", mk(1));
    check(&c);
    let mut d = c.clone();
    d.execute_dml("INSERT INTO items VALUES (17, 1.5, '2025-01-01', 2)").unwrap();
    check(&d);
    assert_eq!(
        d.query("SELECT COUNT(*) FROM items WHERE ItemId = 17 AND d = '2025-01-01' AND g = 2").unwrap().num_rows,
        1
    );
}

/// Mixed table for the direct lookups: BIGINT key with NULLs and duplicates, plain text key, dictionary text key.
fn lookup_block(n: usize, shift: i64) -> DataBlock {
    let ids: Vec<Option<i64>> =
        (0..n as i64).map(|i| if i % 41 == 9 { None } else { Some((i * 31) % 997 - 5 + shift) }).collect();
    let txt: Vec<Option<String>> =
        (0..n).map(|i| if i % 17 == 1 { None } else { Some(format!("t{}", (i as i64 + shift) % 50)) }).collect();
    let words = ["red", "Red", "", "blue", "green"];
    let codes: Vec<u32> =
        (0..n).map(|i| if i % 23 == 4 { u32::MAX } else { ((i + shift as usize) % words.len()) as u32 }).collect();
    let amt: Vec<Option<f64>> = (0..n).map(|i| Some(i as f64 / 3.0)).collect();
    DataBlock::new(vec![
        Column::int64("ItemId", ids),
        Column::str_col("txt", txt),
        Column::str_dict("color", codes, words.iter().map(|w| w.to_string()).collect()),
        Column::float64("amt", amt),
    ])
    .unwrap()
}

/// `KqlContext::lookup` / `lookup_text` return exactly `SELECT <cols> FROM t WHERE k IN (keys)` (scan path), for
/// indexed and small (scanned) tables: hit, miss, duplicates, empty list, NULL rows, integer and text keys (plain
/// and dictionary); after re-registering the table they see the new data; errors name a missing table / column
/// and a wrong key type.
#[test]
fn test_direct_lookup_equals_sql() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut c = KqlContext::new();
    for (name, n) in [("big", 30_000usize), ("small", 100)] {
        c.register(name, lookup_block(n, 0));
    }
    let bare =
        |b: &DataBlock| b.columns.iter().map(|c| c.name.rsplit('.').next().unwrap().to_string()).collect::<Vec<_>>();
    let col_sets: [Option<Vec<&str>>; 4] =
        [None, Some(vec!["amt", "ItemId"]), Some(vec!["txt"]), Some(vec!["color", "txt"])];
    let check = |c: &KqlContext| {
        let h0 = kore_sql::keyindex::hits();
        for t in ["big", "small"] {
            for keys in [vec![17i64], vec![-5, 17, 17, 990, 123_456], vec![], vec![424_242], vec![-6]] {
                for cols in &col_sets {
                    let list = if keys.is_empty() {
                        "NULL".to_string()
                    } else {
                        keys.iter().map(|k| k.to_string()).collect::<Vec<_>>().join(", ")
                    };
                    let sel = cols.as_ref().map(|v| v.join(", ")).unwrap_or_else(|| "*".into());
                    let sql = format!("SELECT {sel} FROM {t} WHERE ItemId IN ({list})");
                    kore_sql::testing::set_no_key_index(true);
                    let want = c.query(&sql).unwrap();
                    for off in [true, false, false] {
                        kore_sql::testing::set_no_key_index(off);
                        let got = c.lookup(t, "itemid", &keys, cols.as_deref()).unwrap();
                        assert_eq!(bare(&got), bare(&want), "{sql}");
                        assert_eq!(rows(&got), rows(&want), "{sql} (index off: {off})");
                    }
                }
            }
            for (col, keys) in [
                ("txt", vec!["t17"]),
                ("txt", vec!["t3", "t17", "t3", "nope"]),
                ("txt", vec![]),
                ("txt", vec!["T17"]),
                ("color", vec!["red"]),
                ("color", vec!["Red", "", "blue", "red"]),
                ("color", vec!["purple"]),
            ] {
                for cols in &col_sets {
                    let list = if keys.is_empty() {
                        "NULL".to_string()
                    } else {
                        keys.iter().map(|k| format!("'{k}'")).collect::<Vec<_>>().join(", ")
                    };
                    let sel = cols.as_ref().map(|v| v.join(", ")).unwrap_or_else(|| "*".into());
                    let sql = format!("SELECT {sel} FROM {t} WHERE {col} IN ({list})");
                    kore_sql::testing::set_no_key_index(true);
                    let want = c.query(&sql).unwrap();
                    // a NULL in the SQL list matches nothing: same rows as without it
                    if !keys.is_empty() {
                        let with_null =
                            c.query(&format!("SELECT {sel} FROM {t} WHERE {col} IN ({list}, NULL)")).unwrap();
                        assert_eq!(rows(&with_null), rows(&want), "{sql} + NULL");
                    }
                    for off in [true, false, false] {
                        kore_sql::testing::set_no_key_index(off);
                        let got = c.lookup_text(t, col, &keys, cols.as_deref()).unwrap();
                        assert_eq!(bare(&got), bare(&want), "{sql}");
                        assert_eq!(rows(&got), rows(&want), "{sql} (index off: {off})");
                    }
                }
            }
        }
        kore_sql::testing::set_no_key_index(false);
        assert!(kore_sql::keyindex::hits() > h0, "index never used");
    };
    check(&c);
    // re-register `big` with other values: the old index must not answer for it
    let before = c.lookup("big", "ItemId", &[17], None).unwrap().num_rows;
    for (name, n) in [("big", 30_000usize), ("small", 100)] {
        c.register(name, lookup_block(n, 3));
    }
    check(&c);
    let after = c.lookup("big", "ItemId", &[17], None).unwrap().num_rows;
    let scan_after = c.query("SELECT COUNT(*) AS n FROM big WHERE ItemId = 17").unwrap();
    assert_eq!(rows(&scan_after), vec![format!("i:Some({after})")]);
    assert!(before > 0 && after > 0);
    // DML builds a new block too
    let mut d = c.clone();
    d.execute_dml("INSERT INTO big VALUES (17, 'fresh', 'red', 0.5)").unwrap();
    assert_eq!(d.lookup("big", "ItemId", &[17], None).unwrap().num_rows, after + 1);
    assert_eq!(d.lookup_text("big", "txt", &["fresh"], None).unwrap().num_rows, 1);
    assert_eq!(c.lookup_text("big", "txt", &["fresh"], None).unwrap().num_rows, 0);

    assert!(format!("{}", c.lookup("nope", "ItemId", &[1], None).unwrap_err()).contains("unknown table"));
    assert!(format!("{}", c.lookup("big", "nope", &[1], None).unwrap_err()).contains("unknown column"));
    assert!(format!("{}", c.lookup("big", "ItemId", &[1], Some(&["nope"])).unwrap_err()).contains("unknown column"));
    assert!(format!("{}", c.lookup("big", "txt", &[1], None).unwrap_err()).contains("not BIGINT"));
    assert!(format!("{}", c.lookup_text("big", "ItemId", &["1"], None).unwrap_err()).contains("not text"));
    assert!(format!("{}", c.lookup_text("big", "amt", &["1"], None).unwrap_err()).contains("not text"));
}
