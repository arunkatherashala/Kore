# KORE Engine — Complete User Guide

> **A columnar SQL engine in Rust, and `kore-self`, a local store with SQL over a being's own versioned log (the owner directory holds the being's log).**  
> Engine benchmark results are documented on branch `master-kore-engine`.

---

## Table of Contents

1. [Quick Start — First Query in 30 Seconds](#1-quick-start)
2. [Loading Data](#2-loading-data)
3. [SELECT Queries](#3-select-queries)
4. [Aggregation Functions](#4-aggregation-functions)
5. [Window Functions](#5-window-functions)
6. [Date & Time Functions](#6-date--time-functions)
7. [String Functions](#7-string-functions)
8. [Math Functions](#8-math-functions)
9. [JOINs](#9-joins)
10. [Subqueries & CTEs](#10-subqueries--ctes)
11. [DML — INSERT / UPDATE / DELETE / MERGE](#11-dml)
12. [Meta Queries — SHOW / DESCRIBE / EXPLAIN](#12-meta-queries)
13. [kore-self — AI Twin & MCP Tools](#13-kore-self--mcp-tools)
14. [Distributed Queries](#14-distributed-queries)
15. [Python Integration](#15-python-integration)
16. [Rust Embedding](#16-rust-embedding)
17. [Benchmarking](#17-benchmarking)
18. [FAQ & Troubleshooting](#18-faq)

---

## 1. Quick Start

### Build
```bash
git clone https://github.com/arunkatherashala/Kore
cd Kore
cargo build --release
```

### Your First Query
```bash
# Run TPC-H benchmark (generates 7.8M rows, runs 17 queries)
cargo run --release -p kore-tpch
```

### Run kore-self (AI Twin + MCP server)
```bash
cargo run --release -p kore-self -- arun
```

### SQL in 30 seconds (via Python)
```python
import subprocess, json

KORE = "./target/release/kore-self.exe"  # or kore-self on Linux/Mac

def kore_query(sql):
    init = json.dumps({"jsonrpc":"2.0","id":1,"method":"initialize",
                       "params":{"protocolVersion":"2024-11-05","capabilities":{},
                                 "clientInfo":{"name":"demo","version":"1"}}})
    msg  = json.dumps({"jsonrpc":"2.0","id":2,"method":"tools/call",
                       "params":{"name":"self_query","arguments":{"sql":sql}}})
    p = subprocess.run([KORE,"arun"], input=(init+"\n"+msg+"\n").encode(),
                       capture_output=True, timeout=15)
    for line in p.stdout.decode().split("\n"):
        try:
            r = json.loads(line)
            if r.get("id") == 2:
                return r["result"]["content"][0]["text"]
        except: pass

# No need to load any table — works out of the box
print(kore_query("SELECT 1 + 1 AS result"))
print(kore_query("SELECT NOW() AS today"))
```

---

## 2. Loading Data

### COPY FROM (recommended — fastest path)
```sql
-- CSV (auto-detects header, comma delimiter)
COPY lineitem FROM '/path/to/tpch_lineitem.csv';

-- TSV
COPY logs FROM '/path/to/logs.tsv' WITH (DELIMITER '\t');

-- CSV without header
COPY raw FROM '/path/to/data.csv' WITH (HEADER FALSE);

-- Parquet
COPY orders FROM '/path/to/orders.parquet';

-- Native .kore binary (fastest re-load)
COPY snapshot FROM '/path/to/data.kore';
```

### LOAD TABLE (alias of COPY)
```sql
LOAD TABLE sales FROM 'sales.parquet';
LOAD TABLE customers FROM 'customers.csv';
```

### CREATE TABLE AS SELECT
```sql
CREATE TABLE summary AS
  SELECT l_returnflag, SUM(l_quantity) AS total_qty
  FROM lineitem
  GROUP BY l_returnflag;
```

### INSERT INTO
```sql
-- From SELECT
INSERT INTO archive SELECT * FROM orders WHERE order_year < 2020;

-- From VALUES
INSERT INTO lookup VALUES (1, 'A', 'Active'), (2, 'B', 'Inactive');
```

### Inline VALUES table
```sql
-- Use VALUES directly in FROM
SELECT *
FROM (VALUES (1, 'Alice', 95.0), (2, 'Bob', 87.5), (3, 'Carol', 92.0))
         AS students(id, name, score)
ORDER BY score DESC;
```

---

## 3. SELECT Queries

### Basic SELECT
```sql
-- All rows
SELECT * FROM customers;

-- Specific columns
SELECT customer_id, name, email FROM customers;

-- No table (expressions, constants, functions)
SELECT 1 + 1 AS two;
SELECT NOW() AS today;
SELECT UPPER('hello kore') AS greeting;
SELECT PI() AS pi, SQRT(2) AS sqrt2;
```

### WHERE Clause
```sql
SELECT * FROM orders WHERE total > 1000;
SELECT * FROM orders WHERE status = 'shipped' AND total > 500;
SELECT * FROM orders WHERE status IN ('shipped', 'delivered');
SELECT * FROM orders WHERE name LIKE 'A%';
SELECT * FROM orders WHERE amount BETWEEN 100 AND 500;
SELECT * FROM orders WHERE notes IS NULL;
SELECT * FROM orders WHERE notes IS NOT NULL;
```

### ORDER BY
```sql
-- Standard sort
SELECT * FROM orders ORDER BY total DESC;

-- Multi-column sort
SELECT * FROM orders ORDER BY status ASC, total DESC;

-- NULLS FIRST / NULLS LAST (standard SQL)
SELECT * FROM orders ORDER BY delivered_at DESC NULLS LAST;
SELECT * FROM orders ORDER BY priority ASC NULLS FIRST;
```

### LIMIT + OFFSET (pagination)
```sql
-- First 10 rows
SELECT * FROM orders ORDER BY id LIMIT 10;

-- Page 3 (rows 21–30)
SELECT * FROM orders ORDER BY id LIMIT 10 OFFSET 20;

-- Standard SQL syntax
SELECT * FROM orders ORDER BY id FETCH FIRST 10 ROWS ONLY;
SELECT * FROM orders ORDER BY id FETCH FIRST 10 ROWS ONLY OFFSET 20;
```

### SELECT DISTINCT
```sql
SELECT DISTINCT status FROM orders;
SELECT DISTINCT country, region FROM customers;
```

### CASE WHEN
```sql
SELECT order_id,
  CASE
    WHEN total > 10000 THEN 'premium'
    WHEN total > 1000  THEN 'standard'
    ELSE 'small'
  END AS tier
FROM orders;
```

### QUALIFY (filter on window function results)
```sql
-- Keep only the most recent order per customer
SELECT customer_id, order_id, order_date
FROM orders
QUALIFY ROW_NUMBER() OVER (PARTITION BY customer_id ORDER BY order_date DESC) = 1;

-- Keep top-3 products by revenue per category
SELECT category, product, revenue
FROM sales
QUALIFY RANK() OVER (PARTITION BY category ORDER BY revenue DESC) <= 3;
```

---

## 4. Aggregation Functions

### Basic Aggregates
```sql
SELECT
  COUNT(*)                AS total_rows,
  COUNT(DISTINCT user_id) AS unique_users,
  SUM(amount)             AS total_amount,
  AVG(amount)             AS avg_amount,
  MIN(amount)             AS min_amount,
  MAX(amount)             AS max_amount
FROM transactions;
```

### GROUP BY + HAVING
```sql
SELECT
  category,
  COUNT(*) AS cnt,
  SUM(revenue) AS total
FROM sales
GROUP BY category
HAVING SUM(revenue) > 10000
ORDER BY total DESC;
```

### GROUP BY ROLLUP (subtotals + grand total)
```sql
SELECT
  country,
  city,
  SUM(revenue) AS revenue
FROM sales
GROUP BY ROLLUP(country, city);
-- Produces: (country, city), (country, NULL), (NULL, NULL)
```

### GROUP BY CUBE (all combinations)
```sql
SELECT region, product, SUM(sales)
FROM data
GROUP BY CUBE(region, product);
```

### Statistical Aggregates
```sql
SELECT
  department,
  AVG(salary)               AS avg_salary,
  STDDEV(salary)            AS salary_stddev,
  VARIANCE(salary)          AS salary_variance,
  MEDIAN(salary)            AS salary_median,
  PERCENTILE_CONT(0.25) WITHIN GROUP (ORDER BY salary) AS p25,
  PERCENTILE_CONT(0.75) WITHIN GROUP (ORDER BY salary) AS p75,
  PERCENTILE_CONT(0.95) WITHIN GROUP (ORDER BY salary) AS p95
FROM employees
GROUP BY department;
```

### String Aggregation
```sql
-- Concatenate values in a group
SELECT
  department,
  STRING_AGG(name, ', ') AS employee_names
FROM employees
GROUP BY department;

-- GROUP_CONCAT (MySQL-style)
SELECT category, GROUP_CONCAT(product) AS products
FROM inventory
GROUP BY category;
```

### ARRAY_AGG
```sql
SELECT department, ARRAY_AGG(salary) AS all_salaries
FROM employees
GROUP BY department;
```

---

## 5. Window Functions

### ROW_NUMBER, RANK, DENSE_RANK
```sql
SELECT
  name,
  department,
  salary,
  ROW_NUMBER() OVER (PARTITION BY department ORDER BY salary DESC) AS rn,
  RANK()        OVER (PARTITION BY department ORDER BY salary DESC) AS rank,
  DENSE_RANK()  OVER (PARTITION BY department ORDER BY salary DESC) AS dense_rank
FROM employees;
```

### PERCENT_RANK, CUME_DIST
```sql
SELECT
  name,
  salary,
  PERCENT_RANK() OVER (ORDER BY salary) AS pct_rank,  -- 0.0 to 1.0
  CUME_DIST()    OVER (ORDER BY salary) AS cume_dist  -- fraction of rows ≤ current
FROM employees;
```

### LAG, LEAD (access adjacent rows)
```sql
SELECT
  order_date,
  revenue,
  LAG(revenue,  1) OVER (ORDER BY order_date) AS prev_day_revenue,
  LEAD(revenue, 1) OVER (ORDER BY order_date) AS next_day_revenue,
  revenue - LAG(revenue, 1) OVER (ORDER BY order_date) AS day_over_day_change
FROM daily_sales;
```

### FIRST_VALUE, LAST_VALUE
```sql
SELECT
  name,
  salary,
  FIRST_VALUE(salary) OVER (PARTITION BY department ORDER BY salary DESC) AS max_in_dept,
  LAST_VALUE(salary)  OVER (PARTITION BY department ORDER BY salary)       AS min_in_dept
FROM employees;
```

### Running Aggregates (ROWS/RANGE frames)
```sql
SELECT
  order_date,
  amount,
  SUM(amount) OVER (
    ORDER BY order_date
    ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW
  ) AS running_total,
  AVG(amount) OVER (
    ORDER BY order_date
    ROWS BETWEEN 6 PRECEDING AND CURRENT ROW
  ) AS rolling_7day_avg
FROM daily_orders;
```

### NTILE (bucketing)
```sql
SELECT name, salary,
  NTILE(4) OVER (ORDER BY salary) AS quartile
FROM employees;
-- 1=bottom 25%, 4=top 25%
```

---

## 6. Date & Time Functions

### Extraction
```sql
SELECT
  order_date,
  YEAR(order_date)             AS yr,
  MONTH(order_date)            AS mo,
  DAY(order_date)              AS dy,
  QUARTER(order_date)          AS qtr,
  EXTRACT(year  FROM order_date) AS year_std,
  EXTRACT(month FROM order_date) AS month_std
FROM orders;
```

### Truncation
```sql
SELECT
  DATE_TRUNC('year',    order_date) AS year_start,
  DATE_TRUNC('quarter', order_date) AS quarter_start,
  DATE_TRUNC('month',   order_date) AS month_start
FROM orders;
```

### Arithmetic
```sql
SELECT
  ship_date,
  DATEADD('day',   7,  ship_date) AS due_date,
  DATEADD('month', 1,  ship_date) AS next_month,
  DATEDIFF('day',  order_date, ship_date) AS days_to_ship,
  NOW()                           AS current_timestamp
FROM shipments;
```

### Formatting
```sql
SELECT STRFTIME('%Y-%m', order_date) AS year_month FROM orders;
SELECT STRFTIME('%d/%m/%Y', order_date) AS formatted FROM orders;
```

---

## 7. String Functions

```sql
SELECT
  UPPER(name)                           AS upper_name,
  LOWER(email)                          AS lower_email,
  TRIM(notes)                           AS clean_notes,
  LTRIM(code)                           AS ltrim_code,
  RTRIM(code)                           AS rtrim_code,
  LENGTH(description)                   AS desc_len,
  LEFT(name, 3)                         AS name_prefix,
  RIGHT(postal_code, 3)                 AS pc_suffix,
  SUBSTRING(phone, 1, 3)                AS area_code,
  REPLACE(email, '@old.com', '@new.com') AS new_email,
  CONCAT(first_name, ' ', last_name)    AS full_name,
  REVERSE(code)                         AS rev_code,
  REPEAT('*', 5)                        AS stars,
  LPAD(id, 6, '0')                      AS padded_id,
  RPAD(name, 20, '.')                   AS padded_name,
  INITCAP(city)                         AS proper_city,
  CHARINDEX('@', email)                 AS at_position,
  SPLIT_PART(email, '@', 2)             AS email_domain,
  ASCII(LEFT(name,1))                   AS first_char_code,
  CHR(65)                               AS letter_A,
  SPACE(3)                              AS three_spaces
FROM contacts;
```

---

## 8. Math Functions

```sql
SELECT
  ABS(-42)            AS absolute,
  ROUND(3.14159, 2)   AS rounded,
  FLOOR(3.7)          AS floored,
  CEIL(3.2)           AS ceiling,
  TRUNCATE(3.987, 1)  AS truncated,   -- 3.9
  SQRT(16)            AS sq_root,
  POWER(2, 10)        AS two_to_ten,
  MOD(17, 5)          AS remainder,
  SIGN(-3.14)         AS sign_val,    -- -1
  LOG(2.718)          AS natural_log,
  LOG10(100)          AS log_base10,
  LOG2(1024)          AS log_base2,
  EXP(1)              AS e,
  PI()                AS pi_val,
  SIN(PI()/2)         AS sine_90,
  COS(0)              AS cosine_0,
  DEGREES(PI())       AS pi_in_deg,   -- 180
  RADIANS(180)        AS deg_in_rad,
  CBRT(27)            AS cube_root,
  GREATEST(1, 5, 3)   AS greatest,
  LEAST(1, 5, 3)      AS least,
  RAND()              AS random_val
FROM dual;
```

---

## 9. JOINs

### INNER JOIN
```sql
SELECT o.order_id, c.name, o.total
FROM orders o
INNER JOIN customers c ON o.customer_id = c.id
WHERE o.total > 1000;
```

### LEFT JOIN
```sql
-- All orders, with customer name (NULL if no match)
SELECT o.order_id, c.name, o.total
FROM orders o
LEFT JOIN customers c ON o.customer_id = c.id;
```

### Multiple JOINs (up to 6 tables)
```sql
SELECT
  o.order_id,
  c.name     AS customer,
  p.name     AS product,
  s.name     AS supplier,
  n.n_name   AS nation,
  r.r_name   AS region
FROM orders o
JOIN customers  c ON o.custkey    = c.custkey
JOIN lineitem   l ON o.orderkey   = l.orderkey
JOIN part       p ON l.partkey    = p.partkey
JOIN supplier   s ON l.suppkey    = s.suppkey
JOIN nation     n ON s.nationkey  = n.nationkey
JOIN region     r ON n.regionkey  = r.regionkey
LIMIT 10;
```

### FULL OUTER JOIN
```sql
SELECT COALESCE(a.id, b.id) AS id, a.val AS left_val, b.val AS right_val
FROM table_a a
FULL OUTER JOIN table_b b ON a.id = b.id;
```

---

## 10. Subqueries & CTEs

### Scalar Subquery
```sql
SELECT name, salary,
  salary - (SELECT AVG(salary) FROM employees) AS vs_avg
FROM employees;
```

### IN Subquery
```sql
SELECT * FROM orders
WHERE customer_id IN (
  SELECT id FROM customers WHERE country = 'USA'
);
```

### EXISTS
```sql
SELECT * FROM customers c
WHERE EXISTS (
  SELECT 1 FROM orders o
  WHERE o.customer_id = c.id AND o.total > 5000
);
```

### Correlated Subquery (auto-decorrelated — O(n) not O(n²))
```sql
-- Orders above average for their category
SELECT product, category, price
FROM products p
WHERE price > (
  SELECT AVG(price) FROM products p2 WHERE p2.category = p.category
);
```

### FROM Subquery
```sql
SELECT dept, avg_sal
FROM (
  SELECT department AS dept, AVG(salary) AS avg_sal
  FROM employees
  GROUP BY department
) dept_avgs
WHERE avg_sal > 80000;
```

### CTE (WITH clause)
```sql
WITH high_value AS (
  SELECT customer_id, SUM(total) AS lifetime_value
  FROM orders
  GROUP BY customer_id
  HAVING SUM(total) > 10000
),
ranked AS (
  SELECT *, RANK() OVER (ORDER BY lifetime_value DESC) AS rank
  FROM high_value
)
SELECT * FROM ranked WHERE rank <= 10;
```

### UNION / INTERSECT / EXCEPT
```sql
-- All customers who ordered this year OR last year
SELECT customer_id FROM orders WHERE YEAR(order_date) = 2026
UNION
SELECT customer_id FROM orders WHERE YEAR(order_date) = 2025;

-- Customers who ordered BOTH this year AND last year
SELECT customer_id FROM orders WHERE YEAR(order_date) = 2026
INTERSECT
SELECT customer_id FROM orders WHERE YEAR(order_date) = 2025;

-- Customers who ordered this year but NOT last year
SELECT customer_id FROM orders WHERE YEAR(order_date) = 2026
EXCEPT
SELECT customer_id FROM orders WHERE YEAR(order_date) = 2025;
```

---

## 11. DML

### UPDATE
```sql
UPDATE orders SET status = 'archived' WHERE order_date < '2020-01-01';
UPDATE products SET price = price * 1.1 WHERE category = 'electronics';
```

### DELETE
```sql
DELETE FROM orders WHERE status = 'cancelled';
DELETE FROM sessions WHERE created_at < '2025-01-01';
```

### MERGE (UPSERT)
```sql
-- Update existing rows, insert new ones
MERGE INTO customers
USING customer_updates src ON customers.id = src.id
WHEN MATCHED     THEN UPDATE SET email = src.email, name = src.name
WHEN NOT MATCHED THEN INSERT VALUES (src.id, src.name, src.email);
```

---

## 12. Meta Queries

```sql
-- List all loaded tables
SHOW TABLES;

-- Show columns and types for a table
DESCRIBE lineitem;
SHOW COLUMNS FROM orders;

-- Explain a query plan
EXPLAIN SELECT COUNT(*) FROM lineitem GROUP BY l_returnflag;
```

**Sample DESCRIBE output:**
```
column_name         data_type   rows
------------------  ----------  -------
l_orderkey          BIGINT      6000000
l_partkey           BIGINT      6000000
l_suppkey           BIGINT      6000000
l_linenumber        BIGINT      6000000
l_quantity          DOUBLE      6000000
l_extendedprice     DOUBLE      6000000
l_shipdate          VARCHAR     6000000
```

---

## 13. kore-self — MCP Tools

`kore-self` is a local memory store with SQL over it, served over MCP (stdio), an optional local HTTP API and an optional local TCP JSON-RPC daemon.

**Target positioning (the only claim):** A local, deterministic, append-only journal of how your recorded beliefs, habits and decisions change. Every change cites the events that caused it. You can query any past version with SQL. Its explanations can be ablation-tested, and its predictions are scored against outcomes.

**Status (milestone M0):** the versioned log is built (milestone M1; see README, "Versioned self: quick start"), without automatic learning or prediction. Today it is a memory store with SQL, simple word-frequency counters and an unvalidated keyword-to-choice predictor. No accuracy number is claimed.

**`mcp.json` / `claude_desktop_config.json`:**
```json
{
  "mcpServers": {
    "kore-self": {
      "command": "/path/to/kore-self",
      "args": ["arun"]
    }
  }
}
```

### Tools

Generated from the tool registry with `kore-self --tool-table`. A test (`docs_match_registry`) fails if this table or the README table differs from the registry.

<!-- tools:begin -->
| Tool | Description |
|---|---|
| `self_ingest` | Store a memory (content, kind, importance) |
| `self_memory_rebuild` | Rebuild memory rows from the versioned log's ingest events (recovery after a load failure, docs/MEMORY_SAFETY.md) |
| `self_research_claim` | Store a source-grounded research claim; evidence, source, confidence, and status are mandatory |
| `self_plan_problem` | Create a verification-gated life plan: understand, research, hypothesize, test, conclude |
| `self_plan_verify_step` | Advance the active life-plan step only when verification evidence is supplied |
| `self_recall` | Search memories by keyword relevance |
| `self_reason` | Retrieve evidence from your memory and return confidence, uncertainty, and a next action |
| `self_context` | Build a plain-text context block from your memories and keyword-count profile, to paste into any LLM |
| `self_stats` | Memory count, kinds breakdown, analysis counters, profile summary, disk usage |
| `self_world_events` | Query events recorded in the world model, filtered by actor |
| `self_world_causality` | Query the causal chain of recorded events starting from an event ID |
| `self_observe_outcome` | Record an action outcome to learn from experience |
| `self_update_belief` | Update confidence in a belief based on evidence |
| `self_learning_accuracy` | Show prediction accuracy, learning cycles, and belief confidence drift (simple counters over recorded outcomes) |
| `self_identity` | Keyword-count profile: top values, thinking-style counters, tracked beliefs |
| `self_belief` | Track a belief |
| `self_dream` | Word-frequency and trend analysis over all memories: repeated topics, early-versus-late shifts, clusters, time patterns |
| `self_shadow` | Passive usage report: tool usage counts, implicit interests, knowledge gaps |
| `self_patterns` | Patterns found by the word-frequency analysis (self_dream) |
| `self_predict` | Keyword-to-choice count predictor: given a context, returns the most frequent past choice |
| `self_contradictions` | List recorded belief changes (moments when a decision or belief was reversed) |
| `self_decisions` | Learned keyword-to-choice counts from your decision memories |
| `self_query` | Run KQL (KORE SQL) on your memories: DISTINCT, CTEs, window functions, joins, CASE WHEN, HAVING, UNION ALL |
| `self_dml` | INSERT INTO / UPDATE / DELETE FROM / CREATE TABLE AS SELECT against named in-session tables |
| `self_save` | Save memories to a native .kore file inside your data directory ([data root]/[owner]/) |
| `self_load` | Load a .kore file from your data directory ([data root]/[owner]/) into a named table for self_query |
| `self_distributed_query` | Run SQL with the Rayon-parallel engine |
| `self_context_sync` | Write a generated copilot-instructions.md (from your memories and profile) into your data directory (default context/copilot-instructions.md) |
| `self_brief` | Template-based briefing: recent work, tracked goals, observed patterns, suggestions |
| `self_pushback` | Decision pushback (does NOT push to GitHub or any remote): compares a decision you describe with your own recorded past decisions, beliefs and keyword-choice counts and lists matches |
| `self_remind` | Set a reminder that is listed in self_brief, mark one done, or list all |
| `self_goals` | Show tracked goals with importance levels |
| `self_read_source` | Read-only: list kore-self's own source files, tool names and line counts |
| `self_plan_feature` | Read-only text suggestion: compares topics in your memories with existing tools and suggests a feature |
| `self_tables` | List SQL tables in this session: memories plus tables created via self_dml or loaded via self_load |
| `self_describe` | Show the schema of a SQL table: columns, types, sample values, row count |
| `self_metrics` | Engine status: tables loaded, total rows, memory count, SQL capabilities |
| `self_version` | Version, tool count and pointer to the engine benchmark documentation |
| `self_sql_explain` | Run SQL and get a short template-based description of the result shape |
| `self_event_add` | Append a dated event to the versioned log (idempotent: the same source, time and text is stored once) |
| `self_belief_revise` | Record a new revision of a belief, habit or decision, citing the events that caused it (caused_by) |
| `self_belief_history` | Show every revision of a key in order, with the cited events expanded (time, source, text) and the supersedes chain |
| `self_sql` | Run one read-only SELECT/WITH over a snapshot of your versioned log (latest, or as_of_version / as_of_time) |
| `self_versions` | List the commits of the versioned log: version, recorded_at, cumulative row counts, short hash |
| `self_diff` | Show the rows added between two versions of the versioned log (v1 exclusive, v2 inclusive) |
| `self_verify` | Recompute every checksum and the hash chain of the versioned log from disk; reports OK or the exact failure and file |
| `self_migrate_v1` | Import beliefs from the pre-log identity state as author=legacy revisions marked unsupported (no causes are invented) |
| `self_ingest_folder` | Read .md and .txt files under an allow-listed folder and store one dated note event per file (idempotent, redacted before storing) |
| `self_ingest_csv` | Import events from a CSV file inside an allow-listed folder; rows without a parseable occurred_at are rejected and counted, never dated now |
| `self_ingest_kore` | Import events from a .kore file written by self_export (idempotent, validated, redacted again before storing) |
| `self_forget` | Permanently remove events from every version of the log, the one documented exception to append-only; requires confirm true |
| `self_export` | Write all events to a CSV or .kore file under the exports folder of your data directory |
| `self_learn` | Derive habits, topic change points and explicit stance statements from the event log with deterministic rules; each derived revision is authored by a rule and cites its events (idempotent, incremental) |
| `self_explain` | Show one revision with the events it cites (the provenance); rev_id may be a unique prefix of at least 8 characters |
| `self_evolve_rules` | Propose a neighbouring set of learner parameters, backtest it on the past of the log (rolling origin) against the current set and a trivial baseline, and promote it only if it wins; every promotion or rejection is logged with its scores |
| `self_ledger_snapshot` | Record frequency-baseline predictions (action in context within the next 7 days) for each habit with enough data, using only events before the window start; one row per habit and window, never scored here |
| `self_ledger_outcome` | Attach an outcome (yes or no) to a stored prediction, optionally citing the event that shows it; no score is computed |
| `self_tag_rules_check` | Read-only: show how your hand-edited tag_rules.txt (keyword rules for topics, actions and contexts in free-text events) matches the log: events and days matched per rule, hits dropped by the negation guard, day-level occasions, and a sample of events no rule matched |
| `predict_make` | Forecast the next choice in a context with the baseline predictors (uniform, frequency, last-choice, recency, context-count), using only events dated at or before made_at, and write the forecasts to the ledger before any outcome exists |
| `predict_resolve` | Attach the choice that actually happened to the forecasts of a question (or one forecast by pred_id) |
| `predict_score` | Read-only scoring report of resolved forecasts: Brier score, log loss, accuracy, calibration bins and ECE with bootstrap 95% intervals per predictor, paired comparison against each baseline, forecasts excluded for breaking the time order, pending counts and logged refusals |
| `self_recall_v2` | Ranked recall over the versioned event log: BM25 keyword relevance plus a recency boost (half-life) and importance, optional kind filter (event kind or tag, so self_ingest kinds like benchmark work) |
| `self_recall_v3` | Meaning-based recall over the versioned event log without an external model: BM25 plus cosine over our own embeddings (E1 hashed char n-gram and word features; E2 mean-pooled hidden states of the local tiny LLM when its pinned weights file is present) plus recency and importance |
| `self_ask_data` | Answer a question over local .kore / Parquet / CSV tables (paths inside an allowed root) with SQL run under verify=all and evidence=on; stores question, SQL, result summary, verify status and evidence hash as an event |
| `self_round_predict` | Record a prediction for an engine round before its outcome: what will happen on a target and the confidence (0..1) that the round wins |
| `self_round_outcome` | Record the outcome of an engine round on a target (won true/false) |
| `self_round_score` | Read-only score of resolved round predictions: hit rate and Brier score, with pending count and each resolved row |
| `self_round_open` | Record that an engine round started, with its mode (B brain-led, C control) and an optional goal text; one open per round |
| `self_round_close` | Record that an opened round ended: whether a follow-up fix was needed, when all tests and guard were green, abandoned or not, actual failing targets, and plan steps offered/accepted |
| `self_proof_report` | Read-only: compute the BRAIN_PROOF metrics M1-M7 from the log (Brier, world_predict top-3 recall, rework and time-to-green by mode, plan acceptance, lesson recall, wrong confident answers); a metric without enough data says insufficient data |
| `being_run` | Hard limits come from controller.txt, a file only the owner writes by hand (caps on live rules, building blocks, search candidates, steps and energy per run; missing or unparseable file = the run is refused); a KILL file in the owner directory stops the loop within one step; every refusal is audited |
| `being_status` | Read-only: the being's steps, budget, per-domain selections and reward per energy, its last decisions with their reasons, and a check that every decision can be re-derived from the log |
| `being_explain` | Read-only: for one decision event, show why the domain was chosen (counts, mean reward per energy, exploration bonus and score of every alternative), the events it cited as evidence, the outcome, and a replay that re-derives the choice from the log |
| `being_rules` | Read-only: the rules the being has discovered by search over its own logged examples (author-defined grammar): form, signature, training and held-out support, the cited example events, how often each was used, and a check that each rule is re-derived from the log alone |
| `being_run_v2` | Opt-in World v2 run (many task families with hidden rules, feedback noise and drift; see docs/world_v2.md) |
| `being_observe` | Read-only behaviour report of the World v2 being, built only from its log: choices per task type and strategy over windows of steps, reported rewards, the being's own estimated regret, rules accepted/used/retired with their evidence, experiments and what they decided, lookahead plans, model changes, controller refusals and stops (kill switch) |
| `being_status_v2` | State of the World v2 being folded from its log, with a replay check of every decision and rule |
| `chat_say` | Say something to the being and get its reply |
| `chat_history` | Read-only: the last messages of a conversation (yours, the being's replies and tool results), from the log |
| `chat_pending` | Read-only: tool calls the thinker proposed that need your approval (listed under L3 in autonomy_policy.txt) and that you have not decided yet |
| `chat_approve` | Approve or reject one pending tool call by id (from chat_pending) |
| `self_fact_record` | Record a claim that cites events of your versioned log, optionally with a read-only SQL check (its engine result hash is stored) and an expires_at |
| `self_fact_check` | Check a claim against the log: verified only if the log passes self_verify, every cited event exists and an attached SQL check reproduces its recorded result hash |
| `self_plan_next` | Ordered next steps built only from the log (failed tests, claims that no longer verify, open work: decisions, open/todo items, 'Open work:' text), ranked by goal relevance, importance and recency; goals are context, internal loop decisions are listed apart |
| `self_work_done` | Close an open work item: append an outcome event tagged done:<event_id> (optionally citing an evidence event), so self_plan_next stops planning it |
| `self_research_due` | Recorded claims that need a re-check: expires_at passed, or a cited event changed or is gone |
| `self_aru_write` | ARU code writer: turn contradicted numeric facts of the log ('fact: key = n', latest value tagged evidence:<event_id>) into regression cases in a <name>_aru.kore table run by the kore-self test harness |
| `self_action_propose_next` | Propose actions from the plan (self_plan_next): steps whose source event holds 'action: <kind> key=value' become that kind, others open_work_item |
| `self_action_list` | Read-only list of the action queue (replayed from the log): kind, params, rationale, confidence, risk, status, result and the event trail |
| `self_action_approve` | Approve a proposed action (by = who approves; being, thinker, self and policy are refused) |
| `self_action_reject` | Reject a proposed action (recorded with reason); lowers the proposal pattern's Beta prior, and a pattern below 0.25 is not proposed again |
| `self_action_run` | Run an approved action with a time budget (default 600 s, max 3600); captures exit code and summary, resolves its round prediction, updates the belief action_success:<kind> and adds a KG edge |
| `self_train_export` | Export the verified examples of a corpus from the log as a typed .kore table with counts: ask_data answers with verify ok and a stored evidence file (sql); passing *_aru cases and lessons that cite evidence (code); confirmed Reasoner answers whose gold SQL runs in KORE (reasoner) |
| `self_train_propose` | Propose a train_model action when at least N (default 500) verified examples are new since the last promoted model; the round prediction is recorded first |
| `self_model_list` | Read-only list of the self-trained model registry: name, corpus, sha256, size, parent, data counts, metrics, status (promoted, rejected, rolled_back) and which row is current |
| `self_model_rollback` | Roll back the current promoted model of a corpus: its row becomes rolled_back and the previous promoted row (hash re-checked against the registry) becomes current again |
| `self_patch_propose` | Propose a bounded patch of one of 5 template types (doc_section, probe_row, tune_constant, aru_case, alias_row): validated against its schema, saved as a unified diff plus a metadata event, applied only inside an allow-listed sandbox worktree, tested with the run_tests action path and left pending (a failing test restores the file) |
| `self_patch_list` | List patches with status (proposed, applied, pending, failed_reverted, accepted), file hashes, diff file and test summary |
| `self_patch_approve` | Mark a pending patch accepted only when its id is listed by hand in the owner's patch_approvals.txt; otherwise it stays pending |
| `self_rollback` | Uniform rollback of a promoted artifact to its prior version, audited with the state hash before and after: kind model (id = corpus), rule (version = log version of the rule set to restore, default the previous set), alias (id = alias id, or version = revert to) or config (version = tuned-config version, default undo the last change) |
| `self_loop_tick` | One deterministic self loop tick (no LLM, no network): ingest numeric facts from watched files (content-hash idempotent), re-check facts, resolve round predictions only through loop_map.txt, run rule evolution and the plan (throttled), write one summary event |
| `self_daily_run` | Alias of self_loop_tick |
| `self_learner_predict` | Class probabilities from the online learner that passed the pre-registered win rule for the task (docs/LEARNERS.md) |
| `self_learner_feed` | Teach the task's learner one observed outcome (online, one update); state is stored as typed .kore in the owner directory |
| `self_kg_build` | Build the knowledge graph (typed .kore kg_nodes / kg_edges, versioned) from loop facts, the round ledger, vpr claims, decision events and an optional commit summary file; idempotent, every edge cites a log event |
| `self_kg_query` | Run one read-only SELECT/WITH over kg_nodes(node_id, kind, name, attrs, first_seen, last_seen, source_event) and kg_edges(src, rel, dst, weight, confidence, evidence_event, valid_from, valid_to) |
| `self_kg_neighbors` | Nodes connected to a node (both directions) up to depth 3, optionally through one relation only, with the evidence event of each edge |
| `self_kg_path` | Shortest path between two nodes of the knowledge graph (edges in either direction), with the evidence event of each hop |
| `self_world_predict` | Predict which tests and benchmarks a change to a crate, file or switch is likely to affect, with probabilities from graph history (noisy-OR) and cited evidence; every item is recorded in the round ledger; returns insufficient evidence when the graph has no support |
| `self_belief_prob` | Posterior probability of a claim (fact:, rule:, kg: edge or any key): Beta-Bernoulli posterior mean, 90% credible interval, evidence count and Bayes-factor evidence strength |
| `self_belief_update` | Update a claim's Beta posterior with one weighted support or contradict evidence event; must cite an existing event of the versioned log (refused otherwise); stored as typed .kore |
| `self_bandit_choose` | Choose the next arm to try for a problem (Thompson sampling by default; discounted_thompson, ucb1, epsilon_greedy, random also available) from Beta posteriors stored as typed .kore |
| `self_bandit_reward` | Record the reward (0..1) of an arm chosen for a problem; updates its Beta posterior (typed .kore) |
| `self_llm_ask` | Queue a question for an LLM source (sql, alias, plan or explain); deduped by content hash, secrets and personal data redacted, capped |
| `self_llm_pending` | Compact list of pending LLM asks (at most 200 chars per item) for a cheap read by the LLM source |
| `self_llm_answer` | Give a proposal for an ask with a source tag; sql and alias are run read-only under verify=all and compared with the expectation, then saved with evidence or rejected; plan and explain stay unverified suggestions |
| `self_llm_trust` | Per-source Beta posterior of the verified share of LLM answers, with counts; a source below llm_trust_min needs owner approval |
<!-- tools:end -->

### Where files go

- Data root: `$KORE_SELF_HOME`, otherwise `~/.kore-self`; one folder per owner: `<root>/<owner>/`.
- Every path argument is resolved inside `<root>/<owner>/` (relative paths are relative to it). `..`, absolute paths elsewhere and symlink escapes are rejected. Example: `self_save({"path": "exports/memories.kore"})`.
- Files are **unencrypted at rest**. On Unix they are created 0600/0700.
- SQL `COPY` and `LOAD TABLE` are disabled in `self_dml` and the HTTP API; use `self_load`.

### Network modes

- `kore-self <owner> api [port]` and `kore-self <owner> live [port]` bind `127.0.0.1` by default.
- Another address needs `--bind <addr>` and `KORE_SELF_TOKEN` (16+ characters). With a token set, send `Authorization: Bearer <token>` (HTTP) or `"authorization": "Bearer <token>"` in every JSON-RPC line (TCP).

### What this does NOT do

- It does not understand, know or model you; "profile" values are counters over words in your memories.
- Its predictor is a keyword-to-choice count and is not scored against outcomes yet.
- It runs no language model, writes no source code, pushes nothing to GitHub, and makes no network calls on its own.
- It is not encrypted at rest and does not yet keep a versioned history with causes (next milestone).
- Author-written narration layers (generated prose such as needs, story, worldview) exist only in builds with `--features legacy-narration`; they are off by default.
- New instances start empty; the author's demo biography is only loaded with `--demo-seed`.

---

## 14. Distributed Queries

KORE has a built-in distributed compute engine that mirrors Apache Spark's architecture — without the JVM.

### Start Workers
```bash
# Terminal 1 — Worker node 1
kore-worker-node --port 9001 --coord 127.0.0.1:7878

# Terminal 2 — Worker node 2
kore-worker-node --port 9002 --coord 127.0.0.1:7878

# Terminal 3 — Worker node 3
kore-worker-node --port 9003 --coord 127.0.0.1:7878
```

### Start Coordinator and Run Query
```bash
kore-coordinator \
  --port 7878 \
  --workers 127.0.0.1:9001,127.0.0.1:9002,127.0.0.1:9003 \
  --sql "SELECT l_returnflag, COUNT(*), SUM(l_extendedprice) FROM lineitem GROUP BY l_returnflag"
```

### How It Works
```
Your SQL
   │
   ▼
Coordinator (port 7878)
   │  partitions DataBlock into N shards (HashPartitioner / RangePartitioner)
   │  sends QueryTask to each worker over TCP
   │
   ├──► Worker :9001  executes SQL on shard  ──► TaskResult
   ├──► Worker :9002  executes SQL on shard  ──► TaskResult
   └──► Worker :9003  executes SQL on shard  ──► TaskResult
            │
            └── two-phase aggregation (local agg → merge) → final DataBlock
```

### Fault Tolerance
- Workers send heartbeats every 5s
- Coordinator retries failed tasks (exponential backoff)
- Lineage DAG tracks computation — lost partitions can be recomputed
- Checkpoint: periodic disk snapshots to truncate lineage chains

---

## 15. Python Integration

### Via kore-self subprocess (works today)
```python
import subprocess, json, time

KORE = "./target/release/kore-self"

class KoreSession:
    """Persistent KORE session — tables survive across queries."""

    def __init__(self):
        self._init = json.dumps({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2024-11-05","capabilities":{},
                      "clientInfo":{"name":"py","version":"1"}}
        })

    def _call(self, tool, args, msg_id=2):
        msg = json.dumps({"jsonrpc":"2.0","id":msg_id,"method":"tools/call",
                          "params":{"name":tool,"arguments":args}})
        p = subprocess.run([KORE,"arun"],
                           input=(self._init+"\n"+msg+"\n").encode(),
                           capture_output=True, timeout=30)
        for line in p.stdout.decode().split("\n"):
            try:
                r = json.loads(line)
                if r.get("id") == msg_id:
                    return r["result"]["content"][0]["text"]
            except: pass
        return ""

    def load(self, table, path):
        return self._call("self_dml", {"sql": f"COPY {table} FROM '{path}'"})

    def query(self, sql):
        return self._call("self_query", {"sql": sql})

    def dml(self, sql):
        return self._call("self_dml", {"sql": sql})


# Example usage
kore = KoreSession()

# Load a CSV
kore.load("sales", "/data/sales.csv")

# Query
print(kore.query("SELECT category, SUM(revenue) total FROM sales GROUP BY category ORDER BY total DESC LIMIT 5"))

# Window function
print(kore.query("""
  SELECT name, revenue,
    RANK() OVER (PARTITION BY category ORDER BY revenue DESC) AS rank
  FROM sales
  QUALIFY rank <= 3
"""))
```

### Via kore-python FFI (native — coming soon)
```python
import kore  # native Python extension via kore-python crate

ctx = kore.Context()
ctx.copy_from("lineitem", "tpch_lineitem.csv")
result = ctx.query("SELECT COUNT(*) FROM lineitem")
print(result.to_pandas())
```

---

## 16. Rust Embedding

Add KORE to your Rust project:

**`Cargo.toml`:**
```toml
[dependencies]
kore-sql  = { path = "path/to/Kore/kore-sql"  }
kore-core = { path = "path/to/Kore/kore-core" }
kore-io   = { path = "path/to/Kore/kore-io"   }
```

**Usage:**
```rust
use kore_sql::executor::KqlContext;
use kore_io::CsvReader;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ctx = KqlContext::new();

    // Load CSV
    let block = CsvReader::new("orders.csv").read()?;
    ctx.register("orders", block);

    // Run SQL
    let result = ctx.query("
        SELECT status, COUNT(*) AS cnt, SUM(total) AS revenue
        FROM orders
        GROUP BY status
        ORDER BY revenue DESC
    ")?;

    for row in 0..result.num_rows {
        println!("{:?}", result.get_row(row));
    }

    // DML
    ctx.execute_dml("UPDATE orders SET status = 'archived' WHERE total < 10")?;

    // Persist
    ctx.save_to_kore("orders", "orders_snapshot.kore")?;

    Ok(())
}
```

### ACID Delta Tables
```rust
use kore_sql::executor::KqlContext;
use kore_core::DataBlock;

let ctx = KqlContext::new();

// Append (ACID)
let new_data: DataBlock = /* ... */;
let version = ctx.delta_insert("./orders_delta", new_data)?;
println!("Written at version {version}");

// Time travel
let v1 = ctx.read_delta_at_version("./orders_delta", 1)?;
let v5 = ctx.read_delta_at_version("./orders_delta", 5)?;
```

---

## 17. Benchmarking

### Run Full TPC-H Benchmark
```bash
# Build + run (generates synthetic 7.8M rows, 17 queries)
cargo run --release -p kore-tpch

# Output includes per-query times
```

### Compare vs DuckDB
```bash
python kore_vs_spark.py
# Requires DuckDB installed: pip install duckdb
```

### Validate All Features
```bash
python -X utf8 validate_all.py
# Should output: ALL 40+ VALIDATIONS PASSED
```

### Run Python Benchmark
```bash
python benchmark_kore.py
# Tests: load CSV, GROUP BY, JOIN, window, sort, correlated subquery
```

### Benchmark Results

Engine benchmark results are documented on branch `master-kore-engine`. This branch makes no performance claims.

---

## 18. FAQ

**Q: Can I use KORE without Rust?**  
A: Yes. The `kore-self` binary is a standalone MCP server. Use it from Python, JavaScript, any language via subprocess. Native Python FFI is in `kore-python`.

**Q: Does KORE support multiple simultaneous queries?**  
A: Yes — the distributed cluster (kore-cluster) runs queries in parallel across workers. Single-node KORE uses Rayon for multi-threaded GROUP BY and parallel execution.

**Q: How do I save query results?**  
```sql
-- Save as native .kore (fastest)
COPY result_table TO 'output.kore';

-- Or use CREATE TABLE AS SELECT and then save
CREATE TABLE result AS SELECT ...;
-- Then from Rust: ctx.save_to_kore("result", "result.kore")
```

**Q: What file formats does KORE read?**  
CSV, TSV, Parquet, Native `.kore` binary, Apache ORC (via kore-orc), Apache Iceberg (via kore-iceberg).

**Q: How does KORE compare to DuckDB?**  
Both are embeddable single-node columnar engines. KORE adds a Delta-style log, a local cluster prototype and the kore-self MCP server. DuckDB has broader SQL dialect coverage and mature client libraries. For measured engine numbers see branch `master-kore-engine`.

**Q: How do I connect from VS Code Copilot?**  
Add to your VS Code `settings.json`:
```json
{
  "github.copilot.chat.mcpServers": {
    "kore": {
      "command": "C:/path/to/kore-self.exe",
      "args": ["arun"]
    }
  }
}
```
Then in Copilot Chat: `@kore run SELECT COUNT(*) FROM orders`

**Q: Is KORE production ready?**  
The SQL engine and benchmarks are solid (15/15 TPC-H, 30/30 features). The distributed cluster is functional but not yet battle-tested at petabyte scale. Use kore-self as an AI data tool today; use the core SQL engine in production for sub-100GB analytical workloads.

**Q: Where does kore-self store its memories?**  
By default: `becoming.kore.json` in the working directory. Set `KORE_SELF_HOME` env var to change location.

---

## Quick Reference Card

```sql
-- Load
COPY t FROM 'file.csv';
COPY t FROM 'file.parquet';
LOAD TABLE t FROM 'file.kore';

-- Inspect
SHOW TABLES;
DESCRIBE t;
EXPLAIN SELECT ...;

-- Query
SELECT col, COUNT(*), SUM(x), AVG(x), STDDEV(x), MEDIAN(x)
FROM t
WHERE cond
GROUP BY col HAVING agg > n
QUALIFY ROW_NUMBER() OVER (...) = 1
ORDER BY col DESC NULLS LAST
LIMIT n OFFSET m;

-- Window
ROW_NUMBER() / RANK() / DENSE_RANK() / PERCENT_RANK() / CUME_DIST()
NTILE(4) / LAG(x,1) / LEAD(x,1) / FIRST_VALUE(x) / LAST_VALUE(x)
SUM(x) OVER (PARTITION BY ... ORDER BY ... ROWS BETWEEN ... AND CURRENT ROW)

-- Date
YEAR(d) MONTH(d) DAY(d) QUARTER(d)
DATE_TRUNC('month', d)
DATEADD('day', 7, d)
DATEDIFF('day', d1, d2)
NOW()

-- Set ops
... UNION ALL ... / UNION ... / INTERSECT ... / EXCEPT ...

-- DML
INSERT INTO t VALUES (...) / SELECT ...
UPDATE t SET col=val WHERE ...
DELETE FROM t WHERE ...
MERGE INTO t USING s ON t.id=s.id WHEN MATCHED THEN UPDATE ... WHEN NOT MATCHED THEN INSERT ...
CREATE TABLE t AS SELECT ...
```

---

*KORE — Pure Rust · no JVM*  
*Built by Sai Arun Kumar Katherashala · github.com/arunkatherashala/Kore*
