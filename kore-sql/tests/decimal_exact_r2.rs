//! DECIMAL audit (round2, updated round3): CAST AS DECIMAL(p,s) returns a
//! double only when it reproduces the exact rounded decimal at scale s;
//! larger values travel as exact decimal text — never silently changed
//! (e.g. '99999999999999999999.99' used to become 100000000000000000000.00,
//! and 9007199254740993 compared equal to 9007199254740992).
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

#[test]
fn decimal_cast_exact_or_loud() {
    let c = KqlContext::new();
    // values a double reproduces exactly at the declared scale keep working
    assert_eq!(rows(&c, "SELECT CAST(123.456 AS DECIMAL(10,2)) AS x"), ["Some(\"123.46\")"]);
    assert_eq!(rows(&c, "SELECT CAST('1.005' AS DECIMAL(10,2)) AS x"), ["Some(\"1.01\")"]);
    assert_eq!(rows(&c, "SELECT CAST(3 AS DECIMAL(5,2)) AS x"), ["Some(\"3.00\")"]);
    assert_eq!(rows(&c, "SELECT CAST(-0.001 AS DECIMAL(5,2)) AS x"), ["Some(\"0.00\")"]);
    assert_eq!(rows(&c, "SELECT CAST('9007199254740992' AS DECIMAL(38,0)) AS x"), ["Some(\"9007199254740992\")"]);
    assert_eq!(rows(&c, "SELECT CAST('123456789.12' AS DECIMAL(18,2)) AS x"), ["Some(\"123456789.12\")"]);
    // precision overflow stays a loud error / TRY_CAST NULL
    assert!(c.query("SELECT CAST('1234567.891' AS DECIMAL(5,2)) AS x").is_err());
    assert_eq!(rows(&c, "SELECT TRY_CAST('1234567.891' AS DECIMAL(5,2)) AS x"), ["None"]);
    // values a double cannot reproduce at the declared scale: exact text
    // (round3), never a silently rounded double
    assert_eq!(
        rows(&c, "SELECT CAST('99999999999999999999.99' AS DECIMAL(38,2)) AS x"),
        ["Some(\"99999999999999999999.99\")"]
    );
    assert_eq!(rows(&c, "SELECT CAST('9007199254740993' AS DECIMAL(38,0)) AS x"), ["Some(\"9007199254740993\")"]);
    assert_eq!(
        rows(&c, "SELECT CAST('0.123456789012345678901234567890' AS DECIMAL(38,30)) AS x"),
        ["Some(\"0.123456789012345678901234567890\")"]
    );
    assert_eq!(
        rows(&c, "SELECT CAST('9007199254740993' AS DECIMAL(38,0)) = CAST('9007199254740992' AS DECIMAL(38,0)) AS x"),
        ["Some(false)"]
    );
    assert_eq!(
        rows(&c, "SELECT TRY_CAST('99999999999999999999.99' AS DECIMAL(38,2)) AS x"),
        ["Some(\"99999999999999999999.99\")"]
    );
    // CAST float->int truncation is the owner's dialect decision (Spark
    // semantics; Snowflake dialect rounds) — pinned here, not changed.
    assert_eq!(rows(&c, "SELECT CAST(1.999 AS INT) AS x"), ["Some(1)"]);
}

#[test]
fn decimal_text_column_from_parquet_stays_exact() {
    // kore-parquet delivers DECIMAL columns as exact text; reading them back
    // must not round. (Aggregation over them is exact since round3.)
    let mut c = KqlContext::new();
    c.register(
        "dec",
        DataBlock::new(vec![Column::str_col(
            "amount",
            vec![Some("99999999999999999999.99".to_string()), Some("0.01".to_string()), None],
        )])
        .unwrap(),
    );
    assert_eq!(rows(&c, "SELECT amount FROM dec"), ["Some(\"99999999999999999999.99\")", "Some(\"0.01\")", "None"]);
}
