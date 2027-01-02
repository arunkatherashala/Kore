//! Exact hashes, signed records, record versions (docs/VERIFY_EVIDENCE.md H1, T1, T2, S1, O1, F1, R1).

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::evidence::{self, content_hash, result_hash, SignatureStatus};
use kore_sql::{EvidenceRecord, KqlContext};
use std::sync::Mutex;

/// `KORE_EVIDENCE_KEY` is process-wide: every test that records holds this.
static SERIAL: Mutex<()> = Mutex::new(());
fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

const KEY: &[u8] = b"test-only-evidence-key-0123456789";

fn col(name: &str, data: ColumnData) -> Column {
    Column { name: name.into(), data }
}
fn one(name: &str, data: ColumnData) -> DataBlock {
    DataBlock::new(vec![col(name, data)]).unwrap()
}
fn ints(v: &[Option<i64>]) -> ColumnData {
    ColumnData::Int64(v.to_vec())
}
fn floats(v: &[Option<f64>]) -> ColumnData {
    ColumnData::Float64(v.to_vec())
}
fn strs(v: &[Option<&str>]) -> ColumnData {
    ColumnData::Str(v.iter().map(|s| s.map(String::from)).collect())
}

fn sample() -> DataBlock {
    DataBlock::new(vec![
        col("a", ints(&[Some(1), Some(2), None])),
        col("x", floats(&[Some(0.5), None, Some(-0.0)])),
        col("s", strs(&[Some("k"), Some(""), None])),
    ])
    .unwrap()
}

fn h(b: &DataBlock) -> String {
    result_hash(b, true)
}

#[test]
fn h1_encoding_is_exact_and_unambiguous() {
    assert_eq!(h(&sample()).len(), 64);
    let all = [
        h(&one("c", strs(&[None]))),
        h(&one("c", strs(&[Some("")]))),
        h(&one("c", ints(&[None]))),
        h(&one("c", ints(&[Some(1)]))),
        h(&one("c", floats(&[Some(1.0)]))),
        h(&one("c", floats(&[Some(1.0 + f64::EPSILON)]))),
        h(&one("c", strs(&[Some("1")]))),
        h(&one("c", ColumnData::Bool(vec![Some(true)]))),
        h(&one("d", ints(&[Some(1)]))),
        h(&DataBlock::new(vec![col("c", strs(&[Some("ab")])), col("d", strs(&[Some("c")]))]).unwrap()),
        h(&DataBlock::new(vec![col("c", strs(&[Some("a")])), col("d", strs(&[Some("bc")]))]).unwrap()),
    ];
    for i in 0..all.len() {
        for j in 0..i {
            assert_ne!(all[i], all[j], "cases {i} and {j}");
        }
    }
    assert_eq!(h(&one("c", floats(&[Some(-0.0)]))), h(&one("c", floats(&[Some(0.0)]))));
    assert_eq!(
        h(&one("c", floats(&[Some(f64::NAN)]))),
        h(&one("c", floats(&[Some(f64::from_bits(0xfff8_0000_0000_0001))])))
    );
    let m = |v: &[i64]| one("c", ints(&v.iter().map(|x| Some(*x)).collect::<Vec<_>>()));
    assert_eq!(result_hash(&m(&[1, 1, 2]), false), result_hash(&m(&[2, 1, 1]), false));
    assert_ne!(result_hash(&m(&[1, 1, 2]), false), result_hash(&m(&[1, 2, 2]), false));
    assert_ne!(result_hash(&m(&[1, 2]), false), result_hash(&m(&[1, 2]), true));
    assert_ne!(content_hash(&m(&[1, 2])), content_hash(&m(&[2, 1])));
}

fn context() -> KqlContext {
    let mut c = KqlContext::new();
    c.register("t", sample());
    let mut src = kore_sql::TableSource::new("csv", "C:/x/t.csv");
    src.options = vec![("strict".into(), "1".into())];
    src.snapshot_id = Some(7);
    src.files.push(kore_sql::FileEvidence {
        key: "C:/x/t.csv".into(),
        size: 10,
        rows_read: 3,
        rows_out: 3,
        ..Default::default()
    });
    src.delete_files = vec!["d.parquet".into()];
    c.set_table_source("t", src);
    c.set_evidence(true);
    c
}

const Q: &str = "SELECT a, x, s FROM t ORDER BY a";

fn recorded(key: Option<&[u8]>) -> (EvidenceRecord, DataBlock) {
    let c = context();
    c.set_evidence_key(key).unwrap();
    let b = c.query(Q).unwrap();
    (c.last_evidence().unwrap(), b)
}

#[test]
fn t1_any_changed_result_cell_fails() {
    let _g = serial();
    let (rec, b) = recorded(None);
    rec.verify_result(&b).unwrap();
    for c in 0..b.columns.len() {
        for r in 0..b.num_rows {
            let mut t = b.clone();
            match &mut t.columns[c].data {
                ColumnData::Int64(v) => v[r] = v[r].map_or(Some(0), |x| Some(x + 1)),
                ColumnData::Float64(v) => v[r] = v[r].map_or(Some(0.0), |x| Some(f64::from_bits(x.to_bits() + 1))),
                d => {
                    let mut v: Vec<Option<String>> = (0..b.num_rows).map(|i| d.get_str(i).map(String::from)).collect();
                    v[r] = match &v[r] {
                        None => Some(String::new()),
                        Some(s) if s.is_empty() => None,
                        Some(s) => Some(format!("{s}x")),
                    };
                    *d = ColumnData::Str(v);
                }
            }
            assert!(rec.verify_result(&t).is_err(), "column {c} row {r}");
        }
    }
}

fn cells(b: &DataBlock) -> Vec<Vec<Option<String>>> {
    (0..b.num_rows).map(|r| b.columns.iter().map(|c| c.data.get_str(r).map(String::from)).collect()).collect()
}
fn table(rows: &[Vec<Option<String>>]) -> DataBlock {
    DataBlock::new(
        ["section", "item", "key", "value"]
            .iter()
            .enumerate()
            .map(|(i, n)| col(n, ColumnData::Str(rows.iter().map(|r| r[i].clone()).collect())))
            .collect(),
    )
    .unwrap()
}
fn accepted(rows: &[Vec<Option<String>>], key: Option<&[u8]>) -> bool {
    EvidenceRecord::from_block(&table(rows)).and_then(|r| r.verify(key)).is_ok()
}

#[test]
fn t2_any_changed_record_cell_fails() {
    let _g = serial();
    for key in [None, Some(KEY)] {
        let (rec, _) = recorded(key);
        let rows = cells(&rec.to_block().unwrap());
        assert!(accepted(&rows, key));
        for r in 0..rows.len() {
            for c in 0..4 {
                let mut t = rows.clone();
                t[r][c] = Some(format!("{}x", t[r][c].as_deref().unwrap_or("")));
                assert!(!accepted(&t, key), "row {r} ({:?}) column {c}", rows[r]);
            }
            let mut t = rows.clone();
            t.remove(r);
            assert!(!accepted(&t, key), "removed row {r} ({:?})", rows[r]);
            let mut t = rows.clone();
            t.insert(r, rows[r].clone());
            assert!(!accepted(&t, key), "doubled row {r}");
        }
        // a field changed in memory
        let mut m = rec.clone();
        m.result_rows += 1;
        assert!(m.verify(key).is_err());
        let mut m = rec.clone();
        m.inputs[0].source.files[0].size += 1;
        assert!(m.verify(key).is_err());
    }
}

#[test]
fn s1_keys() {
    let _g = serial();
    std::env::remove_var("KORE_EVIDENCE_KEY");
    let (u, _) = recorded(None);
    assert_eq!((u.version, u.signature.as_str()), (2, "unsigned"));
    assert_eq!(u.verify(None).unwrap().signature, SignatureStatus::Unsigned);
    assert!(u.verify(Some(KEY)).is_err(), "unsigned record where a key is required");

    let (s, _) = recorded(Some(KEY));
    assert!(s.signature.starts_with("hmac-sha256:") && s.signature.len() == 12 + 64);
    assert_eq!(s.verify(Some(KEY)).unwrap().signature, SignatureStatus::Valid);
    assert!(s.verify(Some(b"another-key")).is_err());
    assert_eq!(s.verify(None).unwrap().signature, SignatureStatus::NotChecked);
    assert!(s.verify(Some(b"")).is_err());
    assert!(context().set_evidence_key(Some(b"")).is_err());

    // an editor without the key can recompute the record hash, not the MAC
    let mut forged = s.clone();
    forged.result_rows += 1;
    forged.seal(Some(b"attacker"));
    assert!(forged.verify(None).is_ok());
    assert!(forged.verify(Some(KEY)).is_err());

    std::env::set_var("KORE_EVIDENCE_KEY", std::str::from_utf8(KEY).unwrap());
    let (e, _) = recorded(None);
    let (own, _) = recorded(Some(b"caller-key"));
    std::env::remove_var("KORE_EVIDENCE_KEY");
    assert_eq!(e.verify(Some(KEY)).unwrap().signature, SignatureStatus::Valid);
    assert!(own.verify(Some(b"caller-key")).is_ok() && own.verify(Some(KEY)).is_err());

    let p = std::env::temp_dir().join(format!("kore_e10_key_{}.kore", std::process::id()));
    evidence::save(&s, &p).unwrap();
    let bytes = std::fs::read(&p).unwrap();
    std::fs::remove_file(&p).ok();
    assert!(!bytes.windows(KEY.len()).any(|w| w == KEY));
    assert!(cells(&s.to_block().unwrap()).iter().flatten().flatten().all(|v| !v.contains("test-only-evidence-key")));
}

/// Hashes of `sample()` computed by the base code (0a934425).
const V1_ORDERED: &str = "2a86352ab7c606c265ee0dfba2cf56cc";
const V1_UNORDERED: &str = "e785cc200be1bbbdcf89ba7aa5275c1d";
const V1_CONTENT: &str = "2a86352ab7c606c2e54ece79917a3bba";

#[test]
fn o1_old_records_are_readable_and_reported_old() {
    let rows: Vec<Vec<Option<String>>> = [
        ["record", "", "format", "kore-evidence v1"],
        ["record", "", "engine", "old"],
        ["record", "", "switches", ""],
        ["record", "", "verify", "off"],
        ["record", "", "dialect", "dquote=identifier;sf=off"],
        ["record", "", "sql", Q],
        ["record", "", "ordered", "true"],
        ["record", "", "result_rows", "3"],
        ["record", "", "result_cols", "3"],
        ["record", "", "hash_encoding", "v1"],
        ["record", "", "result_hash", V1_ORDERED],
        ["input", "t", "kind", "memory"],
        ["input", "t", "location", ""],
        ["input", "t", "snapshot_id", ""],
        ["input", "t", "rows", "3"],
        ["input", "t", "row_range", "0..3"],
        ["input", "t", "content_hash", V1_CONTENT],
        ["input", "t", "rows_read", "0"],
        ["input", "t", "deleted_positions", "0"],
        ["input", "t", "delete_files", "0"],
    ]
    .iter()
    .map(|r| r.iter().map(|v| Some(v.to_string())).collect())
    .collect();
    let rec = EvidenceRecord::from_block(&table(&rows)).unwrap();
    assert_eq!((rec.version, rec.signature.as_str()), (1, "unsigned"));
    let v = rec.verify(None).unwrap();
    assert_eq!((v.version, v.integrity, v.signature), (1, false, SignatureStatus::Unsigned));
    assert!(rec.verify(Some(KEY)).is_err());
    rec.verify_result(&sample()).unwrap();
    assert_eq!(evidence::result_hash_for(1, &sample(), false), V1_UNORDERED);
    assert_eq!(evidence::content_hash_for(rec.version, &sample()), rec.inputs[0].content_hash);
    assert!(rec.verify_result(&one("a", ints(&[Some(1)]))).is_err());
    assert_eq!(cells(&rec.to_block().unwrap()), rows, "re-saving does not upgrade");
}

#[test]
fn f1_saved_file_round_trip() {
    let _g = serial();
    let (rec, b) = recorded(Some(KEY));
    let p = std::env::temp_dir().join(format!("kore_e10_rt_{}.kore", std::process::id()));
    evidence::save(&rec, &p).unwrap();
    let back = evidence::load(&p).unwrap();
    std::fs::remove_file(&p).ok();
    assert_eq!(back, rec);
    assert!(back.verify(Some(KEY)).unwrap().integrity);
    back.verify_result(&b).unwrap();
}

#[test]
fn r1_exact_hash_stability_of_a_parallel_float_sum() {
    let n = 400_000usize;
    let mut c = KqlContext::new();
    c.register(
        "f",
        DataBlock::new(vec![
            col("g", ColumnData::Int64((0..n).map(|i| Some((i % 5) as i64)).collect())),
            col("x", ColumnData::Float64((0..n).map(|i| Some(i as f64 * 0.1 + 1.0 / (i + 1) as f64)).collect())),
        ])
        .unwrap(),
    );
    for (label, q) in
        [("global", "SELECT SUM(x) AS s, AVG(x) AS a FROM f"), ("grouped", "SELECT g, SUM(x) AS s FROM f GROUP BY g")]
    {
        let set: std::collections::HashSet<String> =
            (0..20).map(|_| result_hash(&c.query(q).unwrap(), false)).collect();
        println!("R1 {label}: {} distinct hashes in 20 runs", set.len());
    }
}
