//! The conformance digest (conformance/README.md): `rows N`, then per column
//! `name type nulls fnv64hex`, FNV-1a 64 over every row in order (null: byte 0; value: byte 1 then
//! i64 LE / f64 LE bits with every NaN as 0x7FF8000000000001 / bool byte / u32 LE length + UTF-8).

use kore_core::{ColumnData, DataBlock};

fn fnv(h: &mut u64, bytes: &[u8]) {
    for &b in bytes { *h ^= b as u64; *h = h.wrapping_mul(0x100000001b3); }
}

/// (name, type, nulls, fnv64) per column.
pub fn columns(b: &DataBlock) -> Vec<(String, &'static str, usize, u64)> {
    b.columns.iter().map(|c| {
        let mut h = 0xcbf29ce484222325u64;
        let mut nulls = 0;
        let mut put = |h: &mut u64, v: Option<Vec<u8>>| match v {
            None => { nulls += 1; fnv(h, &[0]); }
            Some(bytes) => { fnv(h, &[1]); fnv(h, &bytes); }
        };
        let s = |s: &str| [&(s.len() as u32).to_le_bytes()[..], s.as_bytes()].concat();
        let ty = match &c.data {
            ColumnData::Int64(v) => { for x in v { put(&mut h, x.map(|x| x.to_le_bytes().to_vec())); } "i64" }
            ColumnData::Float64(v) => {
                for x in v { put(&mut h, x.map(|x| (if x.is_nan() { 0x7FF8_0000_0000_0001u64 } else { x.to_bits() }).to_le_bytes().to_vec())); }
                "f64"
            }
            ColumnData::Bool(v) => { for x in v { put(&mut h, x.map(|x| vec![x as u8])); } "bool" }
            ColumnData::Str(v) => { for x in v { put(&mut h, x.as_deref().map(s)); } "str" }
            ColumnData::StrDict { codes, dict } => {
                for &code in codes {
                    put(&mut h, (code != kore_core::DICT_NULL).then(|| s(&dict[code as usize])));
                }
                "str"
            }
        };
        (c.name.clone(), ty, nulls, h)
    }).collect()
}

/// The digest as text, one line each, `\n`-terminated (the `expected.txt` format). Names are written
/// with the header escape (`crate::canonical::header::escape_name`), so a name never contains a space.
pub fn text(b: &DataBlock) -> String {
    let mut out = format!("rows {}\n", b.num_rows);
    for (n, t, nulls, h) in columns(b) {
        out.push_str(&format!("{} {t} {nulls} {h:016x}\n", crate::canonical::header::escape_name(&n)));
    }
    out
}
