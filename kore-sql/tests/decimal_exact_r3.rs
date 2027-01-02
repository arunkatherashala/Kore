//! Exact DECIMAL arithmetic (round3): big decimal literals, SUM/AVG over
//! decimal text (DECIMAL columns) and CAST AS DECIMAL, and decimal + - *
//! are exact-or-loud — never silently rounded through f64. Exact results
//! that a double cannot reproduce travel as decimal text (the DECIMAL
//! column representation); small exact results keep a double value and
//! display at their decimal scale. DOUBLE literals/columns stay IEEE.
use kore_core::{Column, ColumnData, DataBlock, DICT_NULL};
use kore_sql::KqlContext;

fn rows(c: &KqlContext, sql: &str) -> Vec<String> {
    let b = c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    (0..b.num_rows)
        .map(|i| {
            b.columns
                .iter()
                .map(|col| match &col.data {
                    ColumnData::Int64(v) => format!("{:?}", v[i]),
                    ColumnData::Float64(v) => format!("{:?}", v[i]),
                    ColumnData::Bool(v) => format!("{:?}", v[i]),
                    ColumnData::Str(v) => format!("{:?}", v[i]),
                    ColumnData::StrDict { codes, dict } => format!(
                        "{:?}",
                        if codes[i] == DICT_NULL { None } else { Some(dict[codes[i] as usize].clone()) }
                    ),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    // DECIMAL column as kore-parquet delivers it: exact text
    c.register(
        "dec",
        DataBlock::new(vec![
            Column::str_col("g", vec![Some("a".into()), Some("a".into()), Some("b".into())]),
            Column::str_col("amount", vec![Some("99999999999999999999.99".into()), Some("0.01".into()), None]),
        ])
        .unwrap(),
    );
    c.register(
        "small",
        DataBlock::new(vec![Column::str_col("amount", vec![Some("0.10".into()), Some("0.20".into())])]).unwrap(),
    );
    c.register("dbl", DataBlock::new(vec![Column::float64("x", vec![Some(0.1), Some(0.2)])]).unwrap());
    c
}

#[test]
fn big_decimal_literals_are_exact() {
    let c = ctx();
    assert_eq!(rows(&c, "SELECT 99999999999999999999.99 AS x"), ["Some(\"99999999999999999999.99\")"]);
    assert_eq!(rows(&c, "SELECT 9007199254740993.0 = 9007199254740992.0 AS x"), ["Some(false)"]);
    assert_eq!(rows(&c, "SELECT 9007199254740993.0 AS x"), ["Some(\"9007199254740993.0\")"]);
    assert_eq!(
        rows(&c, "SELECT 0.123456789012345678901234567890 AS x"),
        ["Some(\"0.123456789012345678901234567890\")"]
    );
    assert_eq!(rows(&c, "SELECT -99999999999999999999.99 AS x"), ["Some(\"-99999999999999999999.99\")"]);
    // integer literal beyond i64: exact text, not an error and not rounded
    assert_eq!(rows(&c, "SELECT 99999999999999999999 AS x"), ["Some(\"99999999999999999999\")"]);
    assert_eq!(rows(&c, "SELECT 99999999999999999999 + 1 AS x"), ["Some(\"100000000000000000000\")"]);
    // Spark BD literal is exact; exponent and D suffix stay DOUBLE
    assert_eq!(rows(&c, "SELECT 1.50BD AS x"), ["Some(\"1.50\")"]);
    assert_eq!(rows(&c, "SELECT 1e20 AS x"), ["Some(1e20)"]);
    assert_eq!(rows(&c, "SELECT 1.5D AS x"), ["Some(1.5)"]);
    // beyond the exact cap: loud, never f64-rounded
    let huge = format!("SELECT {}.99 AS x", "9".repeat(401));
    let e = c.query(&huge).unwrap_err().to_string();
    assert!(e.contains("refusing to silently round"), "{e}");
}

#[test]
fn decimal_arithmetic_is_exact() {
    let c = ctx();
    assert_eq!(rows(&c, "SELECT 0.1 + 0.2 AS x"), ["Some(0.3)"]);
    assert_eq!(rows(&c, "SELECT 99999999999999999999.99 + 0.01 AS x"), ["Some(\"100000000000000000000.00\")"]);
    assert_eq!(rows(&c, "SELECT 99999999999999999999.99 - 0.99 AS x"), ["Some(\"99999999999999999999.00\")"]);
    assert_eq!(
        rows(&c, "SELECT 123456789.123456789 * 987654321.987654321 AS x"),
        ["Some(\"121932631356500531.347203169112635269\")"]
    );
    // CAST AS DECIMAL operands: exact value, displayed at the decimal scale
    assert_eq!(rows(&c, "SELECT CAST(1.10 AS DECIMAL(10,2)) + CAST(2.20 AS DECIMAL(10,2)) AS x"), ["Some(\"3.30\")"]);
    assert_eq!(rows(&c, "SELECT CAST(19.99 AS DECIMAL(10,2)) * 3 AS x"), ["Some(\"59.97\")"]);
    assert_eq!(
        rows(&c, "SELECT CAST('99999999999999999999.99' AS DECIMAL(38,2)) + CAST('0.01' AS DECIMAL(38,2)) AS x"),
        ["Some(\"100000000000000000000.00\")"]
    );
    // decimal-text column arithmetic, scale preserved per row
    assert_eq!(
        rows(&c, "SELECT amount + 0.01 AS x FROM dec"),
        ["Some(\"100000000000000000000.00\")", "Some(\"0.02\")", "None"]
    );
    assert_eq!(rows(&c, "SELECT amount * 2 AS x FROM small"), ["Some(\"0.20\")", "Some(\"0.40\")"]);
    // DOUBLE column arithmetic stays IEEE double
    assert_eq!(rows(&c, "SELECT x + 0.2 AS y FROM dbl"), ["Some(0.30000000000000004)", "Some(0.4)"]);
}

#[test]
fn decimal_sum_avg_are_exact() {
    let c = ctx();
    assert_eq!(rows(&c, "SELECT SUM(amount) AS x FROM dec"), ["Some(\"100000000000000000000.00\")"]);
    assert_eq!(rows(&c, "SELECT AVG(amount) AS x FROM dec"), ["Some(\"50000000000000000000.00\")"]);
    assert_eq!(rows(&c, "SELECT SUM(amount) AS x FROM small"), ["Some(\"0.30\")"]);
    assert_eq!(rows(&c, "SELECT AVG(amount) AS x FROM small"), ["Some(\"0.15\")"]);
    // SUM/AVG over CAST AS DECIMAL: exact, displayed at scale
    assert_eq!(rows(&c, "SELECT SUM(CAST(amount AS DECIMAL(10,2))) AS x FROM small"), ["Some(\"0.30\")"]);
    assert_eq!(rows(&c, "SELECT AVG(CAST(amount AS DECIMAL(10,2))) AS x FROM small"), ["Some(\"0.15\")"]);
    assert_eq!(
        rows(&c, "SELECT SUM(CAST(amount AS DECIMAL(38,2))) AS x FROM dec"),
        ["Some(\"100000000000000000000.00\")"]
    );
    assert_eq!(
        rows(&c, "SELECT CAST(amount AS DECIMAL(38,2)) AS x FROM dec"),
        ["Some(\"99999999999999999999.99\")", "Some(\"0.01\")", "None"]
    );
    // derived table of big literals
    assert_eq!(
        rows(&c, "SELECT SUM(x) AS s FROM (SELECT 99999999999999999999.99 AS x UNION ALL SELECT 0.01) t"),
        ["Some(\"100000000000000000000.00\")"]
    );
    // GROUP BY + HAVING over decimal text and CAST
    assert_eq!(
        rows(&c, "SELECT g, SUM(amount) AS s FROM dec GROUP BY g ORDER BY g"),
        ["Some(\"a\")|Some(\"100000000000000000000.00\")", "Some(\"b\")|None"]
    );
    assert_eq!(rows(&c, "SELECT g, SUM(CAST(amount AS DECIMAL(38,2))) AS s FROM dec GROUP BY g HAVING SUM(CAST(amount AS DECIMAL(38,2))) > 1 ORDER BY g"),
               ["Some(\"a\")|Some(\"100000000000000000000.00\")"]);
    // AVG that does not terminate rounds half away from zero at scale + 4
    // (Spark), displayed exactly at that scale — not a binary double tail
    assert_eq!(
        rows(&c, "SELECT AVG(CAST(x AS DECIMAL(10,2))) AS a FROM (VALUES (1.00), (2.00), (2.00)) t(x)"),
        ["Some(\"1.666667\")"]
    );
    // exact AVG carrying more scale than the input displays in full
    assert_eq!(
        rows(&c, "SELECT AVG(CAST(x AS DECIMAL(10,2))) AS a FROM (VALUES (0.10), (0.11)) t(x)"),
        ["Some(0.105)"]
    );
    // window SUM over decimal text / CAST, ROLLUP over decimal text
    assert_eq!(rows(&c, "SELECT SUM(amount) OVER () AS s FROM small"), ["Some(\"0.30\")", "Some(\"0.30\")"]);
    assert_eq!(
        rows(&c, "SELECT SUM(CAST(amount AS DECIMAL(10,2))) OVER () AS s FROM small"),
        ["Some(0.3)", "Some(0.3)"]
    );
    assert_eq!(
        rows(&c, "SELECT g, SUM(amount) AS s FROM dec GROUP BY ROLLUP(g) ORDER BY g"),
        [
            "None|Some(\"100000000000000000000.00\")",
            "Some(\"a\")|Some(\"100000000000000000000.00\")",
            "Some(\"b\")|None"
        ]
    );
    // DOUBLE aggregates unchanged
    assert_eq!(rows(&c, "SELECT SUM(x) AS s FROM dbl"), ["Some(0.30000000000000004)"]);
}

#[test]
fn decimal_cast_loud_where_not_exact() {
    let c = ctx();
    // precision overflow stays loud / TRY_CAST NULL
    assert!(c.query("SELECT CAST('99999999999999999999.99' AS DECIMAL(10,2)) AS x").is_err());
    assert_eq!(rows(&c, "SELECT TRY_CAST('99999999999999999999.99' AS DECIMAL(10,2)) AS x"), ["None"]);
    // unsupported precision for decimal text: loud, not f64-rounded
    let e = c.query("SELECT CAST('1.23' AS DECIMAL(100,2)) AS x").unwrap_err().to_string();
    assert!(e.contains("refusing to silently round"), "{e}");
    // equality of big decimals at different scale spellings
    assert_eq!(rows(&c, "SELECT CAST('100000000000000000000.00' AS DECIMAL(38,2)) = CAST('100000000000000000000.0' AS DECIMAL(38,1)) AS x"),
               ["Some(true)"]);
}
