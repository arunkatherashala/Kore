"""One adapter per engine. Each is imported and used only inside its own worker process.

load()            memory mode: load the tables; file mode: register the files (no data read where the engine allows)
run(qid, sql)     the timed region: query to a complete result in the engine's own in-memory form
rows(result)      its row count
arrow(result)     the result as a pyarrow.Table, for validation (not timed)
cleanup()         releases what the previous run kept (not timed)
"""
import ctypes
import json
import os
import re

import pyarrow as pa

import suites


class Engine:
    def __init__(self, data, tables, mode, threads, suite, memory_gb):
        self.data, self.tables, self.mode, self.threads = data, tables, mode, threads
        self.suite, self.memory_gb = suite, memory_gb

    def path(self, table):
        return os.path.join(self.data, table + ".parquet")

    def rows(self, result):
        return result.num_rows

    def arrow(self, result):
        return result

    def cleanup(self):
        pass

    def close(self):
        pass


class DuckDB(Engine):
    def __init__(self, *a):
        super().__init__(*a)
        import duckdb
        self.version = duckdb.__version__
        self.con = duckdb.connect()
        self.con.execute(f"SET threads={self.threads}")

    def load(self):
        kind = "TABLE" if self.mode == "memory" else "VIEW"
        for t in self.tables:
            p = self.path(t).replace("\\", "/").replace("'", "''")
            self.con.execute(f"CREATE {kind} {t} AS SELECT * FROM read_parquet('{p}')")

    def run(self, qid, sql):
        cur = self.con.execute(sql)
        return (getattr(cur, "to_arrow_table", None) or cur.fetch_arrow_table)()


class Spark(Engine):
    def __init__(self, *a):
        super().__init__(*a)
        import pyspark
        from pyspark.sql import SparkSession
        self.version = pyspark.__version__
        self.spark = (SparkSession.builder.master(f"local[{self.threads}]").appName("bench")
                      .config("spark.driver.memory", f"{self.memory_gb}g")
                      .config("spark.driver.maxResultSize", "0").getOrCreate())
        self.spark.sql("SELECT 1").collect()  # start-up is complete only after a first job

    def load(self):
        for t in self.tables:
            df = self.spark.read.parquet(self.path(t))
            if self.mode == "memory":
                df = df.cache()
                df.count()
            df.createOrReplaceTempView(t)

    def run(self, qid, sql):
        return self.spark.sql(sql).toArrow()

    def close(self):
        self.spark.stop()


class DataFusion(Engine):
    def __init__(self, *a):
        super().__init__(*a)
        import datafusion
        self.version = datafusion.__version__
        self.ctx = datafusion.SessionContext(datafusion.SessionConfig().with_target_partitions(self.threads))

    def load(self):
        for t in self.tables:
            if self.mode == "file":
                self.ctx.register_parquet(t, self.path(t))
            else:
                # read by DataFusion itself (its own column types), kept partitioned
                parts = self.ctx.read_parquet(self.path(t)).collect_partitioned()
                batches = [b for p in parts for b in p]
                spread = [batches[i::self.threads] for i in range(self.threads)]
                self.ctx.register_record_batches(t, [p for p in spread if p] or [batches])

    def run(self, qid, sql):
        df = self.ctx.sql(sql)
        return df.collect(), df

    def rows(self, result):
        return sum(b.num_rows for b in result[0])

    def arrow(self, result):
        batches, df = result
        if not batches:
            return df.schema().empty_table()
        return pa.concat_tables([pa.Table.from_batches([b]) for b in batches], promote_options="permissive")


class Polars(Engine):
    def __init__(self, *a):
        super().__init__(*a)
        import polars as pl
        self.pl = pl
        self.version = pl.__version__
        self.frames = {}

    def load(self):
        for t in self.tables:
            if self.mode == "memory":
                self.frames[t] = self.pl.read_parquet(self.path(t)).lazy()
            else:
                self.frames[t] = self.pl.scan_parquet(self.path(t))
        if self.suite == "tpch":
            self.ctx = self.pl.SQLContext()
            for t, f in self.frames.items():
                self.ctx.register(t, f)

    def run(self, qid, sql):
        if self.suite == "tpch":
            return self.ctx.execute(sql).collect()
        return suites.polars_query(qid, self.frames.__getitem__).collect()

    def rows(self, result):
        return result.height

    def arrow(self, result):
        return result.to_arrow()


class Pandas(Engine):
    pandas_nulls = True

    def __init__(self, *a):
        super().__init__(*a)
        import pandas as pd
        self.pd = pd
        self.version = pd.__version__
        self.frames = {}

    def load(self):
        if self.mode == "memory":
            for t in self.tables:
                self.frames[t] = self.pd.read_parquet(self.path(t))

    def run(self, qid, sql):
        if self.mode == "memory":
            return suites.pandas_query(qid, self.frames.__getitem__)
        return suites.pandas_query(
            qid, lambda t: self.pd.read_parquet(self.path(t), columns=suites.pandas_columns(qid, t)))

    def rows(self, result):
        return len(result)

    def arrow(self, result):
        return pa.Table.from_pandas(result, preserve_index=False)


def parse_columns(text):
    """KORE's column-major JSON to Arrow, one column at a time so that large results do not need several copies."""
    dec = json.JSONDecoder()

    def value_after(key, start):
        i = text.index(f'"{key}":', start) + len(key) + 3
        return dec.raw_decode(text, i)
    names, i = value_after("names", 0)
    types, i = value_after("types", i)
    i = text.index('"columns":[', i) + len('"columns":[')
    kinds = {"int64": pa.int64(), "float64": pa.float64(), "bool": pa.bool_(), "str": pa.large_string()}
    arrays = []
    for c, t in enumerate(types):
        if c:
            i = text.index("[", i)
        col, i = dec.raw_decode(text, i)
        arrays.append(pa.array(col, type=kinds[t]))
        del col
    return pa.Table.from_arrays(arrays, names=names)


class Kore(Engine):
    """KORE through its C API (kore-ffi). KORE_LIB names the shared library."""

    def __init__(self, *a):
        super().__init__(*a)
        lib = ctypes.CDLL(os.environ["KORE_LIB"])
        p, s = ctypes.c_void_p, ctypes.c_char_p
        for name, res, args in (("kore_session_new", p, []), ("kore_session_free", None, [p]),
                                ("kore_session_load_parquet", ctypes.c_int, [p, s, s]),
                                ("kore_session_query_num_rows", ctypes.c_int64, [p, s]),
                                ("kore_session_query_columns", p, [p, s]),
                                ("kore_free_string", None, [p]), ("kore_last_error", s, [])):
            fn = getattr(lib, name)
            fn.restype, fn.argtypes = res, args
        self.lib = lib
        self.version = os.environ.get("KORE_COMMIT", "unknown commit")
        self.session = None
        self.stale = []

    def error(self):
        e = self.lib.kore_last_error()
        return RuntimeError(e.decode("utf-8", "replace") if e else "KORE returned an error without a message")

    def new_session(self, tables):
        session = self.lib.kore_session_new()
        for t in tables:
            if self.lib.kore_session_load_parquet(session, t.encode(), self.path(t).encode()) != 0:
                self.lib.kore_session_free(session)
                raise self.error()
        return session

    def load(self):
        if self.mode == "memory":
            self.session = self.new_session(self.tables)

    def _session_for(self, sql):
        if self.mode == "memory":
            return self.session
        used = [t for t in self.tables if re.search(rf"\b{t}\b", sql, re.I)]
        session = self.new_session(used)
        self.stale.append(session)  # freed outside the timed region
        return session

    def run(self, qid, sql):
        n = self.lib.kore_session_query_num_rows(self._session_for(sql), sql.encode())
        if n < 0:
            raise self.error()
        return n

    def rows(self, result):
        return result

    def export(self, qid, sql):
        """The same run, with the rows handed to the caller (the only way the C API does that: JSON)."""
        ptr = self.lib.kore_session_query_columns(self._session_for(sql), sql.encode())
        if not ptr:
            raise self.error()
        raw = ctypes.string_at(ptr)
        self.lib.kore_free_string(ptr)
        text = raw.decode("utf-8")
        del raw
        return parse_columns(text)

    def cleanup(self):
        while self.stale:
            self.lib.kore_session_free(self.stale.pop())


ENGINES = {"kore": Kore, "kore-old": Kore, "duckdb": DuckDB, "spark": Spark, "datafusion": DataFusion,
           "polars": Polars, "pandas": Pandas}
