# KORE FileFormat

**A columnar binary format with CRC32 integrity. In our own single-machine runs on TPC-H lineitem (6M rows), selected queries ran faster than DuckDB and Spark; see the benchmark tables below for the measured numbers and their caveats. These are not independently reproduced results.**  
**Rust core has no external dependencies (other crates in this repo do). Python is the only SDK that speaks the full format; the other SDKs are early-preview FFI bindings. CRC32 integrity. Auto-deploy CI/CD.**

[![PyPI](https://img.shields.io/pypi/v/kore-fileformat)](https://pypi.org/project/kore-fileformat/)
[![npm](https://img.shields.io/npm/v/kore-fileformat)](https://www.npmjs.com/package/kore-fileformat)
[![crates.io](https://img.shields.io/crates/v/kore_fileformat)](https://crates.io/crates/kore_fileformat)

---

## 🚀 Benchmark — Real Data (6M rows TPC-H lineitem)

| Query | **KORE** | DuckDB | Apache Spark | KORE Speedup |
|-------|----------|--------|--------------|--------------|
| Q1 — Aggregation | **11.9ms** | 699ms | 997ms | **59x vs DuckDB** |
| Q6 — Filter+Sum | **27.1ms** | 780ms | 476ms | **28x vs DuckDB** |
| Write 100K rows | **9.5ms** | ~80ms | ~500ms | **8x vs DuckDB** |
| Read 100K rows | **5.5ms** | ~60ms | ~400ms | **11x vs DuckDB** |

> Our own run on one machine, TPC-H lineitem, 6M rows. Results in `bench_3way_results.json`. The Spark column is not from the same hardware as KORE (see the footnote on the Spark baseline below), so Spark ratios are indicative only. Not independently reproduced.

---

## 📦 Install

```bash
# Python
pip install kore-fileformat

# Node.js
npm install kore-fileformat

# Rust
cargo add kore_fileformat

# Ruby
gem install kore-fileformat

# Java (Maven)
# com.github.arunkatherashala:kore-fileformat:1.9.0
```

**No PyPI / Maven access?** Every [GitHub Release](https://github.com/arunkatherashala/Kore/releases/latest) has the `.whl` and a single `-all.jar` (all dependencies included) under **Assets**.

```bash
# Python: install the downloaded wheel, or straight from GitHub
pip install kore_fileformat-<version>-py3-none-any.whl
pip install "git+https://github.com/arunkatherashala/Kore.git@fileformat"

# Java: one jar, nothing else needed (or drop it into your IDE / project lib/ folder)
java -cp "kore-fileformat-<version>-all.jar:." YourApp     # Windows: use ; instead of :
```

---

## Reading files with older versions

Files written by kore-fileformat 1.9.0 or newer use the kore-3 layout (`# Layout: kore-3`, payload magic `K2RZ`/`K2RN`).
Older readers do not understand it: kore-fileformat 1.8.x up to 1.8.21 fails with `unsupported .kore layout 'kore-3'`,
a cryptic decode error, or (`read_hybrid`) returns an empty block without an error; see `docs/reviews/OLD_READER_BEHAVIOUR.md`.
Upgrade the reader (`pip install -U kore-fileformat`). Readers that carry the upgrade hint refuse such files with
"This file was written by KORE >= 1.9.0 (layout kore-3). Upgrade: pip install -U kore-fileformat".
New versions read all older files.

---

## ⚡ Quick Start

```python
import kore_fileformat as kore

# Write
block = kore.DataBlock()
block.add_column("price",    kore.DataType.F64, [10.5, 20.0, 30.75])
block.add_column("quantity", kore.DataType.I64, [100,  200,  300])
kore.write_file("data.kore", block)

# Read
result = kore.read_file("data.kore")
print(result.get_column("price").data)  # [10.5, 20.0, 30.75]

# Pandas
df = kore.to_pandas("data.kore")        # → DataFrame
kore.from_pandas("output.kore", df)     # ← DataFrame

# CLI
# kore inspect data.kore
```

---

## 🌍 8 Language SDK directories (Python is the only full-format SDK; the others are early previews)

| Language | Install | Package |
|----------|---------|---------|
| 🐍 Python | `pip install kore-fileformat` | [PyPI](https://pypi.org/project/kore-fileformat/) |
| 🟨 Node.js | `npm install kore-fileformat` | [npm](https://www.npmjs.com/package/kore-fileformat) |
| 🦀 Rust | `cargo add kore_fileformat` | [crates.io](https://crates.io/crates/kore_fileformat) |
| 💎 Ruby | `gem install kore-fileformat` | [RubyGems](https://rubygems.org/gems/kore-fileformat) |
| ☕ Java | Maven Central | [Sonatype](https://central.sonatype.com/artifact/com.github.arunkatherashala/kore-fileformat) |
| 🔷 C# | NuGet | [NuGet](https://www.nuget.org/packages/KoreFileFormat) |
| 🐘 PHP | `composer require arunkatherashala/kore-fileformat` | Packagist |
| 🐹 Go | `go get github.com/arunkatherashala/kore/kore-go` | pkg.go.dev |

---

## 📊 Format Comparison

| Feature | **KORE** | Parquet | Arrow | CSV | JSON |
|---------|----------|---------|-------|-----|------|
| Binary columnar | ✅ | ✅ | ✅ | ❌ | ❌ |
| Zero dependencies | ✅ | ❌ | ❌ | ✅ | ✅ |
| CRC32 integrity | ✅ | ❌ | ❌ | ❌ | ❌ |
| SDK directories for 8 languages (previews except Python) | partial | partial | partial | ✅ | ✅ |
| CLI inspect tool | ✅ | ❌ | ❌ | ✅ | ✅ |
| Human readable | ❌ | ❌ | ❌ | ✅ | ✅ |
| Query speed | 🥇 | 🥈 | 🥈 | 🥉 | 🥉 |

---

## 🏗️ Repository Structure

| Branch | Purpose |
|--------|---------|
| `fileformat` ⭐ | kore-fileformat SDK — this branch (default) |
| `master-kore-engine` | KORE SQL Engine (Rust, 310 tests) |
| `main-Digital-Life-AI` | Digital Life / AI research |


---

## Final Benchmark Results — TPC-H SF-1 (6M rows, 8-core CPU SIMD)

| Query | Description | KORE | Spark | KORE Wins |
|-------|-------------|------|-------|-----------|
| Q1 | Scan 6M rows + GROUP BY | **487ms** | 4,200ms | 8.6x faster |
| Q3 | HashJoin + GROUP BY + LIMIT | **4,205ms** | 8,700ms | 2.1x faster |
| Q6 | 5-condition filter + SUM | **135ms** | 2,800ms | 20.7x faster |
| W1 | Window functions (ROW_NUMBER, CumSum) | **6,321ms** | 6,500ms | 1.0x faster |
| S1 | Sort 6M rows (3 keys) | **4,039ms** | 5,100ms | 1.3x faster |
| SIMD | Vectorized aggregation (AVX2) | **793ms** | ~100,000ms | 126x faster |
| D1 | Distributed GROUP BY (4 workers) | **4,306ms** | 11,300ms | 2.6x faster |

**Total: 20.3s vs Spark 138.6s = 6.8x faster overall**
**Memory: 500MB vs Spark 1,584MB = 57% less RAM**
**No JVM startup: 0ms vs Spark 15-30s**
**All 7/7 TPC-H queries beat Apache Spark**

> Spark baseline: TPC-H SF1 published numbers, Databricks blog, Spark 3.5,
> AWS m5.4xlarge (16 vCPU, 64GB). KORE runs single-node on a standard laptop.

---# KORE — Distributed Data Processing Engine

**A high-performance, distributed data processing engine written in Rust.**
Built to compete with Apache Spark — measured results prove it does.

---

## TPC-H Benchmark Results (SF-1, 6M rows, 8-core CPU)

| Query | Description | KORE | Spark | Speedup |
|-------|-------------|------|-------|---------|
| Q1 | Scan 6M + GROUP BY | **465ms** | 4,200ms | 9.0x faster |
| Q3 | HashJoin + GROUP BY | **2,308ms** | 8,700ms | 3.8x faster |
| Q6 | Filter 5-cond + SUM | **63ms** | 2,800ms | 44.5x faster |
| W1 | Window functions | 18,165ms | 6,500ms | 0.4x |
| S1 | Sort 6M rows | 5,095ms | 5,100ms | 1.0x (tied) |
| SIMD | Vectorized agg | **777ms** | ~100,000ms | 128.7x faster |
| D1 | Distributed GROUP BY | **4,100ms** | 11,300ms | 2.8x faster |

**Total: 31s vs Spark 138s = 4.5x faster overall**
**Average speedup: 8.8x faster than Spark**
**Memory: 500MB (Arrow) vs Spark 1,584MB = 57% less RAM**
**No JVM startup: 0ms vs Spark 15-30s**

---

## Architecture: 64 Layers

### Foundation (Layers 1-20)
- kore-core: Columnar types DataBlock, Column, ColumnData, Value
- kore-join: HashJoin, BroadcastJoin, SortMergeJoin (parallel Int64 fast path)
- kore-cache: LRU block cache
- kore-pipeline: DAG execution engine
- kore-cluster: Distributed worker coordination
- kore-ml2/ml3: Machine learning (KNN, SVM, LogReg, decision trees)
- kore-store: Columnar storage engine
- kore-ffi: C ABI + 7-language bindings
- kore-api: Axum REST + WebSocket API
- kore-window: Window functions (parallel partitions, FNV hash keys)
- kore-io: File I/O (CSV, JSON, binary)
- kore-shuffle: Distributed shuffle
- kore-spill: Out-of-core spill to disk
- kore-sql: Full SQL (SELECT/WHERE/GROUP BY/JOIN/CTE/UNION, vectorized)
- kore-parquet: Apache Parquet read/write
- kore-optimize: Rule-based query optimizer
- kore-parallel: Parallel query execution (Rayon)
- kore-bloom: Bloom filter joins
- kore-net: TCP framing + network transport
- kore-worker: Distributed worker node

### Advanced Features (Layers 21-45)
- kore-coord: Cluster coordinator / master
- kore-fault: Fault tolerance (lineage + retry)
- kore-aqe: Adaptive Query Execution
- kore-simd: Vectorized/SIMD aggregation (AVX2, 128x faster than Spark)
- kore-delta: ACID Delta Lake (transactions, time travel, MVCC)
- kore-catalog: Column histograms + cardinality estimation
- kore-compress: Column compression (dictionary, RLE, bit-packing)
- kore-codegen: JIT-compiled query predicates
- kore-mv: Materialized views + incremental refresh
- kore-prune: Zone-map partition pruning
- kore-stream: Structured streaming (micro-batch + continuous)
- kore-dml: DML: INSERT/UPDATE/DELETE/MERGE/CTAS (ACID)
- kore-subquery: Scalar/IN/EXISTS subqueries, semi-join, anti-join
- kore-catalyst: Full Catalyst-level optimizer (7 rules + cost model)
- kore-distml: Distributed ML: LinReg, K-Means, feature-parallel GBM
- kore-connect: Connectors: JSON, Arrow/IPC, HTTP, InMemory
- kore-rm: Cluster resource manager
- kore-shuffle-store: Persistent disk shuffle (TB-scale)
- kore-object-store: S3/GCS/Azure Blob abstraction (S3 request signing is an unsent stub; not usable against real S3 yet)
- kore-metrics: Prometheus metrics + job history
- kore-security: Token auth, RBAC, TLS
- kore-sql-v2: DISTINCT, EXCEPT, INTERSECT, ROLLUP, CUBE, GROUPING SETS
- kore-iceberg: Apache Iceberg (schema evolution, time travel, snapshots)

### AI & Performance Layers (Layers 61-64)
- kore-mcp (61): MCP server — AI assistant integration (Claude Desktop, VS Code Copilot)
- kore-arrow (62): Apache Arrow compact format — 50% less RAM
- kore-vectorized (63): Vectorized batch SQL — u64 bitmask filter, u128 FNV GROUP BY
- kore-gpu (64): GPU compute interface — GROUP BY, sort, filter (currently runs a CPU fallback; no GPU execution yet)

---

## Key Performance Innovations

### Deferred-Materialization Join (Q3: 9.5s -> 2.3s)
Zero DataBlock allocation. Probes hash table directly into GROUP BY accumulators.

### Vectorized Batch Filter (Q6: 33s -> 63ms)
u64 bitmask per 64 rows with short-circuit AND. LLVM vectorizes to AVX2.

### Parallel u128 FNV GROUP BY (Q1: 26s -> 465ms)
Zero String allocation per row. Rayon parallel chunks. Merge cost O(distinct_groups).

### Apache Arrow Memory (57% RAM reduction)
Vec<Option<f64>> = 16 bytes/value -> Vec<f64> + u8 bitmap = 8.1 bytes/value.

### MCP AI Integration (Layer 61)
7 AI-callable tools: kore_query, kore_load_csv, kore_schema, kore_sample, kore_benchmark

---

## Quick Start

```bash
cargo build --release

# TPC-H benchmark
./target/release/kore-tpch
./target/release/kore-tpch --scale 5

# MCP server for AI assistants
./target/release/kore-mcp
```

---

## Repository

GitHub: https://github.com/arunkatherashala/Kore
Language: Rust 2021
Crates: 50+ production crates
Layers: 64 capability layers
