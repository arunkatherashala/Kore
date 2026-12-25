# KORE FileFormat — Python

**Version 1.9.0** | [PyPI](https://pypi.org/project/kore-fileformat/) | [GitHub](https://github.com/arunkatherashala/Kore)

A columnar file format with a human-readable text header (schema and row count open in any text editor). In our benchmarks it produces smaller files than Parquet (zstd) on most datasets; read speed depends on the output type, see docs/benchmarks/BENCH-2026-12-24.md and BENCH-MULTI-2026-12-24.md for the numbers, including where KORE loses.

## Install

```bash
pip install kore-fileformat
```

On Linux x86_64 and Windows x64 the wheel contains the native Rust library (`kore-ffi`). On other
platforms, including macOS unless a `macosx` wheel is listed on PyPI for the release, `pip` installs
the pure-Python fallback: `write_file`/`read_file` give the same results, but slower. To use the native path there,
build the library with `cargo build --release -p kore-ffi` and put its path in the `KORE_FFI_LIB`
environment variable.

The fallback needs the `zstd` extra (`pip install 'kore-fileformat[zstd]'`) to read a zstd-compressed
file, and says so when it is missing.

## .kore v3 — One Format, Everything

```
KORE2 offset=0000000455      ← jump straight to data
# KORE Format v3.0
# Rows: 100,000  Columns: 3
# Compressed: 28,500 bytes (Rust ZSTD/LZ4)
# Schema:
#   price                F64
#   qty                  I64
# Preview (first 5 rows):      <- only with write_file(..., preview_rows=5)
#   [price=10.5 | qty=100]
[binary compressed data — 10x smaller than JSON]
```

## Privacy: no row data in the header by default

The text header shows the schema only. Plaintext row previews are OFF by
default (`preview_rows=0`) for `write_file` and `write_hybrid`; opt in with
`preview_rows=5`. `None` means no preview (never "all rows"), and an explicit
number is capped at `kore.MAX_PREVIEW_ROWS` (100). Exception: the legacy
dialect (`KORE_LEGACY_LAYOUT=1`, or column types the native layout cannot
hold) keeps its string dictionary in the header because decoding needs it.

Readers refuse files whose `# Layout:` marker they do not know (the error
names the layout); `read_hybrid` only opens `.hkore` files and `read_kore` only
raw `write_kore` files - both point to `read_file` for `.kore` v3 files.
Column names are escaped in header lines (marked `# HeaderEscape: 1`), so
newlines or `#` in a name cannot inject header lines.

## Quick Start

```python
import kore_fileformat as kore

# Write — human-readable header + compressed binary
block = kore.DataBlock()
block.add_column('price', kore.DataType.F64, [10.5, 20.0, 30.75])
block.add_column('qty',   kore.DataType.I64, [100,  200,  300])
kore.write_file('data.kore', block)

# Read — returns array.array (no Python object overhead)
result = kore.read_file('data.kore')
print(result.num_rows, result.num_columns)

# Inspect without loading data
kore.inspect_kore('data.kore')           # prints header
header = kore.kore_header('data.kore')   # returns string
stats  = kore.kore_stats('data.kore')    # {'total_kb', 'overhead_pct', ...}
```

## CLI (installed automatically)

```bash
kore inspect data.kore            # show schema + preview (no full read)
kore stats   data.kore            # file size breakdown
kore convert src.kore dst.hkore   # convert formats
kore bench                        # write/read speed benchmark
kore version                      # version string
kore mcp                          # MCP server for AI tools (same as kore-mcp)
```

## MCP for AI tools — 30 seconds

```bash
pip install kore-fileformat
claude mcp add kore -- kore-mcp   # Claude Code; Cursor/VS Code: see docs/MCP.md
```

Your AI agent can then inspect/query/verify/convert `.kore` files
header-first — zero row leak, proof hash on every answer.
`kore-mcp --config cursor` prints a ready config for any tool.

## Benchmark

| Format | Read | Write | Size |
|--------|------|-------|------|
| **KORE .kore** | **79 ns/row** | 255 ns/row | **305 KB** |
| **KORE .hkore** | **28 ns/row** | 154 ns/row | 3,126 KB |
| JSON | 1,096 ns/row | 9,576 ns/row | 6,786 KB |
| CSV | 1,252 ns/row | 3,447 ns/row | 3,368 KB |
| SQLite | 1,258 ns/row | 1,256 ns/row | 3,180 KB |

*(100K rows × 4 cols, warm OS cache)*

## API Reference

| Function | Description |
|----------|-------------|
| `write_file(path, block)` | Write .kore v3 (compressed + human header) |
| `read_file(path)` | Read .kore → DataBlock (returns array.array) |
| `write_hybrid(path, block)` | Write .hkore (raw binary, 28 ns/row read) |
| `read_hybrid(path)` | Read .hkore → DataBlock |
| `inspect_kore(path)` | Print text header (no data load) |
| `kore_header(path)` | Get text header as string |
| `kore_stats(path)` | Dict: total_kb, header_kb, binary_kb, overhead_pct |
| `DataBlock()` | Create empty block |
| `block.add_column(name, dtype, data)` | Add column |
| `block.get_column(name)` | Get column by name |

## Data Types

```python
kore.DataType.F64   # 64-bit float
kore.DataType.I64   # 64-bit integer
kore.DataType.STR   # UTF-8 string
kore.DataType.BOOL  # Boolean
```

## Install

```bash
pip install kore-fileformat==1.9.0
```

Or from source (requires Rust):
```bash
cargo build --release -p kore-ffi
pip install -e .
```

## Quick Start

```python
import kore_fileformat as kore

# --- Write ---
block = kore.DataBlock()
block.add_column('price',    kore.DataType.F64, [10.5, 20.0, 30.75])
block.add_column('quantity', kore.DataType.I64, [100,  200,  300])
kore.write_file('data.kore', block)

# --- Read ---
result = kore.read_file('data.kore')
print(f'{result.num_rows} rows, {result.num_columns} columns')
price_col = result.get_column('price')
print(price_col.data)   # [10.5, 20.0, 30.75]

# --- CRC32 checksum ---
checksum = kore.crc32(b'hello kore')
print(f'crc32 = {checksum:#010x}')   # 0x4b029b4b
```

## API Reference

| Function | Description |
|----------|-------------|
| `write_file(path, block)` | Write DataBlock to .kore binary |
| `read_file(path)` | Read .kore binary into DataBlock |
| `crc32(data: bytes)` | CRC32 checksum |
| `DataBlock()` | Create empty block |
| `block.add_column(name, dtype, data)` | Add a column |
| `block.get_column(name)` | Get column by name |

## Data Types

```python
kore.DataType.I64       # 64-bit integer
kore.DataType.F64       # 64-bit float
kore.DataType.STR       # UTF-8 string
kore.DataType.STR_DICT  # Dictionary-encoded string (compressed)
kore.DataType.BOOL      # Boolean
```

## Run Tests

```bash
python -m pytest test_kore_fileformat.py -v
python test_phase3.py
```

## Ecosystem Integration

Kore works with every major data tool through built-in bridges. Install the optional dependency for the tool you need.

### Apache Arrow

```bash
pip install kore-fileformat pyarrow
```

```python
import kore_fileformat as kore

# Kore → Arrow Table
table = kore.to_arrow("data.kore")

# Arrow Table → Kore
import pyarrow as pa
table = pa.table({"price": [10.5, 20.0], "qty": [100, 200]})
kore.from_arrow("output.kore", table)
```

`from_arrow` stores only what KORE can hold exactly, and refuses everything else instead of converting it silently:

| Arrow type | Result |
|---|---|
| int8..int64, uint8..uint32 | stored as int64 (values exact; to_arrow returns int64) |
| uint64 | int64 if every value fits, else `TypeError` |
| float16/32/64 | stored as float64 (exact) |
| bool | bool |
| string, large_string, string_view | string |
| dictionary of string | decoded to string |
| date32/64, timestamp, time, duration, decimal, binary (all widths), list, struct, map, union, null, dictionary of non-string | `TypeError` naming the column and the Arrow type; no file is written |

The file header carries file-level key/value metadata only, not per-column metadata, so there is no tag that could bring a
date or timestamp back as the same Arrow type. Cast first, for example `col.cast(pa.int64())` for dates and timestamps
(you keep the unit and tz yourself), `col.cast(pa.string())` for an ISO text form, or `col.cast(pa.float64())` for decimals.

### Pandas

```bash
pip install kore-fileformat pandas
```

```python
import kore_fileformat as kore

df = kore.to_pandas("data.kore")           # Kore → DataFrame
kore.from_pandas("output.kore", df)        # DataFrame → Kore
```

### Polars

```bash
pip install kore-fileformat polars pyarrow
```

```python
import kore_fileformat as kore

df = kore.to_polars("data.kore")           # Kore → Polars DataFrame
kore.from_polars("output.kore", df)        # Polars → Kore
```

### DuckDB

```bash
pip install kore-fileformat duckdb pyarrow
```

```python
import kore_fileformat as kore

conn = kore.to_duckdb("data.kore", "sales")
result = conn.execute("SELECT SUM(price) FROM sales").fetchall()
```

### Apache Spark

```bash
pip install kore-fileformat pyspark pyarrow
```

```python
import kore_fileformat as kore
from pyspark.sql import SparkSession

spark = SparkSession.builder.appName("kore").getOrCreate()
df = kore.to_spark(spark, "data.kore")     # Kore → Spark DataFrame
df.createOrReplaceTempView("sales")
spark.sql("SELECT region, SUM(amount) FROM sales GROUP BY region").show()

kore.from_spark("output.kore", df)         # Spark → Kore
```

### Parquet (import/export)

```bash
pip install kore-fileformat pyarrow
```

```python
import kore_fileformat as kore

kore.to_parquet("data.kore", "data.parquet")     # Kore → Parquet
kore.from_parquet("output.kore", "data.parquet") # Parquet → Kore
```

### NumPy

```python
import kore_fileformat as kore

arrays = kore.to_numpy(block)                    # Kore → dict of ndarrays
kore.from_numpy("output.kore", {"x": np_arr})   # ndarrays → Kore
```

### Kafka Streaming

```python
import kore_fileformat as kore

msg = kore.to_kafka_message(block)     # serialize for Kafka producer
block = kore.from_kafka_message(msg)   # deserialize from Kafka consumer
```

### MongoDB

```python
import kore_fileformat as kore

docs = kore.to_mongodb_docs(block)            # Kore → list of dicts
block = kore.from_mongodb_docs(docs)          # list of dicts → Kore
```

## All Interop Functions

| Function | Direction | Requires |
|----------|-----------|----------|
| `to_arrow(path_or_block)` | Kore → PyArrow Table | `pyarrow` |
| `from_arrow(path, table)` | PyArrow Table → Kore | `pyarrow` |
| `to_pandas(path)` | Kore → DataFrame | `pandas` |
| `from_pandas(path, df)` | DataFrame → Kore | `pandas` |
| `to_polars(path)` | Kore → Polars DF | `polars`, `pyarrow` |
| `from_polars(path, df)` | Polars DF → Kore | `polars`, `pyarrow` |
| `to_duckdb(path, table, conn)` | Kore → DuckDB table | `duckdb`, `pyarrow` |
| `to_spark(spark, path)` | Kore → Spark DF | `pyspark`, `pyarrow` |
| `from_spark(path, df)` | Spark DF → Kore | `pyspark` |
| `to_parquet(path, out)` | Kore → Parquet | `pyarrow` |
| `from_parquet(kore, parquet)` | Parquet → Kore | `pyarrow` |
| `to_numpy(block)` | Kore → NumPy arrays | `numpy` |
| `from_numpy(path, arrays)` | NumPy → Kore | `numpy` |
| `to_kafka_message(block)` | Kore → bytes | — |
| `from_kafka_message(msg)` | bytes → Kore | — |
| `to_mongodb_docs(block)` | Kore → list[dict] | — |
| `from_mongodb_docs(docs)` | list[dict] → Kore | — |
