# DQUOTE_IDENT: `"name"` is a quoted identifier, not a string

Branch `engine-dquote-ident`, from master-kore-engine 981f6f0e.

## The problem

`SELECT "d" FROM t` (t has a column `d`) returns the text `d` on every row. DuckDB 1.4.3 and standard
SQL read a double-quoted token as a quoted identifier and return the column. Found by the brain's engine
sync (brain branch brain-engine-sync, docs/engine_sync_2026-12-10.md, P2.5 item 2 / P2.6): the one item
where the synced engine differs from DuckDB.

## Pre-registered pass rule (written before any code change)

- **DQ1** every query in `kore-sql/tests/dquote_ident.rs` gives the same rows (and, where it is an error
  in DuckDB, an error) as DuckDB 1.4.3 on the same tables. The DuckDB answers are written into the test
  file and re-checked by `kore-sql/tests/oracle_duckdb/compare_dquote_ident.py`. The query set covers:
  - `"col"` in SELECT, WHERE, GROUP BY, ORDER BY, JOIN ... ON, HAVING;
  - mixed case: `"Col"` / `"COL"` against a column `col`, and `"camelcol"` against `CamelCol`, following
    DuckDB's rule (checked, not assumed);
  - `"col"` where no such column exists: DuckDB raises a binder error. KORE must raise an error too,
    never return a silent string;
  - table aliases and qualified names: `"t"."col"`, `"a"."col"` with `t AS "a"`, `t."col"`;
  - quoted table names: `FROM "t"`, and a name that needs quoting (space);
  - escaped quotes inside identifiers: `"a""b"` names the column `a"b`;
  - quoted aliases: `AS "My Col"` (the output name keeps its case);
  - single-quoted strings unchanged (`'d'` stays the text `d`; `'it''s'`).
- **DQ2** everything already in master's test suites is unchanged: `cargo test --offline --release
  --no-fail-fast` over kore-sql, kore-core, kore-join, kore-coord, kore-ffi, kore-io, kore-parquet,
  kore-store, kore-object-store gives 0 failed (baseline on 981f6f0e: 719 passed, 0 failed, 14 ignored;
  the count rises only by the new tests). No golden / expected file changes unless this doc explains it
  is this bug.
- **DQ3** an off-switch, `kore_sql::testing::set_dquote_string(true)`, restores the old behaviour
  (double quotes = string literal) and a test shows it.
- **Stop rule**: if any master test, example or doc deliberately pins `"text"` = string, stop and report
  instead of changing it.

## Where the string reading came from (git log -S / blame)

- `kore-sql/src/lexer.rs`, commit ddf2583a (2026-10-03, "feat(sql): Spark SQL coverage ..."): `'"' =>
  self.read_str('"')` with the comment `// Spark: "abc" is a string literal; `abc` is a quoted identifier`.
  So it was intentional, for Spark compatibility (Spark's default dialect reads `"abc"` as a string). Before
  ddf2583a a `"` was a lexer error ("unexpected char"); KORE never had a double-quoted identifier.
- **One master test pins the string reading (stop rule hit):** `kore-sql/tests/sql_coverage.rs`
  (commit 00915e81, 2026-10-03, "700+ Spark SQL coverage cases"; header: expected values from standard SQL /
  Spark SQL semantics), `windows_grouping_sets_and_syntax`, line 513:
  `(r#"select "dq" from t where id=1"#, r#"dq"#)`. With the fix it is `column not found: dq`. The first
  run stopped here and reported. **Owner decision 2026-12-11**: standard SQL is the default, with a Spark mode
  available. So this 2026-10-03 Spark-compat expectation is re-pinned: the default now expects the error
  (`ERR` in the table, and `dquote_reading` asserts `column not found: dq`); the same query under the Spark
  mode still expects `dq` (`dquote_reading`).
- Everything else: no other master test, example or doc asserts `"text"` = string.
  - `kore-sql/tests/p4_bind.rs` `lenient_shapes_still_work` runs `select "count(1)" from (select count(1)
    from t) d` and only checks it is not a bind error; read as an identifier it names the derived column.
  - `kore-coord/src/pushdown_tests.rs` runs `SELECT "CamelCol" AS c FROM t ...` through both the pushdown
    and the old path and compares them; the intent (a column named CamelCol) is the identifier reading.
    `pushdown::sql_words` already treats `"..."` as a possible name (conservative).
  - `docs/SQL_SUPPORT.md` lists only backtick quoting; it now lists double quotes too.
  - Brain-facing code (brain-sync kore-self, read only): no SQL with a double-quoted string. Its
    `world_t/tests_engine.rs` item 3 pins the brain's older engine: `assert!(q("SELECT \"d\" FROM t").is_err())`
    (the older engine rejected it - "quoted identifiers are not supported"). Neither the older engine (error)
    nor master (text `d`) returned the column; with this fix the query returns the column, as DuckDB does.
    Re-pinning that brain test is the brain owner's decision (not done here).

## Decisions

- **Missing column** (`SELECT "nosuch" FROM t`): an error (`column not found: nosuch`, from the existing bind
  check), as DuckDB's binder error. No fallback to a string (SQLite's fallback silently turns a typo into a
  constant; that is the bug class this fixes).
- **Case**: DuckDB 1.4.3 matches quoted identifiers case-insensitively (`"D"` and `"camelcol"` find `d` and
  `CamelCol`); KORE's resolution is already case-insensitive, so `"x"` behaves exactly like `x` / `` `x` ``.
  A quoted alias keeps its case as the output name (`AS "My Col"`).
- `""` (zero length) is an error, as in DuckDB / PostgreSQL. Inside `"..."` a doubled `""` is one `"`; no
  backslash escapes (the same rule as backticks).
- Statements that are not parsed by the SQL lexer (LOAD / COPY / SAVE paths, `DELIMITER "\t"`) strip quotes
  themselves and are unchanged.
- Test switch: `kore_sql::testing::set_dquote_string(true)` turns the Spark reading on process-wide (every
  context and `parse_query`), for A/B tests.

## The option (user-facing)

Default: standard SQL (`"x"` = quoted identifier; a missing column is an error). Spark mode (`"x"` = string
literal) is per session:

| Surface | Spark mode on | back to standard |
|---|---|---|
| Rust `KqlContext` | `ctx.set_dquote_strings(true)` (`&self`; read with `ctx.dquote_strings()`) | `set_dquote_strings(false)` |
| SQL statement | `SET dquote = 'string'` | `SET dquote = 'identifier'` |
| C FFI (`kore.h`) | `kore_session_set_dquote_strings(sess, 1)` | `kore_session_set_dquote_strings(sess, 0)` |
| Python (`kore-ffi/bindings/python/kore.py`) | `session.set_dquote_strings(True)` | `set_dquote_strings(False)` |
| Parser only | `kore_sql::parse_query_opts(sql, true)` | `parse_query(sql)` / `parse_query_opts(sql, false)` |

- `SET dquote` (no value) returns the current reading (`dquote,string` / `dquote,identifier`); any other value
  is an error. Other `SET key = value` statements are still accepted without effect, as before.
- A clone of a context takes the current value and is independent afterwards. A view keeps its SQL text and is
  read under the session's mode at query time. kore-coord's pushdown planner parses with its base context's mode.
- Statement cache: keyed by (reading, SQL text), so the same text in a standard and a Spark session never shares
  a parsed AST (`dq4_statement_cache_does_not_mix_modes`).

## Error hints (owner addition 2026-12-11, "auto detect, just ask")

The default stays: an existing column wins, a missing one is an error, never a silent string. The bind
check's error keeps its text (`column not found: <name>` and `; available columns: ...`, which tests match
on) and appends a hint:

- **Did you mean**: the close column names among the listed columns (bare names). Rule: case-insensitive
  Levenshtein distance 1 for names of up to 3 characters, at most 2 for longer ones (0 never: that name would
  have resolved). At most 3, ordered by distance, then lower-case name, then name; one per spelling.
- **Text**: only for a name written in double quotes (standard reading; the statement text is re-lexed on the
  error path only): with a close name, ` For text, use single quotes: '<name>'`; without one,
  `. No column "<name>". If you meant the text, write '<name>'`. Quotes inside are doubled.
- Unquoted with no close name: the old text, unchanged. Spark mode: `"x"` is text, so no hint arises from it.

Exact texts (`kore-sql/tests/dquote_ident.rs` `dq5_missing_column_hints`), m(id, amount, status),
n(cat, car, cap, cab, bat):

| SQL | error |
|---|---|
| `SELECT "amonut" FROM m` | `column not found: amonut; available columns: m.id, m.amount, m.status. Did you mean "amount"? For text, use single quotes: 'amonut'` |
| `SELECT "cax" FROM n` | `column not found: cax; available columns: n.cat, n.car, n.cap, n.cab, n.bat. Did you mean "cab", "cap", "car"? For text, use single quotes: 'cax'` |
| `SELECT id FROM m WHERE status = "Pending"` | `column not found: Pending; available columns: m.id, m.amount, m.status. No column "Pending". If you meant the text, write 'Pending'` |
| `SELECT amonut FROM m` | `column not found: amonut; available columns: m.id, m.amount, m.status. Did you mean "amount"?` |
| `SELECT zzz FROM m` | `column not found: zzz; available columns: m.id, m.amount, m.status` (unchanged) |

(Each is prefixed `invalid argument: ` by KoreError's display.)

## Result

- `kore-sql/tests/dquote_ident.rs`: DQ1 (24 DuckDB cases, output names, missing-column error), DQ3 (test switch),
  DQ4 (session option both modes, SET, clone, views, cache not mixing modes), DQ5 (error hints).
- `kore-sql/tests/oracle_duckdb/compare_dquote_ident.py`: DuckDB 1.4.3 agrees with the written answers on 24 of 24.
- `kore-sql/tests/sql_coverage.rs`: line 513 re-pinned (above) plus `dquote_reading`.
- `kore-ffi`: `dquote_reading_per_session`.
- First run (before the re-pin): 722 passed, 1 failed (the pinned Spark case), 14 ignored.
- Final run (9 crates, `cargo test --offline --release --no-fail-fast`): **730 passed, 0 failed, 14 ignored**
  (baseline 981f6f0e: 719 / 0 / 14; +11 new tests: 9 in dquote_ident.rs, 1 in sql_coverage.rs, 1 in kore-ffi).
  No golden / expected file changed except sql_coverage.rs line 513, explained above.
