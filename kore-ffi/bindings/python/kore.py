"""
kore.py -- Python bindings for the KORE engine (ctypes, Python 3.8+).

Covers:
  * DataBlock / ML API  (KoreBlock, KoreModel)
  * SQL Session API     (KoreSession, KoreResult, KoreError)

Build the native library first:
    cargo build --release -p kore-ffi

Then either:
    export KORE_LIB=/path/to/libkore_ffi.so   # override path
    python kore.py                             # smoke test
"""

import ctypes
import csv
import json
import math
import os
import re
import sys
import tempfile
from enum import IntEnum
from pathlib import Path
from typing import Dict, List, Optional, Union


# -- Library loading -----------------------------------------------------------

def _find_lib() -> ctypes.CDLL:
    """Search for the KORE shared library, respecting KORE_LIB env var."""
    env_path = os.environ.get("KORE_LIB")
    if env_path:
        return ctypes.CDLL(env_path)

    base = Path(__file__).resolve().parent
    search_roots = [
        base / ".." / ".." / ".." / "target" / "release",
        base / ".." / ".." / "target" / "release",
        base / ".." / "target" / "release",
        Path.cwd() / "target" / "release",
    ]
    names = {
        "win32":  "kore_ffi.dll",
        "linux":  "libkore_ffi.so",
        "darwin": "libkore_ffi.dylib",
    }
    lib_name = names.get(sys.platform, "libkore_ffi.so")

    for root in search_roots:
        candidate = (root / lib_name).resolve()
        if candidate.exists():
            return ctypes.CDLL(str(candidate))

    raise OSError(
        f"KORE shared library '{lib_name}' not found.\n"
        "Build with: cargo build --release -p kore-ffi\n"
        "Then set KORE_LIB=/path/to/lib or place the library in kore/target/release/"
    )


_lib: Optional[ctypes.CDLL] = None


def _get_lib() -> ctypes.CDLL:
    global _lib
    if _lib is None:
        _lib = _find_lib()
        _setup_signatures(_lib)
    return _lib


def _setup_signatures(lib: ctypes.CDLL) -> None:
    """Declare all C function signatures for type-safety and correct ABI."""
    # -- Error handling
    lib.kore_last_error.restype  = ctypes.c_char_p
    lib.kore_last_error.argtypes = []

    # -- DataBlock
    lib.kore_block_new.restype   = ctypes.c_void_p
    lib.kore_block_new.argtypes  = []
    lib.kore_block_free.restype  = None
    lib.kore_block_free.argtypes = [ctypes.c_void_p]

    lib.kore_block_num_rows.restype  = ctypes.c_uint64
    lib.kore_block_num_rows.argtypes = [ctypes.c_void_p]
    lib.kore_block_num_cols.restype  = ctypes.c_uint32
    lib.kore_block_num_cols.argtypes = [ctypes.c_void_p]

    lib.kore_block_add_f64.restype  = ctypes.c_int
    lib.kore_block_add_f64.argtypes = [
        ctypes.c_void_p, ctypes.c_char_p,
        ctypes.POINTER(ctypes.c_double), ctypes.c_uint64,
    ]
    lib.kore_block_add_i64.restype  = ctypes.c_int
    lib.kore_block_add_i64.argtypes = [
        ctypes.c_void_p, ctypes.c_char_p,
        ctypes.POINTER(ctypes.c_int64), ctypes.c_uint64,
    ]
    lib.kore_block_get_f64.restype  = ctypes.c_int64
    lib.kore_block_get_f64.argtypes = [
        ctypes.c_void_p, ctypes.c_char_p,
        ctypes.POINTER(ctypes.c_double), ctypes.c_uint64,
    ]

    # -- HashJoin
    lib.kore_hash_join.restype  = ctypes.c_void_p
    lib.kore_hash_join.argtypes = [
        ctypes.c_void_p, ctypes.c_void_p,
        ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int,
    ]

    # -- ML Models
    lib.kore_model_new.restype   = ctypes.c_void_p
    lib.kore_model_new.argtypes  = [ctypes.c_int, ctypes.c_int, ctypes.c_int]
    lib.kore_model_free.restype  = None
    lib.kore_model_free.argtypes = [ctypes.c_void_p]

    lib.kore_model_fit.restype  = ctypes.c_int
    lib.kore_model_fit.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_double), ctypes.c_uint64, ctypes.c_uint64,
        ctypes.POINTER(ctypes.c_double),
    ]
    lib.kore_model_predict.restype  = ctypes.c_int
    lib.kore_model_predict.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_double), ctypes.c_uint64, ctypes.c_uint64,
        ctypes.POINTER(ctypes.c_double),
    ]

    # -- SQL Session
    lib.kore_session_new.restype   = ctypes.c_void_p
    lib.kore_session_new.argtypes  = []
    lib.kore_session_free.restype  = None
    lib.kore_session_free.argtypes = [ctypes.c_void_p]

    lib.kore_session_load_csv.restype  = ctypes.c_int
    lib.kore_session_load_csv.argtypes = [
        ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p,
    ]
    lib.kore_session_register_block.restype  = ctypes.c_int
    lib.kore_session_register_block.argtypes = [
        ctypes.c_void_p, ctypes.c_char_p, ctypes.c_void_p,
    ]
    # kore_session_query returns a heap-allocated char* that must be freed
    lib.kore_session_query.restype  = ctypes.c_void_p
    lib.kore_session_query.argtypes = [ctypes.c_void_p, ctypes.c_char_p]

    lib.kore_session_row_count.restype  = ctypes.c_int64
    lib.kore_session_row_count.argtypes = [ctypes.c_void_p, ctypes.c_char_p]

    lib.kore_free_string.restype  = None
    lib.kore_free_string.argtypes = [ctypes.c_void_p]

    # Newer session calls. Declared only if the DLL has them, so an older DLL still loads.
    _opt = [
        ("kore_session_load_kore",      ctypes.c_int,    [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p]),
        ("kore_session_save_kore",      ctypes.c_int,    [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p]),
        ("kore_session_load_parquet",   ctypes.c_int,    [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p]),
        ("kore_session_load_csv_rfc",   ctypes.c_int64,  [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]),
        ("kore_session_query_columns",  ctypes.c_void_p, [ctypes.c_void_p, ctypes.c_char_p]),
        ("kore_session_query_num_rows", ctypes.c_int64,  [ctypes.c_void_p, ctypes.c_char_p]),
        ("kore_session_load_parquet_prefix", ctypes.c_void_p,
         [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p,
          ctypes.c_int, ctypes.c_int, ctypes.c_int64]),
        ("kore_session_load_parquet_prefix_cached", ctypes.c_void_p,
         [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p,
          ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_char_p]),
        ("kore_session_load_parquet_prefix_ex", ctypes.c_void_p,
         [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p,
          ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_char_p, ctypes.c_int]),
        ("kore_session_load_iceberg", ctypes.c_void_p,
         [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int64, ctypes.c_int64,
          ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int, ctypes.c_int, ctypes.c_int]),
        ("kore_session_lookup", ctypes.c_void_p,
         [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_int64), ctypes.c_size_t,
          ctypes.c_char_p]),
        ("kore_session_lookup_text", ctypes.c_void_p,
         [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_char_p), ctypes.c_size_t,
          ctypes.c_char_p]),
        ("kore_session_register_laws",  ctypes.c_void_p, [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p]),
        ("kore_session_laws_used",      ctypes.c_void_p, [ctypes.c_void_p]),
        ("kore_session_set_laws_enabled", ctypes.c_int,  [ctypes.c_void_p, ctypes.c_int]),
        ("kore_session_set_dquote_strings", ctypes.c_int, [ctypes.c_void_p, ctypes.c_int]),
        ("kore_session_save_evidence", ctypes.c_int, [ctypes.c_void_p, ctypes.c_char_p]),
        ("kore_evidence_replay", ctypes.c_void_p, [ctypes.c_char_p]),
        ("kore_build_file_index", ctypes.c_void_p,
         [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]),
        ("kore_session_load_with_file_index", ctypes.c_void_p,
         [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_char_p, ctypes.POINTER(ctypes.c_int64), ctypes.c_size_t,
          ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int, ctypes.c_int, ctypes.c_int]),
    ]
    for name, restype, argtypes in _opt:
        fn = getattr(lib, name, None)
        if fn is not None:
            fn.restype = restype
            fn.argtypes = argtypes


class KoreError(RuntimeError):
    """An error reported by the KORE engine.

    ``engine_message`` is the engine's own text (from ``kore_last_error``);
    ``sql`` is the statement that failed, when there was one.
    """

    def __init__(self, engine_message: str, sql: Optional[str] = None, context: str = "") -> None:
        self.engine_message = engine_message
        self.sql = sql
        msg = "KORE error: " + (engine_message or "(no message)")
        if context:
            msg += f" [{context}]"
        if sql is not None:
            msg += f"\n  SQL: {sql}"
        super().__init__(msg)


def _last_error_text(lib: ctypes.CDLL) -> str:
    err = lib.kore_last_error()
    return err.decode("utf-8", errors="replace") if err else ""


def _check_error(lib: ctypes.CDLL) -> None:
    err = _last_error_text(lib)
    if err:
        raise KoreError(err)


# -- KoreBlock -----------------------------------------------------------------

class KoreBlock:
    """In-memory columnar DataBlock. Supports f64 and i64 columns."""

    def __init__(self, _handle: Optional[int] = None) -> None:
        lib = _get_lib()
        self._lib = lib
        self._ptr = _handle if _handle is not None else lib.kore_block_new()
        if not self._ptr:
            _check_error(lib)
            raise RuntimeError("kore_block_new() returned NULL")

    def __del__(self) -> None:
        if getattr(self, "_ptr", None):
            self._lib.kore_block_free(self._ptr)
            self._ptr = None

    @property
    def num_rows(self) -> int:
        return int(self._lib.kore_block_num_rows(self._ptr))

    @property
    def num_cols(self) -> int:
        return int(self._lib.kore_block_num_cols(self._ptr))

    def add_f64(self, name: str, data: List[float]) -> None:
        """Add a float64 column. Use math.nan for NULL values."""
        arr = (ctypes.c_double * len(data))(*data)
        rc = self._lib.kore_block_add_f64(
            self._ptr, name.encode(), arr, ctypes.c_uint64(len(data))
        )
        if rc != 0:
            _check_error(self._lib)

    def add_i64(self, name: str, data: List[int]) -> None:
        """Add an int64 column. Use -(2**63) for NULL values."""
        arr = (ctypes.c_int64 * len(data))(*data)
        rc = self._lib.kore_block_add_i64(
            self._ptr, name.encode(), arr, ctypes.c_uint64(len(data))
        )
        if rc != 0:
            _check_error(self._lib)

    def get_f64(self, col: str) -> List[float]:
        """Read a float64 column as a Python list."""
        n = self.num_rows
        buf = (ctypes.c_double * n)()
        rc = self._lib.kore_block_get_f64(
            self._ptr, col.encode(), buf, ctypes.c_uint64(n)
        )
        if rc < 0:
            _check_error(self._lib)
        return list(buf[:rc])

    def join(
        self,
        right: "KoreBlock",
        left_key: str,
        right_key: str,
        how: str = "inner",
    ) -> "KoreBlock":
        """Hash-join this block with *right*. how in {'inner','left','full'}."""
        join_type = {"inner": 0, "left": 1, "full": 2}.get(how.lower(), 0)
        ptr = self._lib.kore_hash_join(
            self._ptr, right._ptr,
            left_key.encode(), right_key.encode(),
            ctypes.c_int(join_type),
        )
        if not ptr:
            _check_error(self._lib)
        return KoreBlock(_handle=ptr)

    @staticmethod
    def from_dict(d: Dict[str, List]) -> "KoreBlock":
        """Build a KoreBlock from {column_name: [values]} dict."""
        block = KoreBlock()
        for name, values in d.items():
            if values and isinstance(values[0], int):
                block.add_i64(name, values)
            else:
                block.add_f64(name, [float(v) for v in values])
        return block

    def __repr__(self) -> str:
        return f"KoreBlock(rows={self.num_rows}, cols={self.num_cols})"


# -- ML Models -----------------------------------------------------------------

class ModelType(IntEnum):
    RF_REGRESSOR     = 0
    RF_CLASSIFIER    = 1
    GBM_REGRESSOR    = 2
    LINEAR_REGRESSOR = 3
    LOGISTIC         = 4
    KNN_REGRESSOR    = 5
    KNN_CLASSIFIER   = 6
    SVM              = 7


class KoreModel:
    """KORE built-in ML model (random forest, gradient boosting, linear, ...)."""

    def __init__(
        self,
        model_type: ModelType,
        param1: int = 100,
        param2: int = 3,
    ) -> None:
        lib = _get_lib()
        self._lib = lib
        self._ptr = lib.kore_model_new(
            ctypes.c_int(int(model_type)),
            ctypes.c_int(param1),
            ctypes.c_int(param2),
        )
        if not self._ptr:
            _check_error(lib)
            raise RuntimeError("kore_model_new() returned NULL")

    def __del__(self) -> None:
        if getattr(self, "_ptr", None):
            self._lib.kore_model_free(self._ptr)
            self._ptr = None

    def fit(self, X: List[List[float]], y: List[float]) -> "KoreModel":
        """Fit the model. X is a 2-D row-major list; y is the label vector."""
        n_rows = len(X)
        n_cols = len(X[0]) if X else 0
        x_flat = [v for row in X for v in row]
        x_arr = (ctypes.c_double * len(x_flat))(*x_flat)
        y_arr = (ctypes.c_double * n_rows)(*y)
        rc = self._lib.kore_model_fit(
            self._ptr, x_arr,
            ctypes.c_uint64(n_rows), ctypes.c_uint64(n_cols),
            y_arr,
        )
        if rc != 0:
            _check_error(self._lib)
        return self

    def predict(self, X: List[List[float]]) -> List[float]:
        """Return predictions for X."""
        n_rows = len(X)
        n_cols = len(X[0]) if X else 0
        x_flat = [v for row in X for v in row]
        x_arr = (ctypes.c_double * len(x_flat))(*x_flat)
        out = (ctypes.c_double * n_rows)()
        rc = self._lib.kore_model_predict(
            self._ptr, x_arr,
            ctypes.c_uint64(n_rows), ctypes.c_uint64(n_cols),
            out,
        )
        if rc != 0:
            _check_error(self._lib)
        return list(out)

    def __repr__(self) -> str:
        return "KoreModel()"


# -- SQL Session ---------------------------------------------------------------

_QUALIFIED = re.compile(r"^[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*\.([A-Za-z_]\w*)$")


def _display_names(names: List[str]) -> List[str]:
    """Drop a table qualifier (``t.x`` -> ``x``) unless that makes two names equal.

    Names that would still collide get a ``_2``, ``_3`` ... suffix so no column is lost.
    """
    short = []
    for n in names:
        m = _QUALIFIED.match(n)
        short.append(m.group(1) if m else n)
    counts: Dict[str, int] = {}
    for s in short:
        counts[s] = counts.get(s, 0) + 1
    out: List[str] = []
    used: set = set()
    for n, s in zip(names, short):
        name = s if counts[s] == 1 else n
        base, k = name, 2
        while name in used:
            name = f"{base}_{k}"
            k += 1
        used.add(name)
        out.append(name)
    return out


class KoreResult:
    """A query result: column names (SELECT order), KORE types and column lists."""

    __slots__ = ("names", "engine_names", "types", "columns", "num_rows")

    def __init__(self, engine_names: List[str], types: List[str], columns: List[list], num_rows: int) -> None:
        self.engine_names = engine_names
        self.names = _display_names(engine_names)
        self.types = types
        self.columns = columns
        self.num_rows = num_rows

    def to_dict(self) -> Dict[str, list]:
        return dict(zip(self.names, self.columns))

    def rows(self) -> List[tuple]:
        return list(zip(*self.columns)) if self.columns else [()] * self.num_rows

    def dicts(self) -> List[dict]:
        names = self.names
        return [dict(zip(names, r)) for r in zip(*self.columns)] if self.columns else [{} for _ in range(self.num_rows)]

    def __len__(self) -> int:
        return self.num_rows

    def __repr__(self) -> str:
        return f"KoreResult(rows={self.num_rows}, columns={self.names})"


class KoreSession:
    """
    SQL session backed by KORE's in-memory query engine (one session = one
    in-memory database). Load tables once, run many queries.

    Results carry every row with Python types: int (Int64, e.g. COUNT),
    float (Float64, full precision), str (text; dates / timestamps are ISO
    text in this engine), bool, and None for NULL. Errors raise KoreError
    with the engine's message.

    Example::

        with KoreSession() as s:
            s.load_csv("sales", "sales.csv")
            rows = s.query("SELECT region, SUM(amount) AS total FROM sales GROUP BY region")
            cols = s.query_columns("SELECT region, amount FROM sales")
    """

    def __init__(self, lib_path: Optional[str] = None) -> None:
        if lib_path:
            lib = ctypes.CDLL(lib_path)
            _setup_signatures(lib)
            self._lib = lib
        else:
            self._lib = _get_lib()
        self._ptr = self._lib.kore_session_new()
        if not self._ptr:
            raise KoreError(_last_error_text(self._lib), context="kore_session_new returned NULL")

    # -- helpers ---------------------------------------------------------------

    def _live(self) -> int:
        if not getattr(self, "_ptr", None):
            raise KoreError("session is closed")
        return self._ptr

    def _need(self, name: str):
        fn = getattr(self._lib, name, None)
        if fn is None:
            raise KoreError(f"{name} is not in this kore_ffi library; rebuild it: "
                            "cargo build --release -p kore-ffi")
        return fn

    def _load(self, fn_name: str, table: str, path: str) -> None:
        abs_path = str(Path(path).resolve())
        rc = self._need(fn_name)(self._live(), table.encode(), abs_path.encode())
        if rc != 0:
            raise KoreError(_last_error_text(self._lib), context=f"{fn_name} table={table!r} path={abs_path!r}")

    # -- Data loading ----------------------------------------------------------

    def load_csv(self, table: str, path: str, *, strict: bool = False, reader: str = "rfc") -> int:
        """Load a CSV file (header row) as a named table.

        reader="rfc" (default): the kore-io RFC 4180 reader (quoted commas and
        line breaks, ``""`` escapes, empty = NULL). Short rows are padded with
        NULL and extra fields dropped; the number of such malformed rows is
        returned. strict=True makes a malformed row an error.
        reader="line": the older kore-ffi line-based loader (kore_session_load_csv);
        records cannot span lines. Returns 0.
        """
        abs_path = str(Path(path).resolve())
        if reader == "line" or getattr(self._lib, "kore_session_load_csv_rfc", None) is None:
            if reader != "line":
                raise KoreError("kore_session_load_csv_rfc is not in this kore_ffi library; "
                                "rebuild it, or pass reader='line'")
            rc = self._lib.kore_session_load_csv(self._live(), table.encode(), abs_path.encode())
            if rc != 0:
                raise KoreError(_last_error_text(self._lib), context=f"load_csv table={table!r} path={abs_path!r}")
            return 0
        if reader != "rfc":
            raise ValueError("reader must be 'rfc' or 'line'")
        n = self._lib.kore_session_load_csv_rfc(self._live(), table.encode(), abs_path.encode(), 1 if strict else 0)
        if n < 0:
            raise KoreError(_last_error_text(self._lib), context=f"load_csv table={table!r} path={abs_path!r}")
        return int(n)

    def save_evidence(self, path: str) -> None:
        """Write the last evidence record (``SET evidence = on``) as a .kore table (docs/DIRECTION.md P1)."""
        rc = self._need("kore_session_save_evidence")(self._live(), str(Path(path).resolve()).encode())
        if rc != 0:
            raise KoreError(_last_error_text(self._lib), context=f"save_evidence path={path!r}")

    def replay_evidence(self, path: str) -> dict:
        """Re-run a stored evidence record in a fresh engine session from its recorded inputs only.
        Returns {"recorded", "replayed", "same", "inputs"}; raises KoreError when the inputs changed."""
        raw_ptr = self._need("kore_evidence_replay")(str(Path(path).resolve()).encode())
        if not raw_ptr:
            raise KoreError(_last_error_text(self._lib), context=f"replay_evidence path={path!r}")
        try:
            data = ctypes.string_at(raw_ptr)
        finally:
            self._lib.kore_free_string(raw_ptr)
        return json.loads(data)

    def load_parquet(self, table: str, path: str) -> None:
        """Load an Apache Parquet file as a named table."""
        self._load("kore_session_load_parquet", table, path)

    def load_kore(self, table: str, path: str) -> None:
        """Load a native .kore file as a named table."""
        self._load("kore_session_load_kore", table, path)

    def load_parquet_prefix(self, table: str, url: Union[str, List[str]], *, columns: Optional[List[str]] = None,
                            where: Optional[str] = None, threads: int = 0, prune: bool = True,
                            tail_guess: int = 0, cache_dir: Optional[str] = None,
                            hive_partitions: bool = False, probe: bool = True) -> dict:
        """Load every ``.parquet`` object under ``url`` as one table and return the scan report.

        ``url`` is ``s3://bucket/prefix`` (the DLL must be built with ``--features s3``;
        credentials and region come from the AWS default chain, e.g. ``AWS_PROFILE``) or a
        local directory, or a list of them (same bucket / same parent directory) scanned as one
        table with one work queue. ``where`` is a SQL boolean expression: row groups and whole objects
        whose min/max statistics rule it out are not fetched, and it is applied exactly.
        Only ``columns`` (plus the columns ``where`` names) are fetched. ``threads`` and
        ``tail_guess`` 0 = defaults (128 threads, 16 KiB). ``tail_guess`` bytes are read from each
        object's end to get its footer in one request; a smaller value fetches less when
        ``where`` skips many objects. ``cache_dir`` (default None = no cache): keep a local copy of
        every object whose listing has a modified time under ``cache_dir/<bucket>/`` and read
        unchanged ones (same size and modified time) from it on later loads. Use a temp/cache
        directory, never a repository.
        ``hive_partitions``: add a text column per ``name=value`` directory (e.g. ``EventDate``).
        ``probe``: read the integer columns of ``where`` first and skip objects with no match.
        """
        urls = [url] if isinstance(url, str) else list(url)
        urls = [u if u.startswith("s3://") else str(Path(u).resolve()) for u in urls]
        url = "\n".join(urls)
        cols = ",".join(columns) if columns else None
        args = [self._live(), table.encode(), url.encode(),
                cols.encode() if cols else None, where.encode("utf-8") if where else None,
                int(threads), 1 if prune else 0, int(tail_guess)]
        flags = (1 if hive_partitions else 0) | (0 if probe else 2)
        if flags or len(urls) > 1:
            raw_ptr = self._need("kore_session_load_parquet_prefix_ex")(
                *args, str(Path(cache_dir).resolve()).encode() if cache_dir else None, flags)
        elif cache_dir:
            raw_ptr = self._need("kore_session_load_parquet_prefix_cached")(
                *args, str(Path(cache_dir).resolve()).encode())
        else:
            raw_ptr = self._need("kore_session_load_parquet_prefix")(*args)
        if not raw_ptr:
            raise KoreError(_last_error_text(self._lib), context=f"load_parquet_prefix table={table!r} url={url!r}")
        try:
            data = ctypes.string_at(raw_ptr)
        finally:
            self._lib.kore_free_string(raw_ptr)
        return json.loads(data)

    def load_iceberg(self, table: str, location: str, *, columns: Optional[List[str]] = None,
                     where: Optional[str] = None, snapshot_id: int = 0, as_of_ms: int = 0,
                     threads: int = 0, prune: bool = True, probe: bool = True) -> dict:
        """Load a snapshot of an Apache Iceberg table and return the read report (docs/ICEBERG.md).

        ``location`` is a ``*.metadata.json`` or the table directory (its newest metadata file is read),
        ``s3://bucket/..`` (DLL built with ``--features s3``) or a local path. ``snapshot_id`` (non-zero)
        or ``as_of_ms`` (ms since epoch, the snapshot current then) choose an older snapshot; default is
        the current one. Position deletes are applied; equality deletes raise an error. ``where`` also
        skips manifests and data files by partition values and column bounds.
        """
        if not location.startswith(("s3://", "s3a://", "s3n://", "file:")):
            location = str(Path(location).resolve())
        cols = ",".join(columns) if columns else None
        raw_ptr = self._need("kore_session_load_iceberg")(
            self._live(), table.encode(), location.encode(), int(snapshot_id), int(as_of_ms),
            cols.encode() if cols else None, where.encode("utf-8") if where else None,
            int(threads), 1 if prune else 0, 0 if probe else 2)
        if not raw_ptr:
            raise KoreError(_last_error_text(self._lib), context=f"load_iceberg table={table!r} location={location!r}")
        try:
            data = ctypes.string_at(raw_ptr)
        finally:
            self._lib.kore_free_string(raw_ptr)
        return json.loads(data)

    def build_file_index(self, url: Union[str, List[str]], key_col: str, index_path: str, *, threads: int = 0) -> dict:
        """Read only the integer column ``key_col`` of every ``.parquet`` object under ``url`` (a prefix, a local
        directory, or a list of them) and save which objects / row groups hold each key to ``index_path``.
        Returns the build report. Use :meth:`load_with_file_index` to query it."""
        urls = [url] if isinstance(url, str) else list(url)
        urls = [u if u.startswith("s3://") else str(Path(u).resolve()) for u in urls]
        raw_ptr = self._need("kore_build_file_index")(
            "\n".join(urls).encode(), key_col.encode(), str(Path(index_path).resolve()).encode(), int(threads))
        return self._json_or_raise(raw_ptr, f"build_file_index key_col={key_col!r}")

    def load_with_file_index(self, table: str, index_path: str, keys: List[int], *, columns: Optional[List[str]] = None,
                             where: Optional[str] = None, threads: int = 0, verify: bool = True,
                             hive_partitions: bool = False, probe: bool = True) -> dict:
        """Load the rows whose key (the index's key column) is in ``keys``, reading only the objects the index
        points at. ``verify=True`` lists the prefixes again and also scans new or changed objects, so the result
        equals a full scan; ``verify=False`` trusts the index (fastest, for data that no longer changes)."""
        arr = (ctypes.c_int64 * len(keys))(*[int(k) for k in keys])
        cols = ",".join(columns) if columns else None
        raw_ptr = self._need("kore_session_load_with_file_index")(
            self._live(), table.encode(), str(Path(index_path).resolve()).encode(), arr, len(keys),
            cols.encode() if cols else None, where.encode("utf-8") if where else None,
            int(threads), 1 if verify else 0, (1 if hive_partitions else 0) | (0 if probe else 2))
        return self._json_or_raise(raw_ptr, f"load_with_file_index table={table!r}")

    def _json_or_raise(self, raw_ptr, context: str) -> dict:
        if not raw_ptr:
            raise KoreError(_last_error_text(self._lib), context=context)
        try:
            data = ctypes.string_at(raw_ptr)
        finally:
            self._lib.kore_free_string(raw_ptr)
        return json.loads(data)

    def save_kore(self, table: str, path: str) -> None:
        """Save a registered table to a native .kore file."""
        self._load("kore_session_save_kore", table, path)

    def load_table(self, name: str, data: List[dict]) -> None:
        """
        Load a list of dicts as a named table (written to a temporary CSV, loaded,
        then removed).
        """
        if not data:
            raise ValueError("data must contain at least one row")
        fieldnames = list(data[0].keys())
        with tempfile.NamedTemporaryFile(
            mode="w", suffix=".csv", delete=False, newline=""
        ) as fh:
            tmp_path = fh.name
            writer = csv.DictWriter(fh, fieldnames=fieldnames)
            writer.writeheader()
            writer.writerows(data)
        try:
            self.load_csv(name, tmp_path)
        finally:
            try:
                os.unlink(tmp_path)
            except OSError:
                pass

    def register_block(self, table: str, block: KoreBlock) -> None:
        """Register a KoreBlock as a named SQL table (data is copied)."""
        rc = self._lib.kore_session_register_block(
            self._live(), table.encode(), block._ptr
        )
        if rc != 0:
            raise KoreError(_last_error_text(self._lib), context=f"register_block table={table!r}")

    # -- Query -----------------------------------------------------------------

    def execute(self, sql: str) -> KoreResult:
        """Run *sql* and return a KoreResult (every row, typed, SELECT order)."""
        fn = getattr(self._lib, "kore_session_query_columns", None)
        if fn is None:
            raise KoreError("kore_session_query_columns is not in this kore_ffi library; "
                            "rebuild it: cargo build --release -p kore-ffi")
        raw_ptr = fn(self._live(), sql.encode("utf-8"))
        if not raw_ptr:
            raise KoreError(_last_error_text(self._lib), sql=sql)
        try:
            data = ctypes.string_at(raw_ptr)
        finally:
            self._lib.kore_free_string(raw_ptr)
        obj = json.loads(data)
        return KoreResult(obj["names"], obj["types"], obj["columns"], int(obj["num_rows"]))

    def lookup(self, table: str, key_col: str, keys: List, columns: Optional[List[str]] = None) -> KoreResult:
        """Rows of *table* whose *key_col* is one of *keys*, without SQL (key index, docs/KEY_INDEX.md).

        Same rows and order as ``SELECT <columns> FROM table WHERE key_col IN (keys)``. *keys* are
        ints (BIGINT column) or str / None (text column; None matches no row, as in SQL).
        """
        cols = ",".join(columns) if columns else None
        if keys and all(k is None or isinstance(k, str) for k in keys) and any(isinstance(k, str) for k in keys):
            fn = self._need("kore_session_lookup_text")
            arr = (ctypes.c_char_p * len(keys))(*[None if k is None else k.encode("utf-8") for k in keys])
        else:
            fn = self._need("kore_session_lookup")
            arr = (ctypes.c_int64 * len(keys))(*[int(k) for k in keys if k is not None])
            keys = [k for k in keys if k is not None]
        raw_ptr = fn(self._live(), table.encode(), key_col.encode(), arr, len(keys), cols.encode() if cols else None)
        if not raw_ptr and not keys:
            # no keys: the key type is unknown, so a text key column is retried as text
            err = _last_error_text(self._lib)
            if "not BIGINT" not in err:
                raise KoreError(err, context=f"lookup {table}.{key_col}")
            raw_ptr = self._need("kore_session_lookup_text")(
                self._live(), table.encode(), key_col.encode(), (ctypes.c_char_p * 0)(), 0,
                cols.encode() if cols else None)
        if not raw_ptr:
            raise KoreError(_last_error_text(self._lib), context=f"lookup {table}.{key_col}")
        try:
            data = ctypes.string_at(raw_ptr)
        finally:
            self._lib.kore_free_string(raw_ptr)
        obj = json.loads(data)
        return KoreResult(obj["names"], obj["types"], obj["columns"], int(obj["num_rows"]))

    def query(self, sql: str) -> List[dict]:
        """Run *sql*; list of dicts (keys in SELECT order), every row, typed values."""
        return self.execute(sql).dicts()

    def query_rows(self, sql: str) -> List[tuple]:
        """Run *sql*; list of tuples in SELECT column order."""
        return self.execute(sql).rows()

    def query_columns(self, sql: str) -> Dict[str, list]:
        """Run *sql*; dict of column name -> list of values (SELECT order)."""
        return self.execute(sql).to_dict()

    def query_num_rows(self, sql: str) -> int:
        """Run *sql* and return only the row count (nothing is serialised)."""
        n = self._need("kore_session_query_num_rows")(self._live(), sql.encode("utf-8"))
        if n < 0:
            raise KoreError(_last_error_text(self._lib), sql=sql)
        return int(n)

    def query_json(self, sql: str) -> List[dict]:
        """The older row-JSON path (kore_session_query): keys sorted, qualifiers stripped."""
        raw_ptr = self._lib.kore_session_query(self._live(), sql.encode("utf-8"))
        if not raw_ptr:
            raise KoreError(_last_error_text(self._lib), sql=sql)
        try:
            data = ctypes.string_at(raw_ptr)
        finally:
            self._lib.kore_free_string(raw_ptr)
        return json.loads(data)

    # -- Proven data laws (docs/LAWS.md) ---------------------------------------

    def _take_json(self, raw_ptr, context: str):
        if not raw_ptr:
            raise KoreError(_last_error_text(self._lib), context=context)
        try:
            return json.loads(ctypes.string_at(raw_ptr))
        finally:
            self._lib.kore_free_string(raw_ptr)

    def register_laws(self, table: str, codes: List[str]) -> dict:
        """Verify brain rule codes on every row of *table*; keep those that hold exactly.

        Returns {"accepted": [...], "rejected": [[code, violating_rows, first_row]], "unsupported": [[code, why]],
        "rows", "content_hash", "verify_ms"}. Any later change to the table drops the laws until registered again.
        """
        raw = self._need("kore_session_register_laws")(self._live(), table.encode(), "\n".join(codes).encode())
        return self._take_json(raw, f"register_laws table={table!r}")

    def laws_used(self) -> List[str]:
        """Audit lines of the laws the last query used (empty: none)."""
        return self._take_json(self._need("kore_session_laws_used")(self._live()), "laws_used")

    def set_laws_enabled(self, on: bool) -> None:
        """Use verified laws in queries (default) or not."""
        self._need("kore_session_set_laws_enabled")(self._live(), 1 if on else 0)

    def set_dquote_strings(self, on: bool) -> None:
        """Read "abc" as a string literal (Spark) instead of a quoted identifier (default, standard SQL)."""
        self._need("kore_session_set_dquote_strings")(self._live(), 1 if on else 0)

    # -- Metadata --------------------------------------------------------------

    def row_count(self, table: str) -> int:
        """Return the number of rows in *table*, or raise KeyError if absent."""
        n = self._lib.kore_session_row_count(self._live(), table.encode())
        if n < 0:
            raise KeyError(f"Table {table!r} not found in session")
        return int(n)

    # -- Lifecycle -------------------------------------------------------------

    def close(self) -> None:
        """Release the session (safe to call twice); also called by __del__."""
        if getattr(self, "_ptr", None):
            self._lib.kore_session_free(self._ptr)
            self._ptr = None

    def __del__(self) -> None:
        self.close()

    def __enter__(self) -> "KoreSession":
        return self

    def __exit__(self, *_) -> None:
        self.close()

    def __repr__(self) -> str:
        addr = hex(self._ptr) if getattr(self, "_ptr", None) else "closed"
        return f"KoreSession(ptr={addr})"


# -- Smoke test ----------------------------------------------------------------

if __name__ == "__main__":
    print("=== KORE Python bindings smoke test ===\n")

    # DataBlock API
    print("1. DataBlock API")
    block = KoreBlock()
    block.add_f64("x", [1.0, 2.0, 3.0, 4.0])
    block.add_i64("id", [10, 20, 30, 40])
    print(f"   {block}")
    print(f"   x column: {block.get_f64('x')}")

    # ML Model
    print("\n2. ML Model (LinearRegressor)")
    model = KoreModel(ModelType.LINEAR_REGRESSOR)
    X_train = [[1.0], [2.0], [3.0], [4.0], [5.0]]
    y_train = [2.0, 4.0, 6.0, 8.0, 10.0]
    model.fit(X_train, y_train)
    preds = model.predict([[6.0], [7.0]])
    print(f"   Predictions for x=6,7: {preds}")

    # SQL Session
    print("\n3. SQL Session API")
    with KoreSession() as sess:
        sess.load_table("t", [
            {"x": 1, "y": 2.0},
            {"x": 3, "y": 4.0},
            {"x": 5, "y": 6.0},
        ])
        print(f"   row_count('t') = {sess.row_count('t')}")
        print(f"   SELECT SUM(y): {sess.query('SELECT SUM(y) AS total FROM t')}")
        print(f"   WHERE x>1:     {sess.query('SELECT x, y FROM t WHERE x > 1')}")

    # Block -> Session roundtrip
    print("\n4. register_block -> SQL query")
    blk = KoreBlock.from_dict({"a": [10, 20, 30], "b": [1.1, 2.2, 3.3]})
    with KoreSession() as sess2:
        sess2.register_block("blk", blk)
        result = sess2.query("SELECT SUM(b) AS s FROM blk")
        print(f"   SUM(b): {result}")

    print("\nAll tests passed.")