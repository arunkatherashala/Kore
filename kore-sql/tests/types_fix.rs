//! Type fidelity through SQL (docs/TYPES_FIX.md, T1/T2/T3).

use kore_core::ColumnData;
use kore_sql::KqlContext;

fn count(ctx: &KqlContext, sql: &str) -> i64 {
    let r = ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    match &r.columns[0].data {
        ColumnData::Int64(v) => v[0].unwrap(),
        other => panic!("{sql}: expected Int64 count, got {other:?}"),
    }
}

fn text(ctx: &KqlContext, sql: &str) -> String {
    let r = ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    match &r.columns[0].data {
        ColumnData::Str(v) => v[0].clone().unwrap(),
        other => panic!("{sql}: expected Str, got {other:?}"),
    }
}

#[test]
fn types_csv_leading_zero_and_late_text_via_sql() {
    let mut csv = String::from("id,code,kind\n");
    for i in 0..1500 {
        let code = if i % 2 == 0 { "01" } else { "23" };
        let kind = if i == 1200 { "XO".to_string() } else { i.to_string() };
        csv.push_str(&format!("{i},{code},{kind}\n"));
    }
    let block = kore_io::CsvReader::from_bytes(csv.as_bytes()).unwrap();
    let mut ctx = KqlContext::new();
    ctx.register("t", block);
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM t WHERE code = '01'"), 750);
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM t WHERE code = '23'"), 750);
    assert_eq!(text(&ctx, "SELECT code FROM t WHERE id = 0"), "01");
    assert_eq!(text(&ctx, "SELECT kind FROM t WHERE id = 1200"), "XO");
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM t WHERE kind IS NULL"), 0);
}

/// Reference numbers come from `test_types_taxi_pickup_vs_raw_micros` in
/// kore-parquet, which decodes the raw INT64 micros with the low-level
/// parquet column reader (independent of the engine's decoding):
/// rows 2,964,624, 0 nulls, min 1041375579000000 us, max 1706745675000000 us,
/// 81,028 values < 2024-01-02 00:00:00.
#[test]
fn types_taxi_pickup_via_sql() {
    let p = std::path::Path::new(
        "C:/Users/skathera/Projects/kore-realdata/nyc-taxi-2024-01/yellow_tripdata_2024-01.parquet",
    );
    if !p.exists() {
        eprintln!("taxi file absent; skipped");
        return;
    }
    let block = kore_parquet::ParquetReader::new(p).read().unwrap();
    let mut ctx = KqlContext::new();
    ctx.register("taxi", block);
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM taxi"), 2_964_624);
    assert_eq!(text(&ctx, "SELECT MIN(tpep_pickup_datetime) FROM taxi"), "2002-12-31 22:59:39");
    assert_eq!(text(&ctx, "SELECT MAX(tpep_pickup_datetime) FROM taxi"), "2024-02-01 00:01:15");
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM taxi WHERE tpep_pickup_datetime < '2024-01-02'"), 81_028);
    assert_eq!(count(&ctx, "SELECT COUNT(*) FROM taxi WHERE tpep_pickup_datetime IS NULL"), 0);
}
