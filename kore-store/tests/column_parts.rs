//! The column-wise writer (`encode_table_parts` / `encode_str_part` / `table_head`) writes exactly the files of
//! `write_table` and `write_table_compat`, whether string columns come as owned rows or as borrowed views.
use kore_core::{Column, ColumnData, DataBlock};
use kore_store::canonical::{encode_str_part, encode_table_parts, read_table, table_head, write_table, write_table_compat};
use kore_store::strrows::StrView;

fn strings(n: usize, kind: usize) -> Vec<Option<String>> {
    (0..n).map(|i| {
        let r = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(23);
        match kind {
            0 => Some(format!("cat-{}", r % 12)),
            1 => Some(format!("{r:016x}")),
            2 => Some(format!("https://exämple.org/{r}?q={i}")),
            3 => Some(format!("half-{}", i / 2)), // exactly n / 2 distinct values for an even n
            4 => (r % 3 > 0).then(|| ["", "naïve", "日本語", "x"][r as usize % 4].to_string()),
            5 => (r % 5 > 0).then(|| format!("u{r}")),
            6 => None,
            _ => Some(String::new()),
        }
    }).collect()
}

#[test]
fn parts_make_the_same_file() {
    for n in [0usize, 1, 2, 3, 1000, 65_535, 65_536, 65_537, 131_072, 131_073] {
        let mut columns: Vec<Column> = (0..8).map(|k| Column { name: format!("s{k} é"), data: ColumnData::Str(strings(n, k)) }).collect();
        columns.push(Column { name: "i".into(), data: ColumnData::Int64((0..n).map(|i| (i % 7 > 0).then_some(i as i64 * 3)).collect()) });
        columns.push(Column { name: "f".into(), data: ColumnData::Float64((0..n).map(|i| Some(i as f64 / 7.0)).collect()) });
        columns.push(Column { name: "b".into(), data: ColumnData::Bool((0..n).map(|i| Some(i % 3 == 0)).collect()) });
        let block = DataBlock { columns, num_rows: n };
        for compat in [false, true] {
            let want = if compat { write_table_compat(&block) } else { write_table(&block) }.unwrap();
            let owned = encode_table_parts(&block, compat).unwrap();
            let views: Vec<_> = block.columns.iter().zip(&owned).map(|(c, part)| {
                let ColumnData::Str(v) = &c.data else { return None };
                let (mut offsets, mut data, mut bits) = (vec![0u32], String::new(), vec![0u8; n.div_ceil(8) + 1]);
                for (i, s) in v.iter().enumerate() {
                    // a null row may have bytes of its own
                    data.push_str(s.as_deref().unwrap_or("ghost"));
                    offsets.push(data.len() as u32);
                    if s.is_some() { bits[(i + 3) / 8] |= 1 << ((i + 3) % 8); }
                }
                let view = StrView::arrow(&offsets, data.as_bytes(), Some((&bits, 3))).unwrap();
                let p = encode_str_part(&c.name, &view, compat).unwrap();
                assert!(p.payload == part.payload && (p.transform, p.stage, p.crc) == (part.transform, part.stage, part.crc), "{} n={n}", c.name);
                if n > 0 && v.iter().all(|s| s.is_some()) {
                    let joined = v.iter().flatten().map(|s| s.as_str()).collect::<Vec<_>>().join("\0");
                    let q = encode_str_part(&c.name, &StrView::nul_separated(joined.as_bytes(), n).unwrap(), compat).unwrap();
                    assert!(q.payload == part.payload && q.transform == part.transform, "{} n={n} (nul)", c.name);
                }
                Some(p)
            }).collect();
            let parts: Vec<_> = views.iter().zip(&owned).map(|(v, o)| v.as_ref().unwrap_or(o)).collect();
            let mut file = table_head(&parts, n).unwrap();
            for p in &parts { file.extend_from_slice(&p.payload); }
            assert!(file == want, "n={n} compat={compat}");
            let back = read_table(&file, None).unwrap();
            assert_eq!(back.num_rows, n);
            for (a, b) in back.columns.iter().zip(&block.columns) { assert_eq!(a.data, b.data, "{}", a.name); }
        }
    }
}
