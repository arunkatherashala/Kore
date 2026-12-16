//! Exit tests pre-registered in docs/ASK_DATA.md (temp data root, temp data only).

use crate::ask::{self, TemplateProposer};
use crate::versioned::EventRow;
use serde_json::json;


fn sales_csv() -> String {
    let regions = ["east", "west", "north", "south"];
    let products = ["alpha", "beta", "gamma"];
    let mut s = String::from("region,product,customer,sale_date,amount\n");
    for i in 0..60usize {
        let (m, d) = if i < 31 { (1, i + 1) } else { (2, i - 30) };
        let amount = ((i * 37) % 100) as f64 + 0.25 * (i % 4) as f64;
        s.push_str(&format!("{},{},c{:02},2026-{:02}-{:02},{}\n", regions[i % 4], products[i % 3], i % 8, m, d, amount));
    }
    s
}

fn setup(owner: &str) -> std::path::PathBuf {
    crate::safety::test_support::init();
    let dir = crate::safety::owner_dir(owner).join("ask_data_in");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("sales.csv");
    std::fs::write(&p, sales_csv()).unwrap();
    p
}

fn events(owner: &str) -> usize {
    let mut log = crate::log_tools::open(owner).unwrap();
    let evs: Vec<EventRow> = log.open_latest().rows();
    evs.len()
}

const CASES: [(&str, &str); 10] = [
    ("total amount by region", "SELECT region, SUM(amount) AS s FROM sales GROUP BY region ORDER BY region"),
    ("top 3 customers by amount", "SELECT customer, SUM(amount) AS s FROM sales GROUP BY customer ORDER BY s DESC, customer LIMIT 3"),
    ("total amount between 2026-01-10 and 2026-02-05", "SELECT SUM(amount) FROM sales WHERE sale_date BETWEEN '2026-01-10' AND '2026-02-05'"),
    ("how many rows between 2026-01-01 and 2026-01-31", "SELECT COUNT(*) FROM sales WHERE sale_date BETWEEN '2026-01-01' AND '2026-01-31'"),
    ("latest amount per customer", "SELECT customer, amount, sale_date FROM sales WHERE sale_date IN (SELECT MAX(sale_date) FROM sales GROUP BY customer) ORDER BY customer"),
    ("how many distinct customers are there", "SELECT COUNT(DISTINCT customer) FROM sales"),
    ("average amount by product", "SELECT product, AVG(amount) FROM sales GROUP BY product ORDER BY product"),
    ("count by region", "SELECT region, COUNT(*) FROM sales GROUP BY region ORDER BY region"),
    ("what is the total amount", "SELECT SUM(amount) FROM sales"),
    ("maximum amount per product", "SELECT product, MAX(amount) FROM sales GROUP BY product ORDER BY product"),
];

#[test]
fn ask_exit_i_ii_templates_match_hand_sql_and_replay() {
    const OWNER: &str = "ask-exit-i";
    let p = setup(OWNER);
    let tables = vec![("sales".to_string(), p.to_string_lossy().into_owned())];
    let block = ask::csv_block(&sales_csv()).unwrap();
    for (q, hand) in CASES {
        let a = ask::answer(OWNER, q, &tables, None, &TemplateProposer).unwrap_or_else(|e| panic!("{q}: {e}"));
        assert_eq!(a.proposer, "template");
        let mut ctx = kore_sql::KqlContext::new();
        ctx.register("sales", block.clone());
        let h = kore_sql::execute(hand, &ctx).unwrap_or_else(|e| panic!("{hand}: {e}"));
        assert_eq!(crate::kore_query::block_to_rows(&a.block), crate::kore_query::block_to_rows(&h), "{q} / {}", a.sql);
        assert_eq!(a.record.result_hash, kore_sql::evidence::result_hash(&h, a.record.ordered), "{q}");
        // (ii)
        assert_eq!(a.verify, "ok", "{q}");
        let eh = ask::evidence_hash(&a.record);
        assert_eq!(ask::replay(OWNER, &a.record).unwrap(), eh, "{q}");
    }
}

#[test]
fn ask_tool_stores_event_and_evidence_file_replays() {
    const OWNER: &str = "ask-exit-tool";
    let p = setup(OWNER);
    let before = events(OWNER);
    let args = json!({ "question": "total amount by region", "tables": [{ "name": "sales", "path": p.to_string_lossy() }] });
    let r = crate::log_tools::handle("self_ask_data", &args, OWNER).unwrap();
    let out: serde_json::Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap_or_else(|_| panic!("{r}"));
    assert_eq!(out["verify"], "ok", "{out}");
    assert_eq!(out["row_count"], 4);
    assert_eq!(events(OWNER), before + 1);
    let rec = kore_sql::evidence::load(std::path::Path::new(out["evidence_file"].as_str().unwrap())).unwrap();
    assert_eq!(ask::replay(OWNER, &rec).unwrap(), out["evidence_hash"].as_str().unwrap());
    // caller SQL path
    let args = json!({ "question": "anything", "sql": "SELECT COUNT(*) AS n FROM sales", "tables": [{ "name": "sales", "path": p.to_string_lossy() }] });
    let r = crate::log_tools::handle("self_ask_data", &args, OWNER).unwrap();
    assert!(r["content"][0]["text"].as_str().unwrap().contains("\"proposer\":\"caller\""), "{r}");
    // non-read-only SQL refused
    let args = json!({ "question": "x", "sql": "DROP TABLE sales", "tables": [{ "name": "sales", "path": p.to_string_lossy() }] });
    let r = crate::log_tools::handle("self_ask_data", &args, OWNER).unwrap();
    assert_eq!(r["isError"], true, "{r}");
}

#[test]
fn ask_exit_iii_unknown_question_refused() {
    const OWNER: &str = "ask-exit-iii";
    let p = setup(OWNER);
    let before = events(OWNER);
    for q in ["why do customers like alpha", "total colour by region", "top customers by amount", "tell me something"] {
        let args = json!({ "question": q, "tables": [{ "name": "sales", "path": p.to_string_lossy() }] });
        let r = crate::log_tools::handle("self_ask_data", &args, OWNER).unwrap();
        assert_eq!(r["isError"], true, "{q}: {r}");
        assert!(r.to_string().contains(ask::REFUSAL), "{q}: {r}");
    }
    assert_eq!(events(OWNER), before, "a refusal must not store anything");
}

#[test]
fn ask_exit_iv_unsafe_path_refused() {
    const OWNER: &str = "ask-exit-iv";
    setup(OWNER);
    let outside = tempfile::tempdir().unwrap();
    let p = outside.path().join("sales.csv");
    std::fs::write(&p, sales_csv()).unwrap();
    for path in [p.to_string_lossy().into_owned(), "../../sales.csv".to_string()] {
        let e = ask::answer(OWNER, "total amount", &[("sales".into(), path.clone())], None, &TemplateProposer).err().unwrap_or_default();
        assert!(e.contains("Rejected path") || e.contains("cannot read"), "{path}: {e}");
    }
}
