//! docs/JOIN_SPEED.md: the row-id join chain (`set_no_join_chain`) and the typed key kernels (`set_no_typed_keys`)
//! give exactly the answer of the paths they replace (same rows, same order, same values), and on small tables the
//! answers DuckDB 1.4.3 gives on the same data (constants below; the DuckDB script is kept in the session scratchpad).
use kore_core::{Column, ColumnData, DataBlock};
use kore_sql::KqlContext;
use std::sync::Mutex;

/// The switches in `kore_sql::testing` are process-wide: tests that flip them run one at a time.
static LOCK: Mutex<()> = Mutex::new(());

fn rows(b: &DataBlock) -> Vec<String> {
    (0..b.num_rows)
        .map(|i| {
            b.columns
                .iter()
                .map(|c| match &c.data {
                    ColumnData::Int64(v) => format!("{:?}", v[i]),
                    ColumnData::Float64(v) => format!("f{:?}", v[i].map(f64::to_bits)),
                    ColumnData::Bool(v) => format!("{:?}", v[i]),
                    ColumnData::Str(v) => format!("{:?}", v[i]),
                    ColumnData::StrDict { codes, dict } => format!(
                        "{:?}",
                        if codes[i] == kore_core::DICT_NULL { None } else { Some(dict[codes[i] as usize].clone()) }
                    ),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

fn names(b: &DataBlock) -> Vec<String> {
    b.columns.iter().map(|c| c.name.clone()).collect()
}

fn dict_of(v: &[Option<String>]) -> ColumnData {
    let mut dict: Vec<String> = Vec::new();
    let codes = v
        .iter()
        .map(|x| match x {
            None => kore_core::DICT_NULL,
            Some(s) => match dict.iter().position(|d| d == s) {
                Some(p) => p as u32,
                None => {
                    dict.push(s.clone());
                    (dict.len() - 1) as u32
                }
            },
        })
        .collect();
    ColumnData::StrDict { codes, dict }
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

/// Fact table `f` (n rows) and dimensions with duplicate keys, NULL keys, keys missing on either side, plain and
/// dictionary text keys, and a second fact table `g` sharing names with `f` (name clashes in a self-join shape).
fn ctx(n: usize) -> KqlContext {
    let mut r = Lcg(20261209);
    let txt = |r: &mut Lcg, card: u64, nulls: u64| -> Option<String> {
        let x = r.next(card + nulls);
        if x >= card {
            None
        } else {
            Some(format!("k{x:03}"))
        }
    };
    let id: Vec<Option<i64>> = (0..n as i64).map(|i| if i % 97 == 5 { None } else { Some(i) }).collect();
    let k: Vec<Option<i64>> = (0..n)
        .map(|_| {
            let x = r.next(60);
            if x >= 55 {
                None
            } else {
                Some(x as i64)
            }
        })
        .collect();
    let s: Vec<Option<String>> = (0..n).map(|_| txt(&mut r, 300, 10)).collect();
    let d: Vec<Option<String>> = (0..n).map(|_| txt(&mut r, 40, 3)).collect();
    let v: Vec<Option<f64>> = (0..n).map(|i| if i % 13 == 0 { None } else { Some((i % 1000) as f64 * 0.25) }).collect();
    let q: Vec<Option<i64>> = (0..n).map(|i| Some((i % 7) as i64)).collect();
    let mut c = KqlContext::new();
    c.register(
        "f",
        DataBlock::new(vec![
            Column::int64("id", id.clone()),
            Column::int64("k", k),
            Column { name: "s".into(), data: ColumnData::Str(s.clone()) },
            Column { name: "d".into(), data: dict_of(&d) },
            Column { name: "v".into(), data: ColumnData::Float64(v) },
            Column::int64("q", q.clone()),
            Column { name: "sd".into(), data: dict_of(&s) },
        ])
        .unwrap(),
    );
    // g: every third id, its own s / q
    let gid: Vec<Option<i64>> = (0..n as i64).filter(|i| i % 3 == 0).map(Some).collect();
    let gs: Vec<Option<String>> = (0..gid.len()).map(|_| txt(&mut r, 300, 5)).collect();
    let gq: Vec<Option<i64>> = (0..gid.len()).map(|i| Some((i % 11) as i64)).collect();
    c.register(
        "g",
        DataBlock::new(vec![
            Column::int64("id", gid),
            Column { name: "s".into(), data: ColumnData::Str(gs) },
            Column::int64("q", gq),
        ])
        .unwrap(),
    );
    // dk: int key dimension with a duplicate key (7 twice), a NULL key and keys 50..70 (55.. never in f)
    let mut dk: Vec<Option<i64>> = (0..70).map(Some).collect();
    dk.push(Some(7));
    dk.push(None);
    let dkn: Vec<Option<String>> = (0..dk.len()).map(|i| Some(format!("grp{}", i % 4))).collect();
    c.register(
        "dk",
        DataBlock::new(vec![Column::int64("k", dk), Column { name: "grp".into(), data: ColumnData::Str(dkn) }])
            .unwrap(),
    );
    // ds: plain text dimension on s (k000..k249 plus a duplicate and keys not in f), band = dictionary text
    let mut dss: Vec<Option<String>> = (0..250).map(|i| Some(format!("k{i:03}"))).collect();
    dss.push(Some("k010".into()));
    dss.push(Some("zzz".into()));
    dss.push(None);
    let band: Vec<Option<String>> =
        (0..dss.len()).map(|i| if i % 17 == 3 { None } else { Some(format!("b{}", i % 9)) }).collect();
    c.register(
        "ds",
        DataBlock::new(vec![
            Column { name: "s".into(), data: ColumnData::Str(dss.clone()) },
            Column { name: "band".into(), data: dict_of(&band) },
        ])
        .unwrap(),
    );
    // dd: dictionary text dimension on d (k000..k029, k005 twice)
    let mut ddd: Vec<Option<String>> = (0..30).map(|i| Some(format!("k{i:03}"))).collect();
    ddd.push(Some("k005".into()));
    let lab: Vec<Option<String>> = (0..ddd.len()).map(|i| Some(format!("L{}", i % 5))).collect();
    c.register(
        "dd",
        DataBlock::new(vec![
            Column { name: "d".into(), data: dict_of(&ddd) },
            Column { name: "lab".into(), data: ColumnData::Str(lab) },
        ])
        .unwrap(),
    );
    c
}

const QUERIES: &[&str] = &[
    // q7 shape: two LEFT JOINs on text keys (dictionary probe vs dictionary build, plain vs plain)
    "SELECT y.lab, z.band, COUNT(*) AS n, SUM(f.q) AS sq, COUNT(y.lab) AS nl FROM f LEFT JOIN dd y ON f.d = y.d LEFT JOIN ds z ON f.s = z.s GROUP BY y.lab, z.band ORDER BY 1 NULLS FIRST, 2 NULLS FIRST",
    // dictionary probe against plain build, plain probe against dictionary build
    "SELECT z.band, COUNT(*) AS n FROM f LEFT JOIN ds z ON f.sd = z.s GROUP BY z.band ORDER BY 1 NULLS FIRST",
    "SELECT y.lab, COUNT(*) AS n, SUM(f.v) AS sv FROM f JOIN dd y ON f.d = y.d GROUP BY y.lab ORDER BY 1",
    // INNER and LEFT on BIGINT keys with a duplicate build key and a NULL key
    "SELECT a.grp, COUNT(*) AS n, SUM(f.q) AS sq FROM f JOIN dk a ON f.k = a.k GROUP BY a.grp ORDER BY 1",
    "SELECT a.grp, COUNT(*) AS n, COUNT(a.k) AS nk FROM f LEFT JOIN dk a ON f.k = a.k GROUP BY a.grp ORDER BY 1 NULLS FIRST",
    // anti shape and semi-shaped filters after a LEFT JOIN
    "SELECT COUNT(*) AS n, SUM(f.q) AS sq FROM f LEFT JOIN ds z ON f.s = z.s WHERE z.s IS NULL",
    "SELECT COUNT(*) AS n FROM f LEFT JOIN dk a ON f.k = a.k WHERE a.grp = 'grp3'",
    // chain whose second key comes from the joined table; INNER after LEFT
    "SELECT z.band, a.grp, COUNT(*) AS n FROM f LEFT JOIN g ON f.id = g.id JOIN ds z ON g.s = z.s LEFT JOIN dk a ON g.q = a.k GROUP BY z.band, a.grp ORDER BY 1 NULLS FIRST, 2 NULLS FIRST",
    // name clash (f.s / g.s, f.q / g.q), row output with ORDER BY a unique key
    "SELECT f.id, f.s, g.s AS gs, g.q AS gq, z.band FROM f LEFT JOIN g ON f.id = g.id LEFT JOIN ds z ON f.s = z.s WHERE f.id < 400 ORDER BY f.id",
    "SELECT f.id, f.d, y.lab FROM f JOIN dd y ON f.d = y.d WHERE f.id IS NOT NULL ORDER BY f.id DESC LIMIT 7",
    // derived tables on both sides (q5 shape) and a CASE over the right side
    "SELECT x.d, CASE WHEN y.s IS NULL THEN 'missing' WHEN y.s < 'k100' THEN 'low' ELSE 'high' END AS st, COUNT(*) AS n, SUM(x.q) AS sq FROM (SELECT id, d, q FROM f WHERE q > 2) x LEFT JOIN (SELECT id, s FROM g WHERE q < 6) y ON x.id = y.id GROUP BY 1, 2 ORDER BY 1 NULLS FIRST, 2",
    // only COUNT(*) over the join (no column of the join is read afterwards)
    "SELECT COUNT(*) AS n FROM f JOIN dd y ON f.d = y.d",
    "SELECT COUNT(*) AS n FROM f LEFT JOIN dk a ON f.k = a.k LEFT JOIN ds z ON f.s = z.s",
    // bare key names in ON, reversed sides in ON
    "SELECT COUNT(*) AS n, SUM(q) AS sq FROM f JOIN dk ON k = dk.k",
    "SELECT z.band, COUNT(*) AS n FROM f LEFT JOIN ds z ON z.s = f.s GROUP BY z.band ORDER BY 1 NULLS FIRST",
    // a plain projection of every row (no aggregation), text from both sides
    "SELECT f.id, z.band, y.lab FROM f LEFT JOIN ds z ON f.s = z.s LEFT JOIN dd y ON f.d = y.d ORDER BY f.id NULLS FIRST",
];

fn check(c: &KqlContext, sql: &str) {
    let run = |chain_off: bool, typed_off: bool| {
        kore_sql::testing::set_no_join_chain(chain_off);
        kore_sql::testing::set_no_typed_keys(typed_off);
        let b = c.query(sql).unwrap_or_else(|e| panic!("{sql} (chain_off={chain_off} typed_off={typed_off}): {e}"));
        (names(&b), rows(&b))
    };
    let old = run(true, true);
    for (a, b) in [(false, false), (false, true), (true, false)] {
        let got = run(a, b);
        assert_eq!(got.0, old.0, "column names: {sql} (chain_off={a} typed_off={b})");
        assert_eq!(got.1.len(), old.1.len(), "row count: {sql} (chain_off={a} typed_off={b})");
        assert_eq!(got.1, old.1, "rows: {sql} (chain_off={a} typed_off={b})");
    }
    kore_sql::testing::set_no_join_chain(false);
    kore_sql::testing::set_no_typed_keys(false);
}

#[test]
fn js_chain_and_typed_keys_match_old_paths() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 150k rows: parallel probe chunks, parallel gathers and dictionary gathers; 300 rows: the serial paths
    for n in [300usize, 150_000] {
        let c = ctx(n);
        let before = kore_sql::testing::join_chain_hits();
        for q in QUERIES {
            let h = kore_sql::testing::join_chain_hits();
            check(&c, q);
            println!("chain hits {} for {q}", kore_sql::testing::join_chain_hits() - h);
        }
        assert!(kore_sql::testing::join_chain_hits() > before, "the join chain ran (n={n})");
    }
}

#[test]
fn js_other_text_join_sites_match() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let c = ctx(120_000);
    // ON with an extra right-side filter (lazy join on a catalog table), implicit join on text keys, IN subquery
    for q in [
        "SELECT z.band, COUNT(*) AS n FROM f LEFT JOIN ds z ON f.s = z.s AND z.band <> 'b3' GROUP BY z.band ORDER BY 1 NULLS FIRST",
        "SELECT y.lab, COUNT(*) AS n FROM f JOIN dd y ON f.d = y.d AND y.lab <> 'L2' GROUP BY y.lab ORDER BY 1",
        "SELECT z.band, COUNT(*) AS n FROM f, ds z WHERE f.s = z.s GROUP BY z.band ORDER BY 1 NULLS FIRST",
        "SELECT COUNT(*) AS n FROM f WHERE f.d IN (SELECT d FROM dd WHERE lab = 'L1')",
    ] { check(&c, q); }
}

/// Small tables, answers from DuckDB 1.4.3 on the same rows (NULL placement stated explicitly).
fn small() -> KqlContext {
    let s = |v: &[Option<&str>]| -> Vec<Option<String>> { v.iter().map(|x| x.map(|y| y.to_string())).collect() };
    let mut c = KqlContext::new();
    c.register(
        "a",
        DataBlock::new(vec![
            Column::int64("id", vec![Some(1), Some(2), Some(3), Some(4), Some(5), None, Some(7)]),
            Column {
                name: "c".into(),
                data: dict_of(&s(&[Some("x"), Some("y"), None, Some("x"), Some("z"), Some("y"), Some("w")])),
            },
            Column {
                name: "t".into(),
                data: ColumnData::Str(s(&[Some("p"), Some("q"), Some("p"), None, Some("r"), Some("q"), Some("p")])),
            },
            Column::int64("v", vec![Some(10), Some(20), Some(30), Some(40), Some(50), Some(60), Some(70)]),
        ])
        .unwrap(),
    );
    c.register(
        "b",
        DataBlock::new(vec![
            Column { name: "c".into(), data: ColumnData::Str(s(&[Some("x"), Some("y"), Some("y"), Some("v"), None])) },
            Column::int64("w", vec![Some(1), Some(2), Some(3), Some(4), Some(5)]),
        ])
        .unwrap(),
    );
    c.register(
        "e",
        DataBlock::new(vec![
            Column { name: "t".into(), data: dict_of(&s(&[Some("p"), Some("r"), Some("s")])) },
            Column { name: "m".into(), data: ColumnData::Str(s(&[Some("P"), Some("R"), Some("S")])) },
            Column::int64("id", vec![Some(1), Some(5), Some(9)]),
        ])
        .unwrap(),
    );
    c
}

#[test]
fn js_small_tables_equal_duckdb() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let c = small();
    let cases: &[(&str, &[&str])] = &[
        ("SELECT a.id, b.w, e.m FROM a LEFT JOIN b ON a.c = b.c LEFT JOIN e ON a.t = e.t ORDER BY a.id NULLS FIRST, b.w NULLS FIRST",
         &["None|Some(2)|None", "None|Some(3)|None", "Some(1)|Some(1)|Some(\"P\")", "Some(2)|Some(2)|None", "Some(2)|Some(3)|None",
           "Some(3)|None|Some(\"P\")", "Some(4)|Some(1)|None", "Some(5)|None|Some(\"R\")", "Some(7)|None|Some(\"P\")"]),
        ("SELECT a.id, b.w FROM a JOIN b ON a.c = b.c ORDER BY a.id NULLS FIRST, b.w",
         &["None|Some(2)", "None|Some(3)", "Some(1)|Some(1)", "Some(2)|Some(2)", "Some(2)|Some(3)", "Some(4)|Some(1)"]),
        ("SELECT COUNT(*) AS n, SUM(a.v) AS s FROM a LEFT JOIN b ON a.c = b.c WHERE b.c IS NULL", &["Some(3)|Some(150)"]),
        ("SELECT e.m, COUNT(*) AS n, SUM(a.v) AS s FROM a LEFT JOIN e ON a.id = e.id GROUP BY e.m ORDER BY 1 NULLS FIRST",
         &["None|Some(5)|Some(220)", "Some(\"P\")|Some(1)|Some(10)", "Some(\"R\")|Some(1)|Some(50)"]),
        ("SELECT a.id, e.m, b.w FROM a JOIN e ON a.t = e.t LEFT JOIN b ON a.c = b.c ORDER BY a.id",
         &["Some(1)|Some(\"P\")|Some(1)", "Some(3)|Some(\"P\")|None", "Some(5)|Some(\"R\")|None", "Some(7)|Some(\"P\")|None"]),
    ];
    for (sql, want) in cases {
        for off in [false, true] {
            kore_sql::testing::set_no_join_chain(off);
            kore_sql::testing::set_no_typed_keys(off);
            let got = rows(&c.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}")));
            assert_eq!(got, want.iter().map(|s| s.to_string()).collect::<Vec<_>>(), "{sql} (old path={off})");
        }
    }
    kore_sql::testing::set_no_join_chain(false);
    kore_sql::testing::set_no_typed_keys(false);
}
