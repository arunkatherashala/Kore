//! Exit tests pre-registered in docs/REASONER.md (temp data root, temp data only).

use crate::ask::{self, SqlProposer, TemplateProposer};
use crate::reasoner::{days_from_civil, rows_equal, ymd, Reasoner, ReasonerProposer};
use serde_json::json;

const TODAY: (i64, u32, u32) = (2026, 6, 15);

pub(crate) fn today() -> i64 { days_from_civil(TODAY.0, TODAY.1, TODAY.2) }

pub(crate) fn accounts_csv() -> String {
    let mut s = String::from("account_id,name,region,tier,opened_date,credit_limit\n");
    let base = days_from_civil(2024, 1, 1);
    for id in 1..=12i64 {
        s.push_str(&format!("{id},acct{id:02},{},{},{},{}\n", ["east", "west", "north", "south"][(id % 4) as usize], ["gold", "silver", "bronze"][(id % 3) as usize], ymd(base + 41 * id), 1000 * (id % 5 + 1)));
    }
    s
}

pub(crate) fn transactions_csv() -> String {
    let mut s = String::from("txn_id,account_id,symbol,txn_date,amount,txn_type,channel\n");
    let base = days_from_civil(2025, 7, 1);
    for i in 1..=240i64 {
        s.push_str(&format!("{i},{},{},{},{},{},{}\n", (i * 7) % 12 + 1, ["abc", "xyz", "qrs"][(i % 3) as usize], ymd(base + (i * 11) % 350), (i * 37) % 500 + 5,
            ["deposit", "withdrawal", "fee", "transfer"][(i % 4) as usize], ["web", "branch", "mobile"][((i / 4) % 3) as usize]));
    }
    s
}

pub(crate) fn prices_csv() -> String {
    let mut s = String::from("symbol,price_date,close,volume\n");
    let base = days_from_civil(2026, 4, 1);
    for (si, sym) in ["abc", "xyz", "qrs"].iter().enumerate() {
        for d in 0..61i64 {
            let si = si as i64;
            s.push_str(&format!("{sym},{},{},{}\n", ymd(base + d), 100.0 + ((d * 13 + si * 29) % 50) as f64 + 0.5, 1000 + (d * 71 + si * 17) % 900));
        }
    }
    s
}

#[cfg(test)]
fn setup(owner: &str) -> Vec<(String, String)> {
    crate::safety::test_support::init();
    let dir = crate::safety::owner_dir(owner).join("reasoner_in");
    std::fs::create_dir_all(&dir).unwrap();
    let mut out = Vec::new();
    for (n, body) in [("accounts", accounts_csv()), ("transactions", transactions_csv()), ("prices", prices_csv())] {
        let p = dir.join(format!("{n}.csv"));
        std::fs::write(&p, body).unwrap();
        out.push((n.to_string(), p.to_string_lossy().into_owned()));
    }
    out
}

fn hand(sql: &str) -> Vec<Vec<String>> {
    let mut ctx = kore_sql::KqlContext::new();
    ctx.register("accounts", ask::csv_block(&accounts_csv()).unwrap());
    ctx.register("transactions", ask::csv_block(&transactions_csv()).unwrap());
    ctx.register("prices", ask::csv_block(&prices_csv()).unwrap());
    crate::kore_query::block_to_rows(&kore_sql::execute(sql, &ctx).unwrap_or_else(|e| panic!("{sql}: {e}")))
}

pub(crate) const R: &str = "REFUSE";

pub(crate) const QS: [(&str, &str); 60] = [
    ("what is the total amount of all transactions", "SELECT SUM(amount) FROM transactions"),
    ("how many transactions are there", "SELECT COUNT(*) FROM transactions"),
    ("average amount per transaction type", "SELECT txn_type, AVG(amount) FROM transactions GROUP BY txn_type"),
    ("total amount by channel", "SELECT channel, SUM(amount) FROM transactions GROUP BY channel"),
    ("number of transactions by channel", "SELECT channel, COUNT(*) FROM transactions GROUP BY channel"),
    ("maximum amount", "SELECT MAX(amount) FROM transactions"),
    ("smallest transaction amount", "SELECT MIN(amount) FROM transactions"),
    ("mean amount for deposits", "SELECT AVG(amount) FROM transactions WHERE txn_type = 'deposit'"),
    ("count of withdrawals", "SELECT COUNT(*) FROM transactions WHERE txn_type = 'withdrawal'"),
    ("total fee amount", "SELECT SUM(amount) FROM transactions WHERE txn_type = 'fee'"),
    ("total amount of mobile transactions", "SELECT SUM(amount) FROM transactions WHERE channel = 'mobile'"),
    ("how many web deposits", "SELECT COUNT(*) FROM transactions WHERE channel = 'web' AND txn_type = 'deposit'"),
    ("total amount by type and channel", "SELECT txn_type, channel, SUM(amount) FROM transactions GROUP BY txn_type, channel"),
    ("number of distinct accounts in transactions", "SELECT COUNT(DISTINCT account_id) FROM transactions"),
    ("total amount in 2025", "SELECT SUM(amount) FROM transactions WHERE txn_date LIKE '2025%'"),
    ("total amount between 2026-01-01 and 2026-03-31", "SELECT SUM(amount) FROM transactions WHERE txn_date BETWEEN '2026-01-01' AND '2026-03-31'"),
    ("how many transactions last month", "SELECT COUNT(*) FROM transactions WHERE txn_date >= '2026-05-01' AND txn_date < '2026-06-01'"),
    ("total amount this year", "SELECT SUM(amount) FROM transactions WHERE txn_date >= '2026-01-01'"),
    ("count of transactions in the last 30 days", "SELECT COUNT(*) FROM transactions WHERE txn_date >= '2026-05-16' AND txn_date <= '2026-06-15'"),
    ("total amount by month", "SELECT SUBSTR(txn_date, 1, 7), SUM(amount) FROM transactions GROUP BY SUBSTR(txn_date, 1, 7)"),
    ("how many transactions have amount greater than 400", "SELECT COUNT(*) FROM transactions WHERE amount > 400"),
    ("total amount where amount is less than 50", "SELECT SUM(amount) FROM transactions WHERE amount < 50"),
    ("top 5 accounts by total amount", "SELECT account_id, SUM(amount) AS s FROM transactions GROUP BY account_id ORDER BY s DESC, account_id LIMIT 5"),
    ("top 3 transaction types by count", "SELECT txn_type, COUNT(*) AS c FROM transactions GROUP BY txn_type ORDER BY c DESC, txn_type LIMIT 3"),
    ("latest transaction per account", "SELECT t.* FROM transactions t JOIN (SELECT account_id AS a, MAX(txn_date) AS d FROM transactions GROUP BY account_id) m ON t.account_id = m.a AND t.txn_date = m.d"),
    ("most recent amount for each account", "SELECT t.account_id, t.amount, t.txn_date FROM transactions t JOIN (SELECT account_id AS a, MAX(txn_date) AS d FROM transactions GROUP BY account_id) m ON t.account_id = m.a AND t.txn_date = m.d"),
    ("total ammount by chanel", "SELECT channel, SUM(amount) FROM transactions GROUP BY channel"),
    ("highest amount per channel", "SELECT channel, MAX(amount) FROM transactions GROUP BY channel"),
    ("total amount for account 5", "SELECT SUM(amount) FROM transactions WHERE account_id = 5"),
    ("number of transactions for accounts 1, 2 and 3", "SELECT COUNT(*) FROM transactions WHERE account_id IN (1, 2, 3)"),
    ("total amount for deposits and transfers", "SELECT SUM(amount) FROM transactions WHERE txn_type IN ('deposit', 'transfer')"),
    ("how many distinct channels", "SELECT COUNT(DISTINCT channel) FROM transactions"),
    ("list the distinct transaction types", "SELECT DISTINCT txn_type FROM transactions"),
    ("total amount by region", "SELECT a.region, SUM(t.amount) FROM transactions t JOIN accounts a ON t.account_id = a.account_id GROUP BY a.region"),
    ("number of transactions by tier", "SELECT a.tier, COUNT(*) FROM transactions t JOIN accounts a ON t.account_id = a.account_id GROUP BY a.tier"),
    ("total amount for gold accounts", "SELECT SUM(t.amount) FROM transactions t JOIN accounts a ON t.account_id = a.account_id WHERE a.tier = 'gold'"),
    ("average amount by region for deposits", "SELECT a.region, AVG(t.amount) FROM transactions t JOIN accounts a ON t.account_id = a.account_id WHERE t.txn_type = 'deposit' GROUP BY a.region"),
    ("top 2 regions by total amount", "SELECT a.region, SUM(t.amount) AS s FROM transactions t JOIN accounts a ON t.account_id = a.account_id GROUP BY a.region ORDER BY s DESC, a.region LIMIT 2"),
    ("how many accounts", "SELECT COUNT(*) FROM accounts"),
    ("number of accounts by region", "SELECT region, COUNT(*) FROM accounts GROUP BY region"),
    ("average credit limit by tier", "SELECT tier, AVG(credit_limit) FROM accounts GROUP BY tier"),
    ("total credit limit for east accounts", "SELECT SUM(credit_limit) FROM accounts WHERE region = 'east'"),
    ("how many accounts opened in 2024", "SELECT COUNT(*) FROM accounts WHERE opened_date BETWEEN '2024-01-01' AND '2024-12-31'"),
    ("most recently opened account", "SELECT * FROM accounts WHERE opened_date = (SELECT MAX(opened_date) FROM accounts)"),
    ("max credit limit per region", "SELECT region, MAX(credit_limit) FROM accounts GROUP BY region"),
    ("average close price per symbol", "SELECT symbol, AVG(close) FROM prices GROUP BY symbol"),
    ("latest close for each symbol", "SELECT p.symbol, p.close, p.price_date FROM prices p JOIN (SELECT symbol AS s, MAX(price_date) AS d FROM prices GROUP BY symbol) m ON p.symbol = m.s AND p.price_date = m.d"),
    ("total volume by symbol", "SELECT symbol, SUM(volume) FROM prices GROUP BY symbol"),
    ("highest close for abc", "SELECT MAX(close) FROM prices WHERE symbol = 'abc'"),
    ("average volume in may 2026", "SELECT AVG(volume) FROM prices WHERE price_date >= '2026-05-01' AND price_date < '2026-06-01'"),
    ("top 1 symbol by total volume", "SELECT symbol, SUM(volume) AS v FROM prices GROUP BY symbol ORDER BY v DESC, symbol LIMIT 1"),
    ("how many price rows", "SELECT COUNT(*) FROM prices"),
    ("for each transaction show the close price at that time", "SELECT t.txn_id, t.txn_date, t.symbol, p.close FROM transactions t JOIN prices p ON t.symbol = p.symbol AND p.price_date <= t.txn_date QUALIFY ROW_NUMBER() OVER (PARTITION BY t.txn_id ORDER BY p.price_date DESC) = 1"),
    ("transaction amount with the close as of the transaction date", "SELECT t.txn_id, t.txn_date, t.symbol, t.amount, p.close FROM transactions t JOIN prices p ON t.symbol = p.symbol AND p.price_date <= t.txn_date QUALIFY ROW_NUMBER() OVER (PARTITION BY t.txn_id ORDER BY p.price_date DESC) = 1"),
    ("total amount by symbol", "SELECT symbol, SUM(amount) FROM transactions GROUP BY symbol"),
    ("total by region", R),
    ("average date", R),
    ("latest per symbol", R),
    ("how many symbols", R),
    ("what is the weather", R),
];

/// (correct, wrong, refused, lines)
fn score(owner: &str, tables: &[(String, String)], p: &dyn SqlProposer) -> (usize, usize, usize, Vec<String>) {
    let (mut ok, mut wrong, mut refused, mut lines) = (0, 0, 0, Vec::new());
    for (i, (q, exp)) in QS.iter().enumerate() {
        match ask::answer(owner, q, tables, None, p) {
            Err(e) => {
                refused += 1;
                lines.push(format!("{:02} REFUSED {q}: {e}", i + 1));
            }
            Ok(a) => {
                let got = crate::kore_query::block_to_rows(&a.block);
                if *exp != R && rows_equal(&got, &hand(exp)) {
                    ok += 1;
                } else {
                    wrong += 1;
                    lines.push(format!("{:02} WRONG {q}: {} rows={}", i + 1, a.sql, got.len()));
                }
            }
        }
    }
    (ok, wrong, refused, lines)
}

#[test]
fn reasoner_exit_e1_e2_e4_sixty_questions() {
    const OWNER: &str = "reasoner-exit-60";
    let tables = setup(OWNER);
    let rp = ReasonerProposer::new(Reasoner::new(today()));
    let (ok, wrong, refused, lines) = score(OWNER, &tables, &rp);
    let (tok, twrong, trefused, _) = score(OWNER, &tables, &TemplateProposer);
    eprintln!("REASONER_SCORE correct={ok}/60 wrong={wrong} refused={refused}; TEMPLATE_SCORE correct={tok}/60 wrong={twrong} refused={trefused}");
    for l in &lines { eprintln!("  {l}"); }
    assert_eq!(wrong, 0, "{lines:#?}");
    assert!(ok >= 48, "{ok}/60: {lines:#?}");
}

const LEARN: [(&str, &str, &str, &str); 10] = [
    ("total spend by channel", "SELECT channel, SUM(amount) FROM transactions GROUP BY channel", "total spend by type", "SELECT txn_type, SUM(amount) FROM transactions GROUP BY txn_type"),
    ("how many clients", "SELECT COUNT(*) FROM accounts", "number of clients by region", "SELECT region, COUNT(*) FROM accounts GROUP BY region"),
    ("average cap by tier", "SELECT tier, AVG(credit_limit) FROM accounts GROUP BY tier", "total cap by region", "SELECT region, SUM(credit_limit) FROM accounts GROUP BY region"),
    ("biggest amount per channel", "SELECT channel, MAX(amount) FROM transactions GROUP BY channel", "biggest close per symbol", "SELECT symbol, MAX(close) FROM prices GROUP BY symbol"),
    ("total payments in 2025", "SELECT SUM(amount) FROM transactions WHERE txn_date LIKE '2025%'", "total payments for account 5", "SELECT SUM(amount) FROM transactions WHERE account_id = 5"),
    ("average close per ticker", "SELECT symbol, AVG(close) FROM prices GROUP BY symbol", "total volume per ticker", "SELECT symbol, SUM(volume) FROM prices GROUP BY symbol"),
    ("how many accounts per segment", "SELECT tier, COUNT(*) FROM accounts GROUP BY tier", "average credit limit per segment", "SELECT tier, AVG(credit_limit) FROM accounts GROUP BY tier"),
    ("number of transactions per kind", "SELECT txn_type, COUNT(*) FROM transactions GROUP BY txn_type", "total amount per kind", "SELECT txn_type, SUM(amount) FROM transactions GROUP BY txn_type"),
    ("number of accounts per area", "SELECT region, COUNT(*) FROM accounts GROUP BY region", "total credit limit per area", "SELECT region, SUM(credit_limit) FROM accounts GROUP BY region"),
    ("total amount per medium", "SELECT channel, SUM(amount) FROM transactions GROUP BY channel", "number of transactions by medium", "SELECT channel, COUNT(*) FROM transactions GROUP BY channel"),
];

fn events(owner: &str) -> usize {
    let mut log = crate::log_tools::open(owner).unwrap();
    let evs: Vec<crate::versioned::EventRow> = log.open_latest().rows();
    evs.len()
}

#[test]
fn reasoner_exit_e3_learning_from_one_example_each() {
    const OWNER: &str = "reasoner-exit-learn";
    let tables = setup(OWNER);
    let t = today();
    let mut learned = 0;
    for (ex, ex_sql, q, exp) in LEARN {
        let p = ReasonerProposer::load(OWNER, t);
        assert!(ask::answer(OWNER, q, &tables, None, &p).is_err(), "{q} must be refused before learning");
        let before = events(OWNER);
        let l = crate::reasoner::learn(OWNER, ex, &tables, ex_sql, t).unwrap_or_else(|e| panic!("{ex}: {e}"));
        assert_eq!(l["learned"], true, "{ex}: {l}");
        assert_eq!(events(OWNER), before + 1, "learning is logged");
        let p = ReasonerProposer::load(OWNER, t);
        let a = ask::answer(OWNER, q, &tables, None, &p).unwrap_or_else(|e| panic!("{q} after learning: {e}"));
        assert!(rows_equal(&crate::kore_query::block_to_rows(&a.block), &hand(exp)), "{q}: {}", a.sql);
        assert!(a.explain.is_some());
        learned += 1;
    }
    eprintln!("REASONER_LEARN {learned}/10");
    // the stores are .kore files
    let dir = crate::safety::owner_dir(OWNER).join("reasoner");
    assert!(dir.join("aliases.kore").exists() && dir.join("plans.kore").exists());
    // a wrong confirmation demotes the alias: refused again
    let c = crate::reasoner::confirm(OWNER, "total spend by type", &tables, false, t).unwrap();
    assert_eq!(c["confirmed"], false, "{c}");
    let p = ReasonerProposer::load(OWNER, t);
    assert!(ask::answer(OWNER, "total spend by type", &tables, None, &p).is_err());
}

#[test]
fn reasoner_tool_teach_confirm_and_explain() {
    const OWNER: &str = "reasoner-exit-tool";
    let tables = setup(OWNER);
    let tj: Vec<serde_json::Value> = tables.iter().map(|(n, p)| json!({"name": n, "path": p})).collect();
    let r = crate::log_tools::handle("self_ask_data", &json!({"question": "average cost by channel", "tables": tj}), OWNER).unwrap();
    assert_eq!(r["isError"], true, "{r}");
    assert!(r.to_string().contains("unknown word 'cost'"), "{r}");
    let r = crate::log_tools::handle("self_ask_data", &json!({"question": "total cost by type", "learn": true,
        "sql": "SELECT txn_type, SUM(amount) FROM transactions GROUP BY txn_type", "tables": tj}), OWNER).unwrap();
    assert!(r.to_string().contains("\\\"learned\\\":true"), "{r}");
    let r = crate::log_tools::handle("self_ask_data", &json!({"question": "average cost by channel", "confirm": true, "tables": tj}), OWNER).unwrap();
    let out: serde_json::Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap_or_else(|_| panic!("{r}"));
    assert_eq!(out["proposer"], "reasoner");
    assert_eq!(out["verify"], "ok", "{out}");
    assert_eq!(out["plan"]["shape"], "aggregate_by", "{out}");
    assert_eq!(out["confirm"]["confirmed"], true, "{out}");
}
