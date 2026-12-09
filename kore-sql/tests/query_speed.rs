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
