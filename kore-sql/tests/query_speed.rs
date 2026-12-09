//! docs/QUERY_SPEED.md: every fast path added for query speed gives exactly the answer of the path it
//! replaces. Each test runs the same SQL with the fast path on and with it switched off (the old path,
//! kept as the oracle), and checks hand-written values where the shape is small enough.
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;
use std::sync::Mutex;

/// The switches in `kore_sql::testing` are process-wide: tests that flip them run one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn s(v: &[Option<&str>]) -> Vec<Option<String>> { v.iter().map(|x| x.map(|y| y.to_string())).collect() }

/// Render a result block as rows of strings (type tag + value) so two results compare exactly.
fn rows(b: &DataBlock) -> Vec<String> {
    (0..b.num_rows).map(|i| b.columns.iter().map(|c| match &c.data {
        ColumnData::Int64(v) => format!("i:{:?}", v[i]),
        ColumnData::Float64(v) => format!("f:{:?}", v[i].map(f64::to_bits)),
        ColumnData::Bool(v) => format!("b:{:?}", v[i]),
        ColumnData::Str(v) => format!("s:{:?}", v[i]),
        ColumnData::StrDict { codes, dict } => format!("s:{:?}", if codes[i] == u8::MAX { None } else { Some(dict[codes[i] as usize].clone()) }),
    }).collect::<Vec<_>>().join("|")).collect()
}

/// Mixed text codes, repeated to `n` rows; as plain text (`t`) and as dictionary text (`td`).
fn codes_ctx(n: usize) -> KqlContext {
    let base = [Some("100"), Some("0100"), Some("100.0"), Some("XO"), None, Some(" 7"), Some("7"), Some("1e2"), Some("2.5"), Some(""), Some("abc"), Some("-3")];
    let vals: Vec<Option<&str>> = (0..n).map(|i| base[i % base.len()]).collect();
    let mut dict: Vec<String> = Vec::new();
    let codes: Vec<u8> = vals.iter().map(|v| match v {
        None => u8::MAX,
        Some(x) => match dict.iter().position(|d| d == x) { Some(p) => p as u8, None => { dict.push(x.to_string()); (dict.len() - 1) as u8 } },
    }).collect();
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
                    let q = format!("SELECT code, COUNT(*) FROM {tab} WHERE code {neg}IN {list} GROUP BY code ORDER BY code");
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
    let fk: Vec<Option<&str>> = (0..n).map(|i| if i % 7 == 3 { None } else { Some(keys[(i * 5 + i / 3) % keys.len()]) }).collect();
    let mut dict: Vec<String> = Vec::new();
    let codes: Vec<u8> = fk.iter().map(|v| match v {
        None => u8::MAX,
        Some(x) => match dict.iter().position(|d| d == x) { Some(p) => p as u8, None => { dict.push(x.to_string()); (dict.len() - 1) as u8 } },
    }).collect();
    let mut c = KqlContext::new();
    c.register("f", DataBlock::new(vec![
        Column::int64("id", (0..n as i64).map(Some).collect()),
        Column::str_col("k", s(&fk)),
        Column::str_dict("kd", codes, dict),
        Column::int64("v", (0..n as i64).map(|i| Some(i % 11)).collect()),
    ]).unwrap());
    c.register("dm", DataBlock::new(vec![
        Column::str_col("k", s(&[Some("a"), Some("b"), Some("b"), None, Some("c"), Some("q"), Some("a")])),
        Column::str_col("lab", s(&[Some("A1"), Some("B1"), Some("B2"), Some("N"), Some("C1"), Some("Q1"), Some("A2")])),
    ]).unwrap());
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
    let fk: Vec<Option<&str>> = (0..40usize).map(|i| if i % 7 == 3 { None } else { Some(["a", "b", "c", "d", "e", "zz"][(i * 5 + i / 3) % 6]) }).collect();
    let expect: i64 = fk.iter().map(|k| match k { Some("a") | Some("b") => 2, Some("c") => 1, _ => 0 }).sum();
    assert_eq!(rows(&r), vec![format!("i:Some({expect})")]);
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
