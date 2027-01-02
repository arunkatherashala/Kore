//! Apache Avro object container files (the format of Iceberg manifest lists and manifests).
//!
//! [`read_container`] decodes every record of a file with the writer schema stored in its header.
//! Codecs: `null`, `deflate`, `snappy`, `zstandard`. [`write_container`] writes the same format
//! (used by tests to build tables without an external writer).
//!
//! Supported schema forms: the primitive types, `record`, `enum`, `array`, `map`, `fixed`, unions
//! and references to earlier named types. Logical types decode as their underlying type.

use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

use kore_core::KoreError;

fn err(m: impl Into<String>) -> KoreError {
    KoreError::InvalidArgument(format!("avro: {}", m.into()))
}

/// A parsed Avro schema.
#[derive(Debug, Clone, PartialEq)]
pub enum Schema {
    Null,
    Boolean,
    Int,
    Long,
    Float,
    Double,
    Bytes,
    String,
    Record { name: String, names: Arc<Vec<String>>, fields: Vec<Schema> },
    Enum { name: String, symbols: Vec<String> },
    Array(Box<Schema>),
    Map(Box<Schema>),
    Fixed { name: String, size: usize },
    Union(Vec<Schema>),
}

/// A decoded Avro value. Union values are stored as the chosen branch.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Bytes(Vec<u8>),
    Str(String),
    Record { names: Arc<Vec<String>>, values: Vec<Value> },
    Enum(u32, String),
    Array(Vec<Value>),
    Map(Vec<(String, Value)>),
    Fixed(Vec<u8>),
}

impl Value {
    /// Field `name` of a record (`None` for other values or a missing field).
    pub fn get(&self, name: &str) -> Option<&Value> {
        match self {
            Value::Record { names, values } => names.iter().position(|n| n == name).map(|i| &values[i]),
            _ => None,
        }
    }
    /// The value as i64 (int or long), `None` for NULL or another type.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v as i64),
            Value::Long(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytes(b) | Value::Fixed(b) => Some(b),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
}

/// Parse a schema from its JSON text.
pub fn parse_schema(json: &str) -> Result<Schema, KoreError> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| err(format!("schema json: {e}")))?;
    let mut named = HashMap::new();
    parse(&v, None, &mut named)
}

fn full_name(name: &str, ns: Option<&str>) -> String {
    if name.contains('.') {
        name.to_string()
    } else {
        match ns {
            Some(n) if !n.is_empty() => format!("{n}.{name}"),
            _ => name.to_string(),
        }
    }
}

fn parse(v: &serde_json::Value, ns: Option<&str>, named: &mut HashMap<String, Schema>) -> Result<Schema, KoreError> {
    use serde_json::Value as J;
    match v {
        J::String(s) => primitive(s).map(Ok).unwrap_or_else(|| {
            named
                .get(&full_name(s, ns))
                .or_else(|| named.get(s.as_str()))
                .cloned()
                .ok_or_else(|| err(format!("unknown type {s}")))
        }),
        J::Array(items) => Ok(Schema::Union(items.iter().map(|i| parse(i, ns, named)).collect::<Result<_, _>>()?)),
        J::Object(o) => {
            let t = o.get("type").ok_or_else(|| err("schema object without type"))?;
            let t = match t {
                J::String(s) => s.as_str(),
                other => return parse(other, ns, named),
            };
            let name = o.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let ns2 = o.get("namespace").and_then(|n| n.as_str()).or(ns);
            let fname = full_name(name, ns2);
            let s = match t {
                "record" | "error" => {
                    let fields =
                        o.get("fields").and_then(|f| f.as_array()).ok_or_else(|| err("record without fields"))?;
                    let mut names = Vec::with_capacity(fields.len());
                    let mut types = Vec::with_capacity(fields.len());
                    for f in fields {
                        names.push(
                            f.get("name")
                                .and_then(|n| n.as_str())
                                .ok_or_else(|| err("field without name"))?
                                .to_string(),
                        );
                        types.push(parse(f.get("type").ok_or_else(|| err("field without type"))?, ns2, named)?);
                    }
                    Schema::Record { name: fname.clone(), names: Arc::new(names), fields: types }
                }
                "enum" => Schema::Enum {
                    name: fname.clone(),
                    symbols: o
                        .get("symbols")
                        .and_then(|s| s.as_array())
                        .ok_or_else(|| err("enum without symbols"))?
                        .iter()
                        .map(|s| s.as_str().unwrap_or("").to_string())
                        .collect(),
                },
                "array" => Schema::Array(Box::new(parse(
                    o.get("items").ok_or_else(|| err("array without items"))?,
                    ns2,
                    named,
                )?)),
                "map" => {
                    Schema::Map(Box::new(parse(o.get("values").ok_or_else(|| err("map without values"))?, ns2, named)?))
                }
                "fixed" => Schema::Fixed {
                    name: fname.clone(),
                    size: o.get("size").and_then(|s| s.as_u64()).ok_or_else(|| err("fixed without size"))? as usize,
                },
                p => return primitive(p).ok_or_else(|| err(format!("unknown type {p}"))),
            };
            if !name.is_empty() {
                named.insert(fname, s.clone());
            }
            Ok(s)
        }
        _ => Err(err("bad schema")),
    }
}

fn primitive(s: &str) -> Option<Schema> {
    Some(match s {
        "null" => Schema::Null,
        "boolean" => Schema::Boolean,
        "int" => Schema::Int,
        "long" => Schema::Long,
        "float" => Schema::Float,
        "double" => Schema::Double,
        "bytes" => Schema::Bytes,
        "string" => Schema::String,
        _ => return None,
    })
}

/// Read position in a decoded block.
pub struct Cursor<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], KoreError> {
        if self.p + n > self.b.len() {
            return Err(err("unexpected end of data"));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn long(&mut self) -> Result<i64, KoreError> {
        let mut v: u64 = 0;
        let mut shift = 0;
        loop {
            let b = *self.take(1)?.first().unwrap();
            if shift >= 64 {
                return Err(err("varint too long"));
            }
            v |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }
    fn bytes(&mut self) -> Result<&'a [u8], KoreError> {
        let n = self.long()?;
        if n < 0 {
            return Err(err("negative length"));
        }
        self.take(n as usize)
    }
    /// Item count of the next array/map block (0 = end).
    fn block_count(&mut self) -> Result<usize, KoreError> {
        let n = self.long()?;
        if n < 0 {
            self.long()?;
            Ok(n.unsigned_abs() as usize)
        } else {
            Ok(n as usize)
        }
    }
}

/// Decode one value of schema `s` at `c`.
pub fn decode(s: &Schema, c: &mut Cursor) -> Result<Value, KoreError> {
    Ok(match s {
        Schema::Null => Value::Null,
        Schema::Boolean => Value::Bool(c.take(1)?[0] != 0),
        Schema::Int => Value::Int(c.long()? as i32),
        Schema::Long => Value::Long(c.long()?),
        Schema::Float => Value::Float(f32::from_le_bytes(c.take(4)?.try_into().unwrap())),
        Schema::Double => Value::Double(f64::from_le_bytes(c.take(8)?.try_into().unwrap())),
        Schema::Bytes => Value::Bytes(c.bytes()?.to_vec()),
        Schema::String => Value::Str(String::from_utf8(c.bytes()?.to_vec()).map_err(|_| err("invalid UTF-8 string"))?),
        Schema::Record { names, fields, .. } => {
            let mut values = Vec::with_capacity(fields.len());
            for f in fields {
                values.push(decode(f, c)?);
            }
            Value::Record { names: names.clone(), values }
        }
        Schema::Enum { symbols, .. } => {
            let i = c.long()?;
            let sym = symbols.get(i as usize).ok_or_else(|| err("enum index out of range"))?;
            Value::Enum(i as u32, sym.clone())
        }
        Schema::Array(item) => {
            let mut out = Vec::new();
            loop {
                let n = c.block_count()?;
                if n == 0 {
                    break;
                }
                for _ in 0..n {
                    out.push(decode(item, c)?);
                }
            }
            Value::Array(out)
        }
        Schema::Map(val) => {
            let mut out = Vec::new();
            loop {
                let n = c.block_count()?;
                if n == 0 {
                    break;
                }
                for _ in 0..n {
                    let k = String::from_utf8(c.bytes()?.to_vec()).map_err(|_| err("invalid UTF-8 map key"))?;
                    out.push((k, decode(val, c)?));
                }
            }
            Value::Map(out)
        }
        Schema::Fixed { size, .. } => Value::Fixed(c.take(*size)?.to_vec()),
        Schema::Union(branches) => {
            let i = c.long()?;
            let b = branches.get(i as usize).ok_or_else(|| err("union index out of range"))?;
            decode(b, c)?
        }
    })
}

/// A decoded container file: the writer schema, the header metadata and every record.
#[derive(Debug, Clone)]
pub struct Container {
    pub schema: Schema,
    pub schema_json: String,
    pub meta: Vec<(String, Vec<u8>)>,
    pub records: Vec<Value>,
}

impl Container {
    /// Header metadata entry `key` as text.
    pub fn meta_str(&self, key: &str) -> Option<String> {
        self.meta.iter().find(|(k, _)| k == key).map(|(_, v)| String::from_utf8_lossy(v).into_owned())
    }
}

/// Decode an Avro object container file.
pub fn read_container(data: &[u8]) -> Result<Container, KoreError> {
    let mut records = Vec::new();
    let (schema, schema_json, meta) = read_blocks(data, |schema, c| {
        records.push(decode(schema, c)?);
        Ok(())
    })?;
    Ok(Container { schema, schema_json, meta, records })
}

/// Read a container file record by record: `each` gets the writer schema and a cursor at the start of
/// a record and must consume exactly that record ([`decode`] or [`skip`] it, or read its parts).
/// Returns the writer schema, its JSON text and the header metadata.
pub fn read_blocks(
    data: &[u8],
    mut each: impl FnMut(&Schema, &mut Cursor) -> Result<(), KoreError>,
) -> Result<(Schema, String, Vec<(String, Vec<u8>)>), KoreError> {
    if data.len() < 4 || &data[..4] != b"Obj\x01" {
        return Err(err("missing container magic"));
    }
    let mut c = Cursor { b: data, p: 4 };
    let mut meta = Vec::new();
    loop {
        let n = c.block_count()?;
        if n == 0 {
            break;
        }
        for _ in 0..n {
            let k = String::from_utf8(c.bytes()?.to_vec()).map_err(|_| err("invalid header key"))?;
            meta.push((k, c.bytes()?.to_vec()));
        }
    }
    let sync = c.take(16)?.to_vec();
    let get = |k: &str| meta.iter().find(|(m, _)| m == k).map(|(_, v)| v.clone());
    let schema_json = String::from_utf8(get("avro.schema").ok_or_else(|| err("header without avro.schema"))?)
        .map_err(|_| err("schema is not UTF-8"))?;
    let schema = parse_schema(&schema_json)?;
    let codec = get("avro.codec").map(|v| String::from_utf8_lossy(&v).into_owned()).unwrap_or_else(|| "null".into());
    while c.p < data.len() {
        let count = c.long()?;
        let size = c.long()?;
        if count < 0 || size < 0 {
            return Err(err("negative block header"));
        }
        let raw = c.take(size as usize)?;
        if c.take(16)? != sync.as_slice() {
            return Err(err("sync marker mismatch"));
        }
        let block = decompress(&codec, raw)?;
        let mut bc = Cursor { b: &block, p: 0 };
        for _ in 0..count {
            each(&schema, &mut bc)?;
        }
        if bc.p != block.len() {
            return Err(err("block holds more bytes than its records"));
        }
    }
    Ok((schema, schema_json, meta))
}

/// Move `c` past one value of schema `s` without building it.
pub fn skip(s: &Schema, c: &mut Cursor) -> Result<(), KoreError> {
    match s {
        Schema::Null => {}
        Schema::Boolean => {
            c.take(1)?;
        }
        Schema::Int | Schema::Long | Schema::Enum { .. } => {
            c.long()?;
        }
        Schema::Float => {
            c.take(4)?;
        }
        Schema::Double => {
            c.take(8)?;
        }
        Schema::Bytes | Schema::String => {
            c.bytes()?;
        }
        Schema::Fixed { size, .. } => {
            c.take(*size)?;
        }
        Schema::Record { fields, .. } => {
            for f in fields {
                skip(f, c)?;
            }
        }
        Schema::Array(item) | Schema::Map(item) => {
            let is_map = matches!(s, Schema::Map(_));
            loop {
                let n = c.long()?;
                if n == 0 {
                    break;
                }
                if n < 0 {
                    // a negative count is followed by the block's byte size: jump over it
                    let size = c.long()?;
                    if size < 0 {
                        return Err(err("negative block size"));
                    }
                    c.take(size as usize)?;
                    continue;
                }
                for _ in 0..n {
                    if is_map {
                        c.bytes()?;
                    }
                    skip(item, c)?;
                }
            }
        }
        Schema::Union(branches) => {
            let i = c.long()?;
            skip(branches.get(i as usize).ok_or_else(|| err("union index out of range"))?, c)?;
        }
    }
    Ok(())
}

fn decompress(codec: &str, raw: &[u8]) -> Result<Vec<u8>, KoreError> {
    match codec {
        "null" => Ok(raw.to_vec()),
        "deflate" => {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(raw).read_to_end(&mut out).map_err(|e| err(format!("deflate: {e}")))?;
            Ok(out)
        }
        "snappy" => {
            if raw.len() < 4 {
                return Err(err("snappy block too short"));
            }
            snap::raw::Decoder::new().decompress_vec(&raw[..raw.len() - 4]).map_err(|e| err(format!("snappy: {e}")))
        }
        "zstandard" => zstd::stream::decode_all(raw).map_err(|e| err(format!("zstandard: {e}"))),
        other => Err(err(format!("unsupported codec {other}"))),
    }
}

// ─── writing ─────────────────────────────────────────────────────────────────

fn put_long(out: &mut Vec<u8>, v: i64) {
    let mut z = ((v << 1) ^ (v >> 63)) as u64;
    loop {
        if z < 0x80 {
            out.push(z as u8);
            break;
        }
        out.push((z as u8 & 0x7f) | 0x80);
        z >>= 7;
    }
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_long(out, b.len() as i64);
    out.extend_from_slice(b);
}

fn branch_matches(s: &Schema, v: &Value) -> bool {
    matches!(
        (s, v),
        (Schema::Null, Value::Null)
            | (Schema::Boolean, Value::Bool(_))
            | (Schema::Int, Value::Int(_))
            | (Schema::Long, Value::Long(_))
            | (Schema::Float, Value::Float(_))
            | (Schema::Double, Value::Double(_))
            | (Schema::Bytes, Value::Bytes(_))
            | (Schema::String, Value::Str(_))
            | (Schema::Record { .. }, Value::Record { .. })
            | (Schema::Enum { .. }, Value::Enum(..))
            | (Schema::Array(_), Value::Array(_))
            | (Schema::Map(_), Value::Map(_))
            | (Schema::Fixed { .. }, Value::Fixed(_))
    ) || matches!((s, v), (Schema::Long, Value::Int(_)))
}

fn encode(s: &Schema, v: &Value, out: &mut Vec<u8>) -> Result<(), KoreError> {
    match (s, v) {
        (Schema::Null, Value::Null) => {}
        (Schema::Boolean, Value::Bool(b)) => out.push(*b as u8),
        (Schema::Int, Value::Int(i)) => put_long(out, *i as i64),
        (Schema::Long, Value::Long(i)) => put_long(out, *i),
        (Schema::Long, Value::Int(i)) => put_long(out, *i as i64),
        (Schema::Float, Value::Float(f)) => out.extend_from_slice(&f.to_le_bytes()),
        (Schema::Double, Value::Double(f)) => out.extend_from_slice(&f.to_le_bytes()),
        (Schema::Bytes, Value::Bytes(b)) => put_bytes(out, b),
        (Schema::String, Value::Str(t)) => put_bytes(out, t.as_bytes()),
        (Schema::Record { names, fields, .. }, Value::Record { names: vn, values }) => {
            for (n, f) in names.iter().zip(fields) {
                let i = vn.iter().position(|x| x == n).ok_or_else(|| err(format!("record value without field {n}")))?;
                encode(f, &values[i], out)?;
            }
        }
        (Schema::Enum { .. }, Value::Enum(i, _)) => put_long(out, *i as i64),
        (Schema::Array(item), Value::Array(items)) => {
            if !items.is_empty() {
                put_long(out, items.len() as i64);
                for x in items {
                    encode(item, x, out)?;
                }
            }
            put_long(out, 0);
        }
        (Schema::Map(val), Value::Map(items)) => {
            if !items.is_empty() {
                put_long(out, items.len() as i64);
                for (k, x) in items {
                    put_bytes(out, k.as_bytes());
                    encode(val, x, out)?;
                }
            }
            put_long(out, 0);
        }
        (Schema::Fixed { size, .. }, Value::Fixed(b)) if b.len() == *size => out.extend_from_slice(b),
        (Schema::Union(branches), v) => {
            let i = branches
                .iter()
                .position(|b| branch_matches(b, v))
                .ok_or_else(|| err(format!("no union branch for {v:?}")))?;
            put_long(out, i as i64);
            encode(&branches[i], v, out)?;
        }
        (s, v) => return Err(err(format!("value {v:?} does not fit schema {s:?}"))),
    }
    Ok(())
}

/// Write an object container file with the given schema JSON, extra header metadata and codec
/// (`null`, `deflate`, `snappy` or `zstandard`). All records go into one block.
pub fn write_container(
    schema_json: &str,
    meta: &[(&str, &[u8])],
    records: &[Value],
    codec: &str,
) -> Result<Vec<u8>, KoreError> {
    let schema = parse_schema(schema_json)?;
    let mut out = b"Obj\x01".to_vec();
    let mut header: Vec<(&str, Vec<u8>)> =
        vec![("avro.schema", schema_json.as_bytes().to_vec()), ("avro.codec", codec.as_bytes().to_vec())];
    for (k, v) in meta {
        header.push((k, v.to_vec()));
    }
    put_long(&mut out, header.len() as i64);
    for (k, v) in &header {
        put_bytes(&mut out, k.as_bytes());
        put_bytes(&mut out, v);
    }
    put_long(&mut out, 0);
    let sync: Vec<u8> = (0..16u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
    out.extend_from_slice(&sync);
    if !records.is_empty() {
        let mut block = Vec::new();
        for r in records {
            encode(&schema, r, &mut block)?;
        }
        let body = match codec {
            "null" => block,
            "deflate" => {
                use std::io::Write;
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(&block).map_err(|e| err(e.to_string()))?;
                e.finish().map_err(|e| err(e.to_string()))?
            }
            "snappy" => {
                let mut b = snap::raw::Encoder::new().compress_vec(&block).map_err(|e| err(e.to_string()))?;
                let mut crc = flate2::Crc::new();
                crc.update(&block);
                b.extend_from_slice(&crc.sum().to_be_bytes());
                b
            }
            "zstandard" => zstd::stream::encode_all(block.as_slice(), 3).map_err(|e| err(e.to_string()))?,
            other => return Err(err(format!("unsupported codec {other}"))),
        };
        put_long(&mut out, records.len() as i64);
        put_bytes(&mut out, &body);
        out.extend_from_slice(&sync);
    }
    Ok(out)
}

/// Build a record value from `(field, value)` pairs.
pub fn record(fields: Vec<(&str, Value)>) -> Value {
    let names = Arc::new(fields.iter().map(|(n, _)| n.to_string()).collect::<Vec<_>>());
    Value::Record { names, values: fields.into_iter().map(|(_, v)| v).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r#"{"type":"record","name":"r","fields":[
        {"name":"id","type":"long"},
        {"name":"name","type":["null","string"]},
        {"name":"tags","type":{"type":"array","items":{"type":"record","name":"kv","fields":[{"name":"key","type":"int"},{"name":"value","type":"bytes"}]}}},
        {"name":"props","type":{"type":"map","values":"double"}},
        {"name":"kind","type":{"type":"enum","name":"k","symbols":["A","B"]}},
        {"name":"fx","type":{"type":"fixed","name":"f4","size":4}},
        {"name":"again","type":["null","kv"]},
        {"name":"ok","type":"boolean"},
        {"name":"f","type":"float"}]}"#;

    fn sample(i: i64) -> Value {
        record(vec![
            ("id", Value::Long(i * 1_000_000_007 - 3)),
            ("name", if i % 2 == 0 { Value::Null } else { Value::Str(format!("n{i}é")) }),
            (
                "tags",
                Value::Array(
                    (0..i)
                        .map(|k| {
                            record(vec![
                                ("key", Value::Int(k as i32 - 1)),
                                ("value", Value::Bytes(vec![k as u8; k as usize])),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("props", Value::Map(vec![("a".into(), Value::Double(i as f64 / 3.0))])),
            ("kind", Value::Enum((i % 2) as u32, if i % 2 == 0 { "A".into() } else { "B".into() })),
            ("fx", Value::Fixed(vec![1, 2, 3, i as u8])),
            (
                "again",
                if i % 3 == 0 {
                    Value::Null
                } else {
                    record(vec![("key", Value::Int(7)), ("value", Value::Bytes(vec![]))])
                },
            ),
            ("ok", Value::Bool(i % 2 == 1)),
            ("f", Value::Float(i as f32 * 0.5)),
        ])
    }

    #[test]
    fn roundtrip_every_codec() {
        let recs: Vec<Value> = (0..40).map(sample).collect();
        for codec in ["null", "deflate", "snappy", "zstandard"] {
            let bytes = write_container(SCHEMA, &[("x", b"y")], &recs, codec).unwrap();
            let c = read_container(&bytes).unwrap();
            assert_eq!(c.records, recs, "{codec}");
            assert_eq!(c.meta_str("x").as_deref(), Some("y"));
            assert_eq!(c.meta_str("avro.codec").as_deref(), Some(codec));
        }
    }

    #[test]
    fn zigzag_known_encodings() {
        // Avro spec examples
        for (v, enc) in [(0i64, vec![0u8]), (-1, vec![1]), (1, vec![2]), (-64, vec![0x7f]), (64, vec![0x80, 0x01])] {
            let mut o = Vec::new();
            put_long(&mut o, v);
            assert_eq!(o, enc);
            assert_eq!(Cursor { b: &o, p: 0 }.long().unwrap(), v);
        }
        let mut o = Vec::new();
        put_long(&mut o, i64::MIN);
        assert_eq!(Cursor { b: &o, p: 0 }.long().unwrap(), i64::MIN);
    }

    #[test]
    fn skip_consumes_exactly_what_decode_reads() {
        let recs: Vec<Value> = (0..40).map(sample).collect();
        for codec in ["null", "deflate"] {
            let bytes = write_container(SCHEMA, &[], &recs, codec).unwrap();
            let mut n = 0;
            // read_blocks fails when a block's records do not end exactly at its end
            read_blocks(&bytes, |s, c| {
                skip(s, c)?;
                n += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(n, 40);
        }
        let s = parse_schema(r#"{"type":"array","items":"int"}"#).unwrap();
        let mut b = Vec::new();
        for v in [-2i64, 2, 5, -6, 1, 9, 0] {
            put_long(&mut b, v);
        }
        b.push(0xAB);
        let mut c = Cursor { b: &b, p: 0 };
        skip(&s, &mut c).unwrap();
        assert_eq!(c.p, b.len() - 1);
    }

    #[test]
    fn negative_block_counts_are_read() {
        // an array block written with a negative count followed by its byte size
        let s = parse_schema(r#"{"type":"array","items":"int"}"#).unwrap();
        let mut b = Vec::new();
        put_long(&mut b, -2);
        put_long(&mut b, 2);
        put_long(&mut b, 5);
        put_long(&mut b, -6);
        put_long(&mut b, 0);
        assert_eq!(decode(&s, &mut Cursor { b: &b, p: 0 }).unwrap(), Value::Array(vec![Value::Int(5), Value::Int(-6)]));
    }

    #[test]
    fn corrupt_input_is_an_error() {
        let bytes = write_container(SCHEMA, &[], &[sample(3)], "null").unwrap();
        assert!(read_container(&bytes[..bytes.len() - 5]).is_err());
        assert!(read_container(b"nope").is_err());
        let mut bad = bytes.clone();
        let n = bad.len();
        bad[n - 1] ^= 0xff; // sync marker
        assert!(read_container(&bad).is_err());
    }
}
