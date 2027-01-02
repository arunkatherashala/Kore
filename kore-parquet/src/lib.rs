//! KORE Layer 32 — Parquet I/O
//!
//! Read and write Apache Parquet files to/from KORE DataBlocks.
//! Reader uses the Arrow columnar API for fast, allocation-efficient loading.
//! Writer uses the low-level parquet API for fine-grained control.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::data_type::ByteArray;
use parquet::file::properties::WriterProperties;
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::parser::parse_message_type;

use arrow_array::types::{
    Date32Type, Date64Type, Decimal128Type, Decimal256Type, Decimal32Type, Decimal64Type, DurationMicrosecondType,
    DurationMillisecondType, DurationNanosecondType, DurationSecondType, Float32Type, Float64Type, Int16Type,
    Int32Type, Int64Type, Int8Type, Time32MillisecondType, Time32SecondType, Time64MicrosecondType,
    Time64NanosecondType, TimestampMicrosecondType, TimestampMillisecondType, TimestampNanosecondType,
    TimestampSecondType, UInt16Type, UInt32Type, UInt64Type, UInt8Type,
};
use arrow_array::{
    Array, ArrowPrimitiveType, BooleanArray, Float32Array, Float64Array, Int32Array, Int64Array, LargeStringArray,
    PrimitiveArray, RecordBatch, StringArray,
};
use arrow_schema::DataType as ArrowType;

use kore_core::{Column, ColumnData, DataBlock, KoreError};

pub mod pageindex;
pub use pageindex::{decode_column_index, decode_offset_index, ColumnPages, PageLoc, PageOffsets};

// â”€â”€ Error type â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

#[derive(Debug, thiserror::Error)]
pub enum ParquetError {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("Parquet: {0}")]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error("Arrow: {0}")]
    Arrow(#[from] arrow_schema::ArrowError),
    #[error("KORE: {0}")]
    Kore(#[from] KoreError),
}

// â”€â”€ Reader â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

/// Filter predicates that can be pushed down to the Parquet reader to skip
/// entire row groups based on column min/max statistics.
#[derive(Debug, Clone)]
pub enum ParquetFilter {
    Eq(String, ParquetValue),
    Lt(String, ParquetValue),
    Gt(String, ParquetValue),
    Between(String, ParquetValue, ParquetValue),
    In(String, Vec<ParquetValue>),
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub enum ParquetValue {
    Int(i64),
    Float(f64),
    Str(String),
}

impl ParquetFilter {
    /// Returns `true` if the filter can be proven false for the entire row group,
    /// meaning the row group can be safely skipped.
    pub fn can_skip_row_group(&self, col_min: &ParquetValue, col_max: &ParquetValue) -> bool {
        match self {
            ParquetFilter::Eq(_, val) => val < col_min || val > col_max,
            ParquetFilter::Lt(_, val) => col_min >= val,
            // float min / max leave NaN out and NaN is above every number, so a float maximum cannot rule out `>`
            ParquetFilter::Gt(_, val) => !matches!(col_max, ParquetValue::Float(_)) && col_max <= val,
            ParquetFilter::Between(_, lo, hi) => {
                col_min > hi || (col_max < lo && !matches!(hi, ParquetValue::Float(h) if h.is_nan()))
            }
            ParquetFilter::In(_, vals) => vals.iter().all(|v| v < col_min || v > col_max),
        }
    }

    fn column_name(&self) -> &str {
        match self {
            ParquetFilter::Eq(c, _)
            | ParquetFilter::Lt(c, _)
            | ParquetFilter::Gt(c, _)
            | ParquetFilter::Between(c, _, _)
            | ParquetFilter::In(c, _) => c,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RowGroupReadStats {
    pub total_row_groups: usize,
    pub skipped_row_groups: usize,
    pub read_row_groups: usize,
}

/// Where a `ParquetReader` gets its bytes from.
enum ParquetSource {
    /// A local file (the original behaviour of `ParquetReader::new`).
    Path(PathBuf),
    /// A whole Parquet file held in memory (e.g. an object fetched from S3).
    Bytes(bytes::Bytes),
}

pub struct ParquetReader {
    source: ParquetSource,
    filter: Option<ParquetFilter>,
}

impl ParquetReader {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { source: ParquetSource::Path(path.into()), filter: None }
    }

    /// Read a whole Parquet file held in memory. Same decoding as `new(path)`.
    pub fn from_bytes(data: impl Into<bytes::Bytes>) -> Self {
        Self { source: ParquetSource::Bytes(data.into()), filter: None }
    }

    /// Attach a filter predicate for row-group pruning.
    pub fn with_filter(mut self, predicate: ParquetFilter) -> Self {
        self.filter = Some(predicate);
        self
    }

    pub fn read(&self) -> Result<DataBlock, ParquetError> {
        let block = match &self.source {
            ParquetSource::Path(p) => read_all(File::open(p)?)?,
            ParquetSource::Bytes(b) => read_all(b.clone())?,
        };

        if let Some(filter) = &self.filter {
            Ok(apply_post_read_filter(&block, filter))
        } else {
            Ok(block)
        }
    }

    /// Read with row-group-level statistics pruning.
    /// Returns (DataBlock, RowGroupReadStats) showing which row groups were skipped.
    pub fn read_with_stats(&self) -> Result<(DataBlock, RowGroupReadStats), ParquetError> {
        use parquet::file::reader::{FileReader, SerializedFileReader};

        let parquet_reader: Box<dyn FileReader> = match &self.source {
            ParquetSource::Path(p) => Box::new(SerializedFileReader::new(File::open(p)?)?),
            ParquetSource::Bytes(b) => Box::new(SerializedFileReader::new(b.clone())?),
        };
        let metadata = parquet_reader.metadata();
        let num_row_groups = metadata.num_row_groups();

        let mut stats =
            RowGroupReadStats { total_row_groups: num_row_groups, skipped_row_groups: 0, read_row_groups: 0 };

        if let Some(filter) = &self.filter {
            let col_name = filter.column_name();
            let schema_descr = metadata.file_metadata().schema_descr();
            let col_idx = (0..schema_descr.num_columns()).find(|&i| schema_descr.column(i).name() == col_name);

            if let Some(ci) = col_idx {
                for rg_idx in 0..num_row_groups {
                    let rg_meta = metadata.row_group(rg_idx);
                    let col_chunk = rg_meta.column(ci);
                    if let Some(pq_stats) = col_chunk.statistics() {
                        let (rg_min, rg_max) = extract_min_max(pq_stats);
                        if let (Some(min_v), Some(max_v)) = (rg_min, rg_max) {
                            if filter.can_skip_row_group(&min_v, &max_v) {
                                stats.skipped_row_groups += 1;
                                continue;
                            }
                        }
                    }
                    stats.read_row_groups += 1;
                }
            } else {
                stats.read_row_groups = num_row_groups;
            }
        } else {
            stats.read_row_groups = num_row_groups;
        }

        let block = self.read()?;
        Ok((block, stats))
    }
}

fn extract_min_max(stats: &parquet::file::statistics::Statistics) -> (Option<ParquetValue>, Option<ParquetValue>) {
    use parquet::file::statistics::Statistics;
    match stats {
        Statistics::Int64(s) if s.min_opt().is_some() && s.max_opt().is_some() => {
            (Some(ParquetValue::Int(*s.min_opt().unwrap())), Some(ParquetValue::Int(*s.max_opt().unwrap())))
        }
        Statistics::Int32(s) if s.min_opt().is_some() && s.max_opt().is_some() => (
            Some(ParquetValue::Int(*s.min_opt().unwrap() as i64)),
            Some(ParquetValue::Int(*s.max_opt().unwrap() as i64)),
        ),
        Statistics::Double(s) if s.min_opt().is_some() && s.max_opt().is_some() => {
            (Some(ParquetValue::Float(*s.min_opt().unwrap())), Some(ParquetValue::Float(*s.max_opt().unwrap())))
        }
        Statistics::Float(s) if s.min_opt().is_some() && s.max_opt().is_some() => (
            Some(ParquetValue::Float(*s.min_opt().unwrap() as f64)),
            Some(ParquetValue::Float(*s.max_opt().unwrap() as f64)),
        ),
        _ => (None, None),
    }
}

fn apply_post_read_filter(block: &DataBlock, filter: &ParquetFilter) -> DataBlock {
    let col_name = filter.column_name();
    let Some(col) = block.columns.iter().find(|c| c.name == col_name) else {
        return block.clone();
    };
    let indices: Vec<usize> =
        (0..block.num_rows).filter(|&row| matches_filter_at_row(&col.data, row, filter)).collect();
    block.select_rows(&indices)
}

fn matches_filter_at_row(data: &ColumnData, row: usize, filter: &ParquetFilter) -> bool {
    match filter {
        ParquetFilter::Eq(_, val) => cell_cmp(data, row, val, |a, b| a == b),
        ParquetFilter::Lt(_, val) => cell_cmp(data, row, val, |a, b| a < b),
        ParquetFilter::Gt(_, val) => cell_cmp(data, row, val, |a, b| a > b),
        ParquetFilter::Between(_, lo, hi) => {
            cell_cmp(data, row, lo, |a, b| a >= b) && cell_cmp(data, row, hi, |a, b| a <= b)
        }
        ParquetFilter::In(_, vals) => vals.iter().any(|v| cell_cmp(data, row, v, |a, b| a == b)),
    }
}

fn cell_cmp(data: &ColumnData, row: usize, val: &ParquetValue, cmp: fn(&ParquetValue, &ParquetValue) -> bool) -> bool {
    let cell = match data {
        ColumnData::Int64(v) => v.get(row).and_then(|x| *x).map(ParquetValue::Int),
        ColumnData::Float64(v) => v.get(row).and_then(|x| *x).map(ParquetValue::Float),
        ColumnData::Str(v) => v.get(row).and_then(|x| x.clone()).map(ParquetValue::Str),
        _ => None,
    };
    cell.map(|cv| cmp(&cv, val)).unwrap_or(false)
}

fn build_kore_column(
    batches: &[RecordBatch],
    ci: usize,
    dtype: &ArrowType,
    total: usize,
) -> Result<ColumnData, ParquetError> {
    Ok(match dtype {
        ArrowType::Int64 => {
            let mut out: Vec<Option<i64>> = Vec::with_capacity(total);
            for b in batches {
                let a = b.column(ci).as_any().downcast_ref::<Int64Array>().unwrap();
                for i in 0..a.len() {
                    out.push(if a.is_null(i) { None } else { Some(a.value(i)) });
                }
            }
            ColumnData::Int64(out)
        }
        ArrowType::Int32 => {
            let mut out: Vec<Option<i64>> = Vec::with_capacity(total);
            for b in batches {
                let a = b.column(ci).as_any().downcast_ref::<Int32Array>().unwrap();
                for i in 0..a.len() {
                    out.push(if a.is_null(i) { None } else { Some(a.value(i) as i64) });
                }
            }
            ColumnData::Int64(out)
        }
        ArrowType::Float64 => {
            let mut out: Vec<Option<f64>> = Vec::with_capacity(total);
            for b in batches {
                let a = b.column(ci).as_any().downcast_ref::<Float64Array>().unwrap();
                for i in 0..a.len() {
                    out.push(if a.is_null(i) { None } else { Some(a.value(i)) });
                }
            }
            ColumnData::Float64(out)
        }
        ArrowType::Float32 => {
            let mut out: Vec<Option<f64>> = Vec::with_capacity(total);
            for b in batches {
                let a = b.column(ci).as_any().downcast_ref::<Float32Array>().unwrap();
                for i in 0..a.len() {
                    out.push(if a.is_null(i) { None } else { Some(a.value(i) as f64) });
                }
            }
            ColumnData::Float64(out)
        }
        ArrowType::Utf8 | ArrowType::LargeUtf8 => {
            // borrowed text first; a column of at least 65,536 rows with distinct values at most 50% of the
            // rows becomes a dictionary column (kore_core::dict, docs/TEXT_STORAGE.md), else plain Str
            let mut refs: Vec<Option<&str>> = Vec::with_capacity(total);
            for b in batches {
                let arr = b.column(ci);
                if let Some(a) = arr.as_any().downcast_ref::<StringArray>() {
                    for i in 0..a.len() {
                        refs.push(if a.is_null(i) { None } else { Some(a.value(i)) });
                    }
                } else if let Some(a) = arr.as_any().downcast_ref::<LargeStringArray>() {
                    for i in 0..a.len() {
                        refs.push(if a.is_null(i) { None } else { Some(a.value(i)) });
                    }
                }
            }
            let max = kore_core::dict::dict_max_distinct(refs.len());
            if let Some(d) = kore_core::dict::dict_encode(refs.len(), max, |i| refs[i]) {
                return Ok(d);
            }
            ColumnData::Str(refs.iter().map(|x| x.map(|s| s.to_string())).collect())
        }
        ArrowType::Boolean => {
            let mut out: Vec<Option<bool>> = Vec::with_capacity(total);
            for b in batches {
                let a = b.column(ci).as_any().downcast_ref::<BooleanArray>().unwrap();
                for i in 0..a.len() {
                    out.push(if a.is_null(i) { None } else { Some(a.value(i)) });
                }
            }
            ColumnData::Bool(out)
        }
        ArrowType::Int16 => ColumnData::Int64(prim_values::<Int16Type, _>(batches, ci, total, |v| v as i64)),
        ArrowType::Int8 => ColumnData::Int64(prim_values::<Int8Type, _>(batches, ci, total, |v| v as i64)),
        ArrowType::UInt32 => ColumnData::Int64(prim_values::<UInt32Type, _>(batches, ci, total, |v| v as i64)),
        ArrowType::UInt16 => ColumnData::Int64(prim_values::<UInt16Type, _>(batches, ci, total, |v| v as i64)),
        ArrowType::UInt8 => ColumnData::Int64(prim_values::<UInt8Type, _>(batches, ci, total, |v| v as i64)),
        // kore-core has no date/timestamp type: dates and timestamps become
        // ISO-8601 text (UTC), whose text order equals time order, so MIN/MAX
        // and comparisons against '2024-01-02' style literals work. Under the text dictionary rule
        // they become a dictionary column, each distinct value formatted once.
        ArrowType::Date32 => time_text(prim_values::<Date32Type, _>(batches, ci, total, |d| d as i64), format_date),
        ArrowType::Date64 => {
            time_text(prim_values::<Date64Type, _>(batches, ci, total, |ms| ms.div_euclid(86_400_000)), format_date)
        }
        ArrowType::Timestamp(unit, _tz) => {
            use arrow_schema::TimeUnit;
            // Parquet INT96 timestamps are decoded by the Arrow reader as
            // Timestamp(Nanosecond), so they take this arm too. Stored values
            // are UTC-normalised when a timezone is set; we print them in UTC.
            match unit {
                TimeUnit::Second => time_text(prim_values::<TimestampSecondType, _>(batches, ci, total, |v| v), |v| {
                    format_timestamp(v, 1, 0)
                }),
                TimeUnit::Millisecond => {
                    time_text(prim_values::<TimestampMillisecondType, _>(batches, ci, total, |v| v), |v| {
                        format_timestamp(v, 1_000, 3)
                    })
                }
                TimeUnit::Microsecond => {
                    time_text(prim_values::<TimestampMicrosecondType, _>(batches, ci, total, |v| v), |v| {
                        format_timestamp(v, 1_000_000, 6)
                    })
                }
                TimeUnit::Nanosecond => {
                    time_text(prim_values::<TimestampNanosecondType, _>(batches, ci, total, |v| v), |v| {
                        format_timestamp(v, 1_000_000_000, 9)
                    })
                }
            }
        }
        // Dictionary-encoded columns (e.g. a DATE column written from a dictionary array, as
        // some Spark/pyarrow writers produce): unwrap to the value type. Before this arm they
        // fell into the catch-all and read back as all-NULL, silently.
        ArrowType::Dictionary(_, value_type) => {
            let taken = dict_take_batches(batches, ci)?;
            return build_kore_column(&taken, ci, value_type, total);
        }
        ArrowType::UInt64 => {
            let vals = prim_values::<UInt64Type, _>(batches, ci, total, |v| v);
            let mut out = Vec::with_capacity(total);
            for v in vals {
                out.push(match v {
                    None => None,
                    Some(x) => Some(
                        i64::try_from(x).map_err(|_| range_err(format!("parquet UInt64 value {x} exceeds BIGINT")))?,
                    ),
                });
            }
            ColumnData::Int64(out)
        }
        // Exact decimal text (scale applied), never a rounded float or silent NULL.
        ArrowType::Decimal32(_, scale) => ColumnData::Str(
            prim_values::<Decimal32Type, _>(batches, ci, total, |v| v)
                .into_iter()
                .map(|v| v.map(|x| format_decimal(x as i128, *scale as i32)))
                .collect(),
        ),
        ArrowType::Decimal64(_, scale) => ColumnData::Str(
            prim_values::<Decimal64Type, _>(batches, ci, total, |v| v)
                .into_iter()
                .map(|v| v.map(|x| format_decimal(x as i128, *scale as i32)))
                .collect(),
        ),
        ArrowType::Decimal128(_, scale) => ColumnData::Str(
            prim_values::<Decimal128Type, _>(batches, ci, total, |v| v)
                .into_iter()
                .map(|v| v.map(|x| format_decimal(x, *scale as i32)))
                .collect(),
        ),
        ArrowType::Decimal256(_, scale) => ColumnData::Str(
            prim_values::<Decimal256Type, _>(batches, ci, total, |v| v)
                .into_iter()
                .map(|v| v.map(|x| format_decimal256(x, *scale as i32)))
                .collect(),
        ),
        ArrowType::Time32(unit) => {
            use arrow_schema::TimeUnit;
            let (vals, per_sec, frac) = match unit {
                TimeUnit::Second => (prim_values::<Time32SecondType, _>(batches, ci, total, |v| v as i64), 1, 0),
                TimeUnit::Millisecond => {
                    (prim_values::<Time32MillisecondType, _>(batches, ci, total, |v| v as i64), 1_000, 3)
                }
                u => return Err(range_err(format!("parquet Time32 unit {u:?} is not supported"))),
            };
            ColumnData::Str(vals.into_iter().map(|v| v.map(|x| format_time_of_day(x, per_sec, frac))).collect())
        }
        ArrowType::Time64(unit) => {
            use arrow_schema::TimeUnit;
            let (vals, per_sec, frac) = match unit {
                TimeUnit::Microsecond => {
                    (prim_values::<Time64MicrosecondType, _>(batches, ci, total, |v| v), 1_000_000, 6)
                }
                TimeUnit::Nanosecond => {
                    (prim_values::<Time64NanosecondType, _>(batches, ci, total, |v| v), 1_000_000_000, 9)
                }
                u => return Err(range_err(format!("parquet Time64 unit {u:?} is not supported"))),
            };
            ColumnData::Str(vals.into_iter().map(|v| v.map(|x| format_time_of_day(x, per_sec, frac))).collect())
        }
        ArrowType::Duration(unit) => {
            use arrow_schema::TimeUnit;
            ColumnData::Int64(match unit {
                TimeUnit::Second => prim_values::<DurationSecondType, _>(batches, ci, total, |v| v),
                TimeUnit::Millisecond => prim_values::<DurationMillisecondType, _>(batches, ci, total, |v| v),
                TimeUnit::Microsecond => prim_values::<DurationMicrosecondType, _>(batches, ci, total, |v| v),
                TimeUnit::Nanosecond => prim_values::<DurationNanosecondType, _>(batches, ci, total, |v| v),
            })
        }
        ArrowType::Binary | ArrowType::LargeBinary | ArrowType::FixedSizeBinary(_) | ArrowType::BinaryView => {
            let mut out: Vec<Option<String>> = Vec::with_capacity(total);
            for b in batches {
                let arr = b.column(ci);
                macro_rules! hexes {
                    ($t:ty) => {
                        if let Some(a) = arr.as_any().downcast_ref::<$t>() {
                            for i in 0..a.len() {
                                out.push(if a.is_null(i) {
                                    None
                                } else {
                                    Some(a.value(i).iter().map(|x| format!("{x:02x}")).collect())
                                });
                            }
                            continue;
                        }
                    };
                }
                hexes!(arrow_array::BinaryArray);
                hexes!(arrow_array::LargeBinaryArray);
                hexes!(arrow_array::FixedSizeBinaryArray);
                hexes!(arrow_array::BinaryViewArray);
                return Err(range_err(format!(
                    "parquet binary column has an unexpected array type {:?}",
                    arr.data_type()
                )));
            }
            ColumnData::Str(out)
        }
        ArrowType::Utf8View => {
            let mut out: Vec<Option<String>> = Vec::with_capacity(total);
            for b in batches {
                let a = b
                    .column(ci)
                    .as_any()
                    .downcast_ref::<arrow_array::StringViewArray>()
                    .ok_or_else(|| range_err("parquet Utf8View column has an unexpected array type"))?;
                for i in 0..a.len() {
                    out.push(if a.is_null(i) { None } else { Some(a.value(i).to_string()) });
                }
            }
            ColumnData::Str(out)
        }
        ArrowType::Null => ColumnData::Str(vec![None; total]),
        // Never silently NULL: an unsupported type is a loud error naming the type.
        other => return Err(range_err(format!("parquet column type {other:?} is not supported"))),
    })
}

/// Exact decimal text for an unscaled i128 with `scale` fractional digits.
fn format_decimal(v: i128, scale: i32) -> String {
    if scale <= 0 {
        return format!("{}{}", v, "0".repeat((-scale) as usize));
    }
    let scale = scale as usize;
    let sign = if v < 0 { "-" } else { "" };
    let digits = format!("{:0>width$}", v.unsigned_abs(), width = scale + 1);
    let (int, frac) = digits.split_at(digits.len() - scale);
    format!("{sign}{int}.{frac}")
}

fn format_decimal256(v: <Decimal256Type as ArrowPrimitiveType>::Native, scale: i32) -> String {
    // i256 has no Display in arrow; go through its decimal string via to_string on the wrapper
    let s = v.to_string();
    let Ok(x) = s.parse::<i128>() else {
        // beyond i128: place the point in the digit string directly
        if scale <= 0 {
            return format!("{}{}", s, "0".repeat((-scale) as usize));
        }
        let scale = scale as usize;
        let (sign, digits) = match s.strip_prefix('-') {
            Some(d) => ("-", d),
            None => ("", s.as_str()),
        };
        let digits = format!("{:0>width$}", digits, width = scale + 1);
        let (int, frac) = digits.split_at(digits.len() - scale);
        return format!("{sign}{int}.{frac}");
    };
    format_decimal(x, scale)
}

/// `HH:MM:SS[.frac]` for a time-of-day value in units of 1/`per_sec` seconds.
fn format_time_of_day(v: i64, per_sec: i64, frac_digits: usize) -> String {
    let secs = v.div_euclid(per_sec);
    let frac = v.rem_euclid(per_sec);
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if frac_digits == 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{h:02}:{m:02}:{s:02}.{frac:0>frac_digits$}")
    }
}

/// Replace column `ci` of each batch by the values its dictionary keys point at, so the
/// ordinary value-type arms can decode it. Index and value types are matched explicitly;
/// anything else is a loud error, never silent NULLs.
fn dict_take_batches(batches: &[RecordBatch], ci: usize) -> Result<Vec<RecordBatch>, ParquetError> {
    fn take_prim<K, T>(arr: &arrow_array::ArrayRef) -> Option<arrow_array::ArrayRef>
    where
        K: arrow_array::types::ArrowDictionaryKeyType,
        T: ArrowPrimitiveType,
        K::Native: TryInto<i64>,
    {
        let d = arr.as_any().downcast_ref::<arrow_array::DictionaryArray<K>>()?;
        let vals = d.values().as_any().downcast_ref::<PrimitiveArray<T>>()?;
        let keys = d.keys();
        let out: Vec<Option<T::Native>> = (0..d.len())
            .map(|i| {
                if d.is_null(i) || keys.is_null(i) {
                    return None;
                }
                let k: i64 = keys.value(i).try_into().ok()?;
                if k < 0 || vals.is_null(k as usize) {
                    None
                } else {
                    Some(vals.value(k as usize))
                }
            })
            .collect();
        Some(std::sync::Arc::new(PrimitiveArray::<T>::from_iter(out)))
    }
    fn take_with<K>(arr: &arrow_array::ArrayRef) -> Option<arrow_array::ArrayRef>
    where
        K: arrow_array::types::ArrowDictionaryKeyType,
        K::Native: TryInto<i64>,
    {
        // A non-NULL key outside the dictionary is a corrupt file: fail
        // (loud error in the caller) instead of silently reading NULL or
        // panicking on an out-of-bounds dictionary lookup.
        if let Some(d) = arr.as_any().downcast_ref::<arrow_array::DictionaryArray<K>>() {
            let keys = d.keys();
            for i in 0..d.len() {
                if d.is_null(i) || keys.is_null(i) {
                    continue;
                }
                let k: i64 = keys.value(i).try_into().ok()?;
                if k < 0 || k as usize >= d.values().len() {
                    return None;
                }
            }
        }
        macro_rules! prim {
            ($t:ty) => {
                if let Some(a) = take_prim::<K, $t>(arr) {
                    return Some(a);
                }
            };
        }
        prim!(Int64Type);
        prim!(Int32Type);
        prim!(Int16Type);
        prim!(Int8Type);
        prim!(UInt64Type);
        prim!(UInt32Type);
        prim!(UInt16Type);
        prim!(UInt8Type);
        prim!(Float64Type);
        prim!(Float32Type);
        prim!(Date32Type);
        prim!(Date64Type);
        prim!(TimestampSecondType);
        prim!(TimestampMillisecondType);
        prim!(TimestampMicrosecondType);
        prim!(TimestampNanosecondType);
        prim!(Time32SecondType);
        prim!(Time32MillisecondType);
        prim!(Time64MicrosecondType);
        prim!(Time64NanosecondType);
        prim!(DurationSecondType);
        prim!(DurationMillisecondType);
        prim!(DurationMicrosecondType);
        prim!(DurationNanosecondType);
        prim!(Decimal32Type);
        prim!(Decimal64Type);
        prim!(Decimal128Type);
        prim!(Decimal256Type);
        let d = arr.as_any().downcast_ref::<arrow_array::DictionaryArray<K>>()?;
        let keys = d.keys();
        let key = |i: usize| -> Option<usize> {
            if d.is_null(i) || keys.is_null(i) {
                return None;
            }
            let k: i64 = keys.value(i).try_into().ok()?;
            if k < 0 {
                None
            } else {
                Some(k as usize)
            }
        };
        let vals = d.values();
        if let Some(v) = vals.as_any().downcast_ref::<StringArray>() {
            let out: Vec<Option<String>> = (0..d.len())
                .map(|i| key(i).and_then(|k| if v.is_null(k) { None } else { Some(v.value(k).to_string()) }))
                .collect();
            return Some(std::sync::Arc::new(StringArray::from(out)));
        }
        if let Some(v) = vals.as_any().downcast_ref::<LargeStringArray>() {
            let out: Vec<Option<String>> = (0..d.len())
                .map(|i| key(i).and_then(|k| if v.is_null(k) { None } else { Some(v.value(k).to_string()) }))
                .collect();
            return Some(std::sync::Arc::new(LargeStringArray::from(out)));
        }
        if let Some(v) = vals.as_any().downcast_ref::<BooleanArray>() {
            let out: Vec<Option<bool>> =
                (0..d.len()).map(|i| key(i).and_then(|k| if v.is_null(k) { None } else { Some(v.value(k)) })).collect();
            return Some(std::sync::Arc::new(BooleanArray::from(out)));
        }
        if let Some(v) = vals.as_any().downcast_ref::<arrow_array::BinaryArray>() {
            let out: Vec<Option<Vec<u8>>> = (0..d.len())
                .map(|i| key(i).and_then(|k| if v.is_null(k) { None } else { Some(v.value(k).to_vec()) }))
                .collect();
            return Some(std::sync::Arc::new(arrow_array::BinaryArray::from_iter(out.iter().map(|x| x.as_deref()))));
        }
        None
    }
    let mut out = Vec::with_capacity(batches.len());
    for b in batches {
        let arr = b.column(ci);
        let taken = take_with::<Int32Type>(arr)
            .or_else(|| take_with::<Int64Type>(arr))
            .or_else(|| take_with::<Int16Type>(arr))
            .or_else(|| take_with::<Int8Type>(arr))
            .or_else(|| take_with::<UInt32Type>(arr))
            .or_else(|| take_with::<UInt64Type>(arr))
            .or_else(|| take_with::<UInt16Type>(arr))
            .or_else(|| take_with::<UInt8Type>(arr))
            .ok_or_else(|| {
                range_err(format!(
                    "parquet dictionary column type {:?} is not supported or has out-of-range dictionary keys",
                    arr.data_type()
                ))
            })?;
        let mut cols: Vec<arrow_array::ArrayRef> = b.columns().to_vec();
        let taken_type = taken.data_type().clone();
        cols[ci] = taken;
        let mut fields: Vec<arrow_schema::Field> = b.schema().fields().iter().map(|f| (**f).clone()).collect();
        fields[ci] = arrow_schema::Field::new(fields[ci].name(), taken_type, fields[ci].is_nullable());
        out.push(RecordBatch::try_new(std::sync::Arc::new(arrow_schema::Schema::new(fields)), cols)?);
    }
    Ok(out)
}

/// Text column of date/timestamp values `v` (`fmt` gives the text of one value). Same rule as text columns:
/// at least `DICT_MIN_ROWS` rows with at most `dict_max_distinct` distinct values become a dictionary column
/// (codes in first-seen order, each distinct value formatted once), else plain `Str`.
fn time_text(v: Vec<Option<i64>>, fmt: impl Fn(i64) -> String) -> ColumnData {
    let max = kore_core::dict::dict_max_distinct(v.len()).min(kore_core::DICT_NULL as usize);
    if max > 0 {
        let mut index: std::collections::HashMap<i64, u32, kore_core::dict::StrBuildHasher> = Default::default();
        let mut dict: Vec<String> = Vec::new();
        let mut codes: Vec<u32> = Vec::with_capacity(v.len());
        let probe = if v.len() > kore_core::dict::DICT_MIN_ROWS { kore_core::dict::DICT_MIN_ROWS } else { usize::MAX };
        let mut ok = true;
        for (i, x) in v.iter().enumerate() {
            // near-unique values (e.g. event timestamps): give up early, as `dict_encode` does
            if i == probe && dict.len() > kore_core::dict::DICT_MIN_ROWS * 9 / 10 {
                ok = false;
                break;
            }
            let Some(x) = *x else {
                codes.push(kore_core::DICT_NULL);
                continue;
            };
            let c = match index.get(&x) {
                Some(&c) => c,
                None => {
                    if dict.len() >= max {
                        ok = false;
                        break;
                    }
                    let c = dict.len() as u32;
                    index.insert(x, c);
                    dict.push(fmt(x));
                    c
                }
            };
            codes.push(c);
        }
        if ok && !dict.is_empty() {
            return ColumnData::StrDict { codes, dict };
        }
    }
    ColumnData::Str(v.into_iter().map(|x| x.map(&fmt)).collect())
}

/// Collect one primitive column across batches, mapping each non-null value.
fn prim_values<T: ArrowPrimitiveType, X>(
    batches: &[RecordBatch],
    ci: usize,
    total: usize,
    f: impl Fn(T::Native) -> X,
) -> Vec<Option<X>> {
    let mut out: Vec<Option<X>> = Vec::with_capacity(total);
    for b in batches {
        let a = b.column(ci).as_any().downcast_ref::<PrimitiveArray<T>>().unwrap();
        for i in 0..a.len() {
            out.push(if a.is_null(i) { None } else { Some(f(a.value(i))) });
        }
    }
    out
}

/// Days since 1970-01-01 -> (year, month, day), proleptic Gregorian
/// (H. Hinnant's civil_from_days).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// "YYYY-MM-DD" for days since the Unix epoch.
fn format_date(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// "YYYY-MM-DD HH:MM:SS[.f...]" (UTC) for `v` units since the Unix epoch,
/// where `per_sec` units make one second. The fraction is printed with a
/// fixed `frac_digits` width per unit and omitted when zero; both keep text
/// order equal to time order.
fn format_timestamp(v: i64, per_sec: i64, frac_digits: usize) -> String {
    let secs = v.div_euclid(per_sec);
    let frac = v.rem_euclid(per_sec);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let (hh, mm, ss) = (sod / 3600, (sod / 60) % 60, sod % 60);
    if frac == 0 || frac_digits == 0 {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
    } else {
        format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}.{frac:0w$}", w = frac_digits)
    }
}

/// Decode every column and row group from a ChunkReader into a DataBlock.
/// Shared by the file and the in-memory paths so both decode identically.
/// parquet-rs' Arrow reader cannot decode `Dictionary(_, Decimal)` fields
/// ("unsupported data type for byte array dictionary reader"), although
/// dictionary-encoded DECIMAL is ordinary Parquet (Spark/pyarrow emit it for
/// low-cardinality decimal columns, and arrow writers embed the dictionary
/// type in the schema metadata). Present such fields as plain decimal so the
/// reader decodes the dictionary pages itself; values and NULLs are exact.
/// Returns `None` when no field needs rewriting.
fn dict_decimal_schema(schema: &arrow_schema::SchemaRef) -> Option<arrow_schema::SchemaRef> {
    let mut changed = false;
    let fields: Vec<arrow_schema::FieldRef> = schema
        .fields()
        .iter()
        .map(|f| {
            if let ArrowType::Dictionary(_, v) = f.data_type() {
                if matches!(
                    **v,
                    ArrowType::Decimal32(..)
                        | ArrowType::Decimal64(..)
                        | ArrowType::Decimal128(..)
                        | ArrowType::Decimal256(..)
                ) {
                    changed = true;
                    return Arc::new((**f).clone().with_data_type((**v).clone()));
                }
            }
            f.clone()
        })
        .collect();
    changed.then(|| Arc::new(arrow_schema::Schema::new_with_metadata(fields, schema.metadata().clone())))
}

fn arrow_options_for(schema: &arrow_schema::SchemaRef) -> parquet::arrow::arrow_reader::ArrowReaderOptions {
    use parquet::arrow::arrow_reader::ArrowReaderOptions;
    match dict_decimal_schema(schema) {
        Some(s) => ArrowReaderOptions::new().with_schema(s),
        None => ArrowReaderOptions::new(),
    }
}

fn read_all<T: parquet::file::reader::ChunkReader + 'static>(input: T) -> Result<DataBlock, ParquetError> {
    use parquet::arrow::arrow_reader::{ArrowReaderMetadata, ArrowReaderOptions};
    let meta = ArrowReaderMetadata::load(&input, ArrowReaderOptions::new())?;
    let meta = match dict_decimal_schema(meta.schema()) {
        Some(s) => ArrowReaderMetadata::load(&input, ArrowReaderOptions::new().with_schema(s))?,
        None => meta,
    };
    let builder = ParquetRecordBatchReaderBuilder::new_with_metadata(input, meta);
    let schema = builder.schema().clone();
    let reader = builder.with_batch_size(131_072).build()?;
    let batches: Vec<RecordBatch> = reader.collect::<Result<Vec<_>, _>>()?;
    // a 0-row file (no batch at all) still keeps every column of its schema, typed, with 0 rows
    let total: usize = batches.iter().map(|b| b.num_rows()).sum();
    let mut columns: Vec<Column> = Vec::with_capacity(schema.fields().len());
    for (ci, field) in schema.fields().iter().enumerate() {
        let data = build_kore_column(&batches, ci, field.data_type(), total)?;
        columns.push(Column { name: field.name().clone(), data });
    }
    Ok(DataBlock { columns, num_rows: total })
}

// ── Range reads (footer first, then only the needed column chunks) ──────────

/// What a ranged read fetched.
#[derive(Debug, Clone, Default)]
pub struct RangedReadStats {
    /// Size of the whole Parquet object.
    pub file_len: u64,
    /// Number of range requests issued (footer + column chunk ranges).
    pub requests: usize,
    /// Total bytes fetched across all range requests.
    pub bytes_fetched: u64,
    /// Row groups decoded.
    pub row_groups_read: usize,
    /// Top-level columns decoded.
    pub columns_read: usize,
    /// Data pages fetched by a page-wise read (0 = whole column chunks were read).
    pub pages_fetched: usize,
}

fn range_err(msg: impl Into<String>) -> ParquetError {
    ParquetError::Parquet(parquet::errors::ParquetError::General(msg.into()))
}

/// A ChunkReader that only holds the byte ranges that were fetched. Any read
/// outside those ranges is an error (never silently zero-filled).
struct SparseChunkReader {
    len: u64,
    /// (start offset in the file, bytes), sorted by start.
    segments: Vec<(u64, bytes::Bytes)>,
}

impl SparseChunkReader {
    fn segment_for(&self, start: u64, len: u64) -> parquet::errors::Result<(&bytes::Bytes, usize)> {
        for (s, b) in &self.segments {
            let end = *s + b.len() as u64;
            if start >= *s && start + len <= end {
                return Ok((b, (start - *s) as usize));
            }
        }
        Err(parquet::errors::ParquetError::General(format!(
            "range read: bytes {start}..{} were not fetched",
            start + len
        )))
    }
}

impl parquet::file::reader::Length for SparseChunkReader {
    fn len(&self) -> u64 {
        self.len
    }
}

impl parquet::file::reader::ChunkReader for SparseChunkReader {
    type T = std::io::Cursor<bytes::Bytes>;

    fn get_read(&self, start: u64) -> parquet::errors::Result<Self::T> {
        let (b, off) = self.segment_for(start, 0)?;
        Ok(std::io::Cursor::new(b.slice(off..)))
    }

    fn get_bytes(&self, start: u64, length: usize) -> parquet::errors::Result<bytes::Bytes> {
        let (b, off) = self.segment_for(start, length as u64)?;
        Ok(b.slice(off..off + length))
    }
}

/// Read a Parquet object through a range-fetch function, fetching the footer
/// first and then only the column chunks of the requested columns and row
/// groups.
///
/// * `file_len` — total size of the object.
/// * `fetch(start, len)` — returns exactly `len` bytes starting at `start`
///   (e.g. an S3 GET with `Range: bytes=start-(start+len-1)`).
/// * `columns` — top-level column names to decode (`None` = all). Output
///   columns follow file schema order.
/// * `row_groups` — row group indices to decode (`None` = all), in the order
///   given.
pub fn read_ranged<F>(
    file_len: u64,
    fetch: F,
    columns: Option<&[&str]>,
    row_groups: Option<&[usize]>,
) -> Result<(DataBlock, RangedReadStats), ParquetError>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>, String>,
{
    read_ranged_rows(file_len, fetch, columns, row_groups, None)
}

/// [`read_ranged`] that decodes only `rows`: ascending, distinct row numbers counted over the chosen row groups
/// in the order given (row 0 = first row of the first chosen group). The column chunks are still fetched whole,
/// but values of other rows are skipped instead of decoded and converted. `None` = every row.
pub fn read_ranged_rows<F>(
    file_len: u64,
    fetch: F,
    columns: Option<&[&str]>,
    row_groups: Option<&[usize]>,
    rows: Option<&[usize]>,
) -> Result<(DataBlock, RangedReadStats), ParquetError>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>, String>,
{
    read_ranged_rows_paged(file_len, fetch, columns, row_groups, rows, None)
}

/// Page locations for [`read_ranged_rows_paged`]: the OffsetIndex of column chunks and the largest gap between two
/// needed byte ranges that are still fetched as one request.
#[derive(Clone, Copy)]
pub struct PagedRead<'a> {
    pub offsets: &'a PageOffsets,
    pub gap: u64,
    /// `held(start, end)`: the caller already holds these bytes (its `fetch` serves them without a request), so
    /// they are asked for on their own instead of being merged into a larger range to fetch.
    pub held: Option<&'a dyn Fn(u64, u64) -> bool>,
}

/// [`read_ranged_rows`] that, with `paged` and `rows` given and the OffsetIndex of every read column chunk known,
/// fetches only the data pages holding a selected row (plus each chunk's dictionary page) instead of whole column
/// chunks, and decodes with the selection (docs/PAGE_INDEX.md). Row groups with no selected row are not touched.
/// Without page locations for some chunk, with a repeated (nested) column, or if the page-wise decode fails, the
/// whole chunks are fetched as in [`read_ranged_rows`]; the result is the same either way.
pub fn read_ranged_rows_paged<F>(
    file_len: u64,
    mut fetch: F,
    columns: Option<&[&str]>,
    row_groups: Option<&[usize]>,
    rows: Option<&[usize]>,
    paged: Option<PagedRead<'_>>,
) -> Result<(DataBlock, RangedReadStats), ParquetError>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>, String>,
{
    use parquet::arrow::arrow_reader::{ArrowReaderMetadata, ArrowReaderOptions};
    use parquet::arrow::ProjectionMask;

    let mut stats = RangedReadStats { file_len, ..Default::default() };
    let mut get = |start: u64, len: usize, stats: &mut RangedReadStats| -> Result<bytes::Bytes, ParquetError> {
        let v = fetch(start, len).map_err(range_err)?;
        if v.len() != len {
            return Err(range_err(format!("range read: asked {len} bytes at {start}, got {}", v.len())));
        }
        stats.requests += 1;
        stats.bytes_fetched += len as u64;
        Ok(bytes::Bytes::from(v))
    };

    // 1. Footer: last 8 bytes = metadata length (u32 LE) + "PAR1".
    if file_len < 12 {
        return Err(range_err("range read: object too small to be Parquet"));
    }
    let tail = get(file_len - 8, 8, &mut stats)?;
    if &tail[4..8] != b"PAR1" {
        return Err(range_err("range read: missing PAR1 footer magic"));
    }
    let meta_len = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]) as u64;
    if meta_len + 8 > file_len {
        return Err(range_err("range read: footer length exceeds object size"));
    }
    let meta_start = file_len - 8 - meta_len;
    let meta_bytes = get(meta_start, meta_len as usize, &mut stats)?;
    let mut footer = Vec::with_capacity(meta_len as usize + 8);
    footer.extend_from_slice(&meta_bytes);
    footer.extend_from_slice(&tail);
    let footer_reader = SparseChunkReader { len: file_len, segments: vec![(meta_start, bytes::Bytes::from(footer))] };
    let arrow_meta = ArrowReaderMetadata::load(&footer_reader, ArrowReaderOptions::new())?;
    let arrow_meta = match dict_decimal_schema(arrow_meta.schema()) {
        Some(s) => ArrowReaderMetadata::load(&footer_reader, ArrowReaderOptions::new().with_schema(s))?,
        None => arrow_meta,
    };
    let pq_meta = arrow_meta.metadata().clone();
    let schema_descr = pq_meta.file_metadata().schema_descr_ptr();

    // 2. Resolve the projection (root columns) and row groups.
    let arrow_schema = arrow_meta.schema().clone();
    let roots: Vec<usize> = match columns {
        None => (0..arrow_schema.fields().len()).collect(),
        Some(names) => {
            let mut v = Vec::with_capacity(names.len());
            for n in names {
                let idx = arrow_schema
                    .fields()
                    .iter()
                    .position(|f| f.name() == n)
                    .ok_or_else(|| range_err(format!("range read: no column named '{n}'")))?;
                if !v.contains(&idx) {
                    v.push(idx);
                }
            }
            v.sort_unstable();
            v
        }
    };
    let rgs: Vec<usize> = match row_groups {
        None => (0..pq_meta.num_row_groups()).collect(),
        Some(r) => {
            for &i in r {
                if i >= pq_meta.num_row_groups() {
                    return Err(range_err(format!("range read: row group {i} out of {}", pq_meta.num_row_groups())));
                }
            }
            r.to_vec()
        }
    };

    if let (Some(pr), Some(rows)) = (paged, rows) {
        let ok = rgs.iter().all(|&g| {
            (0..schema_descr.num_columns()).all(|leaf| {
                !roots.contains(&schema_descr.get_column_root_idx(leaf))
                    || (schema_descr.column(leaf).max_rep_level() == 0
                        && pr.offsets.get(&(g, leaf)).is_some_and(|v| !v.is_empty()))
            })
        });
        if ok {
            let total_rows: usize = rgs.iter().map(|&g| pq_meta.row_group(g).num_rows() as usize).sum();
            if rows.windows(2).any(|w| w[0] >= w[1]) || rows.last().is_some_and(|&r| r >= total_rows) {
                return Err(range_err(format!("range read: rows must be ascending, distinct and < {total_rows}")));
            }
            let mut segments = footer_reader.segments.clone();
            // on any error fall through to whole chunks (what was fetched stays counted)
            if let Ok(block) =
                read_pages(&mut get, &mut stats, &mut segments, file_len, &arrow_meta, &roots, &rgs, rows, pr)
            {
                return Ok((block, stats));
            }
        }
    }

    // 3. Byte ranges of the needed column chunks, merged when adjacent.
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    for &rg in &rgs {
        let rg_meta = pq_meta.row_group(rg);
        for leaf in 0..schema_descr.num_columns() {
            if roots.contains(&schema_descr.get_column_root_idx(leaf)) {
                let (s, l) = rg_meta.column(leaf).byte_range();
                ranges.push((s, s + l));
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (s, e) in ranges {
        match merged.last_mut() {
            Some(last) if s <= last.1 => {
                if e > last.1 {
                    last.1 = e;
                }
            }
            _ => merged.push((s, e)),
        }
    }

    // 4. Fetch them and decode through the normal Arrow reader.
    let mut segments = footer_reader.segments;
    for (s, e) in merged {
        if e > file_len {
            return Err(range_err("range read: column chunk beyond object end"));
        }
        let b = get(s, (e - s) as usize, &mut stats)?;
        segments.push((s, b));
    }
    segments.sort_by_key(|(s, _)| *s);
    let sparse = SparseChunkReader { len: file_len, segments };

    let mask = ProjectionMask::roots(&schema_descr, roots.iter().copied());
    let mut builder = ParquetRecordBatchReaderBuilder::new_with_metadata(sparse, arrow_meta)
        .with_projection(mask)
        .with_row_groups(rgs.clone())
        .with_batch_size(131_072);
    if let Some(rows) = rows {
        let total_rows: usize = rgs.iter().map(|&g| pq_meta.row_group(g).num_rows() as usize).sum();
        if rows.windows(2).any(|w| w[0] >= w[1]) || rows.last().is_some_and(|&r| r >= total_rows) {
            return Err(range_err(format!("range read: rows must be ascending, distinct and < {total_rows}")));
        }
        let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
        for &r in rows {
            match ranges.last_mut() {
                Some(last) if last.end == r => last.end = r + 1,
                _ => ranges.push(r..r + 1),
            }
        }
        let sel = parquet::arrow::arrow_reader::RowSelection::from_consecutive_ranges(ranges.into_iter(), total_rows);
        builder = builder.with_row_selection(sel);
    }
    let reader = builder.build()?;
    let batches: Vec<RecordBatch> = reader.collect::<Result<Vec<_>, _>>()?;
    stats.row_groups_read = rgs.len();
    stats.columns_read = roots.len();
    Ok((batches_to_block(&batches, &arrow_schema, &roots)?, stats))
}

fn batches_to_block(
    batches: &[RecordBatch],
    arrow_schema: &arrow_schema::Schema,
    roots: &[usize],
) -> Result<DataBlock, ParquetError> {
    let total: usize = batches.iter().map(|b| b.num_rows()).sum();
    let mut out: Vec<Column> = Vec::with_capacity(roots.len());
    for (ci, &root) in roots.iter().enumerate() {
        let field = arrow_schema.field(root);
        let data = if batches.is_empty() {
            build_kore_column(&[], ci, field.data_type(), 0)?
        } else {
            build_kore_column(batches, ci, field.data_type(), total)?
        };
        out.push(Column { name: field.name().clone(), data });
    }
    Ok(DataBlock { columns: out, num_rows: total })
}

/// The page-wise part of [`read_ranged_rows_paged`]: `rows` are already validated against `rgs`.
#[allow(clippy::too_many_arguments)]
fn read_pages(
    get: &mut dyn FnMut(u64, usize, &mut RangedReadStats) -> Result<bytes::Bytes, ParquetError>,
    stats: &mut RangedReadStats,
    segments: &mut Vec<(u64, bytes::Bytes)>,
    file_len: u64,
    arrow_meta: &parquet::arrow::arrow_reader::ArrowReaderMetadata,
    roots: &[usize],
    rgs: &[usize],
    rows: &[usize],
    pr: PagedRead<'_>,
) -> Result<DataBlock, ParquetError> {
    use parquet::arrow::arrow_reader::{ArrowReaderMetadata, RowSelection, RowSelectionPolicy};
    use parquet::arrow::ProjectionMask;
    use parquet::file::page_index::offset_index::{OffsetIndexMetaData, PageLocation};
    use std::ops::Range;
    let pq_meta = arrow_meta.metadata();
    let sd = pq_meta.file_metadata().schema_descr_ptr();
    let n_of = |g: usize| pq_meta.row_group(g).num_rows().max(0) as usize;

    // selected rows of each chosen group, as ranges local to the group
    let mut per: Vec<Vec<Range<usize>>> = vec![Vec::new(); rgs.len()];
    let (mut gi, mut base) = (0usize, 0usize);
    for &r in rows {
        while r >= base + n_of(rgs[gi]) {
            base += n_of(rgs[gi]);
            gi += 1;
        }
        let l = r - base;
        match per[gi].last_mut() {
            Some(last) if last.end == l => last.end = l + 1,
            _ => per[gi].push(l..l + 1),
        }
    }
    // groups with a selected row, and the selection over them
    let mut rgs2: Vec<usize> = Vec::new();
    let mut sel: Vec<Range<usize>> = Vec::new();
    let mut base2 = 0usize;
    for (i, &g) in rgs.iter().enumerate() {
        if per[i].is_empty() {
            continue;
        }
        rgs2.push(g);
        sel.extend(per[i].iter().map(|r| base2 + r.start..base2 + r.end));
        base2 += n_of(g);
    }

    // byte ranges: each read chunk's dictionary page and the data pages overlapping the selection
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let mut pages = 0usize;
    for (i, &g) in rgs.iter().enumerate() {
        if per[i].is_empty() {
            continue;
        }
        let n = n_of(g) as u64;
        for leaf in 0..sd.num_columns() {
            if !roots.contains(&sd.get_column_root_idx(leaf)) {
                continue;
            }
            let locs = &pr.offsets[&(g, leaf)];
            let (start, len) = pq_meta.row_group(g).column(leaf).byte_range();
            if locs[0].offset < start || locs.last().is_some_and(|p| p.offset + p.size > start + len) {
                return Err(range_err("page read: page locations outside the column chunk"));
            }
            if locs[0].offset > start {
                ranges.push((start, locs[0].offset));
            }
            let mut k = 0usize;
            for (p, loc) in locs.iter().enumerate() {
                let (lo, hi) = (loc.first_row, locs.get(p + 1).map(|x| x.first_row).unwrap_or(n));
                while k < per[i].len() && (per[i][k].end as u64) <= lo {
                    k += 1;
                }
                if k < per[i].len() && (per[i][k].start as u64) < hi {
                    ranges.push((loc.offset, loc.offset + loc.size));
                    pages += 1;
                }
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    let mut own: Vec<(u64, u64)> = Vec::new();
    for (s, e) in ranges {
        if pr.held.is_some_and(|h| h(s, e)) {
            own.push((s, e));
            continue;
        }
        match merged.last_mut() {
            Some(last) if s <= last.1 + pr.gap => {
                if e > last.1 {
                    last.1 = e;
                }
            }
            _ => merged.push((s, e)),
        }
    }
    merged.extend(own);
    for (s, e) in merged {
        if e > file_len {
            return Err(range_err("page read: page beyond object end"));
        }
        if segments.iter().any(|(cs, b)| s >= *cs && e <= cs + b.len() as u64) {
            continue;
        }
        let b = get(s, (e - s) as usize, stats)?;
        segments.push((s, b));
    }
    segments.sort_by_key(|(s, _)| *s);
    let sparse = SparseChunkReader { len: file_len, segments: std::mem::take(segments) };

    // the metadata with the page locations of the read chunks, so the reader skips unselected pages unread
    let mut oi: Vec<Vec<OffsetIndexMetaData>> = vec![Vec::new(); pq_meta.num_row_groups()];
    for &g in &rgs2 {
        oi[g] = (0..sd.num_columns())
            .map(|leaf| OffsetIndexMetaData {
                page_locations: pr
                    .offsets
                    .get(&(g, leaf))
                    .filter(|_| roots.contains(&sd.get_column_root_idx(leaf)))
                    .map(|v| {
                        v.iter()
                            .map(|p| PageLocation {
                                offset: p.offset as i64,
                                compressed_page_size: p.size as i32,
                                first_row_index: p.first_row as i64,
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                unencoded_byte_array_data_bytes: None,
            })
            .collect();
    }
    let meta2 = (**pq_meta).clone().into_builder().set_offset_index(Some(oi)).build();
    let am2 = ArrowReaderMetadata::try_new(Arc::new(meta2), arrow_options_for(arrow_meta.schema()))?;
    let arrow_schema = am2.schema().clone();
    let mask = ProjectionMask::roots(&sd, roots.iter().copied());
    let selection = RowSelection::from_consecutive_ranges(sel.into_iter(), base2);
    let reader = ParquetRecordBatchReaderBuilder::new_with_metadata(sparse, am2)
        .with_projection(mask)
        .with_row_groups(rgs2.clone())
        .with_row_selection(selection)
        .with_row_selection_policy(RowSelectionPolicy::Selectors)
        .with_batch_size(131_072)
        .build()?;
    let batches: Vec<RecordBatch> = reader.collect::<Result<Vec<_>, _>>()?;
    if batches.iter().map(|b| b.num_rows()).sum::<usize>() != rows.len() {
        return Err(range_err("page read: row count differs from the selection"));
    }
    stats.row_groups_read = rgs2.len();
    stats.columns_read = roots.len();
    stats.pages_fetched = pages;
    batches_to_block(&batches, &arrow_schema, roots)
}

// ── Capped, batch-wise reading (brain: World M3 / live tables; additive, `read` is unchanged) ──
// From the brain's a8774cdc (docs/BRAIN_NEEDS.md). Same signatures, so the brain's call sites compile unchanged.

/// Row count and (column name, Arrow type as `{:?}`) list of a Parquet file, from its footer only (no data read).
pub fn meta(path: impl AsRef<Path>) -> Result<(i64, Vec<(String, String)>), ParquetError> {
    let file = File::open(path.as_ref())?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let rows = builder.metadata().file_metadata().num_rows();
    let fields = builder.schema().fields().iter().map(|f| (f.name().clone(), format!("{:?}", f.data_type()))).collect();
    Ok((rows, fields))
}

/// Names of the columns the file declares as DECIMAL (plain or dictionary-encoded). `read` gives them as exact
/// fixed-scale text; `KqlContext::mark_decimal_columns` keeps them numbers for ORDER BY.
pub fn decimal_columns(path: impl AsRef<Path>) -> Result<Vec<String>, ParquetError> {
    fn decimal(t: &ArrowType) -> bool {
        match t {
            ArrowType::Decimal32(..)
            | ArrowType::Decimal64(..)
            | ArrowType::Decimal128(..)
            | ArrowType::Decimal256(..) => true,
            ArrowType::Dictionary(_, v) => decimal(v),
            _ => false,
        }
    }
    let file = File::open(path.as_ref())?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    Ok(builder.schema().fields().iter().filter(|f| decimal(f.data_type())).map(|f| f.name().clone()).collect())
}

/// Read a Parquet file batch by batch (at most `batch` rows each), handing every batch to `f` as a DataBlock,
/// and stop with an error before decoding past `max_rows` rows (the footer's row count is checked first).
/// Unlike `read`, timestamp columns are kept: they become Int64 in the column's own unit (see `meta` for the
/// unit). Text is always plain `ColumnData::Str` (never a dictionary column), Int32 / Int64 become Int64,
/// Float32 / Float64 Float64; any other type is refused. Returns the number of rows read.
pub fn read_batches(
    path: impl AsRef<Path>,
    max_rows: usize,
    batch: usize,
    mut f: impl FnMut(DataBlock) -> Result<(), String>,
) -> Result<usize, String> {
    let file = File::open(path.as_ref()).map_err(|e| format!("open: {e}"))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(|e| format!("parquet: {e}"))?;
    let rows = builder.metadata().file_metadata().num_rows();
    if rows < 0 || rows as u64 > max_rows as u64 {
        return Err(format!("the file says {rows} rows; at most {max_rows} may be read"));
    }
    let schema = builder.schema().clone();
    let reader = builder.with_batch_size(batch.max(1)).build().map_err(|e| format!("parquet: {e}"))?;
    let mut seen = 0usize;
    for b in reader {
        let b = b.map_err(|e| format!("arrow: {e}"))?;
        seen += b.num_rows();
        if seen > max_rows {
            return Err(format!("more than {max_rows} rows decoded"));
        }
        let n = b.num_rows();
        let mut columns = Vec::with_capacity(schema.fields().len());
        for (ci, field) in schema.fields().iter().enumerate() {
            let data = match field.data_type() {
                ArrowType::Timestamp(unit, _) => {
                    use arrow_schema::TimeUnit;
                    let one = std::slice::from_ref(&b);
                    ColumnData::Int64(match unit {
                        TimeUnit::Second => prim_values::<TimestampSecondType, _>(one, ci, n, |v| v),
                        TimeUnit::Millisecond => prim_values::<TimestampMillisecondType, _>(one, ci, n, |v| v),
                        TimeUnit::Microsecond => prim_values::<TimestampMicrosecondType, _>(one, ci, n, |v| v),
                        TimeUnit::Nanosecond => prim_values::<TimestampNanosecondType, _>(one, ci, n, |v| v),
                    })
                }
                ArrowType::Utf8 | ArrowType::LargeUtf8 => {
                    // plain text, as the brain's reader gave it (master's `build_kore_column` may build a
                    // dictionary column for 65,536+ rows, which the brain's callers refuse)
                    let arr = b.column(ci);
                    let mut out: Vec<Option<String>> = Vec::with_capacity(n);
                    if let Some(a) = arr.as_any().downcast_ref::<StringArray>() {
                        for i in 0..a.len() {
                            out.push(if a.is_null(i) { None } else { Some(a.value(i).to_string()) });
                        }
                    } else if let Some(a) = arr.as_any().downcast_ref::<LargeStringArray>() {
                        for i in 0..a.len() {
                            out.push(if a.is_null(i) { None } else { Some(a.value(i).to_string()) });
                        }
                    } else {
                        return Err(format!("column {} has an unexpected text array type", field.name()));
                    }
                    ColumnData::Str(out)
                }
                ArrowType::Int64 | ArrowType::Int32 | ArrowType::Float64 | ArrowType::Float32 => {
                    build_kore_column(std::slice::from_ref(&b), ci, field.data_type(), n).map_err(|e| e.to_string())?
                }
                t => return Err(format!("column {} has an unsupported type {t:?}", field.name())),
            };
            columns.push(Column { name: field.name().clone(), data });
        }
        f(DataBlock { columns, num_rows: n })?;
    }
    Ok(seen)
}

pub struct ParquetWriter;

impl ParquetWriter {
    pub fn write_file(block: &DataBlock, path: impl AsRef<Path>) -> Result<(), ParquetError> {
        if block.num_rows == 0 {
            return Ok(());
        }

        let fields: Vec<String> = block
            .columns
            .iter()
            .map(|c| {
                let safe = c.name.replace(['.', ' '], "_");
                match &c.data {
                    ColumnData::Int64(_) => format!("OPTIONAL INT64 {};", safe),
                    ColumnData::Float64(_) => format!("OPTIONAL DOUBLE {};", safe),
                    ColumnData::Bool(_) => format!("OPTIONAL BOOLEAN {};", safe),
                    ColumnData::Str(_) => format!("OPTIONAL BYTE_ARRAY {} (UTF8);", safe),
                    ColumnData::StrDict { .. } => format!("OPTIONAL BYTE_ARRAY {} (UTF8);", safe),
                }
            })
            .collect();

        let schema_str = format!("message schema {{\n  {}\n}}", fields.join("\n  "));
        let schema = Arc::new(parse_message_type(&schema_str)?);
        let props = Arc::new(WriterProperties::builder().build());
        let file = File::create(path)?;
        let mut fw = SerializedFileWriter::new(file, schema, props)?;
        let mut rg = fw.next_row_group()?;

        for col in &block.columns {
            let Some(mut cw) = rg.next_column()? else { continue };
            use parquet::column::writer::ColumnWriter;
            match cw.untyped() {
                ColumnWriter::Int64ColumnWriter(w) => {
                    if let ColumnData::Int64(v) = &col.data {
                        let vals: Vec<i64> = v.iter().filter_map(|x| *x).collect();
                        let defs: Vec<i16> = v.iter().map(|x| x.is_some() as i16).collect();
                        w.write_batch(&vals, Some(&defs), None)?;
                    }
                }
                ColumnWriter::DoubleColumnWriter(w) => {
                    if let ColumnData::Float64(v) = &col.data {
                        let vals: Vec<f64> = v.iter().filter_map(|x| *x).collect();
                        let defs: Vec<i16> = v.iter().map(|x| x.is_some() as i16).collect();
                        w.write_batch(&vals, Some(&defs), None)?;
                    }
                }
                ColumnWriter::BoolColumnWriter(w) => {
                    if let ColumnData::Bool(v) = &col.data {
                        let vals: Vec<bool> = v.iter().filter_map(|x| *x).collect();
                        let defs: Vec<i16> = v.iter().map(|x| x.is_some() as i16).collect();
                        w.write_batch(&vals, Some(&defs), None)?;
                    }
                }
                ColumnWriter::ByteArrayColumnWriter(w) => {
                    match &col.data {
                        ColumnData::Str(v) => {
                            let vals: Vec<ByteArray> =
                                v.iter().filter_map(|x| x.as_deref()).map(|s| ByteArray::from(s.as_bytes())).collect();
                            let defs: Vec<i16> = v.iter().map(|x| x.is_some() as i16).collect();
                            w.write_batch(&vals, Some(&defs), None)?;
                        }
                        ColumnData::StrDict { codes, dict } => {
                            // NULL code: no value, definition level 0 (it used to index the dictionary)
                            let get = |c: u32| if c == kore_core::DICT_NULL { None } else { dict.get(c as usize) };
                            let vals: Vec<ByteArray> =
                                codes.iter().filter_map(|&c| get(c)).map(|s| ByteArray::from(s.as_bytes())).collect();
                            let defs: Vec<i16> = codes.iter().map(|&c| get(c).is_some() as i16).collect();
                            w.write_batch(&vals, Some(&defs), None)?;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            cw.close()?;
        }
        rg.close()?;
        fw.close()?;
        Ok(())
    }
}

// â”€â”€ Tests â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::{Column, ColumnData, Value};

    #[test]
    fn test_roundtrip() {
        let block = DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(2), Some(3)]),
            Column::float64("val", vec![Some(1.5), Some(2.5), Some(3.5)]),
            Column::str_col("tag", vec![Some("a".into()), Some("b".into()), Some("c".into())]),
        ])
        .unwrap();

        let p = std::env::temp_dir().join("kore_pq_test.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p).read().expect("read");
        std::fs::remove_file(&p).ok();
        assert_eq!(b2.num_rows, 3);
    }

    #[test]
    fn test_roundtrip_all_column_types() {
        let block = DataBlock::new(vec![
            Column::int64("i", vec![Some(100), Some(-50), None, Some(i64::MAX)]),
            Column::float64("f", vec![Some(3.14), None, Some(-0.001), Some(f64::MAX)]),
            Column::str_col("s", vec![Some("hello".into()), Some("world".into()), None, Some("".into())]),
            Column::bool_col("b", vec![Some(true), Some(false), None, Some(true)]),
            Column::str_dict("d", vec![0, 1, 0, 1], vec!["cat".into(), "dog".into()]),
        ])
        .unwrap();

        let p = std::env::temp_dir().join("kore_pq_roundtrip_all_types.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p).read().expect("read");
        std::fs::remove_file(&p).ok();

        assert_eq!(b2.num_rows, 4);
        assert_eq!(b2.columns.len(), 5);

        // Int64 column
        if let ColumnData::Int64(v) = &b2.columns[0].data {
            assert_eq!(v[0], Some(100));
            assert_eq!(v[1], Some(-50));
            assert_eq!(v[2], None);
            assert_eq!(v[3], Some(i64::MAX));
        } else {
            panic!("expected Int64");
        }

        // Float64 column
        if let ColumnData::Float64(v) = &b2.columns[1].data {
            assert_eq!(v[0], Some(3.14));
            assert_eq!(v[1], None);
            assert_eq!(v[2], Some(-0.001));
            assert_eq!(v[3], Some(f64::MAX));
        } else {
            panic!("expected Float64");
        }

        // Str column
        if let ColumnData::Str(v) = &b2.columns[2].data {
            assert_eq!(v[0], Some("hello".into()));
            assert_eq!(v[1], Some("world".into()));
            assert_eq!(v[2], None);
            assert_eq!(v[3], Some("".into()));
        } else {
            panic!("expected Str");
        }

        // Bool column — Parquet reads booleans back; check column name
        assert_eq!(b2.columns[3].name, "b");

        // StrDict writes as BYTE_ARRAY, reads back as Str (no NULLs in StrDict for this test)
        if let ColumnData::Str(v) = &b2.columns[4].data {
            assert_eq!(v[0], Some("cat".into()));
            assert_eq!(v[1], Some("dog".into()));
            assert_eq!(v[2], Some("cat".into()));
            assert_eq!(v[3], Some("dog".into()));
        } else {
            panic!("expected Str for StrDict roundtrip");
        }
    }

    #[test]
    fn test_roundtrip_with_nulls() {
        let block = DataBlock::new(vec![
            Column::int64("x", vec![None, Some(42), None, Some(-1), None]),
            Column::float64("y", vec![None, None, Some(1.0), None, Some(2.0)]),
            Column::str_col("z", vec![None, None, None, Some("only".into()), None]),
        ])
        .unwrap();

        let p = std::env::temp_dir().join("kore_pq_nulls.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p).read().expect("read");
        std::fs::remove_file(&p).ok();

        assert_eq!(b2.num_rows, 5);
        if let ColumnData::Int64(v) = &b2.columns[0].data {
            assert_eq!(v[0], None);
            assert_eq!(v[1], Some(42));
            assert_eq!(v[4], None);
        } else {
            panic!("expected Int64");
        }
        if let ColumnData::Str(v) = &b2.columns[2].data {
            assert_eq!(v[0], None);
            assert_eq!(v[3], Some("only".into()));
        } else {
            panic!("expected Str");
        }
    }

    #[test]
    fn test_roundtrip_single_row() {
        let block = DataBlock::new(vec![
            Column::int64("id", vec![Some(999)]),
            Column::str_col("name", vec![Some("solo".into())]),
        ])
        .unwrap();

        let p = std::env::temp_dir().join("kore_pq_single_row.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p).read().expect("read");
        std::fs::remove_file(&p).ok();

        assert_eq!(b2.num_rows, 1);
        assert_eq!(b2.columns[0].data.get_value(0), Value::Int(999));
    }

    #[test]
    fn test_roundtrip_columns_all_nulls() {
        let block = DataBlock::new(vec![
            Column::int64("all_null_int", vec![None, None, None]),
            Column::float64("all_null_f", vec![None, None, None]),
            Column::str_col("all_null_s", vec![None, None, None]),
        ])
        .unwrap();

        let p = std::env::temp_dir().join("kore_pq_all_nulls.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p).read().expect("read");
        std::fs::remove_file(&p).ok();

        assert_eq!(b2.num_rows, 3);
        if let ColumnData::Int64(v) = &b2.columns[0].data {
            assert!(v.iter().all(|x| x.is_none()));
        } else {
            panic!("expected Int64");
        }
        if let ColumnData::Float64(v) = &b2.columns[1].data {
            assert!(v.iter().all(|x| x.is_none()));
        } else {
            panic!("expected Float64");
        }
        if let ColumnData::Str(v) = &b2.columns[2].data {
            assert!(v.iter().all(|x| x.is_none()));
        } else {
            panic!("expected Str");
        }
    }

    #[test]
    fn test_write_empty_block_no_crash() {
        let block = DataBlock::empty();
        let p = std::env::temp_dir().join("kore_pq_empty.parquet");
        ParquetWriter::write_file(&block, &p).expect("write empty should succeed");
        if p.exists() {
            let b2 = ParquetReader::new(&p).read().expect("read");
            assert_eq!(b2.num_rows, 0);
            std::fs::remove_file(&p).ok();
        }
    }

    // ─── ParquetFilter row-group pruning tests ──────────────────────────────

    #[test]
    fn test_parquet_filter_eq_skips() {
        let min = ParquetValue::Int(10);
        let max = ParquetValue::Int(100);

        let f_inside = ParquetFilter::Eq("x".into(), ParquetValue::Int(50));
        assert!(!f_inside.can_skip_row_group(&min, &max));

        let f_outside = ParquetFilter::Eq("x".into(), ParquetValue::Int(200));
        assert!(f_outside.can_skip_row_group(&min, &max));

        let f_below = ParquetFilter::Eq("x".into(), ParquetValue::Int(5));
        assert!(f_below.can_skip_row_group(&min, &max));
    }

    #[test]
    fn test_parquet_filter_lt_skips() {
        let min = ParquetValue::Int(50);
        let max = ParquetValue::Int(100);

        let f_skip = ParquetFilter::Lt("x".into(), ParquetValue::Int(50));
        assert!(f_skip.can_skip_row_group(&min, &max));

        let f_noskip = ParquetFilter::Lt("x".into(), ParquetValue::Int(75));
        assert!(!f_noskip.can_skip_row_group(&min, &max));
    }

    #[test]
    fn test_parquet_filter_gt_skips() {
        let min = ParquetValue::Int(10);
        let max = ParquetValue::Int(50);

        let f_skip = ParquetFilter::Gt("x".into(), ParquetValue::Int(50));
        assert!(f_skip.can_skip_row_group(&min, &max));

        let f_noskip = ParquetFilter::Gt("x".into(), ParquetValue::Int(25));
        assert!(!f_noskip.can_skip_row_group(&min, &max));
    }

    #[test]
    fn test_parquet_filter_between_skips() {
        let min = ParquetValue::Int(10);
        let max = ParquetValue::Int(50);

        let f_overlap = ParquetFilter::Between("x".into(), ParquetValue::Int(30), ParquetValue::Int(60));
        assert!(!f_overlap.can_skip_row_group(&min, &max));

        let f_above = ParquetFilter::Between("x".into(), ParquetValue::Int(100), ParquetValue::Int(200));
        assert!(f_above.can_skip_row_group(&min, &max));

        let f_below = ParquetFilter::Between("x".into(), ParquetValue::Int(0), ParquetValue::Int(5));
        assert!(f_below.can_skip_row_group(&min, &max));
    }

    #[test]
    fn test_parquet_filter_in_skips() {
        let min = ParquetValue::Int(10);
        let max = ParquetValue::Int(50);

        let f_in = ParquetFilter::In("x".into(), vec![ParquetValue::Int(100), ParquetValue::Int(200)]);
        assert!(f_in.can_skip_row_group(&min, &max));

        let f_in_ok = ParquetFilter::In("x".into(), vec![ParquetValue::Int(100), ParquetValue::Int(25)]);
        assert!(!f_in_ok.can_skip_row_group(&min, &max));
    }

    #[test]
    fn test_read_with_eq_filter() {
        let block = DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(2), Some(3), Some(4), Some(5)]),
            Column::str_col(
                "name",
                vec![Some("a".into()), Some("b".into()), Some("c".into()), Some("d".into()), Some("e".into())],
            ),
        ])
        .unwrap();

        let p = std::env::temp_dir().join("kore_pq_filter_eq.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p)
            .with_filter(ParquetFilter::Eq("id".into(), ParquetValue::Int(3)))
            .read()
            .expect("read");
        std::fs::remove_file(&p).ok();

        assert_eq!(b2.num_rows, 1);
        if let ColumnData::Int64(v) = &b2.columns[0].data {
            assert_eq!(v[0], Some(3));
        }
    }

    #[test]
    fn test_read_with_between_filter() {
        let block = DataBlock::new(vec![Column::int64("val", (1..=20).map(|i| Some(i as i64)).collect())]).unwrap();

        let p = std::env::temp_dir().join("kore_pq_filter_between.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p)
            .with_filter(ParquetFilter::Between("val".into(), ParquetValue::Int(5), ParquetValue::Int(10)))
            .read()
            .expect("read");
        std::fs::remove_file(&p).ok();

        assert_eq!(b2.num_rows, 6, "values 5..=10");
    }

    #[test]
    fn test_read_with_in_filter() {
        let block =
            DataBlock::new(vec![Column::int64("id", vec![Some(10), Some(20), Some(30), Some(40), Some(50)])]).unwrap();

        let p = std::env::temp_dir().join("kore_pq_filter_in.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p)
            .with_filter(ParquetFilter::In("id".into(), vec![ParquetValue::Int(20), ParquetValue::Int(40)]))
            .read()
            .expect("read");
        std::fs::remove_file(&p).ok();

        assert_eq!(b2.num_rows, 2);
    }

    #[test]
    fn test_read_with_stats_reports_row_groups() {
        let block = DataBlock::new(vec![Column::int64("x", vec![Some(1), Some(2), Some(3)])]).unwrap();

        let p = std::env::temp_dir().join("kore_pq_stats.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let (b2, stats) = ParquetReader::new(&p)
            .with_filter(ParquetFilter::Eq("x".into(), ParquetValue::Int(2)))
            .read_with_stats()
            .expect("read");
        std::fs::remove_file(&p).ok();

        assert!(stats.total_row_groups >= 1);
        assert_eq!(stats.read_row_groups + stats.skipped_row_groups, stats.total_row_groups);
        assert_eq!(b2.num_rows, 1);
    }
    fn multi_rg_bytes() -> Vec<u8> {
        use arrow_array::{ArrayRef, Float64Array, Int64Array, StringArray};
        use parquet::arrow::ArrowWriter;
        let ids: Vec<Option<i64>> = (0..20).map(|i| if i % 7 == 3 { None } else { Some(i) }).collect();
        let vals: Vec<Option<f64>> = (0..20).map(|i| Some(i as f64 * 0.5)).collect();
        let tags: Vec<Option<String>> =
            (0..20).map(|i| if i % 5 == 0 { None } else { Some(format!("t{i}")) }).collect();
        let batch = RecordBatch::try_from_iter(vec![
            ("id", Arc::new(Int64Array::from(ids)) as ArrayRef),
            ("val", Arc::new(Float64Array::from(vals)) as ArrayRef),
            ("tag", Arc::new(StringArray::from(tags)) as ArrayRef),
        ])
        .unwrap();
        let props = WriterProperties::builder().set_max_row_group_row_count(Some(6)).build();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, batch.schema(), Some(props)).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        buf
    }

    fn assert_same(a: &DataBlock, b: &DataBlock) {
        assert_eq!(a.num_rows, b.num_rows);
        assert_eq!(a.columns.len(), b.columns.len());
        for (x, y) in a.columns.iter().zip(&b.columns) {
            assert_eq!(x.name, y.name);
            assert_eq!(x.data, y.data, "column {}", x.name);
        }
    }

    #[test]
    fn test_from_bytes_matches_file_read() {
        let bytes = multi_rg_bytes();
        let p = std::env::temp_dir().join("kore_pq_from_bytes_test.parquet");
        std::fs::write(&p, &bytes).unwrap();
        let from_file = ParquetReader::new(&p).read().unwrap();
        let from_bytes = ParquetReader::from_bytes(bytes.clone()).read().unwrap();
        assert_eq!(from_file.num_rows, 20);
        assert_same(&from_file, &from_bytes);
        let (_, s1) = ParquetReader::new(&p)
            .with_filter(ParquetFilter::Gt("id".into(), ParquetValue::Int(15)))
            .read_with_stats()
            .unwrap();
        let (_, s2) = ParquetReader::from_bytes(bytes)
            .with_filter(ParquetFilter::Gt("id".into(), ParquetValue::Int(15)))
            .read_with_stats()
            .unwrap();
        assert_eq!(s1.total_row_groups, s2.total_row_groups);
        assert_eq!(s1.skipped_row_groups, s2.skipped_row_groups);
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn test_read_ranged_full_and_projected() {
        let bytes = multi_rg_bytes();
        let full = ParquetReader::from_bytes(bytes.clone()).read().unwrap();
        let fetch = |s: u64, l: usize| Ok(bytes[s as usize..s as usize + l].to_vec());

        // All columns, all row groups == full read.
        let (all, st) = read_ranged(bytes.len() as u64, fetch, None, None).unwrap();
        assert_same(&full, &all);
        assert!(st.row_groups_read >= 4);

        // One column, row groups 1 and 3 (rows 6..12 and 18..20).
        let (part, st2) = read_ranged(bytes.len() as u64, fetch, Some(&["tag"]), Some(&[1, 3])).unwrap();
        assert_eq!(part.columns.len(), 1);
        assert_eq!(part.columns[0].name, "tag");
        let idx: Vec<usize> = (6..12).chain(18..20).collect();
        let want = full.select_rows(&idx);
        assert_eq!(part.num_rows, idx.len());
        assert_eq!(part.columns[0].data, want.columns[2].data);
        assert!(st2.bytes_fetched < st.bytes_fetched);

        // Unknown column / row group are errors, not silent.
        assert!(read_ranged(bytes.len() as u64, fetch, Some(&["nope"]), None).is_err());
        assert!(read_ranged(bytes.len() as u64, fetch, None, Some(&[99])).is_err());
    }

    #[test]
    fn test_read_ranged_rows_decodes_only_selected_rows() {
        let bytes = multi_rg_bytes();
        let full = ParquetReader::from_bytes(bytes.clone()).read().unwrap();
        let fetch = |s: u64, l: usize| Ok(bytes[s as usize..s as usize + l].to_vec());
        // rows across row-group boundaries, a run, single rows, first and last
        let rows = [0usize, 5, 6, 7, 13, 19];
        let (got, _) = read_ranged_rows(bytes.len() as u64, fetch, None, None, Some(&rows)).unwrap();
        assert_same(&full.select_rows(&rows), &got);
        // counted over the chosen row groups only: groups 1 and 3 hold file rows 6..12 and 18..20
        let (g2, _) =
            read_ranged_rows(bytes.len() as u64, fetch, Some(&["tag"]), Some(&[1, 3]), Some(&[0, 5, 6])).unwrap();
        assert_eq!(g2.columns[0].data, full.select_rows(&[6, 11, 18]).columns[2].data);
        let (none, _) = read_ranged_rows(bytes.len() as u64, fetch, None, None, Some(&[])).unwrap();
        assert_eq!(none.num_rows, 0);
        assert!(read_ranged_rows(bytes.len() as u64, fetch, None, None, Some(&[3, 3])).is_err());
        assert!(read_ranged_rows(bytes.len() as u64, fetch, None, None, Some(&[999])).is_err());
    }

    // ── Type fidelity: bool / timestamp / date (docs/TYPES_FIX.md, T3) ──

    fn typed_bytes() -> Vec<u8> {
        use arrow_array::{
            ArrayRef, BooleanArray, Date32Array, TimestampMicrosecondArray, TimestampMillisecondArray,
            TimestampNanosecondArray, TimestampSecondArray,
        };
        use parquet::arrow::ArrowWriter;
        // 2024-01-01 00:57:55 UTC = 1704070675 s.
        let flag = BooleanArray::from(vec![Some(true), None, Some(false), Some(true)]);
        let ms =
            TimestampMillisecondArray::from(vec![Some(1_704_070_675_000), Some(1_704_070_675_123), None, Some(-500)]);
        let us = TimestampMicrosecondArray::from(vec![
            Some(1_704_070_675_000_000),
            Some(1_704_070_675_000_001),
            Some(0),
            None,
        ])
        .with_timezone("UTC");
        let ns = TimestampNanosecondArray::from(vec![
            Some(1_709_164_800_000_000_000),
            None,
            Some(951_782_400_123_456_789),
            Some(1),
        ]);
        let sec = TimestampSecondArray::from(vec![Some(1_704_070_675), Some(253_402_300_799), None, Some(0)])
            .with_timezone("+05:30");
        // 2024-02-29 = 19782, 2000-02-29 = 11016, 1969-12-31 = -1.
        let date = Date32Array::from(vec![Some(19_782), Some(11_016), Some(-1), None]);
        let batch = RecordBatch::try_from_iter(vec![
            ("flag", Arc::new(flag) as ArrayRef),
            ("ts_ms", Arc::new(ms) as ArrayRef),
            ("ts_us", Arc::new(us) as ArrayRef),
            ("ts_ns", Arc::new(ns) as ArrayRef),
            ("ts_s", Arc::new(sec) as ArrayRef),
            ("d", Arc::new(date) as ArrayRef),
        ])
        .unwrap();
        let props = WriterProperties::builder().set_max_row_group_row_count(Some(2)).build();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, batch.schema(), Some(props)).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        buf
    }

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    fn check_typed(b: &DataBlock) {
        assert_eq!(b.num_rows, 4);
        let col = |n: &str| &b.columns.iter().find(|c| c.name == n).unwrap().data;
        assert_eq!(col("flag"), &ColumnData::Bool(vec![Some(true), None, Some(false), Some(true)]));
        assert_eq!(
            col("ts_ms"),
            &ColumnData::Str(vec![
                s("2024-01-01 00:57:55"),
                s("2024-01-01 00:57:55.123"),
                None,
                s("1969-12-31 23:59:59.500")
            ])
        );
        assert_eq!(
            col("ts_us"),
            &ColumnData::Str(vec![
                s("2024-01-01 00:57:55"),
                s("2024-01-01 00:57:55.000001"),
                s("1970-01-01 00:00:00"),
                None
            ])
        );
        assert_eq!(
            col("ts_ns"),
            &ColumnData::Str(vec![
                s("2024-02-29 00:00:00"),
                None,
                s("2000-02-29 00:00:00.123456789"),
                s("1970-01-01 00:00:00.000000001")
            ])
        );
        assert_eq!(
            col("ts_s"),
            &ColumnData::Str(vec![s("2024-01-01 00:57:55"), s("9999-12-31 23:59:59"), None, s("1970-01-01 00:00:00")])
        );
        assert_eq!(col("d"), &ColumnData::Str(vec![s("2024-02-29"), s("2000-02-29"), s("1969-12-31"), None]));
    }

    #[test]
    fn test_types_bool_timestamp_date_all_readers() {
        let bytes = typed_bytes();
        let p = std::env::temp_dir().join("kore_pq_types_fix.parquet");
        std::fs::write(&p, &bytes).unwrap();
        let from_file = ParquetReader::new(&p).read().unwrap();
        std::fs::remove_file(&p).ok();
        check_typed(&from_file);
        let from_bytes = ParquetReader::from_bytes(bytes.clone()).read().unwrap();
        check_typed(&from_bytes);
        let fetch = |st: u64, l: usize| Ok(bytes[st as usize..st as usize + l].to_vec());
        let (ranged, _) = read_ranged(bytes.len() as u64, fetch, None, None).unwrap();
        check_typed(&ranged);
        // Projected + one row group (rows 2..4). Output follows schema order.
        let (part, _) = read_ranged(bytes.len() as u64, fetch, Some(&["ts_ms", "flag"]), Some(&[1])).unwrap();
        assert_eq!(part.columns[0].data, ColumnData::Bool(vec![Some(false), Some(true)]));
        assert_eq!(part.columns[1].data, ColumnData::Str(vec![None, s("1969-12-31 23:59:59.500")]));
    }

    /// Dictionary-encoded DATE (as some Spark/pyarrow writers emit) and the other Arrow types
    /// that used to fall into the catch-all and read back as all-NULL: decimal, time, uint64,
    /// binary and duration must keep their values; a genuinely unsupported type (list) is a
    /// loud error, never silent NULLs. (2026-12-25 photo report: DATE read as NULL, count 0.)
    #[test]
    fn test_dictionary_date_and_other_types_not_silent_null() {
        use arrow_array::types::Int32Type;
        use arrow_array::{
            ArrayRef, BinaryArray, Date32Array, Decimal128Array, DictionaryArray, DurationMicrosecondArray,
            Time64MicrosecondArray, UInt64Array,
        };
        use parquet::arrow::ArrowWriter;
        let dates = Date32Array::from(vec![Some(19_723), Some(19_724), Some(19_725)]); // 2024-01-01..03
        let dd = DictionaryArray::<Int32Type>::try_new(
            arrow_array::Int32Array::from(vec![Some(0), Some(1), Some(2), None, None]),
            Arc::new(dates),
        )
        .unwrap();
        let batch = RecordBatch::try_from_iter(vec![
            (
                "a",
                Arc::new(arrow_array::Int64Array::from(vec![Some(1), Some(2), Some(3), Some(4), Some(5)])) as ArrayRef,
            ),
            ("d", Arc::new(dd) as ArrayRef),
            (
                "dec",
                Arc::new(
                    Decimal128Array::from(vec![Some(150), Some(250), Some(-350), None, None])
                        .with_precision_and_scale(10, 2)
                        .unwrap(),
                ) as ArrayRef,
            ),
            (
                "tm",
                Arc::new(Time64MicrosecondArray::from(vec![
                    Some(3_723_000_000),
                    Some(0),
                    Some(86_399_000_000),
                    None,
                    None,
                ])) as ArrayRef,
            ),
            ("u64", Arc::new(UInt64Array::from(vec![Some(1), Some(2), Some(3), None, None])) as ArrayRef),
            (
                "bin",
                Arc::new(BinaryArray::from_opt_vec(vec![
                    Some(b"a".as_slice()),
                    Some(b"b".as_slice()),
                    Some(b"c".as_slice()),
                    None,
                    None,
                ])) as ArrayRef,
            ),
            (
                "dur",
                Arc::new(DurationMicrosecondArray::from(vec![Some(86_400_000_000), Some(1), Some(2), None, None]))
                    as ArrayRef,
            ),
        ])
        .unwrap();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        let b = ParquetReader::from_bytes(buf.clone()).read().unwrap();
        // the ranged reader takes the same schema-rewrite path
        let (rb, _) = read_ranged(
            buf.len() as u64,
            |start, len| Ok(buf[start as usize..start as usize + len].to_vec()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(rb.columns[0].data, b.columns[0].data);
        assert_eq!(rb.columns[1].data, b.columns[1].data);
        let col = |n: &str| &b.columns.iter().find(|c| c.name == n).unwrap().data;
        assert_eq!(col("d"), &ColumnData::Str(vec![s("2024-01-01"), s("2024-01-02"), s("2024-01-03"), None, None]));
        assert_eq!(col("dec"), &ColumnData::Str(vec![s("1.50"), s("2.50"), s("-3.50"), None, None]));
        assert_eq!(
            col("tm"),
            &ColumnData::Str(vec![s("01:02:03.000000"), s("00:00:00.000000"), s("23:59:59.000000"), None, None])
        );
        assert_eq!(col("u64"), &ColumnData::Int64(vec![Some(1), Some(2), Some(3), None, None]));
        assert_eq!(col("bin"), &ColumnData::Str(vec![s("61"), s("62"), s("63"), None, None]));
        assert_eq!(col("dur"), &ColumnData::Int64(vec![Some(86_400_000_000), Some(1), Some(2), None, None]));
        // unsupported nested type: loud error naming the type, not all-NULL
        let list = arrow_array::ListArray::from_iter_primitive::<arrow_array::types::Int32Type, _, _>(vec![
            Some(vec![Some(1)]),
            None,
        ]);
        let batch = RecordBatch::try_from_iter(vec![("xs", Arc::new(list) as ArrayRef)]).unwrap();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        let err = ParquetReader::from_bytes(buf).read().unwrap_err().to_string();
        assert!(err.contains("not supported"), "{err}");
    }

    /// Dictionary-encoded DECIMAL (dictionary keys over decimal values, as
    /// pyarrow/Spark writers emit for low-cardinality decimal columns) must
    /// read back as exact decimal text, including values far beyond f64
    /// integer precision, NULL keys, and keys pointing at a NULL value.
    #[test]
    fn test_dictionary_decimal_exact_values() {
        use arrow_array::types::Int32Type;
        use arrow_array::{ArrayRef, Decimal128Array, Decimal256Array, DictionaryArray};
        use parquet::arrow::ArrowWriter;
        // DECIMAL(38,10): unscaled values, one with 30 significant digits
        let vals128 = Decimal128Array::from(vec![
            Some(15_000_000_000i128),                          // 1.5000000000
            Some(-2_500_000_000i128),                          // -0.2500000000
            Some(123_456_789_012_345_678_901_234_567_890i128), // 12345678901234567890.1234567890
            None,                                              // NULL dictionary value
            Some(0i128),                                       // 0.0000000000
        ])
        .with_precision_and_scale(38, 10)
        .unwrap();
        let d128 = DictionaryArray::<Int32Type>::try_new(
            arrow_array::Int32Array::from(vec![Some(0), Some(1), Some(2), Some(1), None, Some(3), Some(4), Some(2)]),
            Arc::new(vals128),
        )
        .unwrap();
        // DECIMAL(50,7) via 256-bit: 50 significant digits, beyond i128
        assert!("98765432109876543210987654321098765432109876543210".parse::<i128>().is_err());
        let vals256 = Decimal256Array::from(vec![
            Some("1234500".parse().unwrap()), // 0.1234500 at scale 7
            Some("-98765432109876543210987654321098765432109876543210".parse().unwrap()),
        ])
        .with_precision_and_scale(50, 7)
        .unwrap();
        let d256 = DictionaryArray::<Int32Type>::try_new(
            arrow_array::Int32Array::from(vec![Some(1), Some(0), None, Some(1), Some(0), Some(0), None, Some(1)]),
            Arc::new(vals256),
        )
        .unwrap();
        let batch = RecordBatch::try_from_iter(vec![
            ("dec128", Arc::new(d128) as ArrayRef),
            ("dec256", Arc::new(d256) as ArrayRef),
        ])
        .unwrap();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        let b = ParquetReader::from_bytes(buf.clone()).read().unwrap();
        // the session is told which columns were DECIMAL (ORDER BY by value)
        let path = std::env::temp_dir().join(format!("kore_deccols_{}.parquet", std::process::id()));
        std::fs::write(&path, &buf).unwrap();
        assert_eq!(decimal_columns(&path).unwrap(), ["dec128", "dec256"]);
        std::fs::remove_file(&path).ok();
        // the ranged reader takes the same schema-rewrite path
        let (rb, _) = read_ranged(
            buf.len() as u64,
            |start, len| Ok(buf[start as usize..start as usize + len].to_vec()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(rb.columns[0].data, b.columns[0].data);
        assert_eq!(rb.columns[1].data, b.columns[1].data);
        let col = |n: &str| &b.columns.iter().find(|c| c.name == n).unwrap().data;
        assert_eq!(
            col("dec128"),
            &ColumnData::Str(vec![
                s("1.5000000000"),
                s("-0.2500000000"),
                s("12345678901234567890.1234567890"),
                s("-0.2500000000"),
                None,
                None,
                s("0.0000000000"),
                s("12345678901234567890.1234567890"),
            ])
        );
        assert_eq!(
            col("dec256"),
            &ColumnData::Str(vec![
                s("-9876543210987654321098765432109876543210987.6543210"),
                s("0.1234500"),
                None,
                s("-9876543210987654321098765432109876543210987.6543210"),
                s("0.1234500"),
                s("0.1234500"),
                None,
                s("-9876543210987654321098765432109876543210987.6543210"),
            ])
        );
    }

    /// Plain DECIMAL column physically dictionary-encoded (RLE_DICTIONARY
    /// pages, no dictionary type in the Arrow schema — the Spark/pyarrow
    /// shape) reads back exact, NULLs included.
    #[test]
    fn test_physical_dictionary_decimal_exact() {
        use arrow_array::{ArrayRef, Decimal128Array};
        use parquet::arrow::ArrowWriter;
        use parquet::basic::Encoding;
        use parquet::file::properties::WriterProperties;
        use parquet::file::reader::{FileReader, SerializedFileReader};
        let vals: Vec<Option<i128>> = (0..3000)
            .map(|i| match i % 5 {
                0 => Some(12_345), // 123.45 at scale 2
                1 => None,
                2 => Some(-99_999_999), // -999999.99
                3 => Some(0),
                _ => Some(12_345),
            })
            .collect();
        let arr = Decimal128Array::from(vals).with_precision_and_scale(18, 2).unwrap();
        let batch = RecordBatch::try_from_iter(vec![("amount", Arc::new(arr) as ArrayRef)]).unwrap();
        let props = WriterProperties::builder().set_dictionary_enabled(true).build();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, batch.schema(), Some(props)).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        let meta = SerializedFileReader::new(bytes::Bytes::from(buf.clone())).unwrap();
        let enc: Vec<_> = meta.metadata().row_group(0).column(0).encodings().collect();
        assert!(enc.contains(&Encoding::RLE_DICTIONARY), "expected dictionary encoding, got {enc:?}");
        let b = ParquetReader::from_bytes(buf).read().unwrap();
        let ColumnData::Str(v) = &b.columns[0].data else { panic!("expected text column") };
        assert_eq!(v.len(), 3000);
        assert_eq!(v[0], s("123.45"));
        assert_eq!(v[1], None);
        assert_eq!(v[2], s("-999999.99"));
        assert_eq!(v[3], s("0.00"));
        assert_eq!(v[2999], s("123.45"));
    }

    /// Dates and timestamps follow the text dictionary rule (docs/TEXT_STORAGE.md): a column of at least
    /// `DICT_MIN_ROWS` rows with few distinct values becomes a dictionary column with the same text per row
    /// (NULLs kept); near-unique timestamps stay plain text.
    #[test]
    fn test_dates_and_timestamps_become_dictionary_columns() {
        use arrow_array::{ArrayRef, Date32Array, TimestampMicrosecondArray};
        use parquet::arrow::ArrowWriter;
        let n = 70_000i64;
        let d = Date32Array::from(
            (0..n).map(|i| if i % 97 == 3 { None } else { Some(19_000 + (i % 400) as i32) }).collect::<Vec<_>>(),
        );
        let few = TimestampMicrosecondArray::from(
            (0..n).map(|i| Some(1_704_070_675_000_000 + (i % 50) * 1_000_001)).collect::<Vec<_>>(),
        );
        let uniq = TimestampMicrosecondArray::from((0..n).map(|i| Some(1_704_070_675_000_000 + i)).collect::<Vec<_>>());
        let batch = RecordBatch::try_from_iter(vec![
            ("d", Arc::new(d) as ArrayRef),
            ("few", Arc::new(few) as ArrayRef),
            ("uniq", Arc::new(uniq) as ArrayRef),
        ])
        .unwrap();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        let b = ParquetReader::from_bytes(buf).read().unwrap();
        let col = |name: &str| &b.columns.iter().find(|c| c.name == name).unwrap().data;
        let text = |c: &ColumnData| (0..b.num_rows).map(|r| c.get_str(r).map(str::to_string)).collect::<Vec<_>>();
        let want_d: Vec<Option<String>> =
            (0..n).map(|i| if i % 97 == 3 { None } else { Some(format_date(19_000 + i % 400)) }).collect();
        assert!(matches!(col("d"), ColumnData::StrDict { dict, .. } if dict.len() == 400));
        assert_eq!(text(col("d")), want_d);
        assert!(matches!(col("few"), ColumnData::StrDict { dict, .. } if dict.len() == 50));
        assert_eq!(
            text(col("few")),
            (0..n)
                .map(|i| Some(format_timestamp(1_704_070_675_000_000 + (i % 50) * 1_000_001, 1_000_000, 6)))
                .collect::<Vec<_>>()
        );
        assert!(matches!(col("uniq"), ColumnData::Str(_)));
        assert_eq!(
            text(col("uniq")),
            (0..n).map(|i| Some(format_timestamp(1_704_070_675_000_000 + i, 1_000_000, 6))).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_types_int96_timestamp() {
        use parquet::column::writer::ColumnWriter;
        use parquet::data_type::Int96;
        let schema = Arc::new(parse_message_type("message s { OPTIONAL INT96 t; }").unwrap());
        let mut buf = Vec::new();
        {
            let mut fw =
                SerializedFileWriter::new(&mut buf, schema, Arc::new(WriterProperties::builder().build())).unwrap();
            let mut rg = fw.next_row_group().unwrap();
            let mut cw = rg.next_column().unwrap().unwrap();
            if let ColumnWriter::Int96ColumnWriter(w) = cw.untyped() {
                // INT96 = nanos-of-day (u64 LE as two u32) + Julian day (u32).
                let mk = |jd: u32, nanos: u64| {
                    let mut v = Int96::new();
                    v.set_data(nanos as u32, (nanos >> 32) as u32, jd);
                    v
                };
                let vals = vec![mk(2_440_588, 0), mk(2_460_311, 3_475_000_000_000 + 123_456_000)];
                w.write_batch(&vals, Some(&[1, 0, 1]), None).unwrap();
            } else {
                panic!("expected INT96 writer");
            }
            cw.close().unwrap();
            rg.close().unwrap();
            fw.close().unwrap();
        }
        let b = ParquetReader::from_bytes(buf).read().unwrap();
        // JD 2440588 = 1970-01-01, JD 2460311 = 2024-01-01; 3475 s = 00:57:55.
        assert_eq!(
            b.columns[0].data,
            ColumnData::Str(vec![s("1970-01-01 00:00:00"), None, s("2024-01-01 00:57:55.123456000")])
        );
    }

    #[test]
    fn test_types_text_order_equals_time_order() {
        let vals: Vec<i64> = vec![
            -1_500_000,
            -1,
            0,
            1,
            999_999,
            1_000_000,
            1_704_070_675_000_000,
            1_704_153_599_999_999,
            1_704_153_600_000_000,
        ];
        let txt: Vec<String> = vals.iter().map(|&v| format_timestamp(v, 1_000_000, 6)).collect();
        for w in txt.windows(2) {
            assert!(w[0] < w[1], "{} !< {}", w[0], w[1]);
        }
        assert!(txt[7].as_str() < "2024-01-02" && txt[8].as_str() >= "2024-01-02");
        let mut prev = String::new();
        for d in -25_567..47_482 {
            let t = format_date(d);
            assert!(t > prev);
            assert_eq!(days_from_civil_ref(&t), d, "{t}");
            prev = t;
        }
        assert_eq!(format_date(47_481), "2099-12-31");
        assert_eq!(format_date(-25_567), "1900-01-01");
    }

    /// Independent reference: "YYYY-MM-DD" -> days since epoch by counting
    /// days per year/month (not the civil_from_days algorithm under test).
    fn days_from_civil_ref(t: &str) -> i64 {
        let y: i64 = t[0..4].parse().unwrap();
        let m: usize = t[5..7].parse().unwrap();
        let d: i64 = t[8..10].parse().unwrap();
        let leap = |y: i64| (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let mut days: i64 = 0;
        if y >= 1970 {
            for yy in 1970..y {
                days += if leap(yy) { 366 } else { 365 };
            }
        } else {
            for yy in y..1970 {
                days -= if leap(yy) { 366 } else { 365 };
            }
        }
        let ml = [31, if leap(y) { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        for mm in 0..m - 1 {
            days += ml[mm];
        }
        days + d - 1
    }

    /// Independent reference: "YYYY-MM-DD HH:MM:SS[.ffffff]" -> epoch micros.
    fn micros_ref(t: &str) -> i64 {
        let days = days_from_civil_ref(&t[0..10]);
        let hh: i64 = t[11..13].parse().unwrap();
        let mi: i64 = t[14..16].parse().unwrap();
        let ss: i64 = t[17..19].parse().unwrap();
        let frac: i64 = if t.len() > 19 { format!("{:0<6}", &t[20..])[..6].parse().unwrap() } else { 0 };
        ((days * 86_400 + hh * 3600 + mi * 60 + ss) * 1_000_000) + frac
    }

    /// T3 on the public NYC taxi file: the engine's decoded pickup MIN/MAX and
    /// `< '2024-01-02'` count against a reference computed from the raw INT64
    /// micros via the low-level parquet column reader. Skipped if absent.
    #[test]
    fn test_types_taxi_pickup_vs_raw_micros() {
        use parquet::column::reader::ColumnReader;
        use parquet::file::reader::{FileReader, SerializedFileReader};
        let p = std::path::Path::new(
            "C:/Users/skathera/Projects/kore-realdata/nyc-taxi-2024-01/yellow_tripdata_2024-01.parquet",
        );
        if !p.exists() {
            eprintln!("taxi file absent; skipped");
            return;
        }
        let r = SerializedFileReader::new(File::open(p).unwrap()).unwrap();
        let sd = r.metadata().file_metadata().schema_descr_ptr();
        let ci = (0..sd.num_columns()).find(|&i| sd.column(i).name() == "tpep_pickup_datetime").unwrap();
        eprintln!(
            "pickup physical={:?} logical={:?} converted={:?}",
            sd.column(ci).physical_type(),
            sd.column(ci).logical_type_ref(),
            sd.column(ci).converted_type()
        );
        let (mut n, mut nulls, mut mn, mut mx, mut lt) = (0usize, 0usize, i64::MAX, i64::MIN, 0usize);
        let cutoff: i64 = 1_704_153_600_000_000; // 2024-01-02 00:00:00 UTC in micros
        for rg in 0..r.num_row_groups() {
            let rgr = r.get_row_group(rg).unwrap();
            let ColumnReader::Int64ColumnReader(mut cr) = rgr.get_column_reader(ci).unwrap() else {
                panic!("not INT64")
            };
            loop {
                let (mut vals, mut defs) = (Vec::new(), Vec::new());
                let (recs, _, _) = cr.read_records(65_536, Some(&mut defs), None, &mut vals).unwrap();
                if recs == 0 {
                    break;
                }
                n += recs;
                nulls += recs - vals.len();
                for &v in &vals {
                    mn = mn.min(v);
                    mx = mx.max(v);
                    if v < cutoff {
                        lt += 1;
                    }
                }
            }
        }
        let b = ParquetReader::new(p).read().unwrap();
        assert_eq!(b.num_rows, n);
        let ColumnData::Str(col) = &b.columns.iter().find(|c| c.name == "tpep_pickup_datetime").unwrap().data else {
            panic!("expected Str")
        };
        let got_nulls = col.iter().filter(|v| v.is_none()).count();
        let txt: Vec<&str> = col.iter().flatten().map(|s| s.as_str()).collect();
        let got_min = *txt.iter().min().unwrap();
        let got_max = *txt.iter().max().unwrap();
        let got_lt = txt.iter().filter(|s| **s < "2024-01-02").count();
        eprintln!("taxi rows={n} nulls={nulls} raw_min={mn} raw_max={mx} raw_lt={lt} | engine min={got_min} max={got_max} lt={got_lt}");
        assert_eq!(got_nulls, nulls);
        assert_eq!(micros_ref(got_min), mn);
        assert_eq!(micros_ref(got_max), mx);
        assert_eq!(got_lt, lt);
        assert!(lt > 0 && lt < n);
        // Every value round-trips to its raw micros (first row group).
        let (rg0, _) = {
            let bytes = std::fs::read(p).unwrap();
            let fetch = |st: u64, l: usize| Ok(bytes[st as usize..st as usize + l].to_vec());
            read_ranged(bytes.len() as u64, fetch, Some(&["tpep_pickup_datetime"]), Some(&[0])).unwrap()
        };
        let rgr = r.get_row_group(0).unwrap();
        let ColumnReader::Int64ColumnReader(mut cr) = rgr.get_column_reader(ci).unwrap() else { panic!() };
        let (mut vals, mut defs) = (Vec::new(), Vec::new());
        cr.read_records(rg0.num_rows, Some(&mut defs), None, &mut vals).unwrap();
        let ColumnData::Str(c0) = &rg0.columns[0].data else { panic!() };
        let decoded: Vec<i64> = c0.iter().flatten().map(|t| micros_ref(t)).collect();
        assert_eq!(decoded, vals);
    }

    /// docs/TEXT_STORAGE.md: a text column with more than 254 distinct values (and NULLs) is written from a
    /// dictionary column and read back as a dictionary column with the same values; a near-unique text
    /// column and a short one stay plain Str.
    #[test]
    fn test_text_storage_wide_dictionary_roundtrip() {
        let n = 90_000usize;
        let dict: Vec<String> = (0..5000).map(|i| format!("acct{i:05}")).collect();
        let codes: Vec<u32> =
            (0..n).map(|i| if i % 37 == 3 { kore_core::DICT_NULL } else { ((i * 7919) % 5000) as u32 }).collect();
        let uniq: Vec<Option<String>> = (0..n).map(|i| Some(format!("u{i}"))).collect();
        let block = DataBlock::new(vec![
            Column::str_dict("k", codes.clone(), dict.clone()),
            Column::str_col("u", uniq.clone()),
        ])
        .unwrap();
        let want_k = ColumnData::StrDict { codes, dict }.dict_to_str_vec();
        let p = std::env::temp_dir().join("kore_pq_text_storage.parquet");
        ParquetWriter::write_file(&block, &p).expect("write");
        let b2 = ParquetReader::new(&p).read().expect("read");
        std::fs::remove_file(&p).ok();
        assert!(matches!(&b2.columns[0].data, ColumnData::StrDict { dict, .. } if dict.len() == 5000));
        assert_eq!(b2.columns[0].data.dict_to_str_vec(), want_k);
        assert_eq!(b2.columns[1].data, ColumnData::Str(uniq));
    }
}
