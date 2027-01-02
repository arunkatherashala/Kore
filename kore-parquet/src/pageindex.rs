//! Parquet page index (ColumnIndex / OffsetIndex) decoding (docs/PAGE_INDEX.md).
//!
//! The `parquet` crate decodes page indexes only for whole files (every column of every row group in one range).
//! A one-key read needs the index of a few column chunks, so the two Thrift structures are decoded here from the
//! bytes of one column chunk's entry (`ColumnChunk.column_index_offset/length`, `offset_index_offset/length`).
//! Thrift compact protocol; unknown fields are skipped, so later format additions decode.

use crate::ParquetError;

/// One data page of a column chunk, from its OffsetIndex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageLoc {
    /// Offset of the page (header included) in the file.
    pub offset: u64,
    /// Bytes of the page, header included.
    pub size: u64,
    /// Row (within the row group) of the page's first value.
    pub first_row: u64,
}

/// The ColumnIndex of a column chunk: per data page, whether it holds only NULLs, its min / max (plain-encoded bytes
/// of the physical type; bounds, possibly truncated for byte arrays) and its null count when written.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ColumnPages {
    pub null_pages: Vec<bool>,
    pub min: Vec<Vec<u8>>,
    pub max: Vec<Vec<u8>>,
    pub null_counts: Option<Vec<i64>>,
}

impl ColumnPages {
    pub fn num_pages(&self) -> usize {
        self.null_pages.len()
    }
}

/// Page locations of column chunks, keyed by (row group, leaf column index).
pub type PageOffsets = std::collections::HashMap<(usize, usize), Vec<PageLoc>>;

fn bad(m: &str) -> ParquetError {
    ParquetError::Parquet(parquet::errors::ParquetError::General(format!("page index: {m}")))
}

const T_STOP: u8 = 0;
const T_TRUE: u8 = 1;
const T_FALSE: u8 = 2;
const T_BYTE: u8 = 3;
const T_I16: u8 = 4;
const T_I32: u8 = 5;
const T_I64: u8 = 6;
const T_DOUBLE: u8 = 7;
const T_BINARY: u8 = 8;
const T_LIST: u8 = 9;
const T_SET: u8 = 10;
const T_MAP: u8 = 11;
const T_STRUCT: u8 = 12;

/// Thrift compact protocol reader over a byte slice.
struct Compact<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Compact<'a> {
    fn byte(&mut self) -> Result<u8, ParquetError> {
        let v = *self.b.get(self.p).ok_or_else(|| bad("truncated"))?;
        self.p += 1;
        Ok(v)
    }
    fn varint(&mut self) -> Result<u64, ParquetError> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let c = self.byte()?;
            v |= ((c & 0x7f) as u64) << shift;
            if c & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(bad("varint too long"))
    }
    fn zigzag(&mut self) -> Result<i64, ParquetError> {
        let v = self.varint()?;
        Ok((v >> 1) as i64 ^ -((v & 1) as i64))
    }
    fn bytes(&mut self) -> Result<&'a [u8], ParquetError> {
        let n = usize::try_from(self.varint()?).map_err(|_| bad("length"))?;
        let end = self.p.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| bad("truncated binary"))?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    /// (field id, type); type STOP ends the struct.
    fn field(&mut self, last: &mut i16) -> Result<(i16, u8), ParquetError> {
        let h = self.byte()?;
        let t = h & 0x0f;
        if t == T_STOP {
            return Ok((0, T_STOP));
        }
        let delta = (h >> 4) as i16;
        let id = if delta == 0 { self.zigzag()? as i16 } else { last.wrapping_add(delta) };
        *last = id;
        Ok((id, t))
    }
    /// (element count, element type)
    fn list(&mut self) -> Result<(usize, u8), ParquetError> {
        let h = self.byte()?;
        let n = (h >> 4) as u64;
        let n = if n == 15 { self.varint()? } else { n };
        let n = usize::try_from(n).map_err(|_| bad("list size"))?;
        if n > self.b.len() {
            return Err(bad("list size exceeds input"));
        }
        Ok((n, h & 0x0f))
    }
    fn skip(&mut self, t: u8, depth: usize) -> Result<(), ParquetError> {
        if depth > 32 {
            return Err(bad("nesting too deep"));
        }
        match t {
            T_TRUE | T_FALSE => {}
            T_BYTE => {
                self.byte()?;
            }
            T_I16 | T_I32 | T_I64 => {
                self.varint()?;
            }
            T_DOUBLE => {
                if self.p + 8 > self.b.len() {
                    return Err(bad("truncated double"));
                }
                self.p += 8;
            }
            T_BINARY => {
                self.bytes()?;
            }
            T_LIST | T_SET => {
                let (n, et) = self.list()?;
                for _ in 0..n {
                    self.skip_elem(et, depth + 1)?;
                }
            }
            T_MAP => {
                let n = usize::try_from(self.varint()?).map_err(|_| bad("map size"))?;
                if n > 0 {
                    let kv = self.byte()?;
                    for _ in 0..n {
                        self.skip_elem(kv >> 4, depth + 1)?;
                        self.skip_elem(kv & 0x0f, depth + 1)?;
                    }
                }
            }
            T_STRUCT => {
                let mut last = 0i16;
                loop {
                    let (_, ft) = self.field(&mut last)?;
                    if ft == T_STOP {
                        break;
                    }
                    self.skip(ft, depth + 1)?;
                }
            }
            _ => return Err(bad("unknown type")),
        }
        Ok(())
    }
    /// A list / map element: booleans are one byte there.
    fn skip_elem(&mut self, t: u8, depth: usize) -> Result<(), ParquetError> {
        if t == T_TRUE || t == T_FALSE {
            self.byte()?;
            Ok(())
        } else {
            self.skip(t, depth)
        }
    }
    fn int(&mut self, t: u8) -> Result<i64, ParquetError> {
        match t {
            T_BYTE => Ok(self.byte()? as i8 as i64),
            T_I16 | T_I32 | T_I64 => self.zigzag(),
            _ => Err(bad("integer field of another type")),
        }
    }
}

/// Decode one column chunk's OffsetIndex.
pub fn decode_offset_index(buf: &[u8]) -> Result<Vec<PageLoc>, ParquetError> {
    let mut c = Compact { b: buf, p: 0 };
    let mut out: Option<Vec<PageLoc>> = None;
    let mut last = 0i16;
    loop {
        let (id, t) = c.field(&mut last)?;
        if t == T_STOP {
            break;
        }
        if id == 1 && t == T_LIST {
            let (n, et) = c.list()?;
            if et != T_STRUCT {
                return Err(bad("page_locations is not a list of structs"));
            }
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                let (mut off, mut size, mut first) = (None, None, None);
                let mut l2 = 0i16;
                loop {
                    let (fid, ft) = c.field(&mut l2)?;
                    if ft == T_STOP {
                        break;
                    }
                    match fid {
                        1 => off = Some(c.int(ft)?),
                        2 => size = Some(c.int(ft)?),
                        3 => first = Some(c.int(ft)?),
                        _ => c.skip(ft, 1)?,
                    }
                }
                match (off, size, first) {
                    (Some(o), Some(s), Some(f)) if o >= 0 && s > 0 && f >= 0 => {
                        v.push(PageLoc { offset: o as u64, size: s as u64, first_row: f as u64 })
                    }
                    _ => return Err(bad("page location without offset, size or first row")),
                }
            }
            out = Some(v);
        } else {
            c.skip(t, 0)?;
        }
    }
    let v = out.ok_or_else(|| bad("no page locations"))?;
    if v.is_empty()
        || v[0].first_row != 0
        || v.windows(2).any(|w| w[1].first_row <= w[0].first_row || w[1].offset < w[0].offset + w[0].size)
    {
        return Err(bad("page locations are not ascending"));
    }
    Ok(v)
}

/// Decode one column chunk's ColumnIndex.
pub fn decode_column_index(buf: &[u8]) -> Result<ColumnPages, ParquetError> {
    let mut c = Compact { b: buf, p: 0 };
    let mut out = ColumnPages::default();
    let (mut have_np, mut have_min, mut have_max) = (false, false, false);
    let mut last = 0i16;
    loop {
        let (id, t) = c.field(&mut last)?;
        if t == T_STOP {
            break;
        }
        match (id, t) {
            (1, T_LIST) => {
                let (n, et) = c.list()?;
                if et != T_TRUE && et != T_FALSE {
                    return Err(bad("null_pages is not a list of booleans"));
                }
                out.null_pages = (0..n).map(|_| c.byte().map(|b| b == T_TRUE)).collect::<Result<_, _>>()?;
                have_np = true;
            }
            (2 | 3, T_LIST) => {
                let (n, et) = c.list()?;
                if et != T_BINARY {
                    return Err(bad("min/max values are not binary"));
                }
                let v: Vec<Vec<u8>> = (0..n).map(|_| c.bytes().map(|s| s.to_vec())).collect::<Result<_, _>>()?;
                if id == 2 {
                    out.min = v;
                    have_min = true;
                } else {
                    out.max = v;
                    have_max = true;
                }
            }
            (5, T_LIST) => {
                let (n, et) = c.list()?;
                out.null_counts = Some((0..n).map(|_| c.int(et)).collect::<Result<_, _>>()?);
            }
            _ => c.skip(t, 0)?,
        }
    }
    let n = out.null_pages.len();
    if !(have_np && have_min && have_max)
        || out.min.len() != n
        || out.max.len() != n
        || out.null_counts.as_ref().is_some_and(|c| c.len() != n)
    {
        return Err(bad("column index lists missing or of different lengths"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_page_index_the_parquet_crate_writes() {
        use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
        use parquet::arrow::ArrowWriter;
        use parquet::file::page_index::column_index::ColumnIndexMetaData;
        use parquet::file::properties::{EnabledStatistics, WriterProperties};
        use parquet::file::reader::{FileReader, SerializedFileReader};
        use parquet::file::serialized_reader::ReadOptionsBuilder;
        let ids: ArrayRef = std::sync::Arc::new(Int64Array::from(
            (0..10_000i64).map(|i| if i % 97 == 5 { None } else { Some(i * 3) }).collect::<Vec<_>>(),
        ));
        let txt: ArrayRef =
            std::sync::Arc::new(StringArray::from((0..10_000).map(|i| format!("k{:06}", i)).collect::<Vec<_>>()));
        let rb = RecordBatch::try_from_iter(vec![("id", ids), ("t", txt)]).unwrap();
        let props = WriterProperties::builder()
            .set_data_page_row_count_limit(500)
            .set_write_batch_size(100)
            .set_max_row_group_row_count(Some(4000))
            .set_statistics_enabled(EnabledStatistics::Page)
            .build();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, rb.schema(), Some(props)).unwrap();
        w.write(&rb).unwrap();
        w.close().unwrap();
        let bytes = bytes::Bytes::from(buf);
        let r =
            SerializedFileReader::new_with_options(bytes.clone(), ReadOptionsBuilder::new().with_page_index().build())
                .unwrap();
        let md = r.metadata();
        let (ci, oi) = (md.column_index().unwrap(), md.offset_index().unwrap());
        let mut checked = 0;
        for rg in 0..md.num_row_groups() {
            for leaf in 0..2 {
                let cc = md.row_group(rg).column(leaf);
                let (o, l) = (cc.offset_index_offset().unwrap() as usize, cc.offset_index_length().unwrap() as usize);
                let locs = decode_offset_index(&bytes[o..o + l]).unwrap();
                let want = oi[rg][leaf].page_locations();
                assert_eq!(locs.len(), want.len());
                for (a, b) in locs.iter().zip(want) {
                    assert_eq!(
                        (a.offset as i64, a.size as i32, a.first_row as i64),
                        (b.offset, b.compressed_page_size, b.first_row_index)
                    );
                }
                assert!(locs.len() > 2, "expected several pages");
                let (o, l) = (cc.column_index_offset().unwrap() as usize, cc.column_index_length().unwrap() as usize);
                let cp = decode_column_index(&bytes[o..o + l]).unwrap();
                assert_eq!(cp.num_pages(), locs.len());
                match &ci[rg][leaf] {
                    ColumnIndexMetaData::INT64(x) => {
                        for p in 0..cp.num_pages() {
                            assert_eq!(cp.null_pages[p], x.is_null_page(p));
                            if !cp.null_pages[p] {
                                assert_eq!(
                                    i64::from_le_bytes(cp.min[p][..].try_into().unwrap()),
                                    *x.min_value(p).unwrap()
                                );
                                assert_eq!(
                                    i64::from_le_bytes(cp.max[p][..].try_into().unwrap()),
                                    *x.max_value(p).unwrap()
                                );
                            }
                            assert_eq!(cp.null_counts.as_ref().map(|v| v[p]), x.null_count(p));
                        }
                    }
                    ColumnIndexMetaData::BYTE_ARRAY(x) => {
                        for p in 0..cp.num_pages() {
                            assert_eq!(cp.min[p].as_slice(), x.min_value(p).unwrap());
                            assert_eq!(cp.max[p].as_slice(), x.max_value(p).unwrap());
                        }
                    }
                    other => panic!("unexpected index {other:?}"),
                }
                checked += 1;
            }
        }
        assert_eq!(checked, 6);
    }

    #[test]
    fn corrupt_input_is_an_error_not_a_panic() {
        for b in [&[][..], &[0x19][..], &[0x19, 0xfc][..], &[0x15, 0x02, 0x00][..], &[0xff; 9][..]] {
            assert!(decode_offset_index(b).is_err());
            assert!(decode_column_index(b).is_err());
        }
    }

    #[test]
    fn paged_reads_equal_whole_chunk_reads_and_fetch_less() {
        use arrow_array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
        use parquet::arrow::ArrowWriter;
        use parquet::file::properties::WriterProperties;
        use parquet::file::reader::{FileReader, SerializedFileReader};
        let n = 20_000i64;
        let cols: Vec<(&str, ArrayRef)> = vec![
            ("id", std::sync::Arc::new(Int64Array::from((0..n).collect::<Vec<_>>()))),
            (
                "v",
                std::sync::Arc::new(Float64Array::from(
                    (0..n).map(|i| if i % 13 == 0 { None } else { Some(i as f64 * 0.5) }).collect::<Vec<_>>(),
                )),
            ),
            ("t", std::sync::Arc::new(StringArray::from((0..n).map(|i| format!("tag{}", i % 50)).collect::<Vec<_>>()))),
            (
                "u",
                std::sync::Arc::new(StringArray::from((0..n).map(|i| format!("u{:09}", i * 7919)).collect::<Vec<_>>())),
            ),
        ];
        let rb = RecordBatch::try_from_iter(cols).unwrap();
        let props = WriterProperties::builder()
            .set_data_page_row_count_limit(256)
            .set_write_batch_size(256)
            .set_max_row_group_row_count(Some(6000))
            .build();
        let mut buf = Vec::new();
        let mut w = ArrowWriter::try_new(&mut buf, rb.schema(), Some(props)).unwrap();
        w.write(&rb).unwrap();
        w.close().unwrap();
        let bytes = bytes::Bytes::from(buf);
        let r = SerializedFileReader::new(bytes.clone()).unwrap();
        let md = r.metadata();
        let mut offsets = PageOffsets::new();
        for rg in 0..md.num_row_groups() {
            for leaf in 0..4 {
                let c = md.row_group(rg).column(leaf);
                let (o, l) = (c.offset_index_offset().unwrap() as usize, c.offset_index_length().unwrap() as usize);
                offsets.insert((rg, leaf), decode_offset_index(&bytes[o..o + l]).unwrap());
            }
        }
        let fetch = |s: u64, l: usize| Ok::<Vec<u8>, String>(bytes[s as usize..s as usize + l].to_vec());
        let sels: Vec<(Option<Vec<usize>>, Vec<usize>)> = vec![
            (None, vec![5]),
            (None, vec![0, 1, 2, 19_999]),
            (Some(vec![1, 3]), vec![10, 5999, 6000, 7999]),
            (Some(vec![2]), vec![]),
            (None, (0..20_000).step_by(997).collect()),
            (None, (7000..7600).collect()),
            (Some(vec![3, 0]), vec![0, 255, 256, 2000, 2001, 7999]),
        ];
        for (rgs, rows) in sels {
            for names in [None, Some(vec!["v", "u"])] {
                let (a, sa) =
                    crate::read_ranged_rows(bytes.len() as u64, fetch, names.as_deref(), rgs.as_deref(), Some(&rows))
                        .unwrap();
                let pr = crate::PagedRead { offsets: &offsets, gap: 0, held: None };
                let (b, sb) = crate::read_ranged_rows_paged(
                    bytes.len() as u64,
                    fetch,
                    names.as_deref(),
                    rgs.as_deref(),
                    Some(&rows),
                    Some(pr),
                )
                .unwrap();
                assert_eq!(a.num_rows, rows.len());
                assert_eq!(
                    format!("{:?}", a.columns),
                    format!("{:?}", b.columns),
                    "{rgs:?} {:?}",
                    &rows[..rows.len().min(5)]
                );
                assert!(sb.pages_fetched > 0 || rows.is_empty());
                if rows.len() < 100 {
                    assert!(sb.bytes_fetched < sa.bytes_fetched, "{} vs {}", sb.bytes_fetched, sa.bytes_fetched);
                }
            }
        }
        // a missing page location falls back to whole chunks
        let mut partial = offsets.clone();
        partial.remove(&(0, 1));
        let pr = crate::PagedRead { offsets: &partial, gap: 0, held: None };
        let (b, sb) =
            crate::read_ranged_rows_paged(bytes.len() as u64, fetch, None, None, Some(&[3, 4]), Some(pr)).unwrap();
        assert_eq!((b.num_rows, sb.pages_fetched), (2, 0));
    }
}
