//! Engine sync 2026-12-10 (docs/engine_sync_2026-12-10.md): `.kore` files and brain query results written
//! ONCE with the old engine (brain-engine-sync before the copy of master-kore-engine) by the ignored
//! generator below, then checked with the synced engine:
//!   KORE_GEN_ENGINE_SYNC=<new dir> cargo test -p kore-self --release --offline gen_engine_sync_fixtures -- --ignored
//! `engine_sync.expect` pins the file hashes, the value digest of every file as kore-store reads it, and the
//! rendered result (`versioned::sql::block_strings`, the World T digest form, plus column types) of every query
//! on the table read back from the old file and on the old-written logs of `tests/fixtures_dev/kore-self`.
//! Never re-pin to hide an engine change: a difference is explained in the doc first.

use crate::versioned::{run_readonly_sql, AsOf, VersionedLog};
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::executor::KqlContext;
use kore_store::{rowgroups, CompactOptions, DictSet, KoreReader, KoreWriter};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

#[path = "../tests/common/dev_data.rs"]
#[allow(dead_code)]
mod dev_data;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures_engine_sync")
}

/// Deterministic table: the shapes brain SQL meets (ids, a low-cardinality text, a high-cardinality text,
/// doubles with NULL / -0.0 / 0.0 / negatives / decimals, nullable ints, bools).
fn table() -> DataBlock {
    let n = 2_000i64;
    let groups = ["alpha", "beta", "gamma", "delta", "eps"];
    let id = (0..n).map(Some).collect();
    let g = (0..n).map(|k| if k % 17 == 0 { None } else { Some(groups[(k * 7 % 5) as usize].to_string()) }).collect();
    let h = (0..n).map(|k| Some(format!("k{}_{}", k * 37 % 1009, k % 3))).collect();
    let x = (0..n)
        .map(|k| match k % 23 {
            0 => None,
            1 => Some(-0.0),
            2 => Some(0.0),
            _ => Some(((k * 131 % 997) as f64 - 400.0) / 8.0),
        })
        .collect();
    let m = (0..n).map(|k| if k % 11 == 0 { None } else { Some(k * 13 % 101 - 20) }).collect();
    let b = (0..n).map(|k| if k % 29 == 0 { None } else { Some(k % 3 == 0) }).collect();
    DataBlock::new(vec![
        Column::int64("id", id),
        Column::str_col("g", g),
        Column::str_col("h", h),
        Column::float64("x", x),
        Column::int64("n", m),
        Column::bool_col("b", b),
    ])
    .unwrap()
}

const TABLE_QUERIES: &[&str] = &[
    "SELECT COUNT(*) AS c, COUNT(x) AS cx, SUM(x) AS s, AVG(x) AS a, MIN(x) AS lo, MAX(x) AS hi FROM t",
    "SELECT g, COUNT(*) AS c, SUM(n) AS s FROM t GROUP BY g ORDER BY g",
    "SELECT g, AVG(x) AS a FROM t WHERE n > 10 GROUP BY g ORDER BY a DESC LIMIT 3",
    "SELECT id, x FROM t ORDER BY x DESC, id LIMIT 10",
    "SELECT id, x FROM t ORDER BY x, id LIMIT 5 OFFSET 3",
    "SELECT id, x FROM t WHERE x = 0 ORDER BY id LIMIT 6",
    "SELECT COUNT(DISTINCT g) AS d FROM t",
    "SELECT id, LAG(x) OVER (ORDER BY id) AS p FROM t WHERE id < 8 ORDER BY id",
    "SELECT h FROM t WHERE h LIKE 'k1%' ORDER BY h LIMIT 5",
    "SELECT CASE WHEN x > 0 THEN 'pos' ELSE 'other' END AS s, COUNT(*) AS c FROM t GROUP BY s ORDER BY s",
    "SELECT b, COUNT(*) AS c FROM t GROUP BY b ORDER BY b",
    "SELECT id FROM t WHERE g IS NULL ORDER BY id LIMIT 5",
    "SELECT g, MAX(h) AS m, MIN(n) AS lo FROM t GROUP BY g ORDER BY g",
    "SELECT * FROM t WHERE id IN (1, 2, 3) ORDER BY id",
    "SELECT g, COUNT(*) AS c FROM t GROUP BY g ORDER BY c DESC, g LIMIT 2",
    "SELECT SUM(n) AS s, AVG(n) AS a FROM t WHERE b = true",
    "SELECT id, n FROM t WHERE n IS NOT NULL ORDER BY n DESC, id LIMIT 4",
];

const LOG_QUERIES: &[&str] = &[
    "SELECT COUNT(*) AS c FROM events",
    "SELECT kind, COUNT(*) AS c FROM events GROUP BY kind ORDER BY kind",
    "SELECT occurred_at, COUNT(*) AS c FROM events GROUP BY occurred_at ORDER BY occurred_at LIMIT 5",
    "SELECT key, stance, confidence FROM beliefs_current ORDER BY key",
    "SELECT COUNT(*) AS c FROM revisions",
    "SELECT question_id FROM predictions ORDER BY question_id",
    "SELECT actual, COUNT(*) AS c FROM outcomes GROUP BY actual ORDER BY actual",
];

fn type_name(d: &ColumnData) -> &'static str {
    match d {
        ColumnData::Int64(_) => "int",
        ColumnData::Float64(_) => "float",
        ColumnData::Bool(_) => "bool",
        ColumnData::Str(_) | ColumnData::StrDict { .. } => "text",
    }
}

fn render(r: Result<DataBlock, String>) -> String {
    match r {
        Err(_) => "error\n".into(),
        Ok(b) => {
            let mut s = b.columns.iter().map(|c| format!("{}:{}", c.name, type_name(&c.data))).collect::<Vec<_>>().join(" | ");
            s.push('\n');
            for row in crate::versioned::sql::block_strings(&b) {
                s += &row.join(" | ");
                s.push('\n');
            }
            s
        }
    }
}

fn sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn files() -> [(&'static str, fn(&DataBlock) -> Vec<u8>); 3] {
    [
        ("t_default.kore", |b| KoreWriter::to_bytes(b)),
        ("t_v4.kore", |b| KoreWriter::to_bytes_compact(b, &CompactOptions::new()).unwrap()),
        ("t_rg256.kore", |b| rowgroups::write(b, 256).unwrap()),
    ]
}

fn read_any(bytes: &[u8]) -> DataBlock {
    if rowgroups::is_row_group_file(bytes) {
        rowgroups::read(bytes, None, None).unwrap()
    } else {
        KoreReader::from_bytes_with_dicts(bytes, &DictSet::new()).unwrap()
    }
}

/// What the current code reads and answers from the files in `dir` and the old-written logs.
fn describe(dir: &Path) -> String {
    let mut out = String::new();
    let mut base: Option<DataBlock> = None;
    for (name, _) in files() {
        let bytes = fs::read(dir.join(name)).unwrap();
        let b = read_any(&bytes);
        out += &format!("== file {name} sha256 {}\n{}", sha(&bytes), dev_data::digest(&b));
        if base.is_none() {
            base = Some(b);
        }
    }
    let t = base.unwrap();
    let mut ctx = KqlContext::new();
    ctx.register("t", t);
    for q in TABLE_QUERIES {
        out += &format!("== query {q}\n{}", render(ctx.query(q).map_err(|e| e.to_string())));
    }
    let logs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures_dev").join("kore-self");
    for name in ["vlog_v5", "vlog_v4"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(name);
        copy_tree(&logs.join(name), &root);
        let l = VersionedLog::open(&root, "tester").unwrap();
        for (label, snap) in [("latest", l.open_latest()), ("v10", l.open_at(AsOf::Version(10)).unwrap())] {
            for q in LOG_QUERIES {
                out += &format!("== log {name} {label} {q}\n{}", render(run_readonly_sql(&snap, q).map_err(|e| e.to_string())));
            }
        }
    }
    out
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        let q = to.join(e.file_name());
        if p.is_dir() {
            copy_tree(&p, &q);
        } else {
            fs::copy(&p, &q).unwrap();
        }
    }
}

#[test]
#[ignore]
fn gen_engine_sync_fixtures() {
    let Ok(dir) = std::env::var("KORE_GEN_ENGINE_SYNC") else { return };
    let root = PathBuf::from(dir);
    assert!(!root.exists(), "{} exists", root.display());
    fs::create_dir_all(&root).unwrap();
    let t = table();
    for (name, w) in files() {
        let bytes = w(&t);
        dev_data::same_values(&t, &read_any(&bytes)).unwrap();
        fs::write(root.join(name), bytes).unwrap();
    }
    fs::write(root.join("engine_sync.expect"), describe(&root)).unwrap();
}

/// Files written by the old engine read the same, and every brain query gives the same rendered answer.
#[test]
fn old_engine_files_and_query_results_are_unchanged() {
    let dir = fixture_dir();
    let want = fs::read_to_string(dir.join("engine_sync.expect")).unwrap().replace("\r\n", "\n");
    let got = describe(&dir);
    if got != want {
        for (a, b) in want.lines().zip(got.lines()) {
            assert_eq!(a, b, "first difference against engine_sync.expect");
        }
        panic!("engine_sync.expect: {} lines pinned, {} now", want.lines().count(), got.lines().count());
    }
}

/// The current writer writes the bytes the old engine wrote for the same table.
#[test]
fn current_writer_gives_the_old_bytes() {
    let dir = fixture_dir();
    let t = table();
    for (name, w) in files() {
        assert_eq!(sha(&w(&t)), sha(&fs::read(dir.join(name)).unwrap()), "{name}");
    }
}
