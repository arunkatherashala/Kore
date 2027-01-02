//! Page-index reads, bloom filters and the prefix-cache footer read (docs/PAGE_INDEX.md).
use super::*;
use std::sync::{Arc, Mutex};

use arrow_array::{ArrayRef, Date32Array, Float64Array, Int64Array, RecordBatch, StringArray};
use kore_core::{ColumnData, DataBlock};
use kore_object_store::{LocalStore, ObjectStore};
use kore_sql::KqlContext;

use crate::scan::{scan_parquet_prefix, PrefixScan, PrefixScanReport};

/// The switches are process-wide: tests that turn them off run one at a time.
static SWITCH: Mutex<()> = Mutex::new(());

const KEYS: i64 = 1500;
const DAYS: i32 = 24;
const DAY0: i32 = 20_089; // 2025-01-01

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    KeyDay,
    DayKey,
}

type Row = (i64, i32, Option<f64>, String, String);

/// Table rows: key (1000 + 3k), day, v (NULL every 37th), tag, note.
fn rows(layout: Layout) -> Vec<Row> {
    let mut v = Vec::with_capacity((KEYS * DAYS as i64) as usize);
    for k in 0..KEYS {
        for d in 0..DAYS {
            let i = k * DAYS as i64 + d as i64;
            v.push((
                1000 + k * 3,
                DAY0 + d,
                if i % 37 == 5 { None } else { Some((i % 1000) as f64 / 7.0) },
                format!("T{:02}", (k * 7 + d as i64) % 40),
                format!("n{:08x}", (i * 2_654_435_761) & 0xffff_ffff),
            ));
        }
    }
    if layout == Layout::DayKey {
        v.sort_by_key(|r| (r.1, r.0));
    }
    v
}

/// Write `rows` as `files` objects under a fresh directory: row groups of `rg` rows, pages of at most `page` rows.
fn write(
    tag: &str,
    rows: &[Row],
    files: usize,
    rg: usize,
    page: usize,
    page_index: bool,
    bloom: bool,
) -> std::path::PathBuf {
    use parquet::file::properties::{EnabledStatistics, WriterProperties};
    let dir = std::env::temp_dir().join(format!("kore_pidx_{tag}_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let per = rows.len().div_ceil(files);
    for (fi, chunk) in rows.chunks(per).enumerate() {
        let cols: Vec<(&str, ArrayRef)> = vec![
            ("key", Arc::new(Int64Array::from(chunk.iter().map(|r| r.0).collect::<Vec<_>>()))),
            ("d", Arc::new(Date32Array::from(chunk.iter().map(|r| r.1).collect::<Vec<_>>()))),
            ("v", Arc::new(Float64Array::from(chunk.iter().map(|r| r.2).collect::<Vec<_>>()))),
            ("tag", Arc::new(StringArray::from(chunk.iter().map(|r| r.3.clone()).collect::<Vec<_>>()))),
            ("note", Arc::new(StringArray::from(chunk.iter().map(|r| r.4.clone()).collect::<Vec<_>>()))),
        ];
        let b = RecordBatch::try_from_iter(cols).unwrap();
        let mut p = WriterProperties::builder()
            .set_max_row_group_row_count(Some(rg))
            .set_data_page_row_count_limit(page)
            .set_write_batch_size(page.min(1024))
            .set_column_dictionary_enabled("note".into(), false);
        if !page_index {
            p = p.set_statistics_enabled(EnabledStatistics::Chunk).set_offset_index_disabled(true);
        }
        if bloom {
            p = p.set_column_bloom_filter_enabled("key".into(), true);
        }
        let f = std::fs::File::create(dir.join(format!("part-{fi:03}.parquet"))).unwrap();
        let mut w = parquet::arrow::ArrowWriter::try_new(f, b.schema(), Some(p.build())).unwrap();
        w.write(&b).unwrap();
        w.close().unwrap();
    }
    dir
}

fn cell(c: &ColumnData, r: usize) -> String {
    match c {
        ColumnData::Int64(v) => format!("{:?}", v[r]),
        ColumnData::Float64(v) => format!("{:?}", v[r].map(f64::to_bits)),
        ColumnData::Bool(v) => format!("{:?}", v[r]),
        ColumnData::Str(v) => format!("{:?}", v[r]),
        ColumnData::StrDict { codes, dict } => format!("{:?}", dict.get(codes[r] as usize)),
    }
}

fn row_set(b: &DataBlock) -> Vec<String> {
    let mut v: Vec<String> =
        (0..b.num_rows).map(|r| b.columns.iter().map(|c| cell(&c.data, r)).collect::<Vec<_>>().join("|")).collect();
    v.sort();
    v
}

fn files_of(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "parquet"))
        .collect();
    files.sort();
    files
}

fn reference(dir: &std::path::Path, filter: &str) -> Vec<String> {
    let all =
        DataBlock::concat(files_of(dir).iter().map(|p| kore_parquet::ParquetReader::new(p).read().unwrap()).collect())
            .unwrap();
    let mut ctx = KqlContext::new();
    ctx.register("t", all);
    row_set(&kore_sql::query(&format!("SELECT key, d, v, tag, note FROM t WHERE {filter}"), &ctx).unwrap())
}

fn cols5() -> Option<Vec<String>> {
    Some(["key", "d", "v", "tag", "note"].iter().map(|s| s.to_string()).collect())
}

fn scan(dir: &std::path::Path, filter: &str, pages: bool) -> (DataBlock, PrefixScanReport) {
    set_no_page_index(!pages);
    let o = PrefixScan {
        filter: Some(filter.into()),
        threads: 3,
        columns: cols5(),
        tail_guess: 4096,
        ..Default::default()
    };
    let r = scan_parquet_prefix(Arc::new(LocalStore::new(dir)), "", &o).unwrap();
    set_no_page_index(false);
    r
}

fn big_in(n: usize, step: i64) -> String {
    (0..n as i64).map(|i| (1000 + i * step).to_string()).collect::<Vec<_>>().join(", ")
}

fn filters() -> Vec<String> {
    vec![
        "key = 1600".into(),
        "key = 1600 AND d BETWEEN DATE '2025-01-05' AND DATE '2025-01-09'".into(),
        "key = 1001".into(), // between keys: no row
        "key IN (1000, 2500, 5497, 99999)".into(),
        format!("key IN ({})", big_in(1000, 5)),
        format!("key IN ({})", big_in(5000, 1)),
        "d = DATE '2025-01-07' AND key < 1300".into(),
        "d >= '2025-01-20' AND key > 5400".into(),
        "v IS NULL AND key BETWEEN 2000 AND 2300".into(),
        "key = 3001 OR tag = 'T07' AND key < 1100".into(),
        "tag = 'T13' AND key BETWEEN 1030 AND 1090".into(),
        "key > 5480".into(),
        "key < 1010 OR key > 5490".into(),
        "v > 100.0 AND key = 4000".into(),
        "note = 'n00000000'".into(),
        "key = 4200 AND v IS NOT NULL".into(),
    ]
}

#[test]
fn test_p1_page_reads_equal_full_reads_and_fetch_less() {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    for (tag, layout) in [("kd", Layout::KeyDay), ("dk", Layout::DayKey)] {
        let dir = write(tag, &rows(layout), 3, 4000, 100, true, false);
        for f in filters() {
            let (on, ron) = scan(&dir, &f, true);
            let (off, roff) = scan(&dir, &f, false);
            let want = reference(&dir, &f);
            assert_eq!(row_set(&on), want, "{tag} pages on: {f}");
            assert_eq!(row_set(&off), want, "{tag} pages off: {f}");
            assert!(
                ron.bytes_fetched <= roff.bytes_fetched + 64 * 1024,
                "{tag} {f}: on {} off {}",
                ron.bytes_fetched,
                roff.bytes_fetched
            );
            if f == "key = 1600" || f.starts_with("key = 1600 AND") {
                assert!(ron.bytes_fetched * 5 < roff.bytes_fetched * 3, "{tag} {f}: on {ron:?} off {roff:?}");
                assert!(ron.rows_read < roff.rows_read, "{tag} {f}: {ron:?} {roff:?}");
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn test_p2_no_page_index_reads_as_before() {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let dir = write("nopi", &rows(Layout::DayKey), 2, 4000, 100, false, false);
    for f in [
        "key = 1600".to_string(),
        "key = 1600 AND d BETWEEN DATE '2025-01-05' AND DATE '2025-01-09'".into(),
        format!("key IN ({})", big_in(1000, 5)),
    ] {
        let (on, ron) = scan(&dir, &f, true);
        let (off, roff) = scan(&dir, &f, false);
        assert_eq!(row_set(&on), reference(&dir, &f), "{f}");
        assert_eq!(row_set(&on), row_set(&off), "{f}");
        assert_eq!(
            (ron.bytes_fetched, ron.requests, ron.rows_read),
            (roff.bytes_fetched, roff.requests, roff.rows_read),
            "{f}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Iceberg-style objects: position deletes (absolute positions) with the page selection and the probe.
#[test]
fn test_p3_deleted_positions_with_page_selection() {
    use crate::scan::{scan_objects_ext, Fill, ObjExtra, OutField};
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let all = rows(Layout::DayKey);
    let dir = write("del", &all, 2, 4000, 100, true, false);
    let store: Arc<dyn ObjectStore> = Arc::new(LocalStore::new(&dir));
    let mut listed: Vec<_> = store.list("").unwrap().into_iter().filter(|o| o.path.ends_with(".parquet")).collect();
    listed.sort_by(|a, b| a.path.cmp(&b.path));
    let per = all.len().div_ceil(2);
    let fields = Arc::new(
        ["key", "d", "v", "tag", "note"]
            .iter()
            .map(|n| OutField {
                name: n.to_string(),
                id: None,
                null: if *n == "key" {
                    Fill::NullInt
                } else if *n == "v" {
                    Fill::NullFloat
                } else {
                    Fill::NullText
                },
            })
            .collect::<Vec<_>>(),
    );
    // positions deleted: every 3rd row of keys 1600 / 4000, every row of key 1603, every 101st row
    let mut dels: Vec<Vec<u64>> = vec![Vec::new(), Vec::new()];
    for (i, r) in all.iter().enumerate() {
        let (fi, pos) = (i / per, (i % per) as u64);
        if (r.0 == 1600 || r.0 == 4000) && pos % 3 == 0 || r.0 == 1603 || pos % 101 == 7 {
            dels[fi].push(pos);
        }
    }
    let deleted: std::collections::HashSet<(usize, u64)> =
        dels.iter().enumerate().flat_map(|(f, v)| v.iter().map(move |p| (f, *p))).collect();
    let full =
        DataBlock::concat(files_of(&dir).iter().map(|p| kore_parquet::ParquetReader::new(p).read().unwrap()).collect())
            .unwrap();
    let live: Vec<usize> = (0..all.len()).filter(|&i| !deleted.contains(&(i / per, (i % per) as u64))).collect();
    let mut ctx = KqlContext::new();
    ctx.register("t", full.select_rows(&live));
    for f in [
        "key = 1600",
        "key IN (1600, 1603, 4000)",
        "key = 1603 AND d = DATE '2025-01-03'",
        "d = DATE '2025-01-02' AND key < 1100",
    ] {
        let want = row_set(&kore_sql::query(&format!("SELECT key, d, v, tag, note FROM t WHERE {f}"), &ctx).unwrap());
        assert!(!want.is_empty() || f.contains("1603 AND"), "{f}");
        for pages in [true, false] {
            for probe in [true, false] {
                set_no_page_index(!pages);
                let work = listed.iter().map(|o| (o.path.clone(), o.size_bytes as u64, None)).collect();
                let extras: Vec<ObjExtra> = dels
                    .iter()
                    .map(|d| ObjExtra { fields: fields.clone(), consts: vec![], deleted: Some(Arc::new(d.clone())) })
                    .collect();
                let o =
                    PrefixScan { filter: Some(f.into()), probe, threads: 2, columns: cols5(), ..Default::default() };
                let res = scan_objects_ext(store.clone(), &[], work, Some(&extras), &o, PrefixScanReport::default());
                set_no_page_index(false);
                let (b, _) = res.unwrap();
                assert_eq!(row_set(&b), want, "{f} pages {pages} probe {probe}");
            }
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn test_p4_bloom_filters_skip_row_groups_without_the_key() {
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    // keys are 1000 + 3k: a key between them is inside every group's min/max in the (day, key) layout
    let dir = write("bloom", &rows(Layout::DayKey), 2, 4000, 4000, false, true);
    for f in ["key = 1601", "key IN (1601, 2003)", "key = 1601 OR key = 1603", "key = 1600"] {
        set_no_bloom(true);
        let (off, roff) = scan(&dir, f, true);
        set_no_bloom(false);
        let (on, ron) = scan(&dir, f, true);
        let want = reference(&dir, f);
        assert_eq!(row_set(&on), want, "{f}");
        assert_eq!(row_set(&off), want, "{f}");
        if f == "key = 1600" || f.contains("1603") {
            assert!(ron.row_groups_read > 0, "{f}");
        } else {
            assert_eq!(ron.row_groups_read, 0, "{f}: {ron:?}");
            assert!(roff.row_groups_read > 0 && ron.bytes_fetched < roff.bytes_fetched, "{f}: {ron:?} {roff:?}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn test_p5_compiled_in_lists_equal_the_prover() {
    let q = |w: &str| {
        kore_sql::parse_query(&format!("SELECT * FROM t WHERE {w}")).unwrap().body.unwrap().where_clause.unwrap()
    };
    let int_lists = [big_in(50, 7), "5, 3, 3, 9, 11, 2, 40, 41, 1000".into(), "-5, -3, 0, 2, 4, 6, 8, 10".into()];
    let txt = "'b', 'd', 'a', 'zz', 'm', 'q', 'aa', 'c'";
    for (lo, hi) in [(0i64, 1), (3, 3), (4, 4), (1000, 1340), (1001, 1006), (-10, -6), (12, 39), (2000, 3000)] {
        for l in &int_lists {
            let w = q(&format!("x IN ({l})"));
            for nulls in [Some(0u64), Some(10), None] {
                let st = |_: &str| Some(ColStats { domain: Some(Domain::Int { lo, hi }), nulls, rows: 10 });
                assert_eq!(eval(&compile(&w), &st), may_match(&w, &st), "{l} [{lo},{hi}] {nulls:?}");
                let fl = |_: &str| {
                    Some(ColStats {
                        domain: Some(Domain::Float { lo: lo as f64, hi: hi as f64, nan_free: false }),
                        nulls,
                        rows: 10,
                    })
                };
                assert_eq!(eval(&compile(&w), &fl), may_match(&w, &fl));
            }
        }
    }
    for (lo, hi) in [("a", "a"), ("ab", "az"), ("b", "c"), ("e", "l"), ("zz", "zzz"), ("0", "1")] {
        let w = q(&format!("x IN ({txt})"));
        let st = |_: &str| {
            Some(ColStats {
                domain: Some(Domain::Text { lo: lo.into(), hi: hi.into(), inst: None }),
                nulls: None,
                rows: 10,
            })
        };
        assert_eq!(eval(&compile(&w), &st), may_match(&w, &st), "[{lo},{hi}]");
    }
    let w = q(&format!("x IN ({}) AND y = 3 OR z > 4", big_in(20, 1)));
    let st = |c: &str| {
        Some(ColStats {
            domain: Some(Domain::Int { lo: if c == "x" { 0 } else { 5 }, hi: 9 }),
            nulls: Some(0),
            rows: 10,
        })
    };
    assert_eq!(eval(&compile(&w), &st), may_match(&w, &st));
}

/// The prefix cache: an object whose row groups are all ruled out by its footer is not downloaded whole.
#[test]
fn test_p6_cache_does_not_download_objects_ruled_out_by_their_footer() {
    use kore_object_store::ObjectMeta;
    struct Timed(LocalStore);
    impl ObjectStore for Timed {
        fn store_name(&self) -> &str {
            "timed"
        }
        fn put(&self, p: &str, d: &[u8]) -> Result<(), kore_core::KoreError> {
            self.0.put(p, d)
        }
        fn get(&self, p: &str) -> Result<Vec<u8>, kore_core::KoreError> {
            self.0.get(p)
        }
        fn get_range(&self, p: &str, s: u64, l: usize) -> Result<Vec<u8>, kore_core::KoreError> {
            self.0.get_range(p, s, l)
        }
        fn object_size(&self, p: &str) -> Result<u64, kore_core::KoreError> {
            self.0.object_size(p)
        }
        fn delete(&self, p: &str) -> Result<(), kore_core::KoreError> {
            self.0.delete(p)
        }
        fn list(&self, p: &str) -> Result<Vec<ObjectMeta>, kore_core::KoreError> {
            Ok(self
                .0
                .list(p)?
                .into_iter()
                .map(|mut o| {
                    o.modified = Some(7);
                    o
                })
                .collect())
        }
    }
    let _g = SWITCH.lock().unwrap_or_else(|e| e.into_inner());
    let dir = write("cache", &rows(Layout::KeyDay), 4, 4000, 1000, true, false);
    let cache = std::env::temp_dir().join(format!("kore_pidx_cachedir_{}", std::process::id()));
    std::fs::remove_dir_all(&cache).ok();
    let sizes: Vec<u64> = files_of(&dir).iter().map(|p| std::fs::metadata(p).unwrap().len()).collect();
    assert!(sizes.iter().all(|&s| s > 64 * 1024), "objects must be larger than the footer read: {sizes:?}");
    let total: u64 = sizes.iter().sum();
    let store = Arc::new(Timed(LocalStore::new(&dir)));
    let f = "key = 1600"; // in the first object only (objects hold key ranges)
    let o =
        PrefixScan { filter: Some(f.into()), cache_dir: Some(cache.clone()), columns: cols5(), ..Default::default() };
    let (a, r1) = scan_parquet_prefix(store.clone(), "", &o).unwrap();
    assert_eq!(r1.cache_writes, 1, "{r1:?}");
    assert!(r1.bytes_fetched < sizes[0] + total / 4, "{r1:?} of {sizes:?}");
    let (b, r2) = scan_parquet_prefix(store.clone(), "", &o).unwrap();
    assert_eq!((r2.cache_hits, r2.cache_writes), (1, 0), "{r2:?}");
    assert!(r2.bytes_fetched < r1.bytes_fetched, "{r2:?}");
    let want = reference(&dir, f);
    assert_eq!(row_set(&a), want);
    assert_eq!(row_set(&b), want);
    std::fs::remove_dir_all(&cache).ok();
    std::fs::remove_dir_all(&dir).ok();
}
