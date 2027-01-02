//! docs/SUM_TEXT_NUMERIC.md: SUM / AVG over text-numeric columns stay numeric in every consumer.
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::{execute, KqlContext};

const ROWS: &[(&str, Option<&str>)] = &[
    ("card", Some("10.5")),
    ("card", Some("3")),
    ("transfer", Some("4")),
    ("voucher", Some("2")),
    ("cash", Some("1")),
    ("card", Some("7")),
    ("voucher", Some("3.5")),
    ("wire", Some("100")),
    ("wire", Some("-3")),
    ("sci", Some("1e2")),
    ("sci", Some("20.5")),
    ("neg", Some("-3")),
    ("neg", None),
    ("none", None),
    ("none", None),
    ("big", Some("1000.25")),
    ("nine", Some("9.75")),
    ("nine", Some("0.1")),
    ("nine", Some("0.2")),
];

fn engine(text: bool, rows: &[(&str, Option<&str>)]) -> KqlContext {
    let mut c = KqlContext::new();
    let m = Column::str_col("method", rows.iter().map(|r| Some(r.0.to_string())).collect());
    let a = if text {
        Column::str_col("amount", rows.iter().map(|r| r.1.map(String::from)).collect())
    } else {
        Column::float64("amount", rows.iter().map(|r| r.1.map(|x| x.parse().unwrap())).collect())
    };
    let id = Column { name: "id".into(), data: ColumnData::Int64((0..rows.len() as i64).map(Some).collect()) };
    c.register("t", DataBlock::new(vec![id, m, a]).unwrap());
    c
}

/// Rows as cells: numbers as numbers, text kept as text (so a text answer never matches a number).
#[derive(Debug, Clone)]
enum Cell {
    Null,
    Num(f64),
    Text(String),
}

fn cells(b: &DataBlock) -> Vec<Vec<Cell>> {
    (0..b.num_rows)
        .map(|r| {
            b.columns
                .iter()
                .map(|c| match &c.data {
                    ColumnData::Int64(v) => v[r].map_or(Cell::Null, |x| Cell::Num(x as f64)),
                    ColumnData::Float64(v) => v[r].map_or(Cell::Null, Cell::Num),
                    ColumnData::Bool(v) => v[r].map_or(Cell::Null, |x| Cell::Num(x as i64 as f64)),
                    d => d.get_str(r).map_or(Cell::Null, |s| Cell::Text(s.to_string())),
                })
                .collect()
        })
        .collect()
}

fn same(a: &[Vec<Cell>], b: &[Vec<Cell>]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.len() == y.len()
                && x.iter().zip(y).all(|p| match p {
                    (Cell::Null, Cell::Null) => true,
                    (Cell::Num(x), Cell::Num(y)) => (x - y).abs() <= 1e-9 * x.abs().max(1.0),
                    (Cell::Text(x), Cell::Text(y)) => x == y,
                    _ => false,
                })
        })
}

/// `sum_text/oracle.tsv` (written by `sum_text/gen_oracle.py` from SQLite): `T` table row, `Q` query, `R` result row.
const ORACLE: &str = include_str!("sum_text/oracle.tsv");

fn oracle_cell(s: &str) -> Cell {
    match s.as_bytes()[0] {
        b'#' => Cell::Num(s[1..].parse().unwrap()),
        b'\'' => Cell::Text(s[1..].to_string()),
        _ => Cell::Null,
    }
}

/// E2
#[test]
fn oracle_sqlite() {
    let table: Vec<String> = ORACLE.lines().filter_map(|l| l.strip_prefix("T\t").map(String::from)).collect();
    assert_eq!(
        table,
        ROWS.iter().map(|(m, a)| format!("{m}\t{}", a.unwrap_or("~"))).collect::<Vec<_>>(),
        "oracle table differs from ROWS"
    );
    let mut qs: Vec<(&str, Vec<Vec<Cell>>)> = Vec::new();
    for l in ORACLE.lines() {
        if let Some(q) = l.strip_prefix("Q\t") {
            qs.push((q, Vec::new()));
        }
        if let Some(r) = l.strip_prefix("R\t") {
            qs.last_mut().unwrap().1.push(r.split('\t').map(oracle_cell).collect());
        }
    }
    let (c, mut bad) = (engine(true, ROWS), Vec::new());
    for (q, want) in &qs {
        match execute(q, &c) {
            Ok(b) => {
                let got = cells(&b);
                if !same(&got, want) {
                    bad.push(format!("{q}\n  got  {got:?}\n  want {want:?}"));
                }
            }
            Err(e) => bad.push(format!("{q}\n  error {e}")),
        }
    }
    println!("sum_text_numeric oracle: {} queries, {} differ", qs.len(), bad.len());
    assert!(qs.len() > 150 && bad.is_empty(), "{} of {} differ\n{}", bad.len(), qs.len(), bad.join("\n"));
}

/// E1
#[test]
fn reproducer_text_equals_double() {
    let rows = &ROWS[..7];
    for q in [
        "SELECT method, SUM(amount) AS s FROM t WHERE amount IS NOT NULL GROUP BY method ORDER BY s DESC LIMIT 2",
        "SELECT method, SUM(amount) AS s FROM t GROUP BY method ORDER BY s DESC LIMIT 2",
        "SELECT method, SUM(amount) AS s FROM t GROUP BY method ORDER BY s DESC",
    ] {
        let (a, b) =
            (cells(&execute(q, &engine(true, rows)).unwrap()), cells(&execute(q, &engine(false, rows)).unwrap()));
        assert!(same(&a, &b), "{q}\n{a:?}\n{b:?}");
        assert!(matches!(&a[0][0], Cell::Text(m) if m == "card"));
    }
}

/// E3
#[test]
fn result_type_is_numeric() {
    let c = engine(true, ROWS);
    let b = execute("SELECT SUM(amount) AS s, AVG(amount) AS a FROM t", &c).unwrap();
    assert!(b.columns.iter().all(|c| matches!(c.data, ColumnData::Float64(_))));
    let ty = |c: &KqlContext| cells(&execute("SELECT typeof(s) FROM (SELECT SUM(amount) AS s FROM t) d", c).unwrap());
    assert!(same(&ty(&c), &ty(&engine(false, ROWS))));
}

/// E4
#[test]
fn wide_sums_are_exact_and_ordered() {
    let rows = [
        ("a", Some("99999999999999999999.99")),
        ("a", Some("0.01")),
        ("b", Some("5.50")),
        ("c", Some("20.50")),
        ("d", Some("4.00")),
        ("e", None),
    ];
    let c = engine(true, &rows);
    for q in ["SELECT method, SUM(amount) AS s FROM t GROUP BY method ORDER BY s DESC",
              "SELECT method, SUM(amount) AS s FROM t GROUP BY method ORDER BY SUM(amount) DESC LIMIT 5",
              "SELECT method, s FROM (SELECT method, SUM(amount) AS s FROM t GROUP BY method) d ORDER BY s DESC",
              "SELECT method, s FROM (SELECT method, s, ROW_NUMBER() OVER (ORDER BY s DESC) AS rn FROM (SELECT method, SUM(amount) AS s FROM t GROUP BY method) d) e ORDER BY rn"] {
        let b = execute(q, &c).unwrap();
        let m: String = (0..b.num_rows).map(|r| b.columns[0].data.get_str(r).unwrap().to_string()).collect();
        assert_eq!(m, "acbde", "{q}");
        assert_eq!(b.columns[1].data.get_str(0), Some("100000000000000000000.00"), "{q}");
    }
    let b = execute(
        "SELECT MIN(s) AS lo, MAX(s) AS hi FROM (SELECT method, SUM(amount) AS s FROM t GROUP BY method) d",
        &c,
    )
    .unwrap();
    assert_eq!(b.columns[0].data.get_str(0).map(|s| s.parse::<f64>().unwrap()), Some(4.0));
    assert_eq!(b.columns[1].data.get_str(0), Some("100000000000000000000.00"));
}

/// E5
#[test]
fn sum_is_the_double_nearest_to_the_exact_sum() {
    let rows = [("a", Some("725.03")), ("a", Some("725.03")), ("a", Some("725.03")), ("a", Some("0"))];
    let b = execute("SELECT SUM(amount) AS s FROM t WHERE method = 'a'", &engine(true, &rows)).unwrap();
    assert!(matches!(&b.columns[0].data, ColumnData::Float64(v) if v[0] == Some(2175.09)), "{:?}", b.columns[0].data);
}

/// A DECIMAL column (one common scale) prints at its scale, after a numeric sort.
#[test]
fn decimal_column_prints_at_its_scale() {
    let rows = [("a", Some("5.50")), ("b", Some("20.50")), ("c", Some("4.00")), ("c", Some("0.10"))];
    let b = execute("SELECT method, SUM(amount) AS s FROM t GROUP BY method ORDER BY s DESC", &engine(true, &rows))
        .unwrap();
    let s: Vec<_> = (0..3).map(|r| b.columns[1].data.get_str(r).unwrap().to_string()).collect();
    assert_eq!(s, ["20.50", "5.50", "4.10"]);
}

/// Digit-only sums past 15 digits order by value, not as text (was a doc limit).
#[test]
fn digit_only_wide_sums_and_avgs_order_numerically() {
    let rows = [
        ("a", Some("99999999999999999999")),
        ("a", Some("1")),
        ("b", Some("5")),
        ("c", Some("20")),
        ("d", Some("-99999999999999999999")),
        ("e", None),
    ];
    let c = engine(true, &rows);
    for q in ["SELECT method, SUM(amount) AS s FROM t GROUP BY method ORDER BY s DESC",
              "SELECT method, SUM(amount) AS s FROM t GROUP BY method ORDER BY SUM(amount) DESC LIMIT 5",
              "SELECT method, s FROM (SELECT method, SUM(amount) AS s FROM t GROUP BY method) d ORDER BY s DESC",
              "SELECT method, s FROM (SELECT method, s, ROW_NUMBER() OVER (ORDER BY s DESC) AS rn FROM (SELECT method, SUM(amount) AS s FROM t GROUP BY method) d) e ORDER BY rn"] {
        let b = execute(q, &c).unwrap();
        let m: String = (0..b.num_rows).map(|r| b.columns[0].data.get_str(r).unwrap().to_string()).collect();
        assert_eq!(m, "acbde", "{q}");
        assert_eq!(b.columns[1].data.get_str(0), Some("100000000000000000000"), "{q}");
    }
    let b = execute(
        "SELECT MIN(s) AS lo, MAX(s) AS hi FROM (SELECT method, SUM(amount) AS s FROM t GROUP BY method) d",
        &c,
    )
    .unwrap();
    assert_eq!(b.columns[0].data.get_str(0), Some("-99999999999999999999"));
    assert_eq!(b.columns[1].data.get_str(0), Some("100000000000000000000"));

    let rows = [
        ("a", Some("100000000000000000000")),
        ("a", Some("100000000000000000002")),
        ("b", Some("5")),
        ("c", Some("20")),
    ];
    let b = execute("SELECT method, AVG(amount) AS s FROM t GROUP BY method ORDER BY s DESC", &engine(true, &rows))
        .unwrap();
    let m: String = (0..b.num_rows).map(|r| b.columns[0].data.get_str(r).unwrap().to_string()).collect();
    assert_eq!(m, "acb");
    assert_eq!(b.columns[1].data.get_str(0), Some("100000000000000000001"));
}

/// Two decimal-text columns compare cell by cell as numbers, even where neither cell is wide.
#[test]
fn two_decimal_columns_compare_by_value() {
    let mut c = KqlContext::new();
    let col = |name: &str, vals: &[&str]| Column::str_col(name, vals.iter().map(|s| Some(s.to_string())).collect());
    c.register(
        "t",
        DataBlock::new(vec![
            col("method", &["x", "y", "z"]),
            col("a", &["5.50", "99999999999999999999.99", "20.50"]),
            col("b", &["20.50", "99999999999999999999.99", "5.50"]),
        ])
        .unwrap(),
    );
    // WHERE over the derived SUM columns (vectorised filter) and SELECT of the comparison (row evaluator)
    let b = execute(
        "SELECT method FROM (SELECT method, SUM(a) AS s, SUM(b) AS u FROM t GROUP BY method) d WHERE s < u",
        &c,
    )
    .unwrap();
    assert_eq!(b.num_rows, 1);
    assert_eq!(b.columns[0].data.get_str(0), Some("x"));
    let b = execute("SELECT method, s < u AS lt, s = u AS eq FROM (SELECT method, SUM(a) AS s, SUM(b) AS u FROM t GROUP BY method) d ORDER BY method", &c).unwrap();
    let got = cells(&b);
    assert!(
        same(
            &got,
            &[
                vec![Cell::Text("x".into()), Cell::Num(1.0), Cell::Num(0.0)],
                vec![Cell::Text("y".into()), Cell::Num(0.0), Cell::Num(1.0)],
                vec![Cell::Text("z".into()), Cell::Num(0.0), Cell::Num(0.0)],
            ]
        ),
        "{got:?}"
    );
    // base decimal columns, and the VARCHAR guard: digit-only text within a double's range stays lexical
    let b = execute("SELECT '5.50' < '20.50' AS a, '1.50' = '1.5' AS b, '5' < '20' AS c, 'banana' < 'cherry' AS d", &c)
        .unwrap();
    assert!(
        same(&cells(&b), &[vec![Cell::Num(1.0), Cell::Num(1.0), Cell::Num(0.0), Cell::Num(1.0)]]),
        "{:?}",
        cells(&b)
    );
}
