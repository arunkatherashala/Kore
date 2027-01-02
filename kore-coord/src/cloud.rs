//! Cloud table registry — read tables from S3, local Parquet, or KORE binary format.

use kore_core::{DataBlock, KoreError};
use std::collections::HashMap;

pub struct CloudTableRegistry {
    table_paths: HashMap<String, String>,
}

impl CloudTableRegistry {
    pub fn new() -> Self {
        Self { table_paths: HashMap::new() }
    }

    /// Register a cloud-backed table. Reads from path on first access.
    pub fn register(&mut self, name: &str, path: &str) {
        self.table_paths.insert(name.to_string(), path.to_string());
    }

    /// Load a table from its registered path.
    /// Detects format: .parquet -> ParquetReader, .kore -> KoreReader, s3:// -> S3Store
    pub fn load(&self, name: &str) -> Result<DataBlock, KoreError> {
        let path = self
            .table_paths
            .get(name)
            .ok_or_else(|| KoreError::InvalidArgument(format!("cloud table not registered: {name}")))?;
        load_from_path(path)
    }

    /// List all registered cloud tables.
    pub fn list(&self) -> Vec<(String, String)> {
        self.table_paths.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

impl Default for CloudTableRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Detect format and load a DataBlock from any path.
pub fn load_from_path(path: &str) -> Result<DataBlock, KoreError> {
    if path.starts_with("s3://") {
        let store =
            kore_object_store::from_url(path).map_err(|e| KoreError::InvalidArgument(format!("s3 store: {e}")))?;
        load_from_store(store.as_ref(), s3_key(path))
    } else if path.ends_with(".parquet") {
        kore_parquet::ParquetReader::new(path).read().map_err(|e| KoreError::InvalidArgument(format!("parquet: {e}")))
    } else {
        kore_store::KoreReader::read_file(std::path::Path::new(path))
    }
}

/// Object key of an `s3://bucket/key?params` URL (`""` if there is no key).
pub fn s3_key(url: &str) -> &str {
    let rest = url.trim_start_matches("s3://");
    let rest = rest.split_once('?').map(|(p, _)| p).unwrap_or(rest);
    rest.split_once('/').map(|(_, k)| k).unwrap_or("")
}

/// File formats the object-store loader understands, picked by key extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFormat {
    Parquet,
    Csv,
    Kore,
}

/// Format from the key's extension (case-insensitive); `None` if unknown.
pub fn object_format(key: &str) -> Option<ObjectFormat> {
    let lower = key.to_ascii_lowercase();
    if lower.ends_with(".parquet") {
        Some(ObjectFormat::Parquet)
    } else if lower.ends_with(".csv") {
        Some(ObjectFormat::Csv)
    } else if lower.ends_with(".kore") {
        Some(ObjectFormat::Kore)
    } else {
        None
    }
}

/// Load a DataBlock from `key` in any ObjectStore, picking the reader by the
/// key's extension: `.parquet`, `.csv`, `.kore`.
///
/// A key with any other extension is still accepted if its bytes are a KORE
/// file (the old behaviour of the `s3://` loader, which read everything as
/// KORE); otherwise it is a clear "unsupported extension" error.
pub fn load_from_store(store: &dyn kore_object_store::ObjectStore, key: &str) -> Result<DataBlock, KoreError> {
    match object_format(key) {
        Some(ObjectFormat::Kore) => kore_object_store::read_block(store, key),
        Some(ObjectFormat::Parquet) => {
            let bytes = store.get(key)?;
            kore_parquet::ParquetReader::from_bytes(bytes)
                .read()
                .map_err(|e| KoreError::InvalidArgument(format!("parquet {key}: {e}")))
        }
        Some(ObjectFormat::Csv) => {
            let bytes = store.get(key)?;
            kore_io::CsvReader::from_bytes(&bytes).map_err(|e| KoreError::InvalidArgument(format!("csv {key}: {e}")))
        }
        None => {
            let bytes = store.get(key)?;
            kore_store::KoreReader::from_bytes(&bytes).map_err(|e| {
                KoreError::InvalidArgument(format!(
                    "unsupported object '{key}': extension must be .parquet, .csv or .kore \
                 (and the bytes are not a KORE file: {e})"
                ))
            })
        }
    }
}

/// Load an `s3://bucket/key` URL through the given store instead of the one
/// `from_url` would build. Lets callers (and tests) put any ObjectStore behind
/// an `s3://` name, e.g. a LocalStore standing in for S3.
pub fn load_from_url_with_store(url: &str, store: &dyn kore_object_store::ObjectStore) -> Result<DataBlock, KoreError> {
    if !url.starts_with("s3://") {
        return Err(KoreError::InvalidArgument(format!("not an s3:// url: {url}")));
    }
    load_from_store(store, s3_key(url))
}

/// Range read of a Parquet object: fetch the footer first, then only the
/// column chunks of `columns` (top-level names, `None` = all) in `row_groups`
/// (`None` = all). Uses `ObjectStore::get_range` (HTTP Range on S3).
pub fn load_parquet_ranged(
    store: &dyn kore_object_store::ObjectStore,
    key: &str,
    columns: Option<&[&str]>,
    row_groups: Option<&[usize]>,
) -> Result<(DataBlock, kore_parquet::RangedReadStats), KoreError> {
    let size = store.object_size(key)?;
    kore_parquet::read_ranged(
        size,
        |start, len| store.get_range(key, start, len).map_err(|e| e.to_string()),
        columns,
        row_groups,
    )
    .map_err(|e| KoreError::InvalidArgument(format!("parquet range read {key}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::{Column, ColumnData};

    fn sample_block() -> DataBlock {
        DataBlock {
            num_rows: 3,
            columns: vec![
                Column { name: "id".into(), data: ColumnData::Int64(vec![Some(1), Some(2), Some(3)]) },
                Column { name: "val".into(), data: ColumnData::Float64(vec![Some(1.0), Some(2.0), Some(3.0)]) },
            ],
        }
    }

    #[test]
    fn test_cloud_registry_register_and_list() {
        let mut reg = CloudTableRegistry::new();
        reg.register("sales", "/data/sales.parquet");
        reg.register("orders", "s3://bucket/orders.kore");
        let list = reg.list();
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn test_cloud_registry_load_missing_table() {
        let reg = CloudTableRegistry::new();
        assert!(reg.load("nonexistent").is_err());
    }

    #[test]
    fn test_load_from_parquet_roundtrip() {
        let block = sample_block();
        let dir = std::env::temp_dir().join("kore_cloud_test");
        std::fs::create_dir_all(&dir).ok();
        let path = dir.join("test.parquet");
        kore_parquet::ParquetWriter::write_file(&block, &path).unwrap();
        let loaded = load_from_path(path.to_str().unwrap()).unwrap();
        assert_eq!(loaded.num_rows, 3);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_load_from_kore_roundtrip() {
        let block = sample_block();
        let dir = std::env::temp_dir().join("kore_cloud_kore_test");
        std::fs::create_dir_all(&dir).ok();
        let path = dir.join("test.kore");
        let bytes = kore_store::KoreWriter::to_bytes(&block);
        std::fs::write(&path, &bytes).unwrap();
        let loaded = load_from_path(path.to_str().unwrap()).unwrap();
        assert_eq!(loaded.num_rows, 3);
        std::fs::remove_dir_all(&dir).ok();
    }

    // ── S3 read of Parquet / CSV / .kore (docs/S3_READ.md, E1-E3) ──────────
    // A LocalStore rooted at a temp dir stands in for the S3 bucket; nothing
    // here touches the network.

    use kore_object_store::{LocalStore, ObjectStore};

    fn assert_same(a: &DataBlock, b: &DataBlock) {
        assert_eq!(a.num_rows, b.num_rows, "num_rows");
        assert_eq!(a.columns.len(), b.columns.len(), "column count");
        for (x, y) in a.columns.iter().zip(&b.columns) {
            assert_eq!(x.name, y.name);
            assert_eq!(x.data, y.data, "column {}", x.name);
        }
    }

    fn rich_block() -> DataBlock {
        let n = 50usize;
        DataBlock {
            num_rows: n,
            columns: vec![
                Column {
                    name: "id".into(),
                    data: ColumnData::Int64((0..n as i64).map(|i| if i % 9 == 4 { None } else { Some(i) }).collect()),
                },
                Column {
                    name: "amt".into(),
                    data: ColumnData::Float64(
                        (0..n).map(|i| if i % 11 == 0 { None } else { Some(i as f64 * 1.25) }).collect(),
                    ),
                },
                Column {
                    name: "grp".into(),
                    data: ColumnData::Str(
                        (0..n)
                            .map(|i| if i % 13 == 6 { None } else { Some(["a", "b", "c"][i % 3].to_string()) })
                            .collect(),
                    ),
                },
            ],
        }
    }

    const CSV_TEXT: &str = "id,amt,grp\n1,2.5,a\n2,,b\n3,7.25,a\n4,1.0,\n5,3.5,c\n";

    /// Writes synthetic .parquet / .csv / .kore files into a fresh dir that
    /// doubles as the "bucket" root.
    fn synthetic_bucket(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("kore_s3_read_{tag}"));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let b = rich_block();
        kore_parquet::ParquetWriter::write_file(&b, dir.join("t.parquet")).unwrap();
        std::fs::write(dir.join("t.csv"), CSV_TEXT).unwrap();
        std::fs::write(dir.join("t.kore"), kore_store::KoreWriter::to_bytes(&b)).unwrap();
        dir
    }

    #[test]
    fn test_s3_key_parsing() {
        assert_eq!(s3_key("s3://bkt/a/b/t.parquet"), "a/b/t.parquet");
        assert_eq!(s3_key("s3://bkt/t.csv?endpoint=http://x:9000"), "t.csv");
        assert_eq!(s3_key("s3://bkt"), "");
        assert_eq!(object_format("A/B.PARQUET"), Some(ObjectFormat::Parquet));
        assert_eq!(object_format("x.csv"), Some(ObjectFormat::Csv));
        assert_eq!(object_format("x.kore"), Some(ObjectFormat::Kore));
        assert_eq!(object_format("x.json"), None);
    }

    /// E1: object-store read == local file read, for Parquet, CSV and .kore.
    #[test]
    fn test_e1_store_read_matches_local_read_all_formats() {
        let dir = synthetic_bucket("e1");
        let store = LocalStore::new(&dir);

        let local_pq = kore_parquet::ParquetReader::new(dir.join("t.parquet")).read().unwrap();
        let s3_pq = load_from_url_with_store("s3://bkt/t.parquet", &store).unwrap();
        assert_eq!(local_pq.num_rows, 50);
        assert_same(&local_pq, &s3_pq);
        // Also the same as what the existing local-path loader returns.
        assert_same(&load_from_path(dir.join("t.parquet").to_str().unwrap()).unwrap(), &s3_pq);

        let local_csv = kore_io::CsvReader::new(dir.join("t.csv")).read().unwrap();
        let s3_csv = load_from_url_with_store("s3://bkt/t.csv", &store).unwrap();
        assert_eq!(local_csv.num_rows, 5);
        assert_same(&local_csv, &s3_csv);

        let local_kore = load_from_path(dir.join("t.kore").to_str().unwrap()).unwrap();
        let s3_kore = load_from_url_with_store("s3://bkt/t.kore", &store).unwrap();
        assert_same(&local_kore, &s3_kore);
        assert_same(&rich_block(), &s3_kore);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// E4 (old behaviour kept): a KORE object under an unknown extension still
    /// loads as before; a non-KORE object under an unknown extension is a
    /// clear error naming the supported extensions.
    #[test]
    fn test_unknown_extension_kore_still_loads_else_clear_error() {
        let dir = synthetic_bucket("unknown_ext");
        let store = LocalStore::new(&dir);
        store.put("legacy_block", &kore_store::KoreWriter::to_bytes(&rich_block())).unwrap();
        store.put("notes.json", b"{\"a\":1}").unwrap();
        assert_same(&rich_block(), &load_from_url_with_store("s3://bkt/legacy_block", &store).unwrap());
        let err = load_from_url_with_store("s3://bkt/notes.json", &store).unwrap_err().to_string();
        assert!(err.contains(".parquet, .csv or .kore"), "{err}");
        // A corrupt .parquet / non-s3 url are errors too, not panics.
        store.put("bad.parquet", b"not parquet").unwrap();
        assert!(load_from_url_with_store("s3://bkt/bad.parquet", &store).is_err());
        assert!(load_from_url_with_store("/local/t.parquet", &store).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn sql_rows(ctx: &kore_sql::KqlContext, sql: &str) -> DataBlock {
        ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    /// E2: SQL over a table registered from `s3://...` == SQL over the local file.
    #[test]
    fn test_e2_sql_over_s3_table_matches_local() {
        let dir = synthetic_bucket("e2");
        let store = LocalStore::new(&dir);
        let mut local = kore_sql::KqlContext::new();
        let mut remote = kore_sql::KqlContext::new();
        local.register("p", kore_parquet::ParquetReader::new(dir.join("t.parquet")).read().unwrap());
        local.register("c", kore_io::CsvReader::new(dir.join("t.csv")).read().unwrap());
        local.register("k", load_from_path(dir.join("t.kore").to_str().unwrap()).unwrap());
        remote.register("p", load_from_url_with_store("s3://bkt/t.parquet", &store).unwrap());
        remote.register("c", load_from_url_with_store("s3://bkt/t.csv", &store).unwrap());
        remote.register("k", load_from_url_with_store("s3://bkt/t.kore", &store).unwrap());
        for t in ["p", "c", "k"] {
            for sql in [
                format!("SELECT grp, COUNT(*) AS n, SUM(amt) AS s FROM {t} GROUP BY grp ORDER BY grp"),
                format!("SELECT id, amt FROM {t} WHERE amt > 2.0 ORDER BY id"),
                format!("SELECT COUNT(*) AS n, MIN(id) AS lo, MAX(id) AS hi FROM {t}"),
            ] {
                let a = sql_rows(&local, &sql);
                let b = sql_rows(&remote, &sql);
                assert!(a.num_rows > 0, "{sql}");
                assert_same(&a, &b);
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// E3: range read of chosen columns == the same columns of a full read,
    /// and it fetches fewer bytes.
    #[test]
    fn test_e3_range_read_columns_matches_full_read() {
        let dir = synthetic_bucket("e3");
        let store = LocalStore::new(&dir);
        let full = load_from_url_with_store("s3://bkt/t.parquet", &store).unwrap();
        let size = store.object_size("t.parquet").unwrap();

        let (all, st_all) = load_parquet_ranged(&store, "t.parquet", None, None).unwrap();
        assert_same(&full, &all);
        assert!(st_all.bytes_fetched <= size);

        // Requested out of order; output follows file order (id, grp).
        let (part, st) = load_parquet_ranged(&store, "t.parquet", Some(&["grp", "id"]), Some(&[0])).unwrap();
        assert_eq!(part.num_rows, full.num_rows);
        assert_eq!(part.columns.len(), 2);
        assert_eq!(part.columns[0].name, "id");
        assert_eq!(part.columns[0].data, full.columns[0].data);
        assert_eq!(part.columns[1].name, "grp");
        assert_eq!(part.columns[1].data, full.columns[2].data);
        assert!(st.bytes_fetched < st_all.bytes_fetched);
        assert!(load_parquet_ranged(&store, "t.parquet", Some(&["nope"]), None).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Real public data: NYC TLC yellow taxi 2024-01. Opt-in, because the file
    /// is not in the repo: set KORE_TAXI_PARQUET to a local copy and run with
    /// `--ignored --nocapture`. Prints bytes fetched and ms for full vs range
    /// read (numbers recorded in docs/S3_READ.md).
    #[test]
    #[ignore]
    fn test_taxi_s3_read_e1_e2_e3_with_numbers() {
        use std::time::Instant;
        let path = std::path::PathBuf::from(
            std::env::var("KORE_TAXI_PARQUET")
                .expect("set KORE_TAXI_PARQUET to a local copy of yellow_tripdata_2024-01.parquet"),
        );
        let root = path.parent().unwrap().to_path_buf();
        let key = path.file_name().unwrap().to_str().unwrap().to_string();
        let url = format!("s3://kore-test/{key}");
        let store = LocalStore::new(&root);
        let size = store.object_size(&key).unwrap();

        // E1
        let t = Instant::now();
        let local = kore_parquet::ParquetReader::new(&path).read().unwrap();
        let local_ms = t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        let remote = load_from_url_with_store(&url, &store).unwrap();
        let full_ms = t.elapsed().as_secs_f64() * 1e3;
        assert_same(&local, &remote);
        println!("E1 rows={} cols={} file_bytes={size}", remote.num_rows, remote.columns.len());
        println!("NUM local_file_read_ms={local_ms:.1}");
        println!("NUM full_get_read bytes_fetched={size} requests=1 ms={full_ms:.1}");

        // E2
        let mut a = kore_sql::KqlContext::new();
        let mut b = kore_sql::KqlContext::new();
        a.register("trips", local.clone());
        b.register("trips", remote);
        for sql in [
            "SELECT payment_type, COUNT(*) AS n, SUM(fare_amount) AS fare FROM trips GROUP BY payment_type ORDER BY payment_type",
            "SELECT COUNT(*) AS n, AVG(trip_distance) AS d FROM trips WHERE passenger_count > 2",
            "SELECT PULocationID, SUM(total_amount) AS t FROM trips GROUP BY PULocationID ORDER BY t DESC LIMIT 10",
        ] {
            let ra = sql_rows(&a, sql);
            let rb = sql_rows(&b, sql);
            assert!(ra.num_rows > 0, "{sql}");
            assert_same(&ra, &rb);
            println!("E2 ok rows={} : {sql}", ra.num_rows);
        }

        // E3: all columns via ranges, then 2 columns of all row groups, then
        // 2 columns of the last row group only.
        let t = Instant::now();
        let (all, st) = load_parquet_ranged(&store, &key, None, None).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        assert_same(&local, &all);
        println!(
            "NUM range_all_cols bytes_fetched={} requests={} row_groups={} ms={ms:.1}",
            st.bytes_fetched, st.requests, st.row_groups_read
        );
        let n_rg = st.row_groups_read;

        let cols = ["fare_amount", "trip_distance"];
        let t = Instant::now();
        let (two, st2) = load_parquet_ranged(&store, &key, Some(&cols), None).unwrap();
        let ms2 = t.elapsed().as_secs_f64() * 1e3;
        assert_eq!(two.num_rows, local.num_rows);
        for c in &two.columns {
            let want = local.columns.iter().find(|x| x.name == c.name).unwrap();
            assert_eq!(c.data, want.data, "column {}", c.name);
        }
        println!("NUM range_2_cols bytes_fetched={} requests={} ms={ms2:.1}", st2.bytes_fetched, st2.requests);

        let last = n_rg - 1;
        let t = Instant::now();
        let (one, st3) = load_parquet_ranged(&store, &key, Some(&cols), Some(&[last])).unwrap();
        let ms3 = t.elapsed().as_secs_f64() * 1e3;
        let start = local.num_rows - one.num_rows;
        let idx: Vec<usize> = (start..local.num_rows).collect();
        let want = local.select_rows(&idx);
        for c in &one.columns {
            let w = want.columns.iter().find(|x| x.name == c.name).unwrap();
            assert_eq!(c.data, w.data, "column {}", c.name);
        }
        println!(
            "NUM range_2_cols_last_rg rows={} bytes_fetched={} requests={} ms={ms3:.1}",
            one.num_rows, st3.bytes_fetched, st3.requests
        );
    }
}
