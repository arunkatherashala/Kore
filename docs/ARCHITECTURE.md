# KORE Engine — Architecture

Checked against the code of `master-kore-engine` at `0a934425`, from crate manifests and source references. Nothing
was built or run for this revision.

The workspace has **91 member crates**. There are 93 `kore-*` directories (`kore-grpc` and `kore-sdks` are not
members).

## 1. The path that runs

```
 C / Python caller
        |
     kore-ffi  ------------------------------+
        |                                    |
     kore-sql   parser -> bind -> executor   kore-coord  (Parquet prefix load, TCP dispatch)
        |                                    |        \
     kore-store, kore-parquet, kore-io,      |      kore-iceberg, kore-object-store
     kore-delta                              |
        |                                    kore-worker, kore-net
     kore-core  (DataBlock, Column, Value)
```

`kore-sql` is a single engine: there is no separate optimizer stage from `kore-optimize`, and it does not dispatch to
`kore-parallel`, `kore-simd`, `kore-codegen`, `kore-jit` or `kore-gpu`. Planning, parallelism (Rayon) and fast paths
live inside `kore-sql`.

### Dependency closure of `kore-ffi` and `kore-sql`

| Crate | Used for |
|---|---|
| `kore-core` | shared data types |
| `kore-sql` | lexer, parser, binder, executor |
| `kore-join` | join kernels and row gathering |
| `kore-store` | `.kore` storage |
| `kore-parquet`, `kore-io` | file input and output |
| `kore-delta` | Delta-style table with a JSON transaction log |
| `kore-spill` | spilling operator working state when a memory limit is set |
| `kore-catalog` | column statistics |
| `kore-ffi` | C ABI |
| `kore-coord`, `kore-worker`, `kore-net`, `kore-shuffle` | coordinator, workers, wire protocol, shuffle |
| `kore-catalyst`, `kore-bloom` | plan choice for `Coordinator::execute_planned` / `explain` |
| `kore-fault` | task lineage records |
| `kore-metrics`, `kore-security` | metrics, token auth (off by default) |
| `kore-object-store`, `kore-iceberg` | local and S3 objects, Iceberg tables |
| `kore-arrow` | Arrow-style encoding used on the wire |
| `kore-sortmerge` | join strategy in the coordinator |
| `kore-aqe` | only referenced by the DAG executor, which has no caller outside tests |
| `kore-ml2`, `kore-ml3` | ML functions exposed by the C ABI |
| `kore-window`, `kore-vectorized` | **declared by `kore-sql` but never referenced**; window functions are in `kore-sql/src/window.rs` |

## 2. Other crates

### Other programs and bindings

`kore-api` (REST), `kore-server` (PostgreSQL wire protocol), `kore-mcp` (MCP, 7 tools), `kore-python` (ctypes C ABI),
`kore-pyo3` (PyO3 module), `kore-submit` (job CLI), `kore-demo`, `kore-dist-net` (separate TCP distribution),
`kore-bench`, `kore-tpch`, `kore-benchmark`. Their maturity has not been verified here.

`kore-tpch` compares with hard-coded Spark constants. `kore-benchmark` is **simulated**. Neither is a measurement.

### Used only by those programs or by other non-core crates

`kore-cache`, `kore-cluster`, `kore-pipeline`, `kore-parallel`, `kore-simd`, `kore-jit`, `kore-gpu`,
`kore-distributed`.

* `kore-gpu`: **not a GPU engine** in practice. `cuda` is an empty feature, GPU GROUP BY falls back to the CPU, and
  the SQL engine does not use the crate.
* `kore-jit`: **no JIT**. Specialised Rust loops only.
* `kore-simd`: ordinary Rust over fixed-size chunks, no intrinsics.

### Unused by the SQL path and by every program

**Stubs** (under 40 lines of Rust): `kore-automl`, `kore-autonomy`, `kore-causality`, `kore-continual-learning`,
`kore-explainability`, `kore-gnn`, `kore-knowledge-graph`, `kore-logic`, `kore-meta-learning`, `kore-mlops`,
`kore-neurosymbolic`, `kore-privacy`, `kore-qa`.

**Simulated**: `kore-kafka` (no broker), `kore-streaming` (Kafka consumer is a TODO), `kore-llm` (zero weights),
`kore-quantum` (toy simulator).

**Unused libraries** (some have their own tests; behaviour not verified here): `kore-codegen`, `kore-compress`,
`kore-connect`, `kore-deploy`, `kore-distml`, `kore-dml`, `kore-finetune`, `kore-flight` (own IPC code, not the Arrow
Flight protocol), `kore-graph`, `kore-hdfs`, `kore-ml`, `kore-mlx`, `kore-multimodal`, `kore-mv`, `kore-node`,
`kore-optimize`, `kore-prune`, `kore-rag`, `kore-rl`, `kore-rm`, `kore-sdk`, `kore-shuffle-store`, `kore-sql-v2`,
`kore-stream`, `kore-subquery`, `kore-timeseries`, `kore-vectors`.

DML and subqueries that work in SQL are implemented in `kore-sql`, not in `kore-dml` or `kore-subquery`.

## 3. Data model (`kore-core/src/types.rs`)

```rust
pub struct DataBlock { pub columns: Vec<Column>, pub num_rows: usize }
pub struct Column    { pub name: String, pub data: ColumnData }

pub enum ColumnData {
    Int64(Vec<Option<i64>>),
    Float64(Vec<Option<f64>>),
    Bool(Vec<Option<bool>>),
    Str(Vec<Option<String>>),
    StrDict { codes: Vec<u32>, dict: Vec<String> },   // see docs/TEXT_STORAGE.md
}

pub enum Value { Int(i64), Float(f64), Bool(bool), Str(String), Array(Vec<Value>), Map(Vec<(Value, Value)>), Null }
```

There is no native DECIMAL, DATE or TIMESTAMP column type in this model. Dates are ISO strings. A decimal is stored as
a double when the double reproduces it exactly at its scale, otherwise as exact decimal text. Decimal literals,
`+ - *`, `SUM` / `AVG` over decimals and `CAST(.. AS DECIMAL(p,s))` are exact (`kore-sql/tests/decimal_exact_r2.rs`,
`decimal_exact_r3.rs`).

## 4. Distributed execution (experimental)

`kore-coord` and `kore-worker` talk over TCP using `KoreMsg` (`kore-net`). Messages are length-prefixed
MessagePack, LZ4-compressed by default (`KORE_WIRE=binary`, `binary-raw` or `json`).

* The path can send tasks over partitions, use worker-local tables, and (opt in, `KORE_NET_SHUFFLE=1`) shuffle
  between workers.
* It is **not** comparable to Spark. Tests run on `127.0.0.1` only; multi-machine operation is not proven.
* Present as library code but not called by the normal query path: the DAG executor with AQE, speculative execution,
  worker-loss re-dispatch. TLS is a `kore-net` feature that the coordinator and worker do not use.
* `kore-distributed` and `kore-dist-net` are separate implementations, not the `kore-coord` path.

| Variable | Default | Purpose |
|---|---|---|
| `KORE_COORD_BIND` | `127.0.0.1:7878` | coordinator listen address |
| `KORE_WORKER_BIND` | `127.0.0.1:0` | worker task listener |
| `KORE_WORKER_ADVERTISE` | `127.0.0.1` | address workers advertise |
| `KORE_CLUSTER_LOCAL` | on | use worker-local tables |
| `KORE_NET_SHUFFLE` | off | worker-to-worker shuffle |
| `KORE_WIRE` | `binary` | wire format |
| `KORE_AUTH_REQUIRED` | off | coordinator token check (see section 6) |
| `KORE_CLIENT_TOKEN`, `KORE_WORKER_TOKEN` | none | tokens sent by clients and workers |

## 5. Storage and connectors

* **`.kore`** (`kore-store`): the native columnar format. The source in `kore-store/src` is the reference.
* **Parquet** (`kore-parquet`) and CSV and other file input (`kore-io`).
* **Delta-style tables** (`kore-delta`): a `_delta_log/` JSON commit log with versioned reads and vacuum. It is not
  verified against the Delta Lake protocol, and its ACID behaviour under concurrency is not proven.
* **Iceberg** (`kore-iceberg`): see [`ICEBERG.md`](ICEBERG.md).
* **Object storage** (`kore-object-store`): local files and S3. Real S3 needs the `s3` feature (AWS SDK); without it
  there is only a raw-HTTP stub. **No Google Cloud Storage or Azure Blob store is implemented.**

## 6. Security

Listeners bind to `127.0.0.1` by default. `kore-server` and `kore-api` refuse to start without a credential unless
`--insecure-no-auth` is given, which is accepted on loopback only. There is no LDAP support and no TLS on these two.

**The cluster is not ready for an untrusted network.** `kore-coord` and `kore-worker` have no usable authentication:
`KORE_AUTH_REQUIRED=1` makes the coordinator check tokens, but the `kore-coord` binary has no way to issue one to a
client or worker. Bind them beyond loopback only on a firewalled network.

Settings and breaking changes: [`NETWORK_SECURITY.md`](NETWORK_SECURITY.md).
