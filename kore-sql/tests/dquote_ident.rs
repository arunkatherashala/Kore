//! docs/DQUOTE_IDENT.md: `"name"` is a quoted identifier (standard SQL, DuckDB), not a string literal.
//! Before the fix `SELECT "d" FROM t` returned the text `d` on every row.
//! Expected rows are DuckDB 1.4.3's answers on the same tables
//! (re-checked by tests/oracle_duckdb/compare_dquote_ident.py).
use std::sync::{Mutex, MutexGuard};

use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{testing, KqlContext};

/// The off-switch is process-wide: tests that read or flip it run one at a time.
fn lock() -> MutexGuard<'static, ()> {
    static L: Mutex<()> = Mutex::new(());
    L.lock().unwrap_or_else(|e| e.into_inner())
}

fn s(v: &[Option<&str>]) -> Vec<Option<String>> {
    v.iter().map(|x| x.map(|y| y.to_string())).collect()
}

fn cell(c: &Column, i: usize) -> String {
    match &c.data {
        ColumnData::Int64(v) => v[i].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Float64(v) => v[i].map_or("NULL".into(), |x| {
            if x.fract() == 0.0 && x.abs() < 1e15 {
                format!("{}", x as i64)
            } else {
                x.to_string()
            }
        }),
        ColumnData::Bool(v) => v[i].map_or("NULL".into(), |x| x.to_string()),
        ColumnData::Str(v) => v[i].clone().unwrap_or_else(|| "NULL".into()),
        ColumnData::StrDict { codes, dict } => {
            if codes[i] == u32::MAX {
                "NULL".into()
            } else {
                dict[codes[i] as usize].clone()
            }
        }
    }
}

fn rows(b: &DataBlock) -> Vec<String> {
    (0..b.num_rows).map(|i| b.columns.iter().map(|c| cell(c, i)).collect::<Vec<_>>().join(",")).collect()
}

/// t(id, d, g, CamelCol, a"b, "my col"); u(id, w); "my t"(k). Same data as the oracle script.
fn ctx() -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "t",
        DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(2), Some(3), Some(4)]),
            Column::int64("d", vec![Some(10), Some(20), Some(30), None]),
            Column::str_col("g", s(&[Some("x"), Some("y"), Some("x"), Some("z")])),
            Column::int64("CamelCol", vec![Some(100), Some(200), Some(300), Some(400)]),
            Column::int64("a\"b", vec![Some(7), Some(8), Some(9), None]),
            Column::int64("my col", vec![Some(70), Some(80), Some(90), None]),
        ])
        .unwrap(),
    );
    c.register(
        "u",
        DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(3), Some(5)]),
            Column::str_col("w", s(&[Some("p"), Some("q"), Some("r")])),
        ])
        .unwrap(),
    );
    c.register("my t", DataBlock::new(vec![Column::int64("k", vec![Some(1), Some(2)])]).unwrap());
    c
}

/// (sql, DuckDB 1.4.3 rows; "ERR" = DuckDB raises an error). Keep in sync with compare_dquote_ident.py.
pub const CASES: &[(&str, &[&str])] = &[
    // SELECT
    (r#"SELECT "d" FROM t ORDER BY id"#, &["10", "20", "30", "NULL"]),
    (r#"SELECT "d" = d AS same FROM t ORDER BY id"#, &["true", "true", "true", "NULL"]),
    // mixed case: DuckDB matches quoted identifiers case-insensitively too
    (r#"SELECT "D" FROM t ORDER BY id"#, &["10", "20", "30", "NULL"]),
    (r#"SELECT "camelcol" FROM t ORDER BY id"#, &["100", "200", "300", "400"]),
    (r#"SELECT "CAMELCOL" AS c FROM t ORDER BY id"#, &["100", "200", "300", "400"]),
    // WHERE / GROUP BY / HAVING / ORDER BY
    (r#"SELECT id FROM t WHERE "d" > 15 ORDER BY id"#, &["2", "3"]),
    (r#"SELECT "g", COUNT(*) AS n FROM t GROUP BY "g" ORDER BY "g""#, &["x,2", "y,1", "z,1"]),
    (r#"SELECT g, SUM("d") AS s FROM t GROUP BY g HAVING SUM("d") > 25 ORDER BY g"#, &["x,40"]),
    (r#"SELECT id FROM t ORDER BY "d" DESC NULLS LAST"#, &["3", "2", "1", "4"]),
    // JOIN ON, qualified names, quoted aliases
    (r#"SELECT t.id, u.w FROM t JOIN u ON "t"."id" = "u"."id" ORDER BY t.id"#, &["1,p", "3,q"]),
    (r#"SELECT "a"."d" FROM t AS "a" ORDER BY "a"."id""#, &["10", "20", "30", "NULL"]),
    (r#"SELECT t."d" FROM t ORDER BY id"#, &["10", "20", "30", "NULL"]),
    // quoted table names
    (r#"SELECT "k" FROM "my t" ORDER BY "k""#, &["1", "2"]),
    (r#"SELECT k FROM "T" JOIN "my t" ON 1=1 ORDER BY k LIMIT 1"#, &["1"]),
    // escaped quote inside an identifier, a name with a space
    (r#"SELECT "a""b" FROM t ORDER BY id"#, &["7", "8", "9", "NULL"]),
    (r#"SELECT "my col" FROM t ORDER BY id"#, &["70", "80", "90", "NULL"]),
    (r#"SELECT d AS "My Col" FROM t ORDER BY id"#, &["10", "20", "30", "NULL"]),
    // single-quoted strings unchanged
    (r#"SELECT 'd' FROM t ORDER BY id"#, &["d", "d", "d", "d"]),
    (r#"SELECT 'it''s' AS s"#, &["it's"]),
    (r#"SELECT id FROM t WHERE g = 'x' ORDER BY id"#, &["1", "3"]),
    // no such column / table: DuckDB binder / catalog error; KORE errors too, never a silent string
    (r#"SELECT "nosuch" FROM t"#, &["ERR"]),
    (r#"SELECT id FROM t WHERE "nosuch" = 1"#, &["ERR"]),
    (r#"SELECT * FROM "nosuch_t""#, &["ERR"]),
    (r#"SELECT "" FROM t"#, &["ERR"]),
];

#[test]
fn dq1_matches_duckdb() {
    let _g = lock();
    let c = ctx();
    let mut bad = Vec::new();
    for (sql, want) in CASES {
        let got = match c.query(sql) {
            Ok(b) => rows(&b),
            Err(_) => vec!["ERR".to_string()],
        };
        if got != want.iter().map(|x| x.to_string()).collect::<Vec<_>>() {
            bad.push(format!("{sql}\n  got  {got:?}\n  want {want:?}"));
        }
    }
    assert!(bad.is_empty(), "{} of {} differ from DuckDB:\n{}", bad.len(), CASES.len(), bad.join("\n"));
}

#[test]
fn dq1_output_names() {
    let _g = lock();
    let c = ctx();
    let name = |sql: &str| c.query(sql).unwrap().columns[0].name.clone();
    assert_eq!(name(r#"SELECT d AS "My Col" FROM t"#), "My Col");
    assert_eq!(name(r#"SELECT "CAMELCOL" AS c FROM t"#), "c");
    // the column a quoted name reads is the stored one (bare or with the table qualifier)
    assert!(name(r#"SELECT "a""b" FROM t"#).ends_with("a\"b"));
    assert!(name(r#"SELECT "d" FROM t"#).ends_with('d'));
}

#[test]
fn dq1_missing_column_error_names_it() {
    let _g = lock();
    let e = ctx().query(r#"SELECT "nosuch" FROM t"#).unwrap_err().to_string();
    assert!(e.contains("nosuch"), "{e}");
}

#[test]
fn dq3_switch_restores_old_behaviour() {
    let _g = lock();
    let c = ctx();
    let sql = r#"SELECT "d" FROM t ORDER BY id"#;
    assert_eq!(rows(&c.query(sql).unwrap()), ["10", "20", "30", "NULL"]);
    testing::set_dquote_string(true);
    let old = c.query(sql).map(|b| rows(&b));
    let old_missing = c.query(r#"SELECT "nosuch" AS x FROM t"#).map(|b| rows(&b));
    testing::set_dquote_string(false);
    assert_eq!(old.unwrap(), ["d", "d", "d", "d"]);
    assert_eq!(old_missing.unwrap(), ["nosuch", "nosuch", "nosuch", "nosuch"]);
    // off again: the identifier reading is back (no stale cached AST either way)
    assert_eq!(rows(&c.query(sql).unwrap()), ["10", "20", "30", "NULL"]);
}

/// The user-facing option: per session, by API or by `SET dquote = ...`.
#[test]
fn dq4_session_option_both_modes() {
    let _g = lock();
    let c = ctx();
    assert!(!c.dquote_strings());
    let sql = r#"SELECT "d" FROM t ORDER BY id"#;
    c.set_dquote_strings(true);
    assert!(c.dquote_strings());
    assert_eq!(rows(&c.query(sql).unwrap()), ["d", "d", "d", "d"]);
    assert_eq!(
        rows(&c.query(r#"SELECT "nosuch" AS x FROM t ORDER BY id"#).unwrap()),
        ["nosuch", "nosuch", "nosuch", "nosuch"]
    );
    // single quotes and backticks are the same in both modes
    assert_eq!(rows(&c.query("SELECT 'd', `d` FROM t ORDER BY id").unwrap()), ["d,10", "d,20", "d,30", "d,NULL"]);
    c.set_dquote_strings(false);
    assert_eq!(rows(&c.query(sql).unwrap()), ["10", "20", "30", "NULL"]);

    // SET statement; `SET dquote` shows the current reading; anything else is an error
    assert_eq!(rows(&c.query("SET dquote = 'string'").unwrap()), ["dquote,string"]);
    assert_eq!(rows(&c.query(sql).unwrap()), ["d", "d", "d", "d"]);
    assert_eq!(rows(&c.query("SET dquote").unwrap()), ["dquote,string"]);
    assert_eq!(rows(&c.query("set DQUOTE = identifier;").unwrap()), ["dquote,identifier"]);
    assert_eq!(rows(&c.query(sql).unwrap()), ["10", "20", "30", "NULL"]);
    assert!(c.query("SET dquote = 'spark'").is_err());
    assert!(!c.dquote_strings());
    // other SET keys are still accepted without effect
    assert_eq!(rows(&c.query("SET spark.sql.shuffle.partitions = 8").unwrap()), ["spark.sql.shuffle.partitions,8"]);

    // a clone takes the current value and is independent afterwards
    c.set_dquote_strings(true);
    let k = c.clone();
    c.set_dquote_strings(false);
    assert!(k.dquote_strings() && !c.dquote_strings());
}

/// The statement cache is keyed by the reading: the same text alternates between a standard and a Spark
/// session and each gets its own parse (also for views, CTEs and the decimal display layer, which re-parse).
#[test]
fn dq4_statement_cache_does_not_mix_modes() {
    let _g = lock();
    let std_ctx = ctx();
    let spark = ctx();
    spark.set_dquote_strings(true);
    // (sql, first row in standard mode, first row in Spark mode); CAST('d' AS DECIMAL) is a loud error (strict CAST, TRY_CAST gives NULL)
    for (sql, want_std, want_spark) in [
        (r#"SELECT "d" FROM t ORDER BY id"#, "10", "d"),
        (r#"WITH q AS (SELECT id, "d" AS v FROM t) SELECT v FROM q ORDER BY id"#, "10", "d"),
        (r#"SELECT CAST("d" AS DECIMAL(10,0)) FROM t ORDER BY id"#, "10", "ERR"),
    ] {
        for _ in 0..3 {
            let a = std_ctx.query(sql).map(|b| rows(&b));
            let b = spark.query(sql).map(|b| rows(&b));
            assert_eq!(a.as_ref().map(|r| r[0].as_str()).unwrap_or("ERR"), want_std, "{sql}: {a:?}");
            assert_eq!(b.as_ref().map(|r| r[0].as_str()).unwrap_or("ERR"), want_spark, "{sql}: {b:?}");
        }
    }
    // a missing column: error in standard mode, the text in Spark mode, whichever session parses first
    let sql = r#"SELECT "zz" FROM t"#;
    assert_eq!(rows(&spark.query(sql).unwrap())[0], "zz");
    assert!(std_ctx.query(sql).is_err());
    assert_eq!(rows(&spark.query(sql).unwrap())[0], "zz");
}

/// A view keeps its text; it is read under the session's current mode when queried.
#[test]
fn dq4_views_follow_the_session() {
    let _g = lock();
    let mut c = ctx();
    c.create_view("vq", r#"SELECT id, "d" AS v FROM t"#);
    assert_eq!(rows(&c.query("SELECT v FROM vq ORDER BY id").unwrap()), ["10", "20", "30", "NULL"]);
    c.set_dquote_strings(true);
    assert_eq!(rows(&c.query("SELECT v FROM vq ORDER BY id").unwrap()), ["d", "d", "d", "d"]);
}

/// m(id, amount, status); n(cat, car, cap, cab, bat): for the "column not found" hints.
fn hint_ctx() -> KqlContext {
    let mut c = KqlContext::new();
    c.register(
        "m",
        DataBlock::new(vec![
            Column::int64("id", vec![Some(1)]),
            Column::int64("amount", vec![Some(5)]),
            Column::str_col("status", s(&[Some("Pending")])),
        ])
        .unwrap(),
    );
    c.register(
        "n",
        DataBlock::new(["cat", "car", "cap", "cab", "bat"].iter().map(|n| Column::int64(n, vec![Some(1)])).collect())
            .unwrap(),
    );
    c
}

fn err(c: &KqlContext, sql: &str) -> String {
    c.query(sql).unwrap_err().to_string()
}

/// docs/DQUOTE_IDENT.md "Error hints": the exact texts. The prefix `column not found: <name>` and the column
/// list are unchanged; the hint is appended.
#[test]
fn dq5_missing_column_hints() {
    let _g = lock();
    let c = hint_ctx();
    let cases: &[(&str, &str)] = &[
        // quoted, one close name
        (
            r#"SELECT "amonut" FROM m"#,
            r#"invalid argument: column not found: amonut; available columns: m.id, m.amount, m.status. Did you mean "amount"? For text, use single quotes: 'amonut'"#,
        ),
        // quoted, several close names: at most 3, by distance then name
        (
            r#"SELECT "cax" FROM n"#,
            r#"invalid argument: column not found: cax; available columns: n.cat, n.car, n.cap, n.cab, n.bat. Did you mean "cab", "cap", "car"? For text, use single quotes: 'cax'"#,
        ),
        // quoted, no close name
        (
            r#"SELECT id FROM m WHERE status = "Pending""#,
            r#"invalid argument: column not found: Pending; available columns: m.id, m.amount, m.status. No column "Pending". If you meant the text, write 'Pending'"#,
        ),
        // a quote inside the name is doubled in the suggested text
        (
            r#"SELECT "it's" FROM m"#,
            r#"invalid argument: column not found: it's; available columns: m.id, m.amount, m.status. No column "it's". If you meant the text, write 'it''s'"#,
        ),
        // unquoted, close name: the did-you-mean part only
        (
            "SELECT amonut FROM m",
            r#"invalid argument: column not found: amonut; available columns: m.id, m.amount, m.status. Did you mean "amount"?"#,
        ),
        // case-insensitive distance: AMOUTN is 2 edits from amount
        (
            "SELECT AMOUTN FROM m",
            r#"invalid argument: column not found: AMOUTN; available columns: m.id, m.amount, m.status. Did you mean "amount"?"#,
        ),
        // unquoted, no close name: the old text, unchanged
        ("SELECT zzz FROM m", "invalid argument: column not found: zzz; available columns: m.id, m.amount, m.status"),
    ];
    let mut bad = Vec::new();
    for (sql, want) in cases {
        let got = err(&c, sql);
        if got != *want {
            bad.push(format!("{sql}\n  got  {got}\n  want {want}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    // qualified quoted name: hint on the column part
    let e = err(&c, r#"SELECT m."amonut" FROM m"#);
    assert!(
        e.starts_with("invalid argument: column not found: m.amonut;")
            && e.ends_with(r#". Did you mean "amount"? For text, use single quotes: 'amonut'"#),
        "{e}"
    );
}

/// Spark mode: a double-quoted token is text, so there is nothing to hint; unquoted names still get the
/// did-you-mean part.
#[test]
fn dq5_spark_mode_unaffected() {
    let _g = lock();
    let c = hint_ctx();
    c.set_dquote_strings(true);
    assert_eq!(rows(&c.query(r#"SELECT "amonut" FROM m"#).unwrap()), ["amonut"]);
    assert_eq!(rows(&c.query(r#"SELECT id FROM m WHERE status = "Pending""#).unwrap()), ["1"]);
    assert!(err(&c, "SELECT amonut FROM m").ends_with(r#". Did you mean "amount"?"#));
}
