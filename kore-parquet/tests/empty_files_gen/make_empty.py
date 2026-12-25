r"""Writes the 0-row Parquet fixtures of `kore-parquet/tests/empty_files.rs` and `kore-sql/tests/empty_parquet.rs`
with pyarrow (synthetic data only).

    python -I make_empty.py OUT_DIR

empty.parquet       0 rows, one row group of 0 rows (pyarrow's write_table of an empty table)
empty_norg.parquet  0 rows, no row group at all (a writer opened and closed with nothing written)
small.parquet       3 rows of the same schema (the non-empty side of the joins)
Columns: id int64, f float64, s string, d date32, ts timestamp[us], b bool, dec decimal128(10,2).
"""
import datetime
import decimal
import os
import sys

import pyarrow as pa
import pyarrow.parquet as pq

SCHEMA = pa.schema([
    ("id", pa.int64()), ("f", pa.float64()), ("s", pa.string()), ("d", pa.date32()),
    ("ts", pa.timestamp("us")), ("b", pa.bool_()), ("dec", pa.decimal128(10, 2)),
])

out = sys.argv[1]
os.makedirs(out, exist_ok=True)
pq.write_table(SCHEMA.empty_table(), os.path.join(out, "empty.parquet"))
with pq.ParquetWriter(os.path.join(out, "empty_norg.parquet"), SCHEMA):
    pass
small = pa.table({
    "id": [1, 2, 3], "f": [1.5, None, 3.25], "s": ["a", "b", None],
    "d": [datetime.date(2024, 1, 1), datetime.date(2024, 1, 2), None],
    "ts": [datetime.datetime(2024, 1, 1, 10), None, datetime.datetime(2024, 1, 3, 12, 30)],
    "b": [True, False, None], "dec": [decimal.Decimal("1.10"), None, decimal.Decimal("3.30")],
}, schema=SCHEMA)
pq.write_table(small, os.path.join(out, "small.parquet"))
for n in ("empty", "empty_norg", "small"):
    md = pq.ParquetFile(os.path.join(out, n + ".parquet")).metadata
    print(n, "rows", md.num_rows, "row_groups", md.num_row_groups)
