//! Reading Apache Iceberg tables written by other engines (format versions 1 and 2).
//!
//! [`TableMetadata::parse`] reads a `*.metadata.json`; [`plan_files`] follows the chosen snapshot's
//! manifest list and manifests to the live data files and delete files. Values that partition
//! fields and column bounds hold are decoded per the Iceberg spec (transforms, single-value
//! binary serialization), so a caller can prune files before reading them.
//!
//! Spec: <https://iceberg.apache.org/spec/>.

use std::sync::Mutex;

use kore_core::KoreError;
use kore_object_store::ObjectStore;

use crate::avro::{self, Value};

fn err(m: impl Into<String>) -> KoreError {
    KoreError::InvalidArgument(format!("iceberg: {}", m.into()))
}

// ─── schema ──────────────────────────────────────────────────────────────────

/// A column type of an Iceberg schema.
#[derive(Debug, Clone, PartialEq)]
pub enum IceType {
    Boolean,
    Int,
    Long,
    Float,
    Double,
    Decimal {
        precision: u32,
        scale: u32,
    },
    Date,
    Time,
    /// `nanos` = `timestamp_ns` / `timestamptz_ns`; otherwise microseconds.
    Timestamp {
        tz: bool,
        nanos: bool,
    },
    String,
    Uuid,
    Fixed(usize),
    Binary,
    /// struct / list / map (not read by this reader).
    Nested(String),
}

impl IceType {
    fn parse(v: &serde_json::Value) -> IceType {
        match v {
            serde_json::Value::String(s) => {
                let s = s.as_str();
                match s {
                    "boolean" => IceType::Boolean,
                    "int" => IceType::Int,
                    "long" => IceType::Long,
                    "float" => IceType::Float,
                    "double" => IceType::Double,
                    "date" => IceType::Date,
                    "time" => IceType::Time,
                    "timestamp" => IceType::Timestamp { tz: false, nanos: false },
                    "timestamptz" => IceType::Timestamp { tz: true, nanos: false },
                    "timestamp_ns" => IceType::Timestamp { tz: false, nanos: true },
                    "timestamptz_ns" => IceType::Timestamp { tz: true, nanos: true },
                    "string" => IceType::String,
                    "uuid" => IceType::Uuid,
                    "binary" => IceType::Binary,
                    _ if s.starts_with("decimal(") => {
                        let inner = s.trim_start_matches("decimal(").trim_end_matches(')');
                        let mut it = inner.split(',').map(|x| x.trim().parse::<u32>().unwrap_or(0));
                        IceType::Decimal { precision: it.next().unwrap_or(0), scale: it.next().unwrap_or(0) }
                    }
                    _ if s.starts_with("fixed[") => {
                        IceType::Fixed(s.trim_start_matches("fixed[").trim_end_matches(']').parse().unwrap_or(0))
                    }
                    other => IceType::Nested(other.to_string()),
                }
            }
            serde_json::Value::Object(o) => {
                IceType::Nested(o.get("type").and_then(|t| t.as_str()).unwrap_or("nested").to_string())
            }
            _ => IceType::Nested("unknown".into()),
        }
    }
}

/// A top-level field of a schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub id: i32,
    pub name: String,
    pub required: bool,
    pub ty: IceType,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableSchema {
    pub id: i32,
    pub fields: Vec<Field>,
}

impl TableSchema {
    fn parse(v: &serde_json::Value) -> Result<TableSchema, KoreError> {
        let fields = v.get("fields").and_then(|f| f.as_array()).ok_or_else(|| err("schema without fields"))?;
        Ok(TableSchema {
            id: v.get("schema-id").and_then(|x| x.as_i64()).unwrap_or(0) as i32,
            fields: fields
                .iter()
                .map(|f| {
                    Ok(Field {
                        id: f.get("id").and_then(|x| x.as_i64()).ok_or_else(|| err("field without id"))? as i32,
                        name: f
                            .get("name")
                            .and_then(|x| x.as_str())
                            .ok_or_else(|| err("field without name"))?
                            .to_string(),
                        required: f.get("required").and_then(|x| x.as_bool()).unwrap_or(false),
                        ty: IceType::parse(f.get("type").unwrap_or(&serde_json::Value::Null)),
                    })
                })
                .collect::<Result<_, KoreError>>()?,
        })
    }
    pub fn field(&self, id: i32) -> Option<&Field> {
        self.fields.iter().find(|f| f.id == id)
    }
    pub fn field_by_name(&self, name: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.name.eq_ignore_ascii_case(name))
    }
}

// ─── partitioning ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum Transform {
    Identity,
    Bucket(u32),
    Truncate(u32),
    Year,
    Month,
    Day,
    Hour,
    Void,
    Unknown(String),
}

impl Transform {
    pub fn parse(s: &str) -> Transform {
        let arg = |p: &str| s.strip_prefix(p).and_then(|r| r.strip_suffix(']')).and_then(|n| n.trim().parse().ok());
        match s {
            "identity" => Transform::Identity,
            "year" => Transform::Year,
            "month" => Transform::Month,
            "day" => Transform::Day,
            "hour" => Transform::Hour,
            "void" => Transform::Void,
            _ => {
                if let Some(n) = arg("bucket[") {
                    Transform::Bucket(n)
                } else if let Some(n) = arg("truncate[") {
                    Transform::Truncate(n)
                } else {
                    Transform::Unknown(s.to_string())
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartitionField {
    pub source_id: i32,
    pub field_id: i32,
    pub name: String,
    pub transform: Transform,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartitionSpec {
    pub id: i32,
    pub fields: Vec<PartitionField>,
}

impl PartitionSpec {
    fn parse_fields(arr: &[serde_json::Value]) -> Vec<PartitionField> {
        arr.iter()
            .enumerate()
            .map(|(i, f)| PartitionField {
                source_id: f.get("source-id").and_then(|x| x.as_i64()).unwrap_or(-1) as i32,
                field_id: f.get("field-id").and_then(|x| x.as_i64()).unwrap_or(1000 + i as i64) as i32,
                name: f.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                transform: Transform::parse(f.get("transform").and_then(|x| x.as_str()).unwrap_or("")),
            })
            .collect()
    }
}

// ─── snapshots and table metadata ────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub sequence_number: i64,
    pub timestamp_ms: i64,
    /// Format v2 (and most v1 tables): the manifest list.
    pub manifest_list: Option<String>,
    /// Format v1 without a manifest list: the manifests themselves.
    pub manifests: Vec<String>,
    pub schema_id: Option<i32>,
    pub summary: Vec<(String, String)>,
}

/// Which snapshot to read.
#[derive(Debug, Clone, PartialEq)]
pub enum SnapshotSel {
    /// The table's current snapshot.
    Current,
    Id(i64),
    /// The snapshot that was current at this time (ms since epoch).
    AsOfMs(i64),
    /// A branch or tag name.
    Ref(String),
}

#[derive(Debug, Clone)]
pub struct TableMetadata {
    pub format_version: i32,
    pub location: String,
    pub current_snapshot_id: Option<i64>,
    pub current_schema_id: i32,
    pub schemas: Vec<TableSchema>,
    pub default_spec_id: i32,
    pub specs: Vec<PartitionSpec>,
    pub snapshots: Vec<Snapshot>,
    /// (time, snapshot id) of every change of the current snapshot.
    pub snapshot_log: Vec<(i64, i64)>,
    pub refs: Vec<(String, i64)>,
    pub properties: Vec<(String, String)>,
}

impl TableMetadata {
    pub fn parse(text: &str) -> Result<TableMetadata, KoreError> {
        let v: serde_json::Value = serde_json::from_str(text).map_err(|e| err(format!("metadata json: {e}")))?;
        let i64_of = |x: &serde_json::Value, k: &str| x.get(k).and_then(|y| y.as_i64());
        let format_version = i64_of(&v, "format-version").unwrap_or(1) as i32;
        if format_version > 2 {
            return Err(err(format!("format version {format_version} is not supported (1 and 2 are)")));
        }
        let schemas = match v.get("schemas").and_then(|s| s.as_array()) {
            Some(a) => a.iter().map(TableSchema::parse).collect::<Result<Vec<_>, _>>()?,
            None => vec![TableSchema::parse(v.get("schema").ok_or_else(|| err("metadata without schema"))?)?],
        };
        let current_schema_id = i64_of(&v, "current-schema-id").map(|x| x as i32).unwrap_or(schemas[0].id);
        let specs = match v.get("partition-specs").and_then(|s| s.as_array()) {
            Some(a) => a
                .iter()
                .map(|s| PartitionSpec {
                    id: i64_of(s, "spec-id").unwrap_or(0) as i32,
                    fields: PartitionSpec::parse_fields(
                        s.get("fields").and_then(|f| f.as_array()).map(|x| x.as_slice()).unwrap_or(&[]),
                    ),
                })
                .collect(),
            None => vec![PartitionSpec {
                id: 0,
                fields: PartitionSpec::parse_fields(
                    v.get("partition-spec").and_then(|f| f.as_array()).map(|x| x.as_slice()).unwrap_or(&[]),
                ),
            }],
        };
        let snapshots = v
            .get("snapshots")
            .and_then(|s| s.as_array())
            .map(|a| {
                a.iter()
                    .map(|s| Snapshot {
                        id: i64_of(s, "snapshot-id").unwrap_or(0),
                        parent_id: i64_of(s, "parent-snapshot-id"),
                        sequence_number: i64_of(s, "sequence-number").unwrap_or(0),
                        timestamp_ms: i64_of(s, "timestamp-ms").unwrap_or(0),
                        manifest_list: s.get("manifest-list").and_then(|x| x.as_str()).map(str::to_string),
                        manifests: s
                            .get("manifests")
                            .and_then(|x| x.as_array())
                            .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect())
                            .unwrap_or_default(),
                        schema_id: i64_of(s, "schema-id").map(|x| x as i32),
                        summary: s
                            .get("summary")
                            .and_then(|x| x.as_object())
                            .map(|o| {
                                o.iter()
                                    .map(|(k, v)| {
                                        (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let current_snapshot_id = i64_of(&v, "current-snapshot-id").filter(|&x| x != -1);
        Ok(TableMetadata {
            format_version,
            location: v.get("location").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            current_snapshot_id,
            current_schema_id,
            schemas,
            default_spec_id: i64_of(&v, "default-spec-id").unwrap_or(0) as i32,
            specs,
            snapshots,
            snapshot_log: v
                .get("snapshot-log")
                .and_then(|s| s.as_array())
                .map(|a| {
                    a.iter().filter_map(|e| Some((i64_of(e, "timestamp-ms")?, i64_of(e, "snapshot-id")?))).collect()
                })
                .unwrap_or_default(),
            refs: v
                .get("refs")
                .and_then(|r| r.as_object())
                .map(|o| o.iter().filter_map(|(k, r)| Some((k.clone(), i64_of(r, "snapshot-id")?))).collect())
                .unwrap_or_default(),
            properties: v
                .get("properties")
                .and_then(|p| p.as_object())
                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
                .unwrap_or_default(),
        })
    }

    pub fn schema(&self, id: i32) -> Option<&TableSchema> {
        self.schemas.iter().find(|s| s.id == id)
    }
    pub fn current_schema(&self) -> &TableSchema {
        self.schema(self.current_schema_id).unwrap_or(&self.schemas[self.schemas.len() - 1])
    }
    pub fn spec(&self, id: i32) -> Option<&PartitionSpec> {
        self.specs.iter().find(|s| s.id == id)
    }

    /// The snapshot `sel` names; `Ok(None)` for a table without snapshots (no data).
    pub fn snapshot(&self, sel: &SnapshotSel) -> Result<Option<&Snapshot>, KoreError> {
        let by_id = |id: i64| {
            self.snapshots
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| err(format!("snapshot {id} not in the table metadata")))
        };
        match sel {
            SnapshotSel::Current => self.current_snapshot_id.map(by_id).transpose(),
            SnapshotSel::Id(id) => by_id(*id).map(Some),
            SnapshotSel::Ref(name) => {
                if let Some((_, id)) = self.refs.iter().find(|(n, _)| n == name) {
                    return by_id(*id).map(Some);
                }
                if name == "main" {
                    return self.current_snapshot_id.map(by_id).transpose();
                }
                Err(err(format!("no branch or tag named {name}")))
            }
            SnapshotSel::AsOfMs(t) => {
                let from_log =
                    self.snapshot_log.iter().filter(|(ts, _)| ts <= t).max_by_key(|(ts, _)| *ts).map(|(_, id)| *id);
                let id = from_log.or_else(|| {
                    self.snapshots.iter().filter(|s| s.timestamp_ms <= *t).max_by_key(|s| s.timestamp_ms).map(|s| s.id)
                });
                match id {
                    Some(id) => by_id(id).map(Some),
                    None => Err(err(format!("no snapshot at or before {t} ms"))),
                }
            }
        }
    }

    /// The schema of a snapshot: the one it was written with when recorded, else the current one.
    pub fn snapshot_schema(&self, snap: Option<&Snapshot>, sel: &SnapshotSel) -> &TableSchema {
        // reading the current state uses the current schema (as Spark / Trino do); time travel uses the snapshot's
        match (sel, snap.and_then(|s| s.schema_id)) {
            (SnapshotSel::Current, _) | (SnapshotSel::Ref(_), _) => self.current_schema(),
            (_, Some(id)) => self.schema(id).unwrap_or_else(|| self.current_schema()),
            _ => self.current_schema(),
        }
    }
}

// ─── values ──────────────────────────────────────────────────────────────────

/// A partition value or column bound, decoded.
#[derive(Debug, Clone, PartialEq)]
pub enum Datum {
    Bool(bool),
    /// int, long, date (days), time / timestamp (micros or nanos), and the int results of transforms
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
}

/// Decode a single-value binary serialization (column bounds, partition summaries) of `ty`.
pub fn decode_bound(ty: &IceType, b: &[u8]) -> Option<Datum> {
    let le = |n: usize| -> Option<i64> {
        if b.len() != n {
            return None;
        }
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(b);
        let v = i64::from_le_bytes(a);
        Some(if n == 4 { v as i32 as i64 } else { v })
    };
    Some(match ty {
        IceType::Boolean => Datum::Bool(*b.first()? != 0),
        IceType::Int | IceType::Date => Datum::Int(le(4)?),
        IceType::Long | IceType::Time | IceType::Timestamp { .. } => Datum::Int(le(8)?),
        IceType::Float => Datum::Float(f32::from_le_bytes(b.try_into().ok()?) as f64),
        IceType::Double => Datum::Float(f64::from_le_bytes(b.try_into().ok()?)),
        IceType::String => Datum::Str(String::from_utf8(b.to_vec()).ok()?),
        IceType::Uuid | IceType::Fixed(_) | IceType::Binary => Datum::Bytes(b.to_vec()),
        IceType::Decimal { .. } | IceType::Nested(_) => return None,
    })
}

/// The type a transform produces from a source column of type `src`.
pub fn result_type(t: &Transform, src: &IceType) -> IceType {
    match t {
        Transform::Bucket(_) | Transform::Year | Transform::Month | Transform::Hour => IceType::Int,
        Transform::Day => IceType::Date,
        _ => src.clone(),
    }
}

fn datum_of(v: &Value) -> Option<Datum> {
    Some(match v {
        Value::Bool(b) => Datum::Bool(*b),
        Value::Int(i) => Datum::Int(*i as i64),
        Value::Long(i) => Datum::Int(*i),
        Value::Float(f) => Datum::Float(*f as f64),
        Value::Double(f) => Datum::Float(*f),
        Value::Str(s) => Datum::Str(s.clone()),
        Value::Bytes(b) | Value::Fixed(b) => Datum::Bytes(b.clone()),
        _ => return None,
    })
}

// ─── transforms ──────────────────────────────────────────────────────────────

/// Murmur3 x86 32-bit hash, seed 0 (the hash Iceberg buckets with).
pub fn murmur3_32(data: &[u8]) -> i32 {
    const C1: u32 = 0xcc9e_2d51;
    const C2: u32 = 0x1b87_3593;
    let mut h: u32 = 0;
    let chunks = data.chunks_exact(4);
    let tail = chunks.remainder();
    for c in chunks {
        let mut k = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        k = k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        h ^= k;
        h = h.rotate_left(13).wrapping_mul(5).wrapping_add(0xe654_6b64);
    }
    let mut k: u32 = 0;
    for (i, &b) in tail.iter().enumerate() {
        k |= (b as u32) << (8 * i);
    }
    if !tail.is_empty() {
        k = k.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2);
        h ^= k;
    }
    h ^= data.len() as u32;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    h as i32
}

/// The Iceberg hash of a source value (int/long/date/time/timestamp as 8-byte little-endian long,
/// text as UTF-8, binary as is). `None` for types this reader does not hash.
pub fn hash_datum(ty: &IceType, d: &Datum) -> Option<i32> {
    match (ty, d) {
        (IceType::Int | IceType::Long | IceType::Date | IceType::Time | IceType::Timestamp { .. }, Datum::Int(v)) => {
            Some(murmur3_32(&v.to_le_bytes()))
        }
        (IceType::String, Datum::Str(s)) => Some(murmur3_32(s.as_bytes())),
        (IceType::Uuid | IceType::Fixed(_) | IceType::Binary, Datum::Bytes(b)) => Some(murmur3_32(b)),
        _ => None,
    }
}

const MICROS_PER_DAY: i64 = 86_400_000_000;

/// Days since 1970-01-01 of a (proleptic Gregorian) date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month, day) of a day number.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Apply a transform to a source value of type `src` (`None` = not computable here).
pub fn apply_transform(t: &Transform, src: &IceType, d: &Datum) -> Option<Datum> {
    let day_of = |v: i64| -> Option<i64> {
        match src {
            IceType::Date => Some(v),
            IceType::Timestamp { nanos: false, .. } => Some(v.div_euclid(MICROS_PER_DAY)),
            IceType::Timestamp { nanos: true, .. } => Some(v.div_euclid(MICROS_PER_DAY * 1000)),
            _ => None,
        }
    };
    match t {
        Transform::Identity => Some(d.clone()),
        Transform::Bucket(n) if *n > 0 => hash_datum(src, d).map(|h| Datum::Int(((h & i32::MAX) as u32 % n) as i64)),
        Transform::Truncate(w) if *w > 0 => match (src, d) {
            (IceType::Int | IceType::Long, Datum::Int(v)) => Some(Datum::Int(v - v.rem_euclid(*w as i64))),
            (IceType::String, Datum::Str(s)) => Some(Datum::Str(s.chars().take(*w as usize).collect())),
            _ => None,
        },
        Transform::Year | Transform::Month | Transform::Day => {
            let Datum::Int(v) = d else { return None };
            let days = day_of(*v)?;
            let (y, m, _) = civil_from_days(days);
            Some(Datum::Int(match t {
                Transform::Year => y - 1970,
                Transform::Month => (y - 1970) * 12 + (m - 1),
                _ => days,
            }))
        }
        Transform::Hour => {
            let Datum::Int(v) = d else { return None };
            match src {
                IceType::Timestamp { nanos: false, .. } => Some(Datum::Int(v.div_euclid(3_600_000_000))),
                IceType::Timestamp { nanos: true, .. } => Some(Datum::Int(v.div_euclid(3_600_000_000_000))),
                _ => None,
            }
        }
        _ => None,
    }
}

/// True when the transform keeps order (`a <= b` implies `t(a) <= t(b)`), so range predicates
/// can be checked on transformed values.
pub fn order_preserving(t: &Transform) -> bool {
    matches!(
        t,
        Transform::Identity
            | Transform::Truncate(_)
            | Transform::Year
            | Transform::Month
            | Transform::Day
            | Transform::Hour
    )
}

// ─── manifests ───────────────────────────────────────────────────────────────

/// Summary of one partition field over a manifest's files.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSummary {
    pub contains_null: bool,
    pub contains_nan: Option<bool>,
    pub lower: Option<Vec<u8>>,
    pub upper: Option<Vec<u8>>,
}

/// One entry of a manifest list.
#[derive(Debug, Clone, PartialEq)]
pub struct ManifestRef {
    pub path: String,
    pub length: i64,
    pub spec_id: i32,
    /// 0 = data files, 1 = delete files
    pub content: i32,
    pub sequence_number: i64,
    pub min_sequence_number: i64,
    pub added_snapshot_id: i64,
    pub partitions: Vec<FieldSummary>,
}

/// File content kinds.
pub const CONTENT_DATA: i32 = 0;
pub const CONTENT_POSITION_DELETES: i32 = 1;
pub const CONTENT_EQUALITY_DELETES: i32 = 2;

/// A live data file or delete file of a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct DataFile {
    pub content: i32,
    pub path: String,
    pub format: String,
    pub spec_id: i32,
    /// Partition values in the order of the spec's fields (`None` = NULL or not decodable).
    pub partition: Vec<Option<Datum>>,
    pub record_count: i64,
    pub file_size: i64,
    /// Field id -> single-value serialized bound.
    pub lower_bounds: Vec<(i32, Vec<u8>)>,
    pub upper_bounds: Vec<(i32, Vec<u8>)>,
    pub null_counts: Vec<(i32, i64)>,
    pub value_counts: Vec<(i32, i64)>,
    pub nan_counts: Vec<(i32, i64)>,
    pub equality_ids: Vec<i32>,
    pub data_sequence_number: i64,
}

impl DataFile {
    pub fn lower(&self, id: i32) -> Option<&[u8]> {
        self.lower_bounds.iter().find(|(k, _)| *k == id).map(|(_, v)| v.as_slice())
    }
    pub fn upper(&self, id: i32) -> Option<&[u8]> {
        self.upper_bounds.iter().find(|(k, _)| *k == id).map(|(_, v)| v.as_slice())
    }
    pub fn null_count(&self, id: i32) -> Option<i64> {
        self.null_counts.iter().find(|(k, _)| *k == id).map(|(_, v)| *v)
    }
    pub fn value_count(&self, id: i32) -> Option<i64> {
        self.value_counts.iter().find(|(k, _)| *k == id).map(|(_, v)| *v)
    }
    pub fn nan_count(&self, id: i32) -> Option<i64> {
        self.nan_counts.iter().find(|(k, _)| *k == id).map(|(_, v)| *v)
    }
}

fn int_map(v: Option<&Value>) -> Vec<(i32, i64)> {
    kv_pairs(v).into_iter().filter_map(|(k, v)| Some((k, v.as_i64()?))).collect()
}

fn bytes_map(v: Option<&Value>) -> Vec<(i32, Vec<u8>)> {
    kv_pairs(v).into_iter().filter_map(|(k, v)| Some((k, v.as_bytes()?.to_vec()))).collect()
}

/// Iceberg writes `map<int, X>` as an array of `{key, value}` records.
fn kv_pairs(v: Option<&Value>) -> Vec<(i32, &Value)> {
    match v {
        Some(Value::Array(items)) => {
            items.iter().filter_map(|r| Some((r.get("key")?.as_i64()? as i32, r.get("value")?))).collect()
        }
        Some(Value::Map(items)) => items.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v))).collect(),
        _ => Vec::new(),
    }
}

/// Parse a manifest list.
pub fn parse_manifest_list(data: &[u8], snapshot_sequence: i64) -> Result<Vec<ManifestRef>, KoreError> {
    let c = avro::read_container(data)?;
    c.records
        .iter()
        .map(|r| {
            let path = r
                .get("manifest_path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| err("manifest list entry without manifest_path"))?
                .to_string();
            let parts = match r.get("partitions") {
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|s| FieldSummary {
                        contains_null: s.get("contains_null").and_then(|v| v.as_bool()).unwrap_or(true),
                        contains_nan: s.get("contains_nan").and_then(|v| v.as_bool()),
                        lower: s.get("lower_bound").and_then(|v| v.as_bytes()).map(<[u8]>::to_vec),
                        upper: s.get("upper_bound").and_then(|v| v.as_bytes()).map(<[u8]>::to_vec),
                    })
                    .collect(),
                _ => Vec::new(),
            };
            // v1 manifest lists have no sequence numbers: everything is sequence 0
            let seq = r.get("sequence_number").and_then(|v| v.as_i64());
            Ok(ManifestRef {
                path,
                length: r.get("manifest_length").and_then(|v| v.as_i64()).unwrap_or(0),
                spec_id: r.get("partition_spec_id").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                content: r.get("content").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                sequence_number: seq.unwrap_or(if snapshot_sequence > 0 { snapshot_sequence } else { 0 }),
                min_sequence_number: r.get("min_sequence_number").and_then(|v| v.as_i64()).unwrap_or(seq.unwrap_or(0)),
                added_snapshot_id: r.get("added_snapshot_id").and_then(|v| v.as_i64()).unwrap_or(0),
                partitions: parts,
            })
        })
        .collect()
}

/// Live entries (status EXISTING / ADDED) of a manifest that `keep` accepts. `m` gives the inherited
/// sequence number and spec. `keep` sees each file before its column statistics are read (bounds and
/// counts empty); the statistics of a file it rejects are skipped without being decoded.
pub fn parse_manifest(
    data: &[u8],
    m: &ManifestRef,
    spec: &PartitionSpec,
    keep: &dyn Fn(&DataFile) -> bool,
) -> Result<Vec<DataFile>, KoreError> {
    use crate::avro::Schema;
    const STATS: [&str; 6] =
        ["value_counts", "null_value_counts", "nan_value_counts", "lower_bounds", "upper_bounds", "equality_ids"];
    let mut out = Vec::new();
    avro::read_blocks(data, |schema, c| {
        let Schema::Record { names, fields, .. } = schema else {
            return Err(err(format!("{}: entries are not records", m.path)));
        };
        let (mut status, mut seq): (i64, Option<i64>) = (1, None);
        let mut file: Option<DataFile> = None;
        for (name, fs) in names.iter().zip(fields) {
            match name.as_str() {
                "status" => status = avro::decode(fs, c)?.as_i64().unwrap_or(1),
                "sequence_number" => seq = avro::decode(fs, c)?.as_i64(),
                "data_file" if status != 2 => {
                    file = data_file(fs, c, m, spec, seq.unwrap_or(m.sequence_number), &STATS, keep)?
                }
                _ => avro::skip(fs, c)?,
            }
        }
        if status != 2 {
            if let Some(f) = file {
                out.push(f);
            }
        }
        Ok(())
    })?;
    Ok(out)
}

/// One `data_file` record; `None` when `keep` rejects it (the rest of the record is skipped).
fn data_file(
    s: &avro::Schema,
    c: &mut avro::Cursor,
    m: &ManifestRef,
    spec: &PartitionSpec,
    seq: i64,
    stats: &[&str],
    keep: &dyn Fn(&DataFile) -> bool,
) -> Result<Option<DataFile>, KoreError> {
    let avro::Schema::Record { names, fields, .. } = s else {
        return Err(err(format!("{}: data_file is not a record", m.path)));
    };
    let mut f = DataFile {
        content: m.content,
        path: String::new(),
        format: "PARQUET".into(),
        spec_id: m.spec_id,
        partition: vec![None; spec.fields.len()],
        record_count: 0,
        file_size: 0,
        lower_bounds: vec![],
        upper_bounds: vec![],
        null_counts: vec![],
        value_counts: vec![],
        nan_counts: vec![],
        equality_ids: vec![],
        data_sequence_number: seq,
    };
    let mut decided = false;
    for (i, (name, fs)) in names.iter().zip(fields).enumerate() {
        if !decided && stats.contains(&name.as_str()) {
            decided = true;
            if !keep(&f) {
                for rest in &fields[i..] {
                    avro::skip(rest, c)?;
                }
                return Ok(None);
            }
        }
        match name.as_str() {
            "content" => f.content = avro::decode(fs, c)?.as_i64().unwrap_or(m.content as i64) as i32,
            "file_path" => {
                f.path = avro::decode(fs, c)?
                    .as_str()
                    .ok_or_else(|| err(format!("{}: data_file without file_path", m.path)))?
                    .to_string()
            }
            "file_format" => {
                if let Some(v) = avro::decode(fs, c)?.as_str() {
                    f.format = v.to_string()
                }
            }
            "partition" => {
                let p = avro::decode(fs, c)?;
                if let Value::Record { values, .. } = &p {
                    f.partition = spec
                        .fields
                        .iter()
                        .enumerate()
                        .map(|(i, pf)| p.get(&pf.name).or_else(|| values.get(i)).and_then(datum_of))
                        .collect();
                }
            }
            "record_count" => f.record_count = avro::decode(fs, c)?.as_i64().unwrap_or(0),
            "file_size_in_bytes" => f.file_size = avro::decode(fs, c)?.as_i64().unwrap_or(0),
            "value_counts" => f.value_counts = int_map(Some(&avro::decode(fs, c)?)),
            "null_value_counts" => f.null_counts = int_map(Some(&avro::decode(fs, c)?)),
            "nan_value_counts" => f.nan_counts = int_map(Some(&avro::decode(fs, c)?)),
            "lower_bounds" => f.lower_bounds = bytes_map(Some(&avro::decode(fs, c)?)),
            "upper_bounds" => f.upper_bounds = bytes_map(Some(&avro::decode(fs, c)?)),
            "equality_ids" => {
                if let Value::Array(a) = avro::decode(fs, c)? {
                    f.equality_ids = a.iter().filter_map(|v| v.as_i64().map(|x| x as i32)).collect()
                }
            }
            _ => avro::skip(fs, c)?,
        }
    }
    if f.path.is_empty() {
        return Err(err(format!("{}: data_file without file_path", m.path)));
    }
    if !decided && !keep(&f) {
        return Ok(None);
    }
    Ok(Some(f))
}

// ─── planning ────────────────────────────────────────────────────────────────

/// The files of one snapshot.
#[derive(Debug, Clone)]
pub struct FilePlan {
    pub snapshot_id: Option<i64>,
    pub schema: TableSchema,
    pub data_files: Vec<DataFile>,
    pub delete_files: Vec<DataFile>,
    pub manifests: usize,
    pub manifests_skipped: usize,
}

/// Bytes of immutable table files (manifest lists, manifests) read in this process, by scope and key.
/// Iceberg never rewrites such a file in place, so a cached copy stays valid. `scope` names the store
/// (e.g. `s3://bucket` or a local root); `None` = no caching.
fn cached_get(store: &dyn ObjectStore, scope: Option<&str>, key: &str) -> Result<std::sync::Arc<Vec<u8>>, KoreError> {
    use std::collections::HashMap;
    use std::sync::{Arc, OnceLock};
    const MAX_BYTES: usize = 1 << 30;
    static CACHE: OnceLock<Mutex<(HashMap<String, Arc<Vec<u8>>>, usize)>> = OnceLock::new();
    let Some(scope) = scope else { return Ok(Arc::new(store.get(key)?)) };
    let cache = CACHE.get_or_init(|| Mutex::new((HashMap::new(), 0)));
    let id = format!("{scope}\u{0}{key}");
    if let Some(b) = cache.lock().unwrap().0.get(&id) {
        return Ok(b.clone());
    }
    let b = Arc::new(store.get(key)?);
    let mut c = cache.lock().unwrap();
    if c.1 + b.len() > MAX_BYTES {
        c.0.clear();
        c.1 = 0;
    }
    c.1 += b.len();
    c.0.insert(id, b.clone());
    Ok(b)
}

/// Read the manifests of the snapshot `sel` names and return its live data and delete files.
/// `key_of` turns a path written in the metadata into a key of `store`. `keep_manifest` may skip a
/// manifest from its partition summaries and `keep_file` a file from its partition values (`true` =
/// keep; `keep_file` sees no column statistics). Manifests are fetched in parallel. With `cache_scope`
/// (a name for the store, e.g. `s3://bucket`), manifest lists and manifests are kept in memory for later
/// plans in this process.
#[allow(clippy::too_many_arguments)]
pub fn plan_files(
    store: &dyn ObjectStore,
    meta: &TableMetadata,
    sel: &SnapshotSel,
    key_of: &(dyn Fn(&str) -> Result<String, KoreError> + Sync),
    keep_manifest: &(dyn Fn(&ManifestRef, &PartitionSpec) -> bool + Sync),
    keep_file: &(dyn Fn(&DataFile) -> bool + Sync),
    threads: usize,
    cache_scope: Option<&str>,
) -> Result<FilePlan, KoreError> {
    let snap = meta.snapshot(sel)?;
    let schema = meta.snapshot_schema(snap, sel).clone();
    let Some(snap) = snap else {
        return Ok(FilePlan {
            snapshot_id: None,
            schema,
            data_files: vec![],
            delete_files: vec![],
            manifests: 0,
            manifests_skipped: 0,
        });
    };
    let manifests: Vec<ManifestRef> = match &snap.manifest_list {
        Some(list) => parse_manifest_list(&cached_get(store, cache_scope, &key_of(list)?)?, snap.sequence_number)
            .map_err(|e| err(format!("manifest list {list}: {e}")))?,
        None => snap
            .manifests
            .iter()
            .map(|p| ManifestRef {
                path: p.clone(),
                length: 0,
                spec_id: meta.default_spec_id,
                content: 0,
                sequence_number: 0,
                min_sequence_number: 0,
                added_snapshot_id: snap.id,
                partitions: vec![],
            })
            .collect(),
    };
    let total = manifests.len();
    let kept: Vec<(ManifestRef, PartitionSpec)> = manifests
        .into_iter()
        .filter_map(|m| {
            let spec = meta.spec(m.spec_id).cloned().unwrap_or(PartitionSpec { id: m.spec_id, fields: vec![] });
            keep_manifest(&m, &spec).then_some((m, spec))
        })
        .collect();
    let skipped = total - kept.len();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out: Mutex<Vec<(usize, Vec<DataFile>)>> = Mutex::new(Vec::new());
    let first_err: Mutex<Option<KoreError>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, 256).min(kept.len().max(1)) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= kept.len() || first_err.lock().unwrap().is_some() {
                    return;
                }
                let (m, spec) = &kept[i];
                let r = key_of(&m.path)
                    .and_then(|k| cached_get(store, cache_scope, &k))
                    .and_then(|b| parse_manifest(&b, m, spec, keep_file))
                    .map_err(|e| err(format!("manifest {}: {e}", m.path)));
                match r {
                    Ok(files) => out.lock().unwrap().push((i, files)),
                    Err(e) => {
                        first_err.lock().unwrap().get_or_insert(e);
                        return;
                    }
                }
            });
        }
    });
    if let Some(e) = first_err.into_inner().unwrap() {
        return Err(e);
    }
    let mut parts = out.into_inner().unwrap();
    parts.sort_by_key(|p| p.0);
    let (mut data_files, mut delete_files) = (Vec::new(), Vec::new());
    for (_, files) in parts {
        for f in files {
            if f.content == CONTENT_DATA {
                data_files.push(f)
            } else {
                delete_files.push(f)
            }
        }
    }
    Ok(FilePlan {
        snapshot_id: Some(snap.id),
        schema,
        data_files,
        delete_files,
        manifests: total,
        manifests_skipped: skipped,
    })
}

/// The `*.metadata.json` key to read for a table directory: the one `metadata/version-hint.text`
/// names, else the highest-numbered `metadata/*.metadata.json` (`v12.metadata.json` or
/// `00012-<uuid>.metadata.json`). `table_dir` is a key prefix of `store` (no trailing slash needed).
pub fn latest_metadata_key(store: &dyn ObjectStore, table_dir: &str) -> Result<String, KoreError> {
    let dir = format!("{}/metadata/", table_dir.trim_end_matches('/'));
    if let Ok(h) = store.get(&format!("{dir}version-hint.text")) {
        let v = String::from_utf8_lossy(&h).trim().to_string();
        if !v.is_empty() {
            for k in [format!("{dir}v{v}.metadata.json"), format!("{dir}{v}")] {
                if store.object_size(&k).is_ok() {
                    return Ok(k);
                }
            }
        }
    }
    let listed = store.list(&dir)?;
    let version = |name: &str| -> Option<i64> {
        let base = name.rsplit(['/', '\\']).next()?;
        let stem = base.strip_suffix(".metadata.json")?;
        let stem = stem.strip_prefix('v').unwrap_or(stem);
        stem.split('-').next()?.parse().ok()
    };
    listed
        .iter()
        .filter_map(|o| version(&o.path).map(|v| (v, o.path.clone())))
        .max_by_key(|(v, _)| *v)
        .map(|(_, k)| k)
        .ok_or_else(|| err(format!("no *.metadata.json under {dir}")))
}

/// The delete files that may apply to `data` under the spec's scoping rules. Position deletes:
/// same partition spec and values (or an unpartitioned delete file), a data sequence number not
/// below the data file's, and a `file_path` bound range that holds the data file's path (which rows
/// they delete is known only after reading them). Equality deletes: a newer data sequence number
/// (returned so the caller can refuse them; their partition is not checked).
pub fn applicable_deletes<'a>(data: &DataFile, deletes: &'a [DataFile]) -> Vec<&'a DataFile> {
    const FILE_PATH_ID: i32 = 2_147_483_546;
    deletes
        .iter()
        .filter(|d| {
            if d.content != CONTENT_POSITION_DELETES {
                return d.content == CONTENT_EQUALITY_DELETES && d.data_sequence_number > data.data_sequence_number;
            }
            if d.data_sequence_number < data.data_sequence_number {
                return false;
            }
            let same_part = d.partition.is_empty() || (d.spec_id == data.spec_id && d.partition == data.partition);
            if !same_part {
                return false;
            }
            match (d.lower(FILE_PATH_ID), d.upper(FILE_PATH_ID)) {
                (Some(lo), Some(hi)) => lo <= data.path.as_bytes() && data.path.as_bytes() <= hi,
                _ => true,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_hash_matches_spec_vectors() {
        // https://iceberg.apache.org/spec/#appendix-b-32-bit-hash-requirements
        assert_eq!(hash_datum(&IceType::Int, &Datum::Int(34)), Some(2_017_239_379));
        assert_eq!(hash_datum(&IceType::Long, &Datum::Int(34)), Some(2_017_239_379));
        assert_eq!(hash_datum(&IceType::Date, &Datum::Int(days_from_civil(2017, 11, 16))), Some(-653_330_422));
        let ts = days_from_civil(2017, 11, 16) * MICROS_PER_DAY + ((22 * 60 + 31) * 60 + 8) * 1_000_000;
        assert_eq!(hash_datum(&IceType::Timestamp { tz: false, nanos: false }, &Datum::Int(ts)), Some(-2_047_944_441));
        assert_eq!(
            hash_datum(&IceType::Timestamp { tz: false, nanos: false }, &Datum::Int(ts + 1)),
            Some(-1_207_196_810)
        );
        assert_eq!(hash_datum(&IceType::String, &Datum::Str("iceberg".into())), Some(1_210_000_089));
        assert_eq!(hash_datum(&IceType::Binary, &Datum::Bytes(vec![0, 1, 2, 3])), Some(-188_683_207));
        let time = ((22 * 60 + 31) * 60 + 8) * 1_000_000i64;
        assert_eq!(hash_datum(&IceType::Time, &Datum::Int(time)), Some(-662_762_989));
    }

    #[test]
    fn transforms() {
        let d = |y, m, dd| Datum::Int(days_from_civil(y, m, dd));
        assert_eq!(apply_transform(&Transform::Year, &IceType::Date, &d(2026, 12, 4)), Some(Datum::Int(56)));
        assert_eq!(apply_transform(&Transform::Year, &IceType::Date, &d(1969, 12, 31)), Some(Datum::Int(-1)));
        assert_eq!(apply_transform(&Transform::Month, &IceType::Date, &d(1970, 3, 1)), Some(Datum::Int(2)));
        assert_eq!(apply_transform(&Transform::Day, &IceType::Date, &d(1970, 1, 2)), Some(Datum::Int(1)));
        let ts = Datum::Int(-1); // 1969-12-31 23:59:59.999999
        assert_eq!(
            apply_transform(&Transform::Day, &IceType::Timestamp { tz: true, nanos: false }, &ts),
            Some(Datum::Int(-1))
        );
        assert_eq!(
            apply_transform(&Transform::Hour, &IceType::Timestamp { tz: true, nanos: false }, &ts),
            Some(Datum::Int(-1))
        );
        assert_eq!(apply_transform(&Transform::Truncate(10), &IceType::Int, &Datum::Int(-1)), Some(Datum::Int(-10)));
        assert_eq!(
            apply_transform(&Transform::Truncate(3), &IceType::String, &Datum::Str("iceberg".into())),
            Some(Datum::Str("ice".into()))
        );
        // bucket[N] = (hash & MAX) % N
        assert_eq!(
            apply_transform(&Transform::Bucket(16), &IceType::Int, &Datum::Int(34)),
            Some(Datum::Int((2_017_239_379 % 16) as i64))
        );
        assert_eq!(Transform::parse("bucket[256]"), Transform::Bucket(256));
        assert_eq!(Transform::parse("truncate[4]"), Transform::Truncate(4));
        assert!(matches!(Transform::parse("zorder"), Transform::Unknown(_)));
    }

    #[test]
    fn civil_round_trip() {
        for z in [-800_000i64, -719_468, -1, 0, 1, 59, 60, 10_957, 20_791, 2_932_896] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    }

    #[test]
    fn bounds_decode() {
        assert_eq!(decode_bound(&IceType::Int, &(-5i32).to_le_bytes()), Some(Datum::Int(-5)));
        assert_eq!(decode_bound(&IceType::Long, &(1i64 << 40).to_le_bytes()), Some(Datum::Int(1 << 40)));
        assert_eq!(decode_bound(&IceType::Date, &19_000i32.to_le_bytes()), Some(Datum::Int(19_000)));
        assert_eq!(decode_bound(&IceType::Double, &2.5f64.to_le_bytes()), Some(Datum::Float(2.5)));
        assert_eq!(decode_bound(&IceType::Float, &2.5f32.to_le_bytes()), Some(Datum::Float(2.5)));
        assert_eq!(decode_bound(&IceType::String, b"abc"), Some(Datum::Str("abc".into())));
        assert_eq!(decode_bound(&IceType::Boolean, &[1]), Some(Datum::Bool(true)));
        assert_eq!(decode_bound(&IceType::Int, &[1, 2]), None);
        assert_eq!(decode_bound(&IceType::Decimal { precision: 9, scale: 2 }, &[1]), None);
    }

    #[test]
    fn metadata_v1_and_snapshot_choice() {
        let v1 = r#"{"format-version":1,"location":"/t","schema":{"type":"struct","fields":[{"id":1,"name":"a","required":true,"type":"long"}]},
            "partition-spec":[{"name":"a_bucket","transform":"bucket[4]","source-id":1,"field-id":1000}],
            "current-snapshot-id":2,
            "snapshots":[{"snapshot-id":1,"timestamp-ms":100,"manifest-list":"/t/m1.avro"},{"snapshot-id":2,"parent-snapshot-id":1,"timestamp-ms":200,"manifests":["/t/a.avro"]}],
            "snapshot-log":[{"timestamp-ms":100,"snapshot-id":1},{"timestamp-ms":200,"snapshot-id":2}]}"#;
        let m = TableMetadata::parse(v1).unwrap();
        assert_eq!(m.format_version, 1);
        assert_eq!(m.specs[0].fields[0].transform, Transform::Bucket(4));
        assert_eq!(m.snapshot(&SnapshotSel::Current).unwrap().unwrap().id, 2);
        assert_eq!(m.snapshot(&SnapshotSel::AsOfMs(150)).unwrap().unwrap().id, 1);
        assert_eq!(m.snapshot(&SnapshotSel::AsOfMs(200)).unwrap().unwrap().id, 2);
        assert!(m.snapshot(&SnapshotSel::AsOfMs(99)).is_err());
        assert!(m.snapshot(&SnapshotSel::Id(7)).is_err());
        assert_eq!(m.snapshot(&SnapshotSel::Ref("main".into())).unwrap().unwrap().id, 2);
        assert_eq!(m.snapshot(&SnapshotSel::Current).unwrap().unwrap().manifests, vec!["/t/a.avro".to_string()]);
        let v3 = r#"{"format-version":3,"schemas":[]}"#;
        assert!(TableMetadata::parse(v3).is_err());
        let empty = r#"{"format-version":2,"current-snapshot-id":-1,"schemas":[{"schema-id":0,"fields":[]}],"partition-specs":[{"spec-id":0,"fields":[]}]}"#;
        assert!(TableMetadata::parse(empty).unwrap().snapshot(&SnapshotSel::Current).unwrap().is_none());
    }

    #[test]
    fn delete_scoping() {
        let df = |content, path: &str, seq, part: Vec<Option<Datum>>| DataFile {
            content,
            path: path.into(),
            format: "PARQUET".into(),
            spec_id: 0,
            partition: part,
            record_count: 1,
            file_size: 1,
            lower_bounds: vec![],
            upper_bounds: vec![],
            null_counts: vec![],
            value_counts: vec![],
            nan_counts: vec![],
            equality_ids: vec![],
            data_sequence_number: seq,
        };
        let data = df(0, "s3://b/t/data/x.parquet", 5, vec![Some(Datum::Int(3))]);
        let mut bounded = df(1, "d1", 5, vec![Some(Datum::Int(3))]);
        bounded.lower_bounds = vec![(2_147_483_546, b"s3://b/t/data/y.parquet".to_vec())];
        bounded.upper_bounds = vec![(2_147_483_546, b"s3://b/t/data/y.parquet".to_vec())];
        let dels = vec![
            df(1, "older", 4, vec![Some(Datum::Int(3))]), // older than the data file: no
            df(1, "same", 5, vec![Some(Datum::Int(3))]),  // same sequence: yes (position deletes)
            df(1, "other-part", 6, vec![Some(Datum::Int(4))]), // other partition: no
            bounded,                                      // path bounds exclude x: no
            df(2, "eq-same", 5, vec![Some(Datum::Int(3))]), // equality delete, same sequence: no
            df(2, "eq-newer", 6, vec![Some(Datum::Int(3))]), // equality delete, newer: yes
        ];
        let got: Vec<&str> = applicable_deletes(&data, &dels).iter().map(|d| d.path.as_str()).collect();
        assert_eq!(got, vec!["same", "eq-newer"]);
    }
}
