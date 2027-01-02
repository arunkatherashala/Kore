// Tests for pushdown.rs. A LocalStore rooted at a temp dir stands in for S3;
// nothing here touches the network.
use super::*;
use kore_core::ColumnData;
use kore_object_store::{LocalStore, ObjectMeta};
use std::sync::atomic::{AtomicU64, Ordering};

/// Counts every byte and request that leaves the store.
struct CountingStore {
    inner: LocalStore,
    bytes: AtomicU64,
    requests: AtomicU64,
}
impl CountingStore {
    fn new(root: &std::path::Path) -> Self {
        Self { inner: LocalStore::new(root), bytes: AtomicU64::new(0), requests: AtomicU64::new(0) }
    }
    fn take(&self) -> (u64, u64) {
        (self.bytes.swap(0, Ordering::SeqCst), self.requests.swap(0, Ordering::SeqCst))
    }
}
impl ObjectStore for CountingStore {
    fn put(&self, p: &str, d: &[u8]) -> Result<(), KoreError> {
        self.inner.put(p, d)
    }
    fn get(&self, p: &str) -> Result<Vec<u8>, KoreError> {
        let v = self.inner.get(p)?;
        self.bytes.fetch_add(v.len() as u64, Ordering::SeqCst);
        self.requests.fetch_add(1, Ordering::SeqCst);
        Ok(v)
    }
    fn get_range(&self, p: &str, s: u64, l: usize) -> Result<Vec<u8>, KoreError> {
        let v = self.inner.get_range(p, s, l)?;
        self.bytes.fetch_add(v.len() as u64, Ordering::SeqCst);
        self.requests.fetch_add(1, Ordering::SeqCst);
        Ok(v)
    }
    fn object_size(&self, p: &str) -> Result<u64, KoreError> {
        self.inner.object_size(p)
    }
    fn delete(&self, p: &str) -> Result<(), KoreError> {
        self.inner.delete(p)
    }
    fn list(&self, p: &str) -> Result<Vec<ObjectMeta>, KoreError> {
        self.inner.list(p)
    }
    fn store_name(&self) -> &str {
        "counting"
    }
}

/// Fact table `t`: 100 rows, 4 row groups of 25; `qty` = row index, so the
/// row groups have disjoint qty ranges [0,24] [25,49] [50,74] [75,99].
fn write_fact(path: &std::path::Path) {
    use arrow_array::{ArrayRef, Float64Array, Int32Array, Int64Array, RecordBatch, StringArray};
    let n = 100usize;
    let id: Int64Array = (0..n as i64).map(|i| if i % 17 == 3 { None } else { Some(i) }).collect();
    let qty: Int32Array = (0..n as i32).map(Some).collect();
    let amt: Float64Array = (0..n).map(|i| if i % 7 == 2 { None } else { Some(i as f64 * 0.5) }).collect();
    let grp: StringArray = (0..n).map(|i| if i % 19 == 5 { None } else { Some(["a", "b", "c", "d"][i % 4]) }).collect();
    let camel: Int64Array = (0..n as i64).map(|i| Some((i * 7) % 13)).collect();
    let note: StringArray = (0..n).map(|i| Some(format!("note-{i}-{}", "x".repeat(40 + i % 9)))).collect();
    let cols: Vec<(&str, ArrayRef)> = vec![
        ("id", Arc::new(id)),
        ("qty", Arc::new(qty)),
        ("amt", Arc::new(amt)),
        ("grp", Arc::new(grp)),
        ("CamelCol", Arc::new(camel)),
        ("note", Arc::new(note)),
    ];
    write_batch(path, RecordBatch::try_from_iter(cols).unwrap(), 25);
}

/// Dimension table `d`: 5 rows, 1 row group.
fn write_dim(path: &std::path::Path) {
    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    let grp: StringArray = vec![Some("a"), Some("b"), Some("c"), Some("e"), None].into_iter().collect();
    let label: StringArray =
        vec![Some("alpha"), Some("beta"), Some("gamma"), Some("eps"), Some("none")].into_iter().collect();
    let weight: Int64Array = vec![Some(1), Some(2), None, Some(4), Some(5)].into_iter().collect();
    let cols: Vec<(&str, ArrayRef)> =
        vec![("grp", Arc::new(grp)), ("label", Arc::new(label)), ("weight", Arc::new(weight))];
    write_batch(path, RecordBatch::try_from_iter(cols).unwrap(), 1024);
}

fn write_batch(path: &std::path::Path, b: arrow_array::RecordBatch, rg_rows: usize) {
    let props =
        parquet::file::properties::WriterProperties::builder().set_max_row_group_row_count(Some(rg_rows)).build();
    let f = std::fs::File::create(path).unwrap();
    let mut w = parquet::arrow::ArrowWriter::try_new(f, b.schema(), Some(props)).unwrap();
    w.write(&b).unwrap();
    w.close().unwrap();
}

fn bucket(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kore_pushdown_{tag}"));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    write_fact(&dir.join("t.parquet"));
    write_dim(&dir.join("d.parquet"));
    dir
}

struct Fixture {
    dir: std::path::PathBuf,
    store: Arc<CountingStore>,
    push: PushdownContext,
    before: KqlContext,
}

/// `push`: lazy `t` and `d` + eager `e`. `before`: the old way, whole objects
/// loaded through the store and registered.
fn fixture(tag: &str) -> Fixture {
    let dir = bucket(tag);
    let store = Arc::new(CountingStore::new(&dir));
    let eager = DataBlock {
        num_rows: 3,
        columns: vec![
            kore_core::Column {
                name: "grp".into(),
                data: ColumnData::Str(vec![Some("a".into()), Some("b".into()), Some("z".into())]),
            },
            kore_core::Column { name: "bonus".into(), data: ColumnData::Int64(vec![Some(10), Some(20), Some(30)]) },
        ],
    };
    let mut before = KqlContext::new();
    before.register("t", crate::cloud::load_from_url_with_store("s3://bkt/t.parquet", store.as_ref()).unwrap());
    before.register("d", crate::cloud::load_from_url_with_store("s3://bkt/d.parquet", store.as_ref()).unwrap());
    before.register("e", eager.clone());
    let mut base = KqlContext::new();
    base.register("e", eager);
    let mut push = PushdownContext::with_base(base);
    push.register_url("t", "s3://bkt/t.parquet", store.clone()).unwrap();
    push.register_url("d", "s3://bkt/d.parquet", store.clone()).unwrap();
    store.take();
    Fixture { dir, store, push, before }
}

fn row_strings(b: &DataBlock) -> Vec<String> {
    (0..b.num_rows)
        .map(|r| {
            let one = b.select_rows(&[r]);
            one.columns
                .iter()
                .map(|c| match &c.data {
                    ColumnData::Float64(v) => format!("F{:?}", v[0].map(f64::to_bits)),
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

fn assert_same_result(a: &DataBlock, b: &DataBlock, ordered: bool, sql: &str) {
    let na: Vec<&str> = a.columns.iter().map(|c| c.name.as_str()).collect();
    let nb: Vec<&str> = b.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(na, nb, "column names: {sql}");
    assert_eq!(a.num_rows, b.num_rows, "rows: {sql}");
    let (mut ra, mut rb) = (row_strings(a), row_strings(b));
    if !ordered {
        ra.sort();
        rb.sort();
    }
    assert_eq!(ra, rb, "values: {sql}");
}

/// (sql, ordered)
const P1_QUERIES: &[(&str, bool)] = &[
    ("SELECT id, amt FROM t WHERE amt > 10 ORDER BY id", true),
    ("SELECT grp, COUNT(*) AS n, SUM(amt) AS s, AVG(qty) AS q FROM t GROUP BY grp ORDER BY grp", true),
    ("SELECT grp, MAX(id) AS m FROM t GROUP BY grp HAVING SUM(qty) > 1000 ORDER BY grp", true),
    ("SELECT COUNT(*) AS n FROM t", true),
    ("SELECT COUNT(*) AS n FROM t WHERE qty > 40", true),
    ("SELECT UPPER(grp) AS g, ROUND(amt * 2, 1) AS a2 FROM t WHERE id < 30 ORDER BY id", true),
    ("SELECT CASE WHEN qty < 50 THEN 'lo' ELSE 'hi' END AS band, COUNT(*) AS n FROM t GROUP BY CASE WHEN qty < 50 THEN 'lo' ELSE 'hi' END ORDER BY band", true),
    ("SELECT id, CamelCol FROM t WHERE CamelCol = 3 ORDER BY id", true),
    ("SELECT id, camelcol FROM t WHERE camelcol = 3 ORDER BY id", true),
    ("SELECT \"CamelCol\" AS c FROM t ORDER BY qty LIMIT 5", true),
    ("SELECT * FROM t ORDER BY qty", true),
    ("SELECT t.* FROM t ORDER BY qty LIMIT 7", true),
    ("SELECT * FROM d ORDER BY label", true),
    ("SELECT t.id, d.label FROM t JOIN d ON t.grp = d.grp ORDER BY t.id", true),
    ("SELECT t.grp, d.label, COUNT(*) AS n FROM t JOIN d ON t.grp = d.grp GROUP BY t.grp, d.label ORDER BY t.grp", true),
    ("SELECT t.id, d.weight FROM t LEFT JOIN d ON t.grp = d.grp WHERE t.qty < 20 ORDER BY t.id", true),
    ("SELECT t.id, e.bonus FROM t JOIN e ON t.grp = e.grp ORDER BY t.id", true),
    ("SELECT id FROM t WHERE grp IN (SELECT grp FROM d WHERE weight > 1) ORDER BY id", true),
    ("SELECT id FROM t WHERE EXISTS (SELECT 1 FROM d WHERE d.grp = t.grp AND d.weight = 2) ORDER BY id", true),
    ("SELECT id, qty FROM t WHERE qty > (SELECT AVG(qty) FROM t) ORDER BY id", true),
    ("WITH big AS (SELECT grp, qty FROM t WHERE qty >= 60) SELECT grp, COUNT(*) AS n FROM big GROUP BY grp ORDER BY grp", true),
    ("SELECT grp FROM t WHERE qty < 10 UNION ALL SELECT grp FROM d ORDER BY grp", true),
    ("SELECT x.g, x.s FROM (SELECT grp AS g, SUM(qty) AS s FROM t GROUP BY grp) x ORDER BY x.g", true),
    ("SELECT id, ROW_NUMBER() OVER (PARTITION BY grp ORDER BY qty DESC) AS rn FROM t ORDER BY id", true),
    ("SELECT id, SUM(amt) OVER (ORDER BY qty) AS run FROM t WHERE qty BETWEEN 10 AND 30 ORDER BY id", true),
    ("SELECT DISTINCT grp FROM t ORDER BY grp", true),
    ("SELECT grp, COUNT(*) AS n FROM t GROUP BY grp", false),
    ("SELECT id FROM t WHERE note LIKE 'note-1%' ORDER BY id", true),
    ("SELECT COALESCE(id, -1) AS i, amt IS NULL AS na FROM t ORDER BY qty", true),
    ("SELECT qty FROM t WHERE id IS NULL ORDER BY qty", true),
    // row-group skipping candidates
    ("SELECT id, amt FROM t WHERE qty >= 80 ORDER BY id", true),
    ("SELECT id, amt FROM t WHERE qty >= 80", true),
    ("SELECT COUNT(*) AS n, SUM(amt) AS s FROM t WHERE qty > 1000", true),
    ("SELECT id FROM t WHERE qty = 30", true),
    ("SELECT id FROM t WHERE 30 > qty AND grp = 'b' ORDER BY id", true),
    ("SELECT qty FROM t WHERE qty <= 24 AND id > 5 ORDER BY qty", true),
    ("SELECT qty FROM t WHERE id > 90 ORDER BY qty", true),
    ("SELECT qty FROM t WHERE qty < 5 OR qty > 95 ORDER BY qty", true),
    ("SELECT grp, MIN(qty) AS lo FROM t WHERE qty > 70 GROUP BY grp ORDER BY grp", true),
    ("SELECT qty FROM t WHERE qty > 49 LIMIT 3", true),
    ("SELECT qty, ROW_NUMBER() OVER (ORDER BY qty) AS rn FROM t WHERE qty >= 75 ORDER BY qty", true),
];

/// P1: pushdown result == full-load result for every query.
#[test]
fn test_p1_pushdown_equals_full_load() {
    let f = fixture("p1");
    let (mut pruned, mut narrowed) = (0, 0);
    for &(sql, ordered) in P1_QUERIES {
        let want = f.before.query(sql).unwrap_or_else(|e| panic!("before: {sql}: {e}"));
        let got = f.push.query(sql).unwrap_or_else(|e| panic!("pushdown: {sql}: {e}"));
        let rep = f.push.last_report();
        assert!(!rep.retried_full, "pushdown run failed and fell back: {sql}");
        assert_same_result(&want, &got, ordered, sql);
        if rep.scans.iter().any(|s| s.row_groups.is_some()) {
            pruned += 1;
        }
        if rep.full_load_reason.is_none() {
            narrowed += 1;
        }
    }
    println!("P1 queries={} narrowed={narrowed} row_group_skips={pruned}", P1_QUERIES.len());
    assert!(pruned >= 6, "row-group skipping used {pruned} times");
    assert!(narrowed >= 30, "projection pushdown used {narrowed} times");
    std::fs::remove_dir_all(&f.dir).ok();
}

/// Byte ranges of the given columns' chunks in the given row groups, merged
/// when adjacent (computed from the footer, independently of the planner).
fn chunk_bytes(t: &LazyParquetTable, cols: &[&str], rgs: Option<&[usize]>) -> u64 {
    let sd = t.metadata().file_metadata().schema_descr();
    let roots: Vec<usize> = cols.iter().map(|c| t.columns().iter().position(|x| x == c).unwrap()).collect();
    let all: Vec<usize> = (0..t.metadata().num_row_groups()).collect();
    let mut r: Vec<(u64, u64)> = Vec::new();
    for &rg in rgs.unwrap_or(&all) {
        for leaf in 0..sd.num_columns() {
            if roots.contains(&sd.get_column_root_idx(leaf)) {
                let (s, l) = t.metadata().row_group(rg).column(leaf).byte_range();
                r.push((s, s + l));
            }
        }
    }
    r.sort_unstable();
    let mut m: Vec<(u64, u64)> = Vec::new();
    for (s, e) in r {
        match m.last_mut() {
            Some(x) if s <= x.1 => x.1 = x.1.max(e),
            _ => m.push((s, e)),
        }
    }
    m.iter().map(|(s, e)| e - s).sum()
}

/// P2: the store serves only the footer (once, at register) plus the chunks
/// of the referenced columns.
#[test]
fn test_p2_bytes_fetched_are_referenced_chunks_only() {
    let dir = bucket("p2");
    let store = Arc::new(CountingStore::new(&dir));
    let mut push = PushdownContext::new();
    push.register_url("t", "s3://bkt/t.parquet", store.clone()).unwrap();
    let (reg_bytes, reg_req) = store.take();
    let t_footer = push.lazy_table("t").unwrap().footer_len();
    assert_eq!(reg_bytes, t_footer, "register fetches exactly the footer");
    assert_eq!(reg_req, 2, "register = tail + metadata");
    push.register_url("d", "s3://bkt/d.parquet", store.clone()).unwrap();
    store.take();
    let file_len = store.object_size("t.parquet").unwrap();

    let t = push.lazy_table("t").unwrap();
    let d = push.lazy_table("d").unwrap();
    let all_t: Vec<&str> = t.columns().iter().map(|s| s.as_str()).collect();
    let cheapest = t.columns()[t.cheapest_column()].as_str();
    let cases: Vec<(&str, u64)> = vec![
        ("SELECT grp, SUM(amt) AS s FROM t WHERE id > 10 GROUP BY grp ORDER BY grp", chunk_bytes(t, &["id", "amt", "grp"], None)),
        ("SELECT note FROM t ORDER BY id LIMIT 3", chunk_bytes(t, &["note", "id"], None)),
        ("SELECT COUNT(*) AS n FROM t", chunk_bytes(t, &[cheapest], None)),
        ("SELECT * FROM t ORDER BY qty", chunk_bytes(t, &all_t, None)),
        ("SELECT t.grp, d.label, COUNT(*) AS n FROM t JOIN d ON t.grp = d.grp GROUP BY t.grp, d.label ORDER BY t.grp",
            chunk_bytes(t, &["grp"], None) + chunk_bytes(d, &["grp", "label"], None)),
        ("SELECT id FROM t WHERE grp IN (SELECT grp FROM d WHERE weight > 1) ORDER BY id",
            chunk_bytes(t, &["id", "grp"], None) + chunk_bytes(d, &["grp", "weight"], None)),
        ("SELECT id, amt FROM t WHERE qty >= 80 ORDER BY id", chunk_bytes(t, &["id", "qty", "amt"], Some(&[3]))),
        ("SELECT id FROM t WHERE qty >= 25 AND qty < 50 ORDER BY id", chunk_bytes(t, &["id", "qty"], Some(&[1]))),
    ];
    for (sql, want) in cases {
        push.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let rep = push.last_report();
        let (got, req) = store.take();
        assert!(!rep.retried_full, "{sql}");
        assert_eq!(got, want, "store bytes for: {sql}");
        assert_eq!(rep.bytes_fetched, want, "reported bytes for: {sql}");
        println!("P2 bytes={got} requests={req} (file {file_len}, footer {t_footer}) : {sql}");
    }
    push.query("SELECT qty FROM t").unwrap();
    let (narrow, _) = store.take();
    assert!(narrow < file_len / 4, "{narrow} vs {file_len}");
    std::fs::remove_dir_all(&dir).ok();
}

/// P3: unknown columns (and other bad queries) give the same error as before.
#[test]
fn test_p3_unknown_column_same_error() {
    let f = fixture("p3");
    for sql in [
        "SELECT nope FROM t",
        "SELECT id FROM t WHERE nope > 1",
        "SELECT t.nope FROM t",
        "SELECT grp, SUM(nope) FROM t GROUP BY grp",
        "SELECT id FROM t ORDER BY nope",
        "SELECT t.id FROM t JOIN d ON t.grp = d.nope",
        "SELECT id FROM t WHERE qty > 10 AND nope = 3",
        "SELECT id FROM missing_table",
        "SELEC id FROM t",
    ] {
        let want = f.before.query(sql).err().unwrap_or_else(|| panic!("before should fail: {sql}"));
        let got = f.push.query(sql).err().unwrap_or_else(|| panic!("pushdown should fail: {sql}"));
        assert_eq!(want.to_string(), got.to_string(), "{sql}");
    }
    std::fs::remove_dir_all(&f.dir).ok();
}

/// Fallbacks load every lazy table in full; word extraction keeps quoted names.
#[test]
fn test_full_load_fallbacks_and_words() {
    let f = fixture("fb");
    for sql in
        ["SELECT * FROM t", "SELECT t.* FROM t", "SHOW TABLES", "DESCRIBE t", "SELECT t.id FROM t NATURAL JOIN d"]
    {
        assert!(f.push.plan_columns(sql).is_err(), "should fall back: {sql}");
    }
    let p = f.push.plan_columns("SELECT COUNT(*) FROM t").unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].1.len(), 1);
    let p = f.push.plan_columns("SELECT qty * 2 AS q FROM t").unwrap();
    assert_eq!(p[0].1, vec!["qty".to_string()]);
    let a = f.before.query("SHOW TABLES").unwrap();
    let b = f.push.query("SHOW TABLES").unwrap();
    assert_same_result(&a, &b, false, "SHOW TABLES");
    let w = sql_words("SELECT \"Camel Col\", `x``y`, 'it''s' FROM [my t] -- c1\n");
    for x in ["camel col", "camel", "x`y", "it's", "my t", "c1", "select", "from"] {
        assert!(w.contains(x), "{x}");
    }
    assert!(f.store.take().1 > 0);
    std::fs::remove_dir_all(&f.dir).ok();
}

/// Real public data: NYC TLC yellow taxi 2024-01 (opt-in; set
/// KORE_TAXI_PARQUET to a local copy, run with `--ignored --nocapture`).
#[test]
#[ignore]
fn test_taxi_pushdown_numbers() {
    use std::time::Instant;
    let path = std::path::PathBuf::from(std::env::var("KORE_TAXI_PARQUET").expect("set KORE_TAXI_PARQUET"));
    let root = path.parent().unwrap().to_path_buf();
    let key = path.file_name().unwrap().to_str().unwrap().to_string();
    let url = format!("s3://kore-test/{key}");
    let store = Arc::new(CountingStore::new(&root));
    let file_len = store.object_size(&key).unwrap();
    let mut push = PushdownContext::new();
    let t0 = Instant::now();
    push.register_url("trips", &url, store.clone()).unwrap();
    let (fb, fr) = store.take();
    println!(
        "NUM register footer_bytes={fb} requests={fr} ms={:.1} file_bytes={file_len}",
        t0.elapsed().as_secs_f64() * 1e3
    );
    let queries = [
        "SELECT payment_type, COUNT(*) AS n, SUM(fare_amount) AS fare FROM trips GROUP BY payment_type ORDER BY payment_type",
        "SELECT COUNT(*) AS n, AVG(trip_distance) AS d FROM trips WHERE passenger_count > 2",
        "SELECT PULocationID, SUM(total_amount) AS t FROM trips GROUP BY PULocationID ORDER BY t DESC LIMIT 10",
        "SELECT COUNT(*) AS n FROM trips",
        "SELECT VendorID, COUNT(*) AS n, SUM(tip_amount) AS tips FROM trips WHERE VendorID >= 2 GROUP BY VendorID ORDER BY VendorID",
        "SELECT * FROM trips WHERE fare_amount > 500 ORDER BY fare_amount DESC LIMIT 5",
    ];
    for run in 1..=2 {
        for sql in queries {
            // before: whole-object GET, decode, register, run
            let t = Instant::now();
            let mut before = KqlContext::new();
            before.register("trips", crate::cloud::load_from_url_with_store(&url, store.as_ref()).unwrap());
            let want = before.query(sql).unwrap();
            let full_ms = t.elapsed().as_secs_f64() * 1e3;
            let (full_bytes, full_req) = store.take();
            drop(before);

            let t = Instant::now();
            let got = push.query(sql).unwrap();
            let push_ms = t.elapsed().as_secs_f64() * 1e3;
            let (push_bytes, push_req) = store.take();
            let rep = push.last_report();
            assert!(!rep.retried_full, "{sql}");
            assert_same_result(&want, &got, true, sql);
            let cols = rep.scans.first().and_then(|s| s.columns.as_ref().map(|c| c.len()));
            let rgs = rep.scans.first().and_then(|s| s.row_groups.clone());
            println!("NUM run={run} full_bytes={full_bytes} full_req={full_req} full_ms={full_ms:.1} push_bytes={push_bytes} push_req={push_req} push_ms={push_ms:.1} cols={cols:?} rgs={rgs:?} fallback={:?} rows={} : {sql}",
                rep.full_load_reason, got.num_rows);
        }
    }
}

// ── Zone maps: wider row-group pruning (docs/ZONE_MAPS.md) ──────────────────

/// 2023-01-01 in days since the Unix epoch.
const DAY0: i64 = 19_358;

fn write_props(path: &std::path::Path, b: arrow_array::RecordBatch, rg_rows: usize) {
    let props = parquet::file::properties::WriterProperties::builder()
        .set_max_row_group_row_count(Some(rg_rows))
        .set_statistics_truncate_length(Some(32))
        .build();
    let f = std::fs::File::create(path).unwrap();
    let mut w = parquet::arrow::ArrowWriter::try_new(f, b.schema(), Some(props)).unwrap();
    w.write(&b).unwrap();
    w.close().unwrap();
}

/// `ids`: sorted by the text id CONTRACTNO = "C{i:07}". `rg` rows per group.
/// flag is true exactly in the odd groups; note is NULL in all of groups 2
/// and 5 and in every 10th row of group 6; amt has a NaN at row 12,345 and
/// NULLs at multiples of 97; qty, region overlap in every group; longtxt is
/// longer than the 32-byte statistics truncation, so its min/max are inexact.
fn write_ids(path: &std::path::Path, n: usize, rg: usize) {
    use arrow_array::{ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray};
    let contract: StringArray = (0..n).map(|i| Some(format!("C{i:07}"))).collect();
    let qty: Int64Array = (0..n as i64).map(|i| Some(i % 1000)).collect();
    let amt: Float64Array = (0..n)
        .map(|i| {
            if i == 12_345 {
                Some(f64::NAN)
            } else if i % 97 == 0 {
                None
            } else {
                Some(i as f64 * 0.25)
            }
        })
        .collect();
    let flag: BooleanArray = (0..n).map(|i| Some((i / rg) % 2 == 1)).collect();
    let note: StringArray = (0..n)
        .map(|i| {
            let g = i / rg;
            if g == 2 || g == 5 || (g == 6 && i % 10 == 0) {
                None
            } else {
                Some(format!("n{i}"))
            }
        })
        .collect();
    let region: StringArray = (0..n).map(|i| Some(["east", "west", "north", "south"][(i * 7) % 4])).collect();
    let longtxt: StringArray = (0..n).map(|i| Some(format!("L{}{i:07}", "x".repeat(40)))).collect();
    let cols: Vec<(&str, ArrayRef)> = vec![
        ("CONTRACTNO", Arc::new(contract)),
        ("qty", Arc::new(qty)),
        ("amt", Arc::new(amt)),
        ("flag", Arc::new(flag)),
        ("note", Arc::new(note)),
        ("region", Arc::new(region)),
        ("longtxt", Arc::new(longtxt)),
    ];
    write_props(path, RecordBatch::try_from_iter(cols).unwrap(), rg);
}

/// `ev`: 365 days of 2023, `per_day` rows per day, sorted by date. ev_ts is
/// micros (with a .123456 fraction), ev_ts_ms millis with a UTC zone,
/// ev_day_txt the date as plain text.
fn write_events(path: &std::path::Path, per_day: usize, rg: usize) {
    use arrow_array::{
        ArrayRef, Date32Array, Float32Array, RecordBatch, StringArray, TimestampMicrosecondArray,
        TimestampMillisecondArray,
    };
    let n = per_day * 365;
    let step = (86_400 / per_day) as i64;
    let day = |i: usize| DAY0 + (i / per_day) as i64;
    let secs = |i: usize| day(i) * 86_400 + (i % per_day) as i64 * step;
    let ev_date: Date32Array = (0..n).map(|i| Some(day(i) as i32)).collect();
    let ev_ts = TimestampMicrosecondArray::from((0..n).map(|i| secs(i) * 1_000_000 + 123_456).collect::<Vec<i64>>());
    let ev_ts_ms =
        TimestampMillisecondArray::from((0..n).map(|i| secs(i) * 1_000).collect::<Vec<i64>>()).with_timezone("UTC");
    let txt: StringArray = (0..n).map(|i| Some(kore_sql::datetime::fmt_date(day(i)))).collect();
    let val: Float32Array = (0..n).map(|i| Some((i % 1000) as f32)).collect();
    let kind: StringArray = (0..n).map(|i| Some(["a", "b"][i % 2])).collect();
    let cols: Vec<(&str, ArrayRef)> = vec![
        ("ev_date", Arc::new(ev_date)),
        ("ev_ts", Arc::new(ev_ts)),
        ("ev_ts_ms", Arc::new(ev_ts_ms)),
        ("ev_day_txt", Arc::new(txt)),
        ("val", Arc::new(val)),
        ("kind", Arc::new(kind)),
    ];
    write_props(path, RecordBatch::try_from_iter(cols).unwrap(), rg);
}

const IDS_N: usize = 40_000;
const IDS_RG: usize = 5_000; // 8 groups
const EV_PER_DAY: usize = 100;
const EV_RG: usize = 3_650; // 10 groups of 36.5 days

struct ZoneFx {
    dir: std::path::PathBuf,
    store: Arc<CountingStore>,
    on: PushdownContext,
    off: PushdownContext,
    full: KqlContext,
}

fn zone_fixture(tag: &str) -> ZoneFx {
    let dir = std::env::temp_dir().join(format!("kore_zone_{tag}"));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    write_ids(&dir.join("ids.parquet"), IDS_N, IDS_RG);
    write_events(&dir.join("ev.parquet"), EV_PER_DAY, EV_RG);
    let store = Arc::new(CountingStore::new(&dir));
    let mut full = KqlContext::new();
    full.register("ids", crate::cloud::load_from_url_with_store("s3://bkt/ids.parquet", store.as_ref()).unwrap());
    full.register("ev", crate::cloud::load_from_url_with_store("s3://bkt/ev.parquet", store.as_ref()).unwrap());
    let mut on = PushdownContext::new();
    let mut off = PushdownContext::new();
    off.set_row_group_pruning(false);
    for p in [&mut on, &mut off] {
        p.register_url("ids", "s3://bkt/ids.parquet", store.clone()).unwrap();
        p.register_url("ev", "s3://bkt/ev.parquet", store.clone()).unwrap();
    }
    store.take();
    ZoneFx { dir, store, on, off, full }
}

/// (sql, ordered). Every query is a pruning candidate; several must not prune.
const Z1_QUERIES: &[(&str, bool)] = &[
    ("SELECT CONTRACTNO, qty FROM ids WHERE CONTRACTNO = 'C0012345'", true),
    ("SELECT COUNT(*) AS n, SUM(qty) AS s FROM ids WHERE CONTRACTNO IN ('C0000007', 'C0012345', 'C0039999', 'C0099999')", true),
    ("SELECT CONTRACTNO FROM ids WHERE CONTRACTNO BETWEEN 'C0020000' AND 'C0024999' ORDER BY CONTRACTNO DESC LIMIT 5", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO >= 'C0035000'", true),
    ("SELECT CONTRACTNO, amt FROM ids WHERE CONTRACTNO < 'C0000100' ORDER BY CONTRACTNO", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO > 'C0039999'", true),
    ("SELECT CONTRACTNO FROM ids WHERE CONTRACTNO = 'C0012345' OR CONTRACTNO = 'C0030000' ORDER BY CONTRACTNO", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO = 'C0012345' OR qty = 5", true),
    ("SELECT COUNT(*) AS n, MIN(CONTRACTNO) AS lo FROM ids WHERE flag", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE NOT flag AND CONTRACTNO < 'C0010000'", true),
    ("SELECT CONTRACTNO FROM ids WHERE flag = TRUE AND CONTRACTNO IN ('C0000001', 'C0005001', 'C0010001') ORDER BY CONTRACTNO", true),
    ("SELECT COUNT(*) AS n, MIN(CONTRACTNO) AS lo, MAX(CONTRACTNO) AS hi FROM ids WHERE note IS NULL", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE note IS NOT NULL AND CONTRACTNO BETWEEN 'C0010000' AND 'C0014999'", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE amt > 9000", true),
    ("SELECT COUNT(*) AS n, SUM(amt) AS s FROM ids WHERE amt < 1000", true),
    ("SELECT CONTRACTNO, amt FROM ids WHERE amt BETWEEN 2500 AND 2600 ORDER BY CONTRACTNO", true),
    ("SELECT CONTRACTNO FROM ids WHERE amt = 3086.25", true),
    ("SELECT CONTRACTNO FROM ids WHERE amt <= 3086.25 AND amt >= 3086.0 ORDER BY CONTRACTNO", true),
    ("SELECT CONTRACTNO FROM ids WHERE longtxt = 'Lxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx0000005'", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO = 'C0012345' AND longtxt > 'A'", true),
    ("SELECT region, COUNT(*) AS n FROM ids WHERE region = 'east' AND CONTRACTNO >= 'C0039990' GROUP BY region", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE qty = 5 AND CONTRACTNO < 'C0010000'", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO LIKE 'C00123%'", true),
    ("SELECT region, COUNT(*) AS n FROM ids WHERE CONTRACTNO >= 'C0030000' GROUP BY region ORDER BY region", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO = 12345", true),
    ("SELECT CONTRACTNO FROM ids WHERE 'C0000003' > CONTRACTNO ORDER BY CONTRACTNO", true),
    ("SELECT qty AS CONTRACTNO FROM ids WHERE CONTRACTNO = 'C0000001'", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO IN ('C0000001', NULL)", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO NOT IN ('C0000001')", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE qty < 0 OR CONTRACTNO = 'C0000002'", true),
    ("SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO = 'c0012345'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_date >= '2023-06-01' AND ev_date < '2023-07-01'", true),
    ("SELECT COUNT(*) AS n, MIN(ev_ts) AS lo FROM ev WHERE ev_date = DATE '2023-03-15'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_date BETWEEN '2023-12-01' AND '2023-12-31'", true),
    ("SELECT COUNT(*) AS n, MIN(ev_ts) AS lo FROM ev WHERE ev_ts >= '2023-11-15'", true),
    ("SELECT COUNT(*) AS n, MAX(ev_ts) AS hi FROM ev WHERE ev_ts < TIMESTAMP '2023-01-20 12:00:00'", true),
    ("SELECT ev_ts, kind FROM ev WHERE ev_ts = '2023-05-05 00:14:24.123456'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt >= '2023-10-01'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt = '2023-02-03 00:00:00'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt < '2023-01-05 00:00:00'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt >= '2024-01-01'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt >= '2023-12'", true),
    ("SELECT COUNT(*) AS n, MIN(ev_ts_ms) AS lo FROM ev WHERE ev_ts_ms > '2023-12-25 10:00:00'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_date IN ('2023-01-01', '2023-12-31')", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_ts IS NULL", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE val < 3 AND ev_date > '2023-09-01'", true),
    ("SELECT kind, COUNT(*) AS n, MIN(ev_ts) AS lo FROM ev WHERE ev_date >= DATE '2023-08-01' AND ev_date <= DATE '2023-08-31' GROUP BY kind ORDER BY kind", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_ts > '2023-12-31 23:59:59'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_date >= '2023-06'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_date = '2023-6-1'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_ts >= '2023-07-01T00:00:00'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE ev_ts < '2023-02-01' OR ev_date > '2023-12-20'", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE val > 998.5", true),
    ("SELECT COUNT(*) AS n FROM ev WHERE val >= 0 AND ev_ts_ms <= '2023-01-02'", true),
];

/// Z1: pruning on == pruning off == full load, for every query.
#[test]
fn test_z1_pruning_on_equals_off() {
    let f = zone_fixture("z1");
    let mut pruned = 0;
    for &(sql, ordered) in Z1_QUERIES {
        let want = f.full.query(sql).unwrap_or_else(|e| panic!("full: {sql}: {e}"));
        let off = f.off.query(sql).unwrap_or_else(|e| panic!("off: {sql}: {e}"));
        let rep_off = f.off.last_report();
        let on = f.on.query(sql).unwrap_or_else(|e| panic!("on: {sql}: {e}"));
        let rep = f.on.last_report();
        assert!(!rep.retried_full && !rep_off.retried_full, "fell back: {sql}");
        assert!(rep_off.scans.iter().all(|s| s.row_groups.is_none()), "pruning off still pruned: {sql}");
        assert_same_result(&want, &off, ordered, sql);
        assert_same_result(&want, &on, ordered, sql);
        let rgs = rep.scans.first().and_then(|s| s.row_groups.clone());
        if rgs.is_some() {
            pruned += 1;
        }
        println!(
            "Z1 rows={} rgs={rgs:?} bytes_on={} bytes_off={} : {sql}",
            on.num_rows, rep.bytes_fetched, rep_off.bytes_fetched
        );
    }
    // shapes that must keep every group
    for sql in [
        "SELECT CONTRACTNO FROM ids WHERE longtxt = 'Lxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx0000005'", // truncated stats
        "SELECT COUNT(*) AS n FROM ids WHERE amt > 9000",                                                // float >: NaN
        "SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO = 'C0012345' OR qty = 5", // one OR branch unprunable
        "SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO LIKE 'C00123%'",
        "SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO = 12345",
        "SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO NOT IN ('C0000001')",
        "SELECT qty AS CONTRACTNO FROM ids WHERE CONTRACTNO = 'C0000001'", // alias shadows the column
        "SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt = '2023-02-03 00:00:00'", // instants only bounded by year
        "SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt >= '2023-10-01'",   // same: text dates, groups span months
    ] {
        let p = f.on.plan_columns(sql).unwrap();
        assert_eq!(p[0].2, None, "must not prune: {sql}");
    }
    println!("Z1 queries={} pruned={pruned}", Z1_QUERIES.len());
    assert!(pruned >= 30, "row-group pruning used {pruned} times");
    std::fs::remove_dir_all(&f.dir).ok();
}

/// Z2: the store serves only the referenced columns' chunks of the kept row
/// groups. Kept groups are written by hand from the data layout.
#[test]
fn test_z2_skipped_groups_not_fetched() {
    let f = zone_fixture("z2");
    let ids = f.on.lazy_table("ids").unwrap();
    let ev = f.on.lazy_table("ev").unwrap();
    assert_eq!(ids.metadata().num_row_groups(), 8);
    assert_eq!(ev.metadata().num_row_groups(), 10);
    // ev group g holds rows [3650g, 3650g+3649] = days [floor(36.5g), floor(36.5g+36.49)]
    let cases: Vec<(&str, u64, Vec<usize>)> = vec![
        (
            "SELECT qty FROM ids WHERE CONTRACTNO = 'C0012345'",
            chunk_bytes(ids, &["qty", "CONTRACTNO"], Some(&[2])),
            vec![2],
        ),
        (
            "SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO IN ('C0000007', 'C0039999')",
            chunk_bytes(ids, &["CONTRACTNO"], Some(&[0, 7])),
            vec![0, 7],
        ),
        (
            "SELECT COUNT(*) AS n FROM ids WHERE flag",
            chunk_bytes(ids, &["flag"], Some(&[1, 3, 5, 7])),
            vec![1, 3, 5, 7],
        ),
        (
            "SELECT COUNT(*) AS n FROM ids WHERE note IS NULL",
            chunk_bytes(ids, &["note"], Some(&[2, 5, 6])),
            vec![2, 5, 6],
        ),
        (
            "SELECT SUM(qty) AS s FROM ids WHERE CONTRACTNO BETWEEN 'C0012000' AND 'C0016000'",
            chunk_bytes(ids, &["qty", "CONTRACTNO"], Some(&[2, 3])),
            vec![2, 3],
        ),
        // June 2023 = days 151..180: group 4 (days 146..182)
        (
            "SELECT COUNT(*) AS n FROM ev WHERE ev_date >= '2023-06-01' AND ev_date < '2023-07-01'",
            chunk_bytes(ev, &["ev_date"], Some(&[4])),
            vec![4],
        ),
        // day 19: group 0
        (
            "SELECT COUNT(*) AS n FROM ev WHERE ev_ts < TIMESTAMP '2023-01-20 12:00:00'",
            chunk_bytes(ev, &["ev_ts"], Some(&[0])),
            vec![0],
        ),
        // Dec 21..31 = days 354..364: group 9 (days 328..364); Jan: group 0
        (
            "SELECT COUNT(*) AS n FROM ev WHERE ev_ts < '2023-02-01' OR ev_date > '2023-12-20'",
            chunk_bytes(ev, &["ev_ts", "ev_date"], Some(&[0, 9])),
            vec![0, 9],
        ),
        // a literal that is not date-like compares byte-wise only: "2023-12" > every "2023-0x"/"2023-11"
        // text except in group 9 (Nov 25 .. Dec 31)
        (
            "SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt >= '2023-12'",
            chunk_bytes(ev, &["ev_day_txt"], Some(&[9])),
            vec![9],
        ),
    ];
    for (sql, want, rgs) in cases {
        let got_block = f.on.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let rep = f.on.last_report();
        let (got, req) = f.store.take();
        assert!(!rep.retried_full, "{sql}");
        assert_eq!(rep.scans[0].row_groups.as_deref(), Some(rgs.as_slice()), "kept groups: {sql}");
        assert_eq!(got, want, "store bytes: {sql}");
        let all = f.off.query(sql).unwrap();
        let (off_bytes, off_req) = f.store.take();
        assert_same_result(&all, &got_block, true, sql);
        assert!(off_bytes > got, "{sql}");
        println!("Z2 bytes_on={got} req_on={req} bytes_off={off_bytes} req_off={off_req} rgs={rgs:?} : {sql}");
    }
    std::fs::remove_dir_all(&f.dir).ok();
}

/// Counting queries checked against DuckDB (`docs/ZONE_MAPS.md`). Opt-in: set
/// KORE_ZONE_DIR; writes ids.parquet and ev.parquet there (the Z1 files) and
/// prints `DUCK|<where>|<count>` for the compare script.
#[test]
#[ignore]
fn test_zone_duckdb_counts() {
    let dir = std::path::PathBuf::from(std::env::var("KORE_ZONE_DIR").expect("set KORE_ZONE_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    write_ids(&dir.join("ids.parquet"), IDS_N, IDS_RG);
    write_events(&dir.join("ev.parquet"), EV_PER_DAY, EV_RG);
    let store = Arc::new(LocalStore::new(&dir));
    let mut on = PushdownContext::new();
    on.register_url("ids", "s3://bkt/ids.parquet", store.clone()).unwrap();
    on.register_url("ev", "s3://bkt/ev.parquet", store).unwrap();
    for (t, w) in ZONE_DUCK_WHERE {
        let b = on.query(&format!("SELECT COUNT(*) AS n FROM {t} WHERE {w}")).unwrap();
        let ColumnData::Int64(v) = &b.columns[0].data else { panic!() };
        let rgs = on.last_report().scans[0].row_groups.clone();
        println!("DUCK|{t}|{w}|{}|rgs={rgs:?}", v[0].unwrap());
    }
}

/// A copy of ids.parquet rewritten by pyarrow (KORE_ZONE_DIR/ids_pa.parquet,
/// 8 groups of 5,000): which statistics does that writer give us? Opt-in.
#[test]
#[ignore]
fn test_zone_pyarrow_file() {
    let dir = std::path::PathBuf::from(std::env::var("KORE_ZONE_DIR").expect("set KORE_ZONE_DIR"));
    let store = Arc::new(LocalStore::new(&dir));
    let mut on = PushdownContext::new();
    on.register_parquet("ids", store.clone(), "ids_pa.parquet").unwrap();
    let mut off = PushdownContext::new();
    off.set_row_group_pruning(false);
    off.register_parquet("ids", store, "ids_pa.parquet").unwrap();
    for (sql, _) in Z1_QUERIES.iter().filter(|(s, _)| s.contains(" ids ")) {
        let a = off.query(sql).unwrap();
        let b = on.query(sql).unwrap();
        assert!(!on.last_report().retried_full, "{sql}");
        assert_same_result(&a, &b, true, sql);
        println!("PA rgs={:?} : {sql}", on.last_report().scans[0].row_groups);
    }
}

/// WHERE clauses whose meaning is the same in DuckDB and the engine.
const ZONE_DUCK_WHERE: &[(&str, &str)] = &[
    ("ids", "CONTRACTNO = 'C0012345'"),
    ("ids", "CONTRACTNO IN ('C0000007', 'C0012345', 'C0039999', 'C0099999')"),
    ("ids", "CONTRACTNO BETWEEN 'C0020000' AND 'C0024999'"),
    ("ids", "CONTRACTNO >= 'C0035000'"),
    ("ids", "CONTRACTNO > 'C0039999'"),
    ("ids", "CONTRACTNO = 'C0012345' OR CONTRACTNO = 'C0030000'"),
    ("ids", "flag"),
    ("ids", "NOT flag AND CONTRACTNO < 'C0010000'"),
    ("ids", "note IS NULL"),
    ("ids", "note IS NOT NULL AND CONTRACTNO BETWEEN 'C0010000' AND 'C0014999'"),
    ("ids", "amt < 1000"),
    ("ids", "amt BETWEEN 2500 AND 2600"),
    ("ids", "region = 'east' AND CONTRACTNO >= 'C0039990'"),
    ("ids", "qty = 5 AND CONTRACTNO < 'C0010000'"),
    ("ev", "ev_date >= '2023-06-01' AND ev_date < '2023-07-01'"),
    ("ev", "ev_date = DATE '2023-03-15'"),
    ("ev", "ev_date BETWEEN '2023-12-01' AND '2023-12-31'"),
    ("ev", "ev_ts >= '2023-11-15'"),
    ("ev", "ev_ts < TIMESTAMP '2023-01-20 12:00:00'"),
    ("ev", "ev_ts = '2023-05-05 00:14:24.123456'"),
    ("ev", "ev_day_txt >= '2023-10-01'"),
    ("ev", "ev_ts_ms > '2023-12-25 10:00:00'"),
    ("ev", "ev_date IN ('2023-01-01', '2023-12-31')"),
    ("ev", "ev_ts IS NULL"),
    ("ev", "val < 3 AND ev_date > '2023-09-01'"),
    ("ev", "ev_ts > '2023-12-31 23:59:59'"),
    ("ev", "ev_ts < '2023-02-01' OR ev_date > '2023-12-20'"),
];

/// Numbers: bytes / requests / ms with pruning on and off, on bigger sorted
/// files (written to KORE_ZONE_DIR) and, when KORE_TAXI_PARQUET is set, on the
/// NYC taxi file. Opt-in: `--ignored --nocapture`.
#[test]
#[ignore]
fn test_zone_numbers() {
    use std::time::Instant;
    let dir = std::path::PathBuf::from(std::env::var("KORE_ZONE_DIR").expect("set KORE_ZONE_DIR"));
    std::fs::create_dir_all(&dir).unwrap();
    if !dir.join("ids_big.parquet").exists() {
        write_ids(&dir.join("ids_big.parquet"), 4_000_000, 65_536);
    }
    if !dir.join("ev_big.parquet").exists() {
        write_events(&dir.join("ev_big.parquet"), 10_000, 65_536);
    }
    let mut sets: Vec<(std::path::PathBuf, Vec<(&str, String, &str)>)> = vec![(dir.clone(), vec![
        ("ids", "ids_big.parquet".into(), "SELECT COUNT(*) AS n, SUM(qty) AS s FROM ids WHERE CONTRACTNO = 'C1234567'"),
        ("ids", "ids_big.parquet".into(), "SELECT COUNT(*) AS n, SUM(amt) AS s FROM ids WHERE CONTRACTNO IN ('C0000007', 'C2000000', 'C3999999')"),
        ("ids", "ids_big.parquet".into(), "SELECT region, COUNT(*) AS n FROM ids WHERE CONTRACTNO BETWEEN 'C1000000' AND 'C1099999' GROUP BY region ORDER BY region"),
        ("ids", "ids_big.parquet".into(), "SELECT COUNT(*) AS n FROM ids WHERE CONTRACTNO = 'C1234567' OR qty = 5"),
        ("ev", "ev_big.parquet".into(), "SELECT COUNT(*) AS n, SUM(val) AS s FROM ev WHERE ev_date >= '2023-06-01' AND ev_date < '2023-07-01'"),
        ("ev", "ev_big.parquet".into(), "SELECT kind, COUNT(*) AS n FROM ev WHERE ev_ts >= '2023-12-24' AND ev_ts < '2023-12-25' GROUP BY kind ORDER BY kind"),
        ("ev", "ev_big.parquet".into(), "SELECT COUNT(*) AS n FROM ev WHERE ev_day_txt >= '2023-12-01'"),
        ("ev", "ev_big.parquet".into(), "SELECT COUNT(*) AS n FROM ev WHERE val < 10"),
    ])];
    if let Ok(p) = std::env::var("KORE_TAXI_PARQUET") {
        let p = std::path::PathBuf::from(p);
        let key = p.file_name().unwrap().to_str().unwrap().to_string();
        sets.push((p.parent().unwrap().to_path_buf(), vec![
            ("trips", key.clone(), "SELECT COUNT(*) AS n FROM trips WHERE tpep_pickup_datetime >= '2024-01-15' AND tpep_pickup_datetime < '2024-01-16'"),
            ("trips", key.clone(), "SELECT COUNT(*) AS n, SUM(fare_amount) AS f FROM trips WHERE tpep_pickup_datetime < '2024-01-02'"),
            ("trips", key.clone(), "SELECT COUNT(*) AS n FROM trips WHERE tpep_pickup_datetime < '2023-01-01'"),
            ("trips", key.clone(), "SELECT COUNT(*) AS n FROM trips WHERE store_and_fwd_flag = 'Y'"),
            ("trips", key.clone(), "SELECT COUNT(*) AS n FROM trips WHERE store_and_fwd_flag > 'Y'"),
            ("trips", key.clone(), "SELECT COUNT(*) AS n FROM trips WHERE fare_amount < -500"),
            ("trips", key.clone(), "SELECT COUNT(*) AS n FROM trips WHERE Airport_fee IS NULL"),
            ("trips", key.clone(), "SELECT COUNT(*) AS n FROM trips WHERE VendorID IN (6) AND passenger_count BETWEEN 1 AND 2"),
        ]));
    }
    for (root, queries) in sets {
        let store = Arc::new(CountingStore::new(&root));
        for run in 1..=2 {
            for (name, key, sql) in &queries {
                let mut on = PushdownContext::new();
                on.register_parquet(name, store.clone(), key).unwrap();
                let mut off = PushdownContext::new();
                off.set_row_group_pruning(false);
                off.register_parquet(name, store.clone(), key).unwrap();
                let groups = on.lazy_table(name).unwrap().metadata().num_row_groups();
                store.take();
                let t = Instant::now();
                let a = off.query(sql).unwrap();
                let off_ms = t.elapsed().as_secs_f64() * 1e3;
                let (off_b, off_r) = store.take();
                let t = Instant::now();
                let b = on.query(sql).unwrap();
                let on_ms = t.elapsed().as_secs_f64() * 1e3;
                let (on_b, on_r) = store.take();
                let rep = on.last_report();
                assert!(!rep.retried_full, "{sql}");
                assert_same_result(&a, &b, true, sql);
                let read = rep.scans[0].row_groups.as_ref().map_or(groups, |g| g.len());
                let first = format!(
                    "{:?}",
                    b.select_rows(&[0]).columns.iter().map(|c| format!("{:?}", c.data)).collect::<Vec<_>>()
                );
                println!("ZNUM run={run} file={key} groups_read={read}/{groups} off_bytes={off_b} off_req={off_r} off_ms={off_ms:.1} on_bytes={on_b} on_req={on_r} on_ms={on_ms:.1} first_row={first} : {sql}");
            }
        }
    }
}
