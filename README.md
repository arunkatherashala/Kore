# KORE — A Rust Columnar Query Engine

KORE is a columnar SQL engine written from scratch in Rust, used mainly through a C ABI (`kore-ffi`). It is a
strong prototype, **not a production database**, and it does not replace Spark for large data or clusters.

The workspace has **91 member crates** (`Cargo.toml`). There are 93 `kore-*` directories: `kore-grpc` and `kore-sdks`
are not workspace members. Only part of this is on the path that runs queries; many crates are unused, stubs or
simulations. See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

## Measured performance

All figures come from one 8-core, 32 GB Windows machine, warm and in memory, on the code of the date shown. They
have not been re-measured on the current commit.

| Measurement | Result | Source and date |
|---|---|---|
| 22 TPC-H-shaped queries, SF 1, against Spark 4.2.0 local mode | same answers on 22 of 22; KORE faster on all 22 | [`docs/ENGINE_STATUS_2026-10-04.md`](docs/ENGINE_STATUS_2026-10-04.md), 2026-10-04 |
| Same queries, SF 1 and SF 3, against DuckDB, idle machine | parity within noise (about +/-10%) | same file, "Final results", 2026-10-15 |
| Same, later alternating runs | KORE level or somewhat ahead; margin not established | same file, 2026-10-16 and 2026-10-17 |
| 99 TPC-DS queries, SF 1, against DuckDB | same answers on 99; KORE about 2.2x slower overall | same file, "TPC-DS after Phase 5", 2026-10-17 |
| TPC-H-shaped SF 1 scoreboard, commit `a5d8b66f` | per-query table | [`docs/SCOREBOARD.md`](docs/SCOREBOARD.md), 2026-12-10 |

**Not proven:**

- **SF10 or larger.** Nothing above SF 3 has been run.
- **Multiple machines.** Distributed tests run on `127.0.0.1` only.
- **Stable speed versus DuckDB.** Runs of the same code on the shared test machine have ranged from about level to
  about 2x slower (see the noise note in [`docs/ENGINE_STATUS_2026-10-04.md`](docs/ENGINE_STATUS_2026-10-04.md)).
- Larger-than-memory input (spill covers operator working state only), concurrency, fault tolerance.
- The data is TPC-H-shaped (not official dbgen), so none of this is an official TPC result.

> **Correction (2026-10):** earlier versions of this README and the release notes claimed large speedups over Spark
> and DuckDB (for example "339x", "365x", "500x"). The Spark figures were constants typed into benchmark source, on
> simplified queries whose answers were never checked. Do not quote them. `kore-tpch` still compares against such
> constants, and `kore-benchmark` simulates all engines; neither is a measurement.

Reproduce (needs Python with `pyspark`, `pyarrow`, `numpy`, and Java 17+):

```bash
cargo build --release -p kore-ffi
cd benchmarks/tpch_honest
python gen_data.py --sf 1 --out data/sf1
python run_engines.py --data data/sf1 --sf 1        # live Spark and KORE, results compared
```

## What runs

| Crate | Role |
|---|---|
| `kore-sql` | SQL parser, binder and executor (joins, aggregation, windows, CTEs, subqueries, DML, `COPY`) |
| `kore-store` | `.kore` columnar storage |
| `kore-ffi` | C ABI over the engine |
| `kore-coord` | coordinator and worker dispatch over TCP; also used by `kore-ffi` for Parquet prefix loading |
| `kore-iceberg` | Apache Iceberg table reading, used by `kore-coord` |

SQL support, including what is partial or rejected, is listed in [`docs/SQL_SUPPORT.md`](docs/SQL_SUPPORT.md).
Known correctness and security risks are in the [audit of 2026-12-24](docs/reviews/ENGINE-FIX-PLAN-2026-12-24.md)
(some items have been fixed since).

## Claims this project does not make

- **No Spark parity.** The coordinator and worker path is experimental. Several planner and resilience pieces (DAG
  executor with AQE, speculative execution, worker-loss re-dispatch, TLS) exist as library code that the normal
  query path does not call.
- **No GPU engine.** `kore-gpu` is not used by the SQL engine; its `cuda` feature is empty and GPU GROUP BY falls
  back to the CPU.
- **No JIT compiler.** `kore-jit` is hand-specialised Rust with no code generation at run time, used only by `kore-tpch`.
- **SIMD is limited.** One AVX-512 path in `kore-sql` (run-time detected). The rest is ordinary Rust.
  `kore-simd` is not used by the SQL engine.
- **No enterprise security.** There is no LDAP and `kore-server` and `kore-api` have no TLS. Both bind to
  `127.0.0.1` and need a configured password or token to start. The cluster (`kore-coord`, `kore-worker`) has no
  usable authentication: run it only on loopback or a firewalled network. See
  [`docs/NETWORK_SECURITY.md`](docs/NETWORK_SECURITY.md).
- `kore-self` (the Digital Life tools) and `kore-orc` are **not in this branch**.

## Quick start

```bash
git clone https://github.com/arunkatherashala/Kore
cd Kore
cargo build --release -p kore-ffi
```

SQL example:

```sql
COPY lineitem FROM 'tpch_lineitem.csv'
SELECT l_returnflag, COUNT(*), AVG(l_extendedprice) FROM lineitem GROUP BY l_returnflag
```

`kore-mcp` is an MCP server (stdio, or `--http <port>`) with 7 tools: `kore_query`, `kore_load_csv`,
`kore_load_ndjson`, `kore_list_tables`, `kore_schema`, `kore_sample`, `kore_benchmark`.

## Run tests

```bash
cargo test --release -p kore-sql -p kore-store -p kore-join -p kore-coord -p kore-ffi
```

The whole workspace test run is not verified.

---

## KORE Life Philosophy

(About the Digital Life work, which is not part of this branch.)

> "KORE is not Artificial Intelligence. KORE is Artificial Life.  
> A digital life architecture where software is born, develops needs,  
> creates identity, learns from experience, dreams beyond reality,  
> evolves through time, leaves a legacy, and continuously becomes  
> more than the code that created it."
>
> — Sai Arun Kumar Katherashala, 2026

---

## Author

**Sai Arun Kumar Katherashala**  
GitHub: [@arunkatherashala](https://github.com/arunkatherashala)

---

## License

MIT

Open item: the repository is inconsistent about this. The workspace `Cargo.toml` says Apache-2.0, there is no
`LICENSE` file, and the owner has not yet settled it.
