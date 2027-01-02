use super::*;
use std::collections::BTreeMap;

use arrow_array::{ArrayRef, BooleanArray, Date32Array, Float64Array, Int64Array, RecordBatch, StringArray};
use arrow_schema::{DataType, Field as AField, Schema as ASchema};
use kore_iceberg::avro::{record, write_container, Value};
use kore_iceberg::table::{days_from_civil, Datum};
use kore_object_store::LocalStore;

const BUCKET: &str = "s3://test-bucket/";

fn key_of(p: &str) -> Result<String, KoreError> {
    p.strip_prefix(BUCKET)
        .map(str::to_string)
        .ok_or_else(|| KoreError::InvalidArgument(format!("not in the test bucket: {p}")))
}

/// One table row of the model.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: i64,
    label: String,
    d: i64,
    amt: f64,
    flag: Option<bool>,
}

fn row(id: i64, with_flag: bool) -> Row {
    Row {
        id,
        label: format!("n{id}"),
        d: days_from_civil(2024 + id % 3, 1 + id % 12, 1 + id % 28),
        amt: id as f64 * 1.5,
        flag: if with_flag { Some(id % 2 == 0) } else { None },
    }
}

fn bucket4(id: i64) -> i64 {
    match apply_transform(&Transform::Bucket(4), &IceType::Long, &Datum::Int(id)) {
        Some(Datum::Int(b)) => b,
        _ => unreachable!(),
    }
}
fn year(d: i64) -> i64 {
    table::civil_from_days(d).0 - 1970
}

fn fid(name: &str, ty: DataType, id: i32) -> AField {
    AField::new(name, ty, true).with_metadata([("PARQUET:field_id".to_string(), id.to_string())].into())
}

/// Parquet bytes of `rows` (row groups of 7 rows); `v1` = written with the renamed and added columns.
fn data_file(rows: &[Row], v1: bool) -> Vec<u8> {
    let mut fields = vec![
        fid("id", DataType::Int64, 1),
        fid(if v1 { "label" } else { "name" }, DataType::Utf8, 2),
        fid("d", DataType::Date32, 3),
        fid("amt", DataType::Float64, 4),
    ];
    let mut cols: Vec<ArrayRef> = vec![
        Arc::new(Int64Array::from(rows.iter().map(|r| r.id).collect::<Vec<_>>())),
        Arc::new(StringArray::from(rows.iter().map(|r| r.label.clone()).collect::<Vec<_>>())),
        Arc::new(Date32Array::from(rows.iter().map(|r| r.d as i32).collect::<Vec<_>>())),
        Arc::new(Float64Array::from(rows.iter().map(|r| r.amt).collect::<Vec<_>>())),
    ];
    if v1 {
        fields.push(fid("flag", DataType::Boolean, 5));
        cols.push(Arc::new(BooleanArray::from(rows.iter().map(|r| r.flag).collect::<Vec<_>>())));
    }
    parquet_bytes(Arc::new(ASchema::new(fields)), cols)
}

fn parquet_bytes(schema: Arc<ASchema>, cols: Vec<ArrayRef>) -> Vec<u8> {
    let batch = RecordBatch::try_new(schema.clone(), cols).unwrap();
    let props = parquet::file::properties::WriterProperties::builder().set_max_row_group_size(7).build();
    let mut buf = Vec::new();
    let mut w = parquet::arrow::ArrowWriter::try_new(&mut buf, schema, Some(props)).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    buf
}

fn delete_file(target: &str, pos: &[i64]) -> Vec<u8> {
    let schema = Arc::new(ASchema::new(vec![
        fid("file_path", DataType::Utf8, 2_147_483_546),
        fid("pos", DataType::Int64, 2_147_483_545),
    ]));
    parquet_bytes(
        schema,
        vec![Arc::new(StringArray::from(vec![target; pos.len()])), Arc::new(Int64Array::from(pos.to_vec()))],
    )
}

const LIST_SCHEMA: &str = r#"{"type":"record","name":"manifest_file","fields":[
 {"name":"manifest_path","type":"string"},{"name":"manifest_length","type":"long"},{"name":"partition_spec_id","type":"int"},
 {"name":"content","type":"int"},{"name":"sequence_number","type":"long"},{"name":"min_sequence_number","type":"long"},
 {"name":"added_snapshot_id","type":"long"},
 {"name":"partitions","type":["null",{"type":"array","items":{"type":"record","name":"r508","fields":[
   {"name":"contains_null","type":"boolean"},{"name":"contains_nan","type":["null","boolean"]},
   {"name":"lower_bound","type":["null","bytes"]},{"name":"upper_bound","type":["null","bytes"]}]}}]}]}"#;

fn entry_schema(partition_fields: &str) -> String {
    format!(
        r#"{{"type":"record","name":"manifest_entry","fields":[
 {{"name":"status","type":"int"}},{{"name":"snapshot_id","type":["null","long"]}},
 {{"name":"sequence_number","type":["null","long"]}},{{"name":"file_sequence_number","type":["null","long"]}},
 {{"name":"data_file","type":{{"type":"record","name":"r2","fields":[
   {{"name":"content","type":"int"}},{{"name":"file_path","type":"string"}},{{"name":"file_format","type":"string"}},
   {{"name":"partition","type":{{"type":"record","name":"r102","fields":[{partition_fields}]}}}},
   {{"name":"record_count","type":"long"}},{{"name":"file_size_in_bytes","type":"long"}},
   {{"name":"null_value_counts","type":["null",{{"type":"array","items":{{"type":"record","name":"k121_v122","fields":[{{"name":"key","type":"int"}},{{"name":"value","type":"long"}}]}}}}]}},
   {{"name":"lower_bounds","type":["null",{{"type":"array","items":{{"type":"record","name":"k126_v127","fields":[{{"name":"key","type":"int"}},{{"name":"value","type":"bytes"}}]}}}}]}},
   {{"name":"upper_bounds","type":["null",{{"type":"array","items":"k126_v127"}}]}},
   {{"name":"equality_ids","type":["null",{{"type":"array","items":"int"}}]}}]}}}}]}}"#
    )
}

const PART_FIELDS: &str = r#"{"name":"id_bucket","type":["null","int"]},{"name":"d_year","type":["null","int"]}"#;

/// A file as a manifest entry describes it.
struct Entry {
    status: i32,
    seq: Option<i64>,
    content: i32,
    path: String,
    part: Vec<Value>,
    rows: i64,
    size: i64,
    bounds: Option<(Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>)>,
    eq_ids: Vec<i32>,
}

fn manifest(schema: &str, entries: &[Entry]) -> Vec<u8> {
    let recs: Vec<Value> = entries
        .iter()
        .map(|e| {
            let kv = |k: i32, v: &[u8]| record(vec![("key", Value::Int(k)), ("value", Value::Bytes(v.to_vec()))]);
            let (lo, hi) = match &e.bounds {
                Some((id_lo, id_hi, d_lo, d_hi)) => {
                    (Value::Array(vec![kv(1, id_lo), kv(3, d_lo)]), Value::Array(vec![kv(1, id_hi), kv(3, d_hi)]))
                }
                None => (Value::Null, Value::Null),
            };
            record(vec![
                ("status", Value::Int(e.status)),
                ("snapshot_id", Value::Null),
                ("sequence_number", e.seq.map(Value::Long).unwrap_or(Value::Null)),
                ("file_sequence_number", Value::Null),
                (
                    "data_file",
                    record(vec![
                        ("content", Value::Int(e.content)),
                        ("file_path", Value::Str(e.path.clone())),
                        ("file_format", Value::Str("PARQUET".into())),
                        (
                            "partition",
                            record(if e.part.len() == 2 {
                                vec![("id_bucket", e.part[0].clone()), ("d_year", e.part[1].clone())]
                            } else {
                                vec![("region", e.part[0].clone())]
                            }),
                        ),
                        ("record_count", Value::Long(e.rows)),
                        ("file_size_in_bytes", Value::Long(e.size)),
                        ("null_value_counts", Value::Null),
                        ("lower_bounds", lo),
                        ("upper_bounds", hi),
                        (
                            "equality_ids",
                            if e.eq_ids.is_empty() {
                                Value::Null
                            } else {
                                Value::Array(e.eq_ids.iter().map(|i| Value::Int(*i)).collect())
                            },
                        ),
                    ]),
                ),
            ])
        })
        .collect();
    write_container(schema, &[("format-version", b"2")], &recs, "deflate").unwrap()
}

/// (path, spec, content, seq, added snapshot, summaries) of one manifest list entry.
fn manifest_list(items: &[(String, i32, i64, i64, Vec<(i64, i64)>)]) -> Vec<u8> {
    let recs: Vec<Value> = items
        .iter()
        .map(|(path, content, seq, snap, sums)| {
            record(vec![
                ("manifest_path", Value::Str(path.clone())),
                ("manifest_length", Value::Long(1)),
                ("partition_spec_id", Value::Int(0)),
                ("content", Value::Int(*content)),
                ("sequence_number", Value::Long(*seq)),
                ("min_sequence_number", Value::Long(*seq)),
                ("added_snapshot_id", Value::Long(*snap)),
                (
                    "partitions",
                    Value::Array(
                        sums.iter()
                            .map(|(lo, hi)| {
                                record(vec![
                                    ("contains_null", Value::Bool(false)),
                                    ("contains_nan", Value::Null),
                                    ("lower_bound", Value::Bytes((*lo as i32).to_le_bytes().to_vec())),
                                    ("upper_bound", Value::Bytes((*hi as i32).to_le_bytes().to_vec())),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();
    write_container(LIST_SCHEMA, &[], &recs, "snappy").unwrap()
}

struct Fixture {
    store: Arc<dyn ObjectStore>,
    meta_key: String,
    snap1: i64,
    /// live rows of each snapshot (model)
    rows1: Vec<Row>,
    rows2: Vec<Row>,
}

fn fixture(tag: &str, with_equality_delete: bool) -> Fixture {
    let dir = std::env::temp_dir().join(format!("kore_iceberg_{tag}"));
    std::fs::remove_dir_all(&dir).ok();
    let store: Arc<dyn ObjectStore> = Arc::new(LocalStore::new(&dir));
    let put = |path: &str, b: &[u8]| store.put(&key_of(path).unwrap(), b).unwrap();
    let t = format!("{BUCKET}warehouse/tbl");

    // group 1 (snapshot 1, old schema) and group 2 (snapshot 2, new schema), one file per (bucket, year)
    let group = |ids: std::ops::Range<i64>, v1: bool| {
        let mut g: BTreeMap<(i64, i64), Vec<Row>> = BTreeMap::new();
        for id in ids {
            let r = row(id, v1);
            g.entry((bucket4(id), year(r.d))).or_default().push(r);
        }
        g
    };
    let mut files1 = Vec::new(); // (path, part, rows, size)
    for ((b, y), rows) in group(0..300, false) {
        let path = format!("{t}/data/g1-b{b}-y{y}.parquet");
        let bytes = data_file(&rows, false);
        put(&path, &bytes);
        files1.push((path, (b, y), rows, bytes.len() as i64));
    }
    let mut files2 = Vec::new();
    for ((b, y), rows) in group(300..600, true) {
        let path = format!("{t}/data/g2-b{b}-y{y}.parquet");
        let bytes = data_file(&rows, true);
        put(&path, &bytes);
        files2.push((path, (b, y), rows, bytes.len() as i64));
    }
    let bounds = |rows: &[Row]| {
        let (ilo, ihi) = (rows.iter().map(|r| r.id).min().unwrap(), rows.iter().map(|r| r.id).max().unwrap());
        let (dlo, dhi) = (rows.iter().map(|r| r.d).min().unwrap(), rows.iter().map(|r| r.d).max().unwrap());
        (
            ilo.to_le_bytes().to_vec(),
            ihi.to_le_bytes().to_vec(),
            (dlo as i32).to_le_bytes().to_vec(),
            (dhi as i32).to_le_bytes().to_vec(),
        )
    };
    let part = |b: i64, y: i64| vec![Value::Int(b as i32), Value::Int(y as i32)];
    let entry = |status, seq, f: &(String, (i64, i64), Vec<Row>, i64), with_bounds: bool| Entry {
        status,
        seq,
        content: 0,
        path: f.0.clone(),
        part: part(f.1 .0, f.1 .1),
        rows: f.2.len() as i64,
        size: f.3,
        bounds: with_bounds.then(|| bounds(&f.2)),
        eq_ids: vec![],
    };
    let es = entry_schema(PART_FIELDS);
    let sums = |fs: &[&(String, (i64, i64), Vec<Row>, i64)]| {
        vec![
            (fs.iter().map(|f| f.1 .0).min().unwrap(), fs.iter().map(|f| f.1 .0).max().unwrap()),
            (fs.iter().map(|f| f.1 .1).min().unwrap(), fs.iter().map(|f| f.1 .1).max().unwrap()),
        ]
    };

    // snapshot 1: group 1 added (sequence numbers inherited)
    let m1a = format!("{t}/metadata/m1-added.avro");
    put(
        &m1a,
        &manifest(&es, &files1.iter().enumerate().map(|(i, f)| entry(1, None, f, i % 2 == 0)).collect::<Vec<_>>()),
    );
    let l1 = format!("{t}/metadata/snap-1.avro");
    put(&l1, &manifest_list(&[(m1a, 0, 1, 1, sums(&files1.iter().collect::<Vec<_>>()))]));

    // snapshot 2: group 1 existing (seq 1) except file 0 removed; group 2 added; position deletes
    let m1e = format!("{t}/metadata/m1-existing.avro");
    put(
        &m1e,
        &manifest(
            &es,
            &files1
                .iter()
                .enumerate()
                .map(|(i, f)| entry(if i == 0 { 2 } else { 0 }, Some(1), f, i % 2 == 0))
                .collect::<Vec<_>>(),
        ),
    );
    let m2 = format!("{t}/metadata/m2-added.avro");
    put(
        &m2,
        &manifest(&es, &files2.iter().enumerate().map(|(i, f)| entry(1, None, f, i % 3 == 0)).collect::<Vec<_>>()),
    );
    let (f1, f2, g) = (&files1[1], &files2[0], &files2[1]);
    let del =
        |name: &str, target: &(String, (i64, i64), Vec<Row>, i64), pos: &[i64], seq: Option<i64>, content: i32| {
            let path = format!("{t}/data/{name}.parquet");
            let bytes = delete_file(&target.0, pos);
            put(&path, &bytes);
            Entry {
                status: 1,
                seq,
                content,
                path,
                part: part(target.1 .0, target.1 .1),
                rows: pos.len() as i64,
                size: bytes.len() as i64,
                bounds: None,
                eq_ids: if content == 2 { vec![1] } else { vec![] },
            }
        };
    let mut dels = vec![
        del("del-a", f1, &[0, 3, 8, 9, 3], None, 1), // group-1 file, seq 2 >= 1: applies (3 twice)
        del("del-b", f2, &[1, 2], None, 1),          // group-2 file, seq 2 >= 2: applies
        del("del-stale", g, &[0], Some(1), 1),       // seq 1 < 2: must not apply
    ];
    if with_equality_delete {
        dels.push(del("del-eq", g, &[0], Some(3), 2));
    }
    let m3 = format!("{t}/metadata/m3-deletes.avro");
    put(&m3, &manifest(&es, &dels));
    let l2 = format!("{t}/metadata/snap-2.avro");
    let s1: Vec<_> = files1.iter().collect();
    let s2: Vec<_> = files2.iter().collect();
    put(&l2, &manifest_list(&[(m1e, 0, 1, 1, sums(&s1)), (m2, 0, 2, 2, sums(&s2)), (m3, 1, 2, 2, sums(&s2))]));

    let meta = format!(
        r#"{{"format-version":2,"table-uuid":"u","location":"{t}","last-sequence-number":2,"last-updated-ms":2000,
      "last-column-id":5,"current-schema-id":1,
      "schemas":[{{"type":"struct","schema-id":0,"fields":[{{"id":1,"name":"id","required":false,"type":"long"}},{{"id":2,"name":"name","required":false,"type":"string"}},
                  {{"id":3,"name":"d","required":false,"type":"date"}},{{"id":4,"name":"amt","required":false,"type":"double"}}]}},
                 {{"type":"struct","schema-id":1,"fields":[{{"id":1,"name":"id","required":false,"type":"long"}},{{"id":2,"name":"label","required":false,"type":"string"}},
                  {{"id":3,"name":"d","required":false,"type":"date"}},{{"id":4,"name":"amt","required":false,"type":"double"}},{{"id":5,"name":"flag","required":false,"type":"boolean"}}]}}],
      "default-spec-id":0,"partition-specs":[{{"spec-id":0,"fields":[{{"name":"id_bucket","transform":"bucket[4]","source-id":1,"field-id":1000}},{{"name":"d_year","transform":"year","source-id":3,"field-id":1001}}]}}],
      "last-partition-id":1001,"default-sort-order-id":0,"sort-orders":[{{"order-id":0,"fields":[]}}],"properties":{{}},
      "current-snapshot-id":2,
      "snapshots":[{{"snapshot-id":1,"sequence-number":1,"timestamp-ms":1000,"manifest-list":"{l1}","schema-id":0,"summary":{{"operation":"append"}}}},
                   {{"snapshot-id":2,"parent-snapshot-id":1,"sequence-number":2,"timestamp-ms":2000,"manifest-list":"{l2}","schema-id":1,"summary":{{"operation":"overwrite"}}}}],
      "snapshot-log":[{{"timestamp-ms":1000,"snapshot-id":1}},{{"timestamp-ms":2000,"snapshot-id":2}}],"metadata-log":[]}}"#
    );
    let meta_path = format!("{t}/metadata/00002-x.metadata.json");
    put(&meta_path, meta.as_bytes());

    // the model
    let rows1: Vec<Row> = files1.iter().flat_map(|f| f.2.clone()).collect();
    let mut rows2 = Vec::new();
    for (i, f) in files1.iter().enumerate() {
        if i == 0 {
            continue;
        }
        for (p, r) in f.2.iter().enumerate() {
            if i == 1 && [0, 3, 8, 9].contains(&p) {
                continue;
            }
            rows2.push(r.clone());
        }
    }
    for (i, f) in files2.iter().enumerate() {
        for (p, r) in f.2.iter().enumerate() {
            if i == 0 && [1, 2].contains(&p) {
                continue;
            }
            rows2.push(r.clone());
        }
    }
    assert!(f1.2.len() > 9 && f2.2.len() > 2, "fixture files too small");
    Fixture { store, meta_key: key_of(&meta_path).unwrap(), snap1: 1, rows1, rows2 }
}

fn cell(c: &ColumnData, r: usize) -> String {
    match c {
        ColumnData::Int64(v) => format!("{:?}", v[r]),
        ColumnData::Float64(v) => format!("{:?}", v[r]),
        ColumnData::Bool(v) => format!("{:?}", v[r]),
        ColumnData::Str(v) => format!("{:?}", v[r]),
        ColumnData::StrDict { codes, dict } => format!("{:?}", dict.get(codes[r] as usize)),
    }
}

fn rows_of(b: &DataBlock) -> Vec<String> {
    let mut v: Vec<String> =
        (0..b.num_rows).map(|r| b.columns.iter().map(|c| cell(&c.data, r)).collect::<Vec<_>>().join("|")).collect();
    v.sort();
    v
}

fn model(rows: &[Row], keep: impl Fn(&Row) -> bool, cols: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = rows
        .iter()
        .filter(|r| keep(r))
        .map(|r| {
            cols.iter()
                .map(|c| match *c {
                    "id" => format!("{:?}", Some(r.id)),
                    "label" | "name" => format!("{:?}", Some(r.label.clone())),
                    "d" => format!("{:?}", Some(dt::fmt_date(r.d))),
                    "amt" => format!("{:?}", Some(r.amt)),
                    "flag" => format!("{:?}", r.flag),
                    _ => unreachable!(),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect();
    v.sort();
    v
}

fn run(fx: &Fixture, o: &IcebergScan) -> (DataBlock, IcebergReport) {
    scan_iceberg(fx.store.clone(), &fx.meta_key, &key_of, o).unwrap()
}

fn with(filter: &str) -> IcebergScan {
    IcebergScan { filter: Some(filter.into()), threads: 4, ..Default::default() }
}

#[test]
fn current_snapshot_applies_deletes_and_schema_evolution() {
    let fx = fixture("current", false);
    let (b, r) = run(&fx, &IcebergScan { threads: 4, ..Default::default() });
    let names: Vec<&str> = b.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "label", "d", "amt", "flag"]);
    assert_eq!(rows_of(&b), model(&fx.rows2, |_| true, &["id", "label", "d", "amt", "flag"]));
    assert_eq!(r.snapshot_id, Some(2));
    assert_eq!(
        r.deleted_positions, 6,
        "4 + 2 positions; the stale delete file and the duplicate position do not count"
    );
    assert_eq!(
        r.delete_files_read, 3,
        "the stale delete file may apply to a same-partition group-1 file, so it is read"
    );
}

#[test]
fn filters_prune_and_match_unpruned() {
    let fx = fixture("filters", false);
    let cases: Vec<(&str, Box<dyn Fn(&Row) -> bool>)> = vec![
        ("id IN (5, 17, 351, 599)", Box::new(|r: &Row| [5, 17, 351, 599].contains(&r.id))),
        ("id = 7", Box::new(|r: &Row| r.id == 7)),
        ("d >= DATE '2026-01-01'", Box::new(|r: &Row| r.d >= days_from_civil(2026, 1, 1))),
        ("d < DATE '2024-06-01' AND amt > 100", Box::new(|r: &Row| r.d < days_from_civil(2024, 6, 1) && r.amt > 100.0)),
        ("label = 'n9' OR label = 'n360'", Box::new(|r: &Row| r.label == "n9" || r.label == "n360")),
        ("flag IS NULL AND id < 20", Box::new(|r: &Row| r.flag.is_none() && r.id < 20)),
        ("flag", Box::new(|r: &Row| r.flag == Some(true))),
        (
            "id IN (1, 2) OR d = DATE '2025-02-03'",
            Box::new(|r: &Row| [1, 2].contains(&r.id) || r.d == days_from_civil(2025, 2, 3)),
        ),
    ];
    for (f, keep) in cases {
        let want = model(&fx.rows2, keep, &["id", "label", "d", "amt", "flag"]);
        let (b, r) = run(&fx, &with(f));
        assert_eq!(rows_of(&b), want, "{f}");
        let (b2, r2) = run(&fx, &IcebergScan { prune: false, probe: false, ..with(f) });
        assert_eq!(rows_of(&b2), want, "{f} without pruning");
        assert_eq!(r2.data_files_skipped, 0);
        if f.starts_with("id IN (5") || f == "id = 7" || f.starts_with("d >=") {
            assert!(r.data_files_skipped > 0, "{f} should skip files: {r:?}");
        }
    }
}

#[test]
fn bucket_pruning_reads_only_matching_buckets() {
    let fx = fixture("buckets", false);
    let (b, r) = run(&fx, &with("id = 7"));
    assert_eq!(b.num_rows, 1);
    // only files of id 7's bucket are read: at most one per (group, year) = 6 of them
    assert!(r.data_files_skipped >= r.data_files - 6 && r.data_files >= 20, "{r:?}");
}

#[test]
fn manifest_summaries_skip_manifests() {
    let fx = fixture("manifests", false);
    let (b, r) =
        run(&fx, &IcebergScan { columns: Some(vec!["ID".into(), "amt".into()]), ..with("d >= DATE '2030-01-01'") });
    assert_eq!(b.num_rows, 0);
    assert_eq!(b.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "amt"]);
    assert_eq!(r.manifests_skipped, 3, "every manifest's years end in 2026: {r:?}");
}

#[test]
fn time_travel_reads_the_old_snapshot_and_schema() {
    let fx = fixture("travel", false);
    let want = model(&fx.rows1, |_| true, &["id", "name", "d", "amt"]);
    for sel in [SnapshotSel::Id(fx.snap1), SnapshotSel::AsOfMs(1500)] {
        let (b, r) = run(&fx, &IcebergScan { snapshot: sel.clone(), threads: 4, ..Default::default() });
        assert_eq!(
            b.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["id", "name", "d", "amt"],
            "{sel:?}"
        );
        assert_eq!(rows_of(&b), want, "{sel:?}");
        assert_eq!(r.deleted_positions, 0);
    }
    assert!(scan_iceberg(
        fx.store.clone(),
        &fx.meta_key,
        &key_of,
        &IcebergScan { snapshot: SnapshotSel::AsOfMs(10), ..Default::default() }
    )
    .is_err());
}

#[test]
fn probe_and_deletes_together() {
    let fx = fixture("probe", false);
    // positions 0, 3, 8, 9 of the second group-1 file and 1, 2 of the first group-2 file are deleted;
    // ask for every id so the probe passes rows inside deleted positions too
    let ids: Vec<String> = (0..600).map(|i| i.to_string()).collect();
    let f = format!("id IN ({})", ids.join(","));
    let want = model(&fx.rows2, |_| true, &["id", "amt"]);
    for probe in [true, false] {
        let (b, _) = run(&fx, &IcebergScan { columns: Some(vec!["id".into(), "amt".into()]), probe, ..with(&f) });
        assert_eq!(rows_of(&b), want, "probe={probe}");
    }
}

#[test]
fn equality_deletes_are_refused() {
    let fx = fixture("eqdel", true);
    let e = scan_iceberg(fx.store.clone(), &fx.meta_key, &key_of, &IcebergScan { threads: 2, ..Default::default() })
        .unwrap_err();
    assert!(e.to_string().contains("equality deletes are not supported"), "{e}");
}

#[test]
fn unknown_column_is_an_error() {
    let fx = fixture("badcol", false);
    let e = scan_iceberg(
        fx.store.clone(),
        &fx.meta_key,
        &key_of,
        &IcebergScan { columns: Some(vec!["nope".into()]), ..Default::default() },
    )
    .unwrap_err();
    assert!(e.to_string().contains("column nope is not in the table"), "{e}");
}

#[test]
fn identity_partition_fills_a_column_the_file_lacks() {
    let dir = std::env::temp_dir().join("kore_iceberg_identity");
    std::fs::remove_dir_all(&dir).ok();
    let store: Arc<dyn ObjectStore> = Arc::new(LocalStore::new(&dir));
    let t = format!("{BUCKET}w/ident");
    let put = |path: &str, b: &[u8]| store.put(&key_of(path).unwrap(), b).unwrap();
    let schema = Arc::new(ASchema::new(vec![fid("id", DataType::Int64, 1)]));
    let mut entries = Vec::new();
    for (i, region) in ["east", "west"].iter().enumerate() {
        let path = format!("{t}/data/{region}.parquet");
        let bytes =
            parquet_bytes(schema.clone(), vec![Arc::new(Int64Array::from(vec![i as i64 * 10, i as i64 * 10 + 1]))]);
        put(&path, &bytes);
        entries.push(Entry {
            status: 1,
            seq: None,
            content: 0,
            path,
            part: vec![Value::Str(region.to_string())],
            rows: 2,
            size: bytes.len() as i64,
            bounds: None,
            eq_ids: vec![],
        });
    }
    let m = format!("{t}/metadata/m.avro");
    put(&m, &manifest(&entry_schema(r#"{"name":"region","type":["null","string"]}"#), &entries));
    let l = format!("{t}/metadata/snap.avro");
    put(&l, &manifest_list(&[(m, 0, 1, 1, vec![])]));
    let meta = format!(
        r#"{{"format-version":2,"location":"{t}","current-schema-id":0,
      "schemas":[{{"schema-id":0,"fields":[{{"id":1,"name":"id","required":true,"type":"long"}},{{"id":2,"name":"region","required":false,"type":"string"}}]}}],
      "default-spec-id":0,"partition-specs":[{{"spec-id":0,"fields":[{{"name":"region","transform":"identity","source-id":2,"field-id":1000}}]}}],
      "current-snapshot-id":1,"snapshots":[{{"snapshot-id":1,"sequence-number":1,"timestamp-ms":1,"manifest-list":"{l}"}}]}}"#
    );
    put(&format!("{t}/metadata/v1.metadata.json"), meta.as_bytes());
    let mk = key_of(&format!("{t}/metadata/v1.metadata.json")).unwrap();
    let (b, _) = scan_iceberg(store.clone(), &mk, &key_of, &IcebergScan::default()).unwrap();
    assert_eq!(
        rows_of(&b),
        ["Some(0)|Some(\"east\")", "Some(1)|Some(\"east\")", "Some(10)|Some(\"west\")", "Some(11)|Some(\"west\")"]
    );
    let (b, r) = scan_iceberg(store.clone(), &mk, &key_of, &with("region = 'west'")).unwrap();
    assert_eq!(rows_of(&b), ["Some(10)|Some(\"west\")", "Some(11)|Some(\"west\")"]);
    assert_eq!(r.data_files_skipped, 1);
    // the latest metadata file of the table directory
    let latest = table::latest_metadata_key(store.as_ref(), &key_of(&t).unwrap()).unwrap();
    assert!(latest.replace('\\', "/").ends_with("ident/metadata/v1.metadata.json"), "{latest}");
    assert_eq!(store.get(&latest).unwrap(), store.get(&mk).unwrap());
}

/// Evidence records (docs/DIRECTION.md P1): the report lists exactly the data files read and the delete files
/// applied; a re-scan pinned to the recorded snapshot reads the same files and gives the same table content.
#[test]
fn evidence_lists_exactly_the_files_read() {
    use std::collections::BTreeSet;
    let fx = fixture("evidence", false);
    let dir = std::env::temp_dir().join("kore_iceberg_evidence");
    // independent truth: every data file in the store with the ids it holds (read on its own)
    let mut ids_of: BTreeMap<String, BTreeSet<i64>> = BTreeMap::new();
    for o in fx.store.list("warehouse/tbl/data/").unwrap() {
        if !o.path.ends_with(".parquet") {
            continue;
        }
        let key = o.path.replace('\\', "/");
        let key = key[key.find("warehouse/").unwrap()..].to_string(); // the store key
        let b = kore_parquet::ParquetReader::new(dir.join(&key).to_str().unwrap()).read().unwrap();
        let Some(c) = b.columns.iter().find(|c| c.name == "id") else { continue }; // delete files have file_path, pos
        let ColumnData::Int64(v) = &c.data else { panic!("id is not Int64") };
        ids_of.insert(key, v.iter().flatten().copied().collect());
    }
    let files_with = |ids: &BTreeSet<i64>| -> BTreeSet<String> {
        ids_of.iter().filter(|(_, s)| !s.is_disjoint(ids)).map(|(k, _)| k.clone()).collect()
    };
    let listed = |r: &IcebergReport| -> BTreeSet<String> { r.scan.files.iter().map(|f| f.key.clone()).collect() };

    // current snapshot, no filter: exactly the files holding the snapshot's rows
    let (b, r) = run(&fx, &IcebergScan { threads: 4, ..Default::default() });
    let ids2: BTreeSet<i64> = fx.rows2.iter().map(|x| x.id).collect();
    assert_eq!(listed(&r), files_with(&ids2));
    assert_eq!(r.scan.files.len(), r.data_files - r.data_files_skipped);
    assert_eq!(r.scan.files.iter().map(|f| f.rows_out).sum::<usize>(), b.num_rows);
    assert_eq!(r.delete_files.len(), r.delete_files_read);
    assert_eq!(r.delete_files.len(), 3);
    assert!(r.delete_files.iter().all(|d| key_of(d).is_ok_and(|k| fx.store.get(&k).is_ok())));
    assert_eq!(r.metadata_key, fx.meta_key);

    // the old snapshot: its own files
    let (_, r1) = run(&fx, &IcebergScan { snapshot: SnapshotSel::Id(fx.snap1), threads: 4, ..Default::default() });
    let ids1: BTreeSet<i64> = fx.rows1.iter().map(|x| x.id).collect();
    assert_eq!(listed(&r1), files_with(&ids1));
    assert!(r1.delete_files.is_empty());
    assert_ne!(listed(&r1), listed(&r));

    // a pruning filter: files with output rows are exactly those holding the matching rows; nothing else is read
    let want: BTreeSet<i64> = [5, 17, 351, 599].into_iter().filter(|i| ids2.contains(i)).collect();
    let (_, rf) = run(&fx, &with("id IN (5, 17, 351, 599)"));
    let contributing: BTreeSet<String> =
        rf.scan.files.iter().filter(|f| f.rows_out > 0).map(|f| f.key.clone()).collect();
    assert_eq!(contributing, files_with(&want));
    assert!(listed(&rf).is_subset(&listed(&r)));
    assert_eq!(rf.scan.files.len(), rf.data_files - rf.data_files_skipped);
    assert!(rf.data_files_skipped > 0);

    // replay: pinned to the recorded snapshot, same files and same content
    let snap = r.snapshot_id.unwrap();
    let (b2, r2) = run(&fx, &IcebergScan { snapshot: SnapshotSel::Id(snap), threads: 2, ..Default::default() });
    assert_eq!(r2.scan.files, r.scan.files);
    assert_eq!(r2.delete_files, r.delete_files);
    assert_eq!(kore_sql::evidence::content_hash(&b2), kore_sql::evidence::content_hash(&b));
}

/// A snapshot whose data files are `files` (rows of each; an empty list = a 0-row file with no row group).
fn fixture_files(tag: &str, files: &[Vec<Row>]) -> (Arc<dyn ObjectStore>, String) {
    let dir = std::env::temp_dir().join(format!("kore_iceberg_{tag}"));
    std::fs::remove_dir_all(&dir).ok();
    let store: Arc<dyn ObjectStore> = Arc::new(LocalStore::new(&dir));
    let put = |path: &str, b: &[u8]| store.put(&key_of(path).unwrap(), b).unwrap();
    let t = format!("{BUCKET}warehouse/tbl");
    let mut entries = Vec::new();
    for (i, rows) in files.iter().enumerate() {
        let path = format!("{t}/data/f{i}.parquet");
        let bytes = data_file(rows, false);
        put(&path, &bytes);
        entries.push(Entry {
            status: 1,
            seq: None,
            content: 0,
            path,
            part: vec![Value::Int(0), Value::Int(54)],
            rows: rows.len() as i64,
            size: bytes.len() as i64,
            bounds: None,
            eq_ids: vec![],
        });
    }
    let m = format!("{t}/metadata/m1.avro");
    put(&m, &manifest(&entry_schema(PART_FIELDS), &entries));
    let l = format!("{t}/metadata/snap-1.avro");
    put(&l, &manifest_list(&[(m, 0, 1, 1, vec![(0, 3), (0, 100)])]));
    let meta = format!(
        r#"{{"format-version":2,"table-uuid":"u","location":"{t}","last-sequence-number":1,"last-updated-ms":1000,
      "last-column-id":4,"current-schema-id":0,
      "schemas":[{{"type":"struct","schema-id":0,"fields":[{{"id":1,"name":"id","required":false,"type":"long"}},{{"id":2,"name":"name","required":false,"type":"string"}},
                  {{"id":3,"name":"d","required":false,"type":"date"}},{{"id":4,"name":"amt","required":false,"type":"double"}}]}}],
      "default-spec-id":0,"partition-specs":[{{"spec-id":0,"fields":[{{"name":"id_bucket","transform":"bucket[4]","source-id":1,"field-id":1000}},{{"name":"d_year","transform":"year","source-id":3,"field-id":1001}}]}}],
      "last-partition-id":1001,"default-sort-order-id":0,"sort-orders":[{{"order-id":0,"fields":[]}}],"properties":{{}},
      "current-snapshot-id":1,
      "snapshots":[{{"snapshot-id":1,"sequence-number":1,"timestamp-ms":1000,"manifest-list":"{l}","schema-id":0,"summary":{{"operation":"append"}}}}],
      "snapshot-log":[{{"timestamp-ms":1000,"snapshot-id":1}}],"metadata-log":[]}}"#
    );
    let meta_path = format!("{t}/metadata/00001-x.metadata.json");
    put(&meta_path, meta.as_bytes());
    (store, key_of(&meta_path).unwrap())
}

fn kinds(b: &DataBlock) -> Vec<(String, &'static str)> {
    b.columns
        .iter()
        .map(|c| {
            (
                c.name.clone(),
                match c.data {
                    ColumnData::Int64(_) => "int",
                    ColumnData::Float64(_) => "float",
                    ColumnData::Bool(_) => "bool",
                    ColumnData::Str(_) | ColumnData::StrDict { .. } => "text",
                },
            )
        })
        .collect()
}

#[test]
fn empty_data_file_keeps_schema() {
    // the data file has 0 rows and no row group; before the fix the scan failed with "has no row groups"
    let (store, key) = fixture_files("empty_only", &[vec![]]);
    for o in [
        IcebergScan { threads: 2, ..Default::default() },
        IcebergScan { filter: Some("id > 5".into()), threads: 2, ..Default::default() },
    ] {
        let (b, _) = scan_iceberg(store.clone(), &key, &key_of, &o).unwrap();
        assert_eq!(b.num_rows, 0);
        let want: Vec<(String, &str)> = [("id", "int"), ("name", "text"), ("d", "text"), ("amt", "float")]
            .iter()
            .map(|(n, k)| (n.to_string(), *k))
            .collect();
        assert_eq!(kinds(&b), want);
    }
    // an empty file next to a non-empty one: the rows of the non-empty one
    let rows: Vec<Row> = (0..5).map(|i| row(i, false)).collect();
    let (store, key) = fixture_files("empty_mixed", &[vec![], rows.clone()]);
    let (b, _) = scan_iceberg(store, &key, &key_of, &IcebergScan { threads: 2, ..Default::default() }).unwrap();
    assert_eq!(rows_of(&b), model(&rows, |_| true, &["id", "name", "d", "amt"]));
}
