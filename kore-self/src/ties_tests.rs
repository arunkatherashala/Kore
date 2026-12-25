//! Tests of the tie checks and of identifier quoting (docs/TIES_R7.md).

use crate::ask::{csv_block, qi, schema_of};
use crate::reasoner::{plan_key, Reasoner, World};
use crate::reasoner_exit_tests::today;
use crate::ties::{run, TIE};
use kore_core::DataBlock;
use kore_sql::KqlContext;

fn load(tables: &[(&str, &str)]) -> (KqlContext, Vec<(String, DataBlock)>) {
    let mut ctx = KqlContext::new();
    let t: Vec<(String, DataBlock)> = tables.iter().map(|(n, c)| (n.to_string(), csv_block(c).unwrap())).collect();
    for (n, b) in &t { ctx.register(n, b.clone()); }
    (ctx, t)
}

fn ask_with(r: &Reasoner, tables: &[(&str, &str)], q: &str) -> Result<Vec<Vec<String>>, String> {
    let (ctx, t) = load(tables);
    let schemas: Vec<_> = t.iter().map(|(n, b)| schema_of(n, b)).collect();
    let blocks: Vec<DataBlock> = t.iter().map(|x| x.1.clone()).collect();
    let o = r.answer(q, &World::new(&schemas, &blocks)).map_err(|e| e.msg())?;
    run(&ctx, &|| t.clone(), &o).map(|b| crate::kore_query::block_to_rows(&b))
}

fn ask(tables: &[(&str, &str)], q: &str) -> Result<Vec<Vec<String>>, String> { ask_with(&Reasoner::new(today()), tables, q) }

fn tied(tables: &[(&str, &str)], q: &str) {
    let a = ask(tables, q);
    assert!(matches!(&a, Err(e) if e.starts_with(TIE)), "{q}: {a:?}");
}

const H: &str = "pickup_id,depot_id,material,pickup_date,volume,weight\n";

#[test]
fn c1_top_n_is_refused_only_when_the_cut_is_tied() {
    // totals: glass 30, paper 20, metal 20, wood 5
    let t = format!("{H}1,1,glass,2025-01-01,30,0.3\n2,1,paper,2025-01-02,20,0.1\n3,2,metal,2025-01-03,20,0.7\n4,2,wood,2025-01-04,5,0.9\n5,1,paper,2025-01-05,0,0.2\n");
    let p = [("pickups", t.as_str())];
    tied(&p, "top 2 materials by total volume");
    assert_eq!(ask(&p, "top 1 materials by total volume").unwrap().len(), 1);
    assert_eq!(ask(&p, "top 3 materials by total volume").unwrap().len(), 3, "a tie inside the top N does not matter");
    assert_eq!(ask(&p, "top 9 materials by total volume").unwrap().len(), 4, "fewer groups than N");
    tied(&p, "bottom 2 materials by total volume");
    assert_eq!(ask(&p, "bottom 1 materials by total volume").unwrap()[0][0], "wood");
    tied(&p, "top 2 materials by number of pickups");
    assert_eq!(ask(&p, "top 1 materials by number of pickups").unwrap()[0][0], "paper");
    // 0.1 + 0.2 and 0.3 are equal in exact arithmetic, not in binary
    tied(&p, "bottom 1 materials by total weight");
    // a tie only behind the filter
    tied(&p, "top 1 materials by number of pickups for depot_id 2");
}

#[test]
fn c1_a_missing_ranking_value_is_refused() {
    let t = format!("{H}1,1,glass,2025-01-01,30,1\n2,1,paper,2025-01-02,,1\n3,1,paper,2025-01-03,,1\n");
    tied(&[("pickups", &t)], "top 2 materials by total volume");
    assert_eq!(ask(&[("pickups", &t)], "top 1 materials by total volume").unwrap()[0][0], "glass");
}

#[test]
fn c2_c3_latest_is_refused_only_when_the_date_is_shared() {
    let t = format!("{H}1,1,glass,2025-01-01,30,1\n2,1,paper,2025-01-01,20,1\n3,2,glass,2025-03-03,7,1\n4,2,paper,2025-02-02,9,1\n");
    let p = [("pickups", t.as_str())];
    assert_eq!(ask(&p, "latest volume").unwrap(), vec![vec!["7".to_string()]]);
    tied(&p, "earliest volume");
    assert_eq!(ask(&p, "latest volume per material").unwrap().len(), 2);
    assert_eq!(ask(&p, "latest pickup per material").unwrap().len(), 2);
    tied(&p, "earliest volume for each depot_id");
    let u = format!("{t}5,2,paper,2025-03-03,7,1\n");
    let u = [("pickups", u.as_str())];
    tied(&u, "latest volume");
    assert_eq!(ask(&u, "highest volume").unwrap(), vec![vec!["30".to_string()]]);
    assert_eq!(ask(&u, "latest volume per material").unwrap().len(), 2);
    let n = format!("{t}6,3,metal,,7,1\n");
    tied(&[("pickups", &n)], "latest volume per material");
}

#[test]
fn a_tied_extreme_value_is_still_answered() {
    let t = format!("{H}1,1,glass,2025-01-01,30,1\n2,1,paper,2025-01-02,30,1\n");
    assert_eq!(ask(&[("pickups", &t)], "highest volume").unwrap(), vec![vec!["30".to_string()]]);
}

#[test]
fn c4_as_of_join_with_two_equal_quotes_is_refused() {
    let trades = "txn_id,symbol,txn_date,amount\n1,abc,2026-01-05,10\n2,xyz,2026-01-06,20\n";
    let prices = "symbol,price_date,close\nabc,2026-01-04,1.5\nxyz,2026-01-04,2.5\n";
    let q = "for each transaction show the close price at that time";
    assert_eq!(ask(&[("transactions", trades), ("prices", prices)], q).unwrap().len(), 2);
    let twice = format!("{prices}abc,2026-01-04,1.7\n");
    tied(&[("transactions", trades), ("prices", &twice)], q);
}

#[test]
fn c5_stored_sql_that_depends_on_row_order_is_refused() {
    let q = "biggest pickup";
    let stored = |sql: &str| {
        let mut r = Reasoner::new(today());
        r.plans.push((plan_key(q), sql.into(), 1));
        r
    };
    let one = format!("{H}1,1,glass,2025-01-01,30,1\n2,1,paper,2025-01-02,20,1\n");
    let two = format!("{one}3,1,wood,2025-01-03,30,1\n");
    let open = stored("SELECT material FROM pickups ORDER BY volume DESC LIMIT 1");
    assert_eq!(ask_with(&open, &[("pickups", &one)], q).unwrap()[0][0], "glass");
    assert!(ask_with(&open, &[("pickups", &two)], q).unwrap_err().starts_with(TIE));
    let ruled = stored("SELECT material FROM pickups ORDER BY volume DESC, pickup_id LIMIT 1");
    assert_eq!(ask_with(&ruled, &[("pickups", &two)], q).unwrap()[0][0], "glass", "the owner wrote the tie-break");
}

const NAMES: [&str; 15] = ["limit", "order", "group", "select", "from", "table", "where", "key", "index", "value", "date", "unit price", "größe", "od\"d", "end"];

#[test]
fn t4_every_name_survives_quoting_as_column_table_and_output() {
    assert_eq!(qi("od\"d"), "\"od\"\"d\"");
    for n in NAMES {
        let c = |name: &str, data| kore_core::Column { name: name.into(), data };
        let b = DataBlock::new(vec![
            c("kind", kore_core::ColumnData::Str(vec![Some("a".into()), Some("b".into()), Some("a".into())])),
            c(n, kore_core::ColumnData::Int64(vec![Some(1), Some(5), Some(2)])),
        ]).unwrap();
        for t in ["things", n] {
            let mut ctx = KqlContext::new();
            ctx.register(t, b.clone());
            let (x, s, t) = (qi(n), qi(&format!("sum_{n}")), qi(t));
            let sql = format!("SELECT kind, SUM({x}) AS {s} FROM {t} WHERE {x} > 0 GROUP BY kind ORDER BY {s} DESC, kind LIMIT 1");
            let out = kore_sql::execute(&sql, &ctx).unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert_eq!(crate::kore_query::block_to_rows(&out), vec![vec!["b".to_string(), "5".to_string()]], "{sql}");
            let sql = format!("SELECT {x}, COUNT(*) AS n FROM {t} t0 WHERE t0.{x} = 5 GROUP BY {x} ORDER BY {x}");
            let out = kore_sql::execute(&sql, &ctx).unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert_eq!(crate::kore_query::block_to_rows(&out), vec![vec!["5".to_string(), "1".to_string()]], "{sql}");
        }
    }
}

#[test]
fn t4_questions_on_a_keyword_column_are_answered() {
    let t = "card_id,tier,limit,rank\n1,gold,10,1\n2,gold,30,2\n3,basic,5,3\n";
    let p = [("cards", t)];
    assert_eq!(ask(&p, "total limit").unwrap(), vec![vec!["45".to_string()]]);
    let rows = ask(&p, "average limit by tier").unwrap();
    assert_eq!((rows.len(), rows[0][0].as_str()), (2, "basic"));
    assert_eq!(ask(&p, "top 1 tier by total limit").unwrap()[0][0], "gold");
}

/// A tie is final: it is neither the refusal that asks an LLM source nor an alias to learn.
#[test]
fn self_ask_data_refuses_a_tie_without_queueing_it() {
    const O: &str = "ties-tool";
    crate::safety::test_support::init();
    let dir = crate::safety::owner_dir(O).join("in");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("pickups.csv");
    std::fs::write(&f, format!("{H}1,1,glass,2025-01-01,30,1\n2,1,paper,2025-01-01,20,1\n")).unwrap();
    let tables = vec![("pickups".to_string(), f.to_string_lossy().into_owned())];
    let r = crate::reasoner::ReasonerProposer::load(O, today());
    let e = crate::ask::answer(O, "latest volume", &tables, None, &r).err().unwrap();
    assert!(e.starts_with(TIE) && !e.starts_with(crate::ask::REFUSAL), "{e}");
    let a = crate::ask::answer(O, "highest volume", &tables, None, &r).unwrap();
    assert_eq!((a.verify.as_str(), a.record.sql.as_str()), ("ok", a.sql.as_str()));
    assert!(crate::ask::answer(O, "top 1 depot_id by total volume", &tables, None, &crate::ask::TemplateProposer).is_ok());
    assert!(crate::ask::answer(O, "latest volume per depot_id", &tables, None, &crate::ask::TemplateProposer).err().unwrap().starts_with(TIE));
}
