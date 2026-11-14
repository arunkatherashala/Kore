//! Demo helper (not a test result): writes small CSV / Parquet slices of the owner's taxi file for a live demo.
//! The source is read only after its SHA-256 matches the pinned constant; it is never written.
//!
//!   LIVE_DEMO_SRC=<yellow_tripdata_2024-01.parquet> LIVE_DEMO_OUT=<staging dir> [LIVE_DEMO_OFFSET=<rows>] \
//!     cargo test -p kore-self --offline --release live::demo -- --ignored --nocapture
//!
//! LIVE_DEMO_OFFSET (default 0, below the stride) shifts every slice: e.g. 120000 gives held-out slices whose rows
//! no default slice contains (Week 2 `neg-with` test). LIVE_DEMO_ALL_CSV=1 writes every slice as CSV (the same rows;
//! used to count the ground truth of a test, never fed to the checker).

use crate::being::world_m3::source::{check_hash, SOURCE_ROWS};
use kore_core::{Column, ColumnData, DataBlock};

const SLICES: usize = 12;
const ROWS: usize = 3000;
const STRIDE: usize = 240_000;

#[test]
#[ignore]
fn live_demo_slices() {
    let (Ok(src), Ok(out)) = (std::env::var("LIVE_DEMO_SRC"), std::env::var("LIVE_DEMO_OUT")) else {
        println!("set LIVE_DEMO_SRC and LIVE_DEMO_OUT");
        return;
    };
    let src = std::path::PathBuf::from(src);
    let sha = check_hash(&src).expect("the pinned SHA-256");
    println!("source sha256 {sha} (matches the pinned constant)");
    let off: usize = std::env::var("LIVE_DEMO_OFFSET").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    assert!(off == 0 || (ROWS..=STRIDE - ROWS).contains(&off), "the offset must keep the slices apart from the default ones");
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    let (_, fields) = kore_parquet::meta(&src).unwrap();
    let mut slices: Vec<Vec<Vec<Option<String>>>> = vec![vec![vec![]; fields.len()]; SLICES];
    let mut kinds: Vec<u8> = vec![0; fields.len()];
    let mut base = 0usize;
    let n = kore_parquet::read_batches(&src, SOURCE_ROWS + 1, 131_072, |b| {
        let rows = b.num_rows;
        for k in 0..SLICES {
            let (a, z) = (k * STRIDE + off, k * STRIDE + off + ROWS);
            let lo = a.max(base);
            let hi = z.min(base + rows);
            if lo >= hi {
                continue;
            }
            for (ci, col) in b.columns.iter().enumerate() {
                let ts = fields[ci].1.starts_with("Timestamp(");
                for r in lo - base..hi - base {
                    let v = match &col.data {
                        ColumnData::Int64(v) if ts => {
                            kinds[ci] = 3;
                            v[r].map(|x| super::table::ts_text(x.div_euclid(1_000_000)))
                        }
                        ColumnData::Int64(v) => {
                            kinds[ci] = 1;
                            v[r].map(|x| x.to_string())
                        }
                        ColumnData::Float64(v) => {
                            kinds[ci] = 2;
                            v[r].map(|x| format!("{x:.2}"))
                        }
                        ColumnData::Str(v) => {
                            kinds[ci] = 3;
                            v[r].clone()
                        }
                        _ => None,
                    };
                    slices[k][ci].push(v);
                }
            }
        }
        base += rows;
        Ok(())
    })
    .unwrap();
    assert_eq!(n, SOURCE_ROWS);
    assert!(fields.iter().all(|f| !f.1.starts_with("Timestamp(") || f.1.contains("Microsecond")), "{fields:?}");
    for (k, s) in slices.iter().enumerate() {
        let name = format!("taxi_{:02}_rows_{}", k + 1, k * STRIDE + off);
        if k % 2 == 0 || std::env::var("LIVE_DEMO_ALL_CSV").is_ok() {
            let mut t = String::new();
            crate::csvio::write_record(&mut t, &fields.iter().map(|f| f.0.as_str()).collect::<Vec<_>>());
            for r in 0..s[0].len() {
                let rec: Vec<String> = s.iter().map(|c| c[r].clone().unwrap_or_default()).collect();
                crate::csvio::write_record(&mut t, &rec);
            }
            std::fs::write(out.join(format!("{name}.csv")), t).unwrap();
        } else {
            let cols: Vec<Column> = s
                .iter()
                .enumerate()
                .map(|(ci, c)| match kinds[ci] {
                    1 => Column::int64(&fields[ci].0, c.iter().map(|v| v.as_deref().and_then(|x| x.parse().ok())).collect()),
                    2 => Column::float64(&fields[ci].0, c.iter().map(|v| v.as_deref().and_then(|x| x.parse().ok())).collect()),
                    _ => Column::str_col(&fields[ci].0, c.clone()),
                })
                .collect();
            let b = DataBlock::new(cols).unwrap();
            kore_parquet::ParquetWriter::write_file(&b, out.join(format!("{name}.parquet"))).unwrap();
        }
        println!("slice {} rows {} -> {name}", k + 1, s[0].len());
    }
    // the source is unchanged
    assert_eq!(check_hash(&src).unwrap(), sha);
}
