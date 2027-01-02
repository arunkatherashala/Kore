//! CSV P0 through SQL COPY (docs/CSV_P0.md, C1-C3).

use kore_core::ColumnData;
use kore_sql::KqlContext;

/// First value of the first column as a number (COUNT may be typed Int64 or
/// Float64 depending on the branch; compare the value only).
fn num(ctx: &KqlContext, sql: &str) -> f64 {
    let r = ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    match &r.columns[0].data {
        ColumnData::Int64(v) => v[0].unwrap() as f64,
        ColumnData::Float64(v) => v[0].unwrap(),
        other => panic!("{sql}: expected a number, got {other:?}"),
    }
}

fn text(ctx: &KqlContext, sql: &str) -> Option<String> {
    let r = ctx.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    r.columns[0].data.get_str(0).map(|s| s.to_string())
}

fn write(tag: &str, body: &str) -> (std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!("kore_sql_csvp0_{tag}"));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("t.csv");
    std::fs::write(&p, body).unwrap();
    let s = p.to_string_lossy().replace('\\', "/");
    (dir, s)
}

/// Leading-zero codes stay text, a late `XO` keeps the column text with no
/// NULLs, and quoted commas / line breaks do not shift columns, through COPY.
#[test]
fn csv_p0_copy_codes_late_text_and_quotes() {
    let mut csv = String::from("id,code,kind,name,tail\n");
    for i in 0..1500 {
        let code = if i % 2 == 0 { "01" } else { "03" };
        let kind = if i == 1200 { "XO".to_string() } else { i.to_string() };
        let name = match i % 500 {
            7 => "\"Lee, Ann\"".to_string(),
            8 => "\"two\nlines \"\"q\"\"\"".to_string(),
            _ => format!("n{i}"),
        };
        csv.push_str(&format!("{i},{code},{kind},{name},t{i}\n"));
    }
    let (dir, path) = write("codes", &csv);
    let mut ctx = KqlContext::new();
    let (op, rows) = ctx.execute_dml(&format!("COPY t FROM '{path}'")).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!((op.as_str(), rows), ("COPY FROM", 1500));
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE code = '01'"), 750.0);
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE code = '03'"), 750.0);
    assert_eq!(text(&ctx, "SELECT code FROM t WHERE id = 1").as_deref(), Some("03"));
    assert_eq!(text(&ctx, "SELECT kind FROM t WHERE id = 1200").as_deref(), Some("XO"));
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE kind IS NULL"), 0.0);
    assert_eq!(text(&ctx, "SELECT name FROM t WHERE id = 507").as_deref(), Some("Lee, Ann"));
    assert_eq!(text(&ctx, "SELECT name FROM t WHERE id = 1008").as_deref(), Some("two\nlines \"q\""));
    assert_eq!(text(&ctx, "SELECT tail FROM t WHERE id = 1008").as_deref(), Some("t1008"));
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE tail = CONCAT('t', CAST(id AS VARCHAR))"), 1500.0);
}

/// C2: COPY reports malformed rows; STRICT makes it fail.
#[test]
fn csv_p0_copy_malformed_rows_reported_and_strict() {
    let (dir, path) = write("bad", "a,b,c\n1,x,2\n2,y\n3,z,4\n4\n");
    let mut ctx = KqlContext::new();
    let (op, rows) = ctx.execute_dml(&format!("COPY t FROM '{path}'")).unwrap();
    assert_eq!(rows, 4);
    assert_eq!(op, "COPY FROM (malformed rows: 2)");
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE c IS NULL"), 2.0);
    let e = ctx.execute_dml(&format!("COPY s FROM '{path}' WITH (HEADER true, STRICT true)")).unwrap_err().to_string();
    assert!(e.contains("row 2") && e.contains("expected 3"), "{e}");
    let (op, _) = ctx.execute_dml(&format!("COPY u FROM '{path}' WITH (STRICT false)")).unwrap();
    assert_eq!(op, "COPY FROM (malformed rows: 2)");
    std::fs::remove_dir_all(&dir).ok();
}

/// C3: empty is NULL in every type; a text code column with an empty value
/// stays text (empty does not break leading-zero detection or re-inference);
/// an all-empty column is usable.
#[test]
fn csv_p0_copy_empty_is_null_every_type() {
    let mut csv = String::from("id,i,f,b,code,late,none\n");
    for r in 0..1200 {
        let e = r % 4 == 1;
        let late = if r == 1100 {
            "\"\"".to_string()
        } else if r == 1150 {
            "007".to_string()
        } else {
            r.to_string()
        };
        csv.push_str(&format!(
            "{r},{},{},{},{},{late},\n",
            if e { "" } else { "5" },
            if e { "" } else { "1.5" },
            if e { "" } else { "true" },
            match r % 4 {
                0 => "01",
                1 => "",
                _ => "03",
            }
        ));
    }
    let (dir, path) = write("empty", &csv);
    let mut ctx = KqlContext::new();
    ctx.execute_dml(&format!("COPY t FROM '{path}'")).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    for c in ["i", "f", "b", "code"] {
        assert_eq!(num(&ctx, &format!("SELECT COUNT(*) FROM t WHERE {c} IS NULL")), 300.0, "{c}");
        assert_eq!(num(&ctx, &format!("SELECT COUNT({c}) FROM t")), 900.0, "{c}");
    }
    assert_eq!(num(&ctx, "SELECT SUM(i) FROM t"), 4500.0);
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE code = '01'"), 300.0);
    assert_eq!(text(&ctx, "SELECT code FROM t WHERE id = 0").as_deref(), Some("01"));
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE late IS NULL"), 1.0);
    assert_eq!(text(&ctx, "SELECT late FROM t WHERE id = 1150").as_deref(), Some("007"));
    assert_eq!(text(&ctx, "SELECT late FROM t WHERE id = 5").as_deref(), Some("5"));
    // All-empty column.
    assert_eq!(num(&ctx, "SELECT COUNT(none) FROM t"), 0.0);
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE none IS NULL"), 1200.0);
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE none = 'x'"), 0.0);
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE COALESCE(none, 'd') = 'd'"), 1200.0);
    let r = ctx.query("SELECT id, none FROM t WHERE id < 3 ORDER BY id").unwrap();
    assert_eq!(r.num_rows, 3);
}

/// C4: a large low-cardinality text column is loaded as StrDict; SQL answers
/// match the values computed from the generated rows.
#[test]
fn csv_p0_copy_dictionary_text_column() {
    let cats = ["red", "green", "blue", "Lee, Ann"];
    let n = 70_000usize;
    let mut csv = String::from("id,cat,code\n");
    let mut red = 0;
    let mut nulls = 0;
    let mut lee_sum = 0i64;
    for i in 0..n {
        let c = if i % 97 == 0 {
            nulls += 1;
            ""
        } else {
            cats[(i * 7 + i / 3) % 4]
        };
        if c == "red" {
            red += 1;
        }
        if c == "Lee, Ann" {
            lee_sum += i as i64;
        }
        let cq = if c.contains(',') { format!("\"{c}\"") } else { c.to_string() };
        csv.push_str(&format!("{i},{cq},{:02}\n", i % 12));
    }
    let (dir, path) = write("dict", &csv);
    let block = kore_io::CsvReader::new(&path).read().unwrap();
    assert!(matches!(&block.columns[1].data, ColumnData::StrDict { dict, .. } if dict.len() == 4));
    let mut ctx = KqlContext::new();
    ctx.execute_dml(&format!("COPY t FROM '{path}'")).unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE cat = 'red'"), red as f64);
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE cat IS NULL"), nulls as f64);
    assert_eq!(num(&ctx, "SELECT SUM(id) FROM t WHERE cat = 'Lee, Ann'"), lee_sum as f64);
    assert_eq!(num(&ctx, "SELECT COUNT(*) FROM t WHERE code = '01'"), (0..n).filter(|i| i % 12 == 1).count() as f64);
    let r = ctx.query("SELECT cat, COUNT(*) AS c FROM t GROUP BY cat ORDER BY cat").unwrap();
    assert_eq!(r.num_rows, 5);
}
