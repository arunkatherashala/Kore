//! docs/TEXT_STORAGE.md X2: dictionary text columns with more than 254 distinct values (u32 codes) give
//! the same SQL answers as the same rows in a plain `Str` column.

use kore_core::{Column, ColumnData, DataBlock, DICT_NULL};
use kore_sql::KqlContext;

/// Deterministic scramble so that codes (first-seen order) differ from the text order.
fn mix(i: u64) -> u64 {
    let mut x = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 29;
    x.wrapping_mul(0xbf58_476d_1ce4_e5b9)
}

/// Text values: `distinct` values over `n` rows, every 101st row NULL.
fn values(n: usize, distinct: usize, tag: &str) -> Vec<Option<String>> {
    (0..n)
        .map(|i| if i % 101 == 7 { None } else { Some(format!("{tag}{:06}", mix(i as u64) % distinct as u64)) })
        .collect()
}

fn as_dict(v: &[Option<String>]) -> ColumnData {
    let d = kore_core::dict::dict_encode(v.len(), usize::MAX, |i| v[i].as_deref()).expect("dictionary");
    let ColumnData::StrDict { codes, dict } = &d else { unreachable!() };
    assert!(dict.len() > 254, "wide dictionary expected, got {}", dict.len());
    assert_eq!(codes.iter().any(|&c| c == DICT_NULL), v.iter().any(|x| x.is_none()));
    d
}

fn block(cols: Vec<(&str, ColumnData)>) -> DataBlock {
    DataBlock::new(cols.into_iter().map(|(n, d)| Column { name: n.into(), data: d }).collect()).unwrap()
}

/// Result table as text cells; integers and floats with the same value print the same.
fn cells(b: &DataBlock) -> Vec<Vec<String>> {
    (0..b.num_rows)
        .map(|r| {
            b.columns
                .iter()
                .map(|c| match &c.data {
                    ColumnData::Int64(v) => v[r].map(|x| format!("{}", x as f64)).unwrap_or_else(|| "NULL".into()),
                    ColumnData::Float64(v) => v[r].map(|x| format!("{x}")).unwrap_or_else(|| "NULL".into()),
                    ColumnData::Bool(v) => v[r].map(|x| x.to_string()).unwrap_or_else(|| "NULL".into()),
                    d => d.get_str(r).map(|s| format!("'{s}'")).unwrap_or_else(|| "NULL".into()),
                })
                .collect()
        })
        .collect()
}

struct Pair {
    dict: KqlContext,
    plain: KqlContext,
}

/// Tables `t(id, k, kn, v)` and `d(k, label)`; `k`, `kn` (numeric text) and `d.k` are dictionaries in one
/// context and plain text in the other.
fn setup(n: usize, distinct: usize) -> Pair {
    let k = values(n, distinct, "acct");
    let kn: Vec<Option<String>> = (0..n)
        .map(|i| if i % 97 == 3 { None } else { Some(format!("{}", mix(i as u64 + 7) % distinct as u64)) })
        .collect();
    let id: Vec<Option<i64>> = (0..n as i64).map(Some).collect();
    let v: Vec<Option<i64>> =
        (0..n).map(|i| if i % 53 == 1 { None } else { Some((mix(i as u64 + 1) % 1000) as i64 - 300) }).collect();
    // dimension: every third key, plus keys that are not in t; its own dictionary (different codes)
    let dk: Vec<Option<String>> =
        (0..distinct + 400).rev().filter(|j| j % 3 == 0).map(|j| Some(format!("acct{j:06}"))).collect();
    let label: Vec<Option<String>> = (0..dk.len()).map(|j| Some(format!("L{}", j % 7))).collect();
    let mk = |dict: bool| {
        let s = |x: &Vec<Option<String>>| if dict { as_dict(x) } else { ColumnData::Str(x.clone()) };
        let mut ctx = KqlContext::new();
        ctx.register(
            "t",
            block(vec![
                ("id", ColumnData::Int64(id.clone())),
                ("k", s(&k)),
                ("kn", s(&kn)),
                ("v", ColumnData::Int64(v.clone())),
            ]),
        );
        ctx.register("d", block(vec![("k", s(&dk)), ("label", ColumnData::Str(label.clone()))]));
        // plain-text copy of the dimension, for a dictionary-to-plain join
        ctx.register("dp", block(vec![("k", ColumnData::Str(dk.clone())), ("label", ColumnData::Str(label.clone()))]));
        ctx
    };
    Pair { dict: mk(true), plain: mk(false) }
}

fn queries(distinct: usize) -> Vec<String> {
    let a = format!("acct{:06}", distinct / 3);
    let b = format!("acct{:06}", distinct - 1);
    vec![
        // =
        format!("SELECT COUNT(*), SUM(v) FROM t WHERE k = '{a}'"),
        format!("SELECT id, v FROM t WHERE k = '{b}' ORDER BY id"),
        "SELECT COUNT(*) FROM t WHERE k = 'nope'".into(),
        format!("SELECT COUNT(*) FROM t WHERE k <> '{a}'"),
        // IN
        format!("SELECT k, COUNT(*), SUM(v) FROM t WHERE k IN ('{a}', '{b}', 'acct000000', 'missing') GROUP BY k ORDER BY k"),
        format!("SELECT COUNT(*) FROM t WHERE k NOT IN ('{a}', '{b}')"),
        // LIKE
        "SELECT COUNT(*) FROM t WHERE k LIKE 'acct00%'".into(),
        "SELECT COUNT(*), SUM(v) FROM t WHERE k LIKE '%9_'".into(),
        "SELECT COUNT(*) FROM t WHERE k NOT LIKE '%1%'".into(),
        // GROUP BY (full result)
        "SELECT k, COUNT(*), SUM(v), MIN(id) FROM t GROUP BY k ORDER BY k".into(),
        "SELECT k, kn, COUNT(*) FROM t WHERE id < 20000 GROUP BY k, kn ORDER BY k, kn".into(),
        "SELECT SUBSTR(k, 1, 7) AS p, COUNT(*) FROM t GROUP BY SUBSTR(k, 1, 7) ORDER BY p".into(),
        "SELECT k, COUNT(*) AS c FROM t GROUP BY k HAVING COUNT(*) > 2 ORDER BY c DESC, k LIMIT 25".into(),
        // COUNT DISTINCT
        "SELECT COUNT(DISTINCT k), COUNT(k), COUNT(*) FROM t".into(),
        "SELECT kn, COUNT(DISTINCT k) FROM t WHERE id < 30000 GROUP BY kn ORDER BY kn LIMIT 40".into(),
        // MIN / MAX
        "SELECT MIN(k), MAX(k), MIN(kn), MAX(kn) FROM t".into(),
        "SELECT v, MIN(k), MAX(k) FROM t GROUP BY v ORDER BY v LIMIT 60".into(),
        // ORDER BY
        "SELECT id, k FROM t ORDER BY k, id LIMIT 300".into(),
        "SELECT id, k FROM t ORDER BY k DESC, id LIMIT 300".into(),
        "SELECT id, k FROM t ORDER BY k NULLS FIRST, id LIMIT 300".into(),
        "SELECT id, k FROM t ORDER BY k DESC NULLS LAST, id DESC LIMIT 300".into(),
        "SELECT id, k, kn FROM t ORDER BY k, kn, id".into(),
        // JOIN on it (dictionary to dictionary with a different dictionary, dictionary to plain)
        "SELECT d.label, COUNT(*), SUM(t.v) FROM t JOIN d ON t.k = d.k GROUP BY d.label ORDER BY d.label".into(),
        "SELECT t.id, t.k, d.label FROM t JOIN d ON t.k = d.k ORDER BY t.id LIMIT 500".into(),
        "SELECT t.k, dp.label FROM t JOIN dp ON t.k = dp.k WHERE t.id < 40000 ORDER BY t.k, t.id".into(),
        "SELECT COUNT(*), COUNT(d.k) FROM t LEFT JOIN d ON t.k = d.k".into(),
        "SELECT d.k, COUNT(t.id) FROM d LEFT JOIN t ON d.k = t.k GROUP BY d.k ORDER BY d.k LIMIT 400".into(),
        "SELECT COUNT(*) FROM t a JOIN t b ON a.k = b.k WHERE a.id < 5000".into(),
        // window PARTITION BY
        "SELECT id, k, ROW_NUMBER() OVER (PARTITION BY k ORDER BY id) AS rn FROM t WHERE id < 30000 ORDER BY id".into(),
        "SELECT id, SUM(v) OVER (PARTITION BY k) AS s, COUNT(*) OVER (PARTITION BY k) AS c FROM t ORDER BY id LIMIT 3000".into(),
        "SELECT id, RANK() OVER (PARTITION BY kn ORDER BY k) AS r FROM t WHERE id < 20000 ORDER BY id".into(),
        // CAST
        "SELECT SUM(CAST(kn AS BIGINT)), MAX(CAST(kn AS BIGINT)) FROM t".into(),
        "SELECT id, CAST(k AS VARCHAR), CAST(SUBSTR(k, 5) AS BIGINT) + 1 FROM t WHERE id < 2000 ORDER BY id".into(),
        "SELECT CAST(kn AS BIGINT) AS x, COUNT(*) FROM t WHERE id < 30000 GROUP BY CAST(kn AS BIGINT) ORDER BY x LIMIT 100".into(),
        "SELECT COUNT(*) FROM t WHERE CAST(kn AS BIGINT) < 100".into(),
        // misc text functions over the dictionary
        "SELECT UPPER(k), LENGTH(k), COUNT(*) FROM t WHERE id < 10000 GROUP BY UPPER(k), LENGTH(k) ORDER BY 1".into(),
        "SELECT COUNT(*) FROM t WHERE k IS NULL".into(),
        "SELECT COALESCE(k, 'none') AS c, COUNT(*) FROM t WHERE id < 5000 GROUP BY COALESCE(k, 'none') ORDER BY c".into(),
        "SELECT DISTINCT k FROM t WHERE id < 9000 ORDER BY k".into(),
    ]
}

fn check(n: usize, distinct: usize) {
    let p = setup(n, distinct);
    let mut nonempty = 0;
    for q in queries(distinct) {
        let a = p.dict.query(&q).unwrap_or_else(|e| panic!("dict: {q}: {e}"));
        let b = p.plain.query(&q).unwrap_or_else(|e| panic!("plain: {q}: {e}"));
        let (ca, cb) = (cells(&a), cells(&b));
        if ca != cb {
            let first = ca.iter().zip(&cb).position(|(x, y)| x != y);
            panic!(
                "{q}: dictionary and plain differ (rows {} vs {}, first differing row {first:?}: {:?} vs {:?})",
                ca.len(),
                cb.len(),
                first.map(|i| &ca[i]),
                first.map(|i| &cb[i])
            );
        }
        if !ca.is_empty() {
            nonempty += 1;
        }
    }
    assert!(nonempty >= 35, "too many empty results: {nonempty}");
    // independent check of a few answers
    let r = p.dict.query("SELECT COUNT(DISTINCT k) FROM t").unwrap();
    let k = values(n, distinct, "acct");
    let want = k.iter().flatten().collect::<std::collections::HashSet<_>>().len();
    assert_eq!(cells(&r)[0][0], format!("{}", want as f64));
}

#[test]
fn text_storage_x2_dict_5000_same_as_plain() {
    check(60_000, 5_000);
}

#[test]
fn text_storage_x2_dict_70000_same_as_plain() {
    check(160_000, 70_000);
}

/// A CSV text column with 70,000 distinct values over 160,000 rows loads as a dictionary (CsvReader and
/// COPY) and gives the same answers as the plain column.
#[test]
fn text_storage_x2_csv_wide_dictionary() {
    let (n, distinct) = (160_000usize, 70_000usize);
    let k = values(n, distinct, "acct");
    let mut csv = String::from("id,k,v\n");
    for (i, x) in k.iter().enumerate() {
        csv.push_str(&format!("{i},{},{}\n", x.as_deref().unwrap_or(""), i % 17));
    }
    let dir = std::env::temp_dir().join("kore_sql_text_storage_csv");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.csv");
    std::fs::write(&path, &csv).unwrap();
    let ps = path.to_string_lossy().replace('\\', "/");
    let blk = kore_io::CsvReader::new(&ps).read().unwrap();
    assert!(
        matches!(&blk.columns[1].data, ColumnData::StrDict { dict, .. } if dict.len() > 60_000),
        "k should be a wide dictionary"
    );
    let mut copy = KqlContext::new();
    copy.execute_dml(&format!("COPY t FROM '{ps}'")).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    let mut plain = KqlContext::new();
    plain.register(
        "t",
        block(vec![
            ("id", ColumnData::Int64((0..n as i64).map(Some).collect())),
            ("k", ColumnData::Str(k.clone())),
            ("v", ColumnData::Int64((0..n).map(|i| Some((i % 17) as i64)).collect())),
        ]),
    );
    for q in [
        "SELECT COUNT(*), COUNT(k), COUNT(DISTINCT k) FROM t",
        "SELECT k, COUNT(*), SUM(v) FROM t GROUP BY k ORDER BY k",
        "SELECT COUNT(*) FROM t WHERE k LIKE '%77%'",
        "SELECT MIN(k), MAX(k) FROM t",
        "SELECT id FROM t WHERE k IN ('acct000001', 'acct012345') ORDER BY id",
    ] {
        assert_eq!(cells(&copy.query(q).unwrap()), cells(&plain.query(q).unwrap()), "{q}");
    }
}
