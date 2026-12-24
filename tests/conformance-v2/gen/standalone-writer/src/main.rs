//! Usage: conf-standalone-writer <out_file>. Writes a small table with the standalone crate
//! (dtype codes 1/2 swapped relative to the canonical format). Every canonical reader must refuse it.
use kore_fileformat::{to_bytes, DataBlock, DataType};
fn main() {
    let out = std::env::args().nth(1).expect("usage: conf-standalone-writer <out_file>");
    let mut b = DataBlock::new();
    b.add_column("i", DataType::I64, (0..100u64).map(|k| (k as i64 * 7919 - 1000) as u64).collect());
    b.add_column("f", DataType::F64, (0..100u64).map(|k| (k as f64 / 8.0).to_bits()).collect());
    std::fs::write(out, to_bytes(&b)).unwrap();
}
