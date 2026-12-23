//! Blind head-to-head export (docs/H2H.md). Run once:
//! `cargo test h2h_export -- --ignored --nocapture`. Writes only under C:/Users/skathera/kw/h2h.
//! in/ holds what an answering agent may see; gold/ must never be reachable from in/.

use crate::reasoner_exit_tests as ex;
use crate::taskm::data;
use std::fs;
use std::path::Path;

const ROOT: &str = "C:/Users/skathera/kw/h2h";
const TEMPLATE: &str = "{SCHEMA}\n\nQuestion: {QUESTION}\n\nReturn one SQL query (standard SQL, DuckDB dialect) that answers the question, or the single word UNANSWERABLE if the schema cannot answer it. No explanation.\n";
const README: &str = "Task: for each row of questions.tsv (id, set, question, schema) build the prompt from prompt.txt, using schemas/<schema>.sql as {SCHEMA} and the question text as {QUESTION}, and answer it one shot: no tools, no retries, no execution. Write out/<system>_answers.tsv with two tab-separated columns per question: id, then either one SQL query on a single line or the single word UNANSWERABLE.\n";

fn parse(csv: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let mut l = csv.lines();
    let h = l.next().unwrap().split(',').map(String::from).collect();
    (h, l.filter(|x| !x.is_empty()).map(|x| x.split(',').map(String::from).collect()).collect())
}

fn ty(rows: &[Vec<String>], c: usize) -> &'static str {
    if rows.iter().all(|r| r[c].parse::<i64>().is_ok()) { "BIGINT" } else if rows.iter().all(|r| r[c].parse::<f64>().is_ok()) { "DOUBLE" } else { "VARCHAR" }
}

/// (ddl for one table, sample inserts)
fn table_sql(name: &str, csv: &str) -> (String, String) {
    let (h, rows) = parse(csv);
    let tys: Vec<&str> = (0..h.len()).map(|c| ty(&rows, c)).collect();
    let cols: Vec<String> = h.iter().zip(&tys).map(|(c, t)| format!("  {c} {t}")).collect();
    let ddl = format!("CREATE TABLE {name} (\n{}\n);\n", cols.join(",\n"));
    let mut ins = String::new();
    for r in rows.iter().take(3) {
        let v: Vec<String> = r.iter().zip(&tys).map(|(x, t)| if *t == "VARCHAR" { format!("'{x}'") } else { x.clone() }).collect();
        ins.push_str(&format!("INSERT INTO {name} VALUES ({});\n", v.join(", ")));
    }
    (ddl, ins)
}

fn write(p: &str, s: &str) {
    let p = Path::new(p);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}

#[test]
#[ignore]
fn h2h_export() {
    // (schema name, [(table, csv)])
    let mut schemas: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for si in data::TEST2 {
        let s = &data::SCHEMAS[si];
        schemas.push((s.name.to_string(), vec![(s.fact.to_string(), s.fact_csv()), (s.dim.to_string(), s.dim_csv())]));
    }
    schemas.push(("fin60".into(), vec![("accounts".into(), ex::accounts_csv()), ("transactions".into(), ex::transactions_csv()), ("prices".into(), ex::prices_csv())]));
    for (name, tabs) in &schemas {
        let mut text = String::new();
        if name == "fin60" { text.push_str("-- reference date for relative dates (today): 2026-06-15\n"); }
        let mut full = String::new();
        for (t, csv) in tabs {
            let (ddl, ins) = table_sql(t, csv);
            text.push_str(&format!("{ddl}{ins}\n"));
            full.push_str(&ddl);
            write(&format!("{ROOT}/gold/tables/{name}/{t}.csv"), csv);
        }
        write(&format!("{ROOT}/in/schemas/{name}.sql"), &text);
        write(&format!("{ROOT}/gold/tables/{name}/_ddl.sql"), &full);
    }
    // (set, schema, question, gold)
    let mut all: Vec<(&str, String, String, String)> = Vec::new();
    for (k, si) in data::TEST2.iter().enumerate() {
        for q in data::questions(*si) { all.push((if k == 0 { "S7" } else { "S8" }, data::SCHEMAS[*si].name.to_string(), q.text, q.sql)); }
    }
    for (q, g) in ex::QS.iter() { all.push(("SIXTY", "fin60".into(), q.to_string(), g.to_string())); }
    assert_eq!(all.len(), 300);
    // fixed-seed shuffle (LCG Fisher-Yates)
    let mut st: u64 = 20261223;
    for i in (1..all.len()).rev() {
        st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        all.swap(i, ((st >> 33) as usize) % (i + 1));
    }
    let (mut qs, mut gs) = (String::from("id\tset\tquestion\tschema\n"), String::from("id\tgold\n"));
    for (i, (set, sch, q, g)) in all.iter().enumerate() {
        let id = format!("q{:04}", i + 1);
        assert!(!q.contains('\t') && !g.contains('\t') && !g.contains('\n'));
        qs.push_str(&format!("{id}\t{set}\t{q}\t{sch}\n"));
        gs.push_str(&format!("{id}\t{g}\n"));
    }
    write(&format!("{ROOT}/in/questions.tsv"), &qs);
    write(&format!("{ROOT}/gold/gold.tsv"), &gs);
    write(&format!("{ROOT}/in/prompt.txt"), TEMPLATE);
    write(&format!("{ROOT}/in/README.txt"), README);
}
