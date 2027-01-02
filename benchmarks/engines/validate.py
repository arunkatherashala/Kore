"""Result validator: an engine's Arrow table against the DuckDB reference (rules in docs/BENCH_ENGINES.md)."""
import re
from decimal import Decimal, InvalidOperation

import numpy as np
import pandas as pd
import pyarrow as pa
import pyarrow.compute as pc

REL_TOL = 1e-8
ABS_TOL = 1e-9


class Mismatch(Exception):
    pass


def _plain(col):
    """One contiguous-friendly array without dictionary / view / large string encodings."""
    t = col.type
    if pa.types.is_dictionary(t):
        col = col.cast(t.value_type)
        t = col.type
    if pa.types.is_string(t) or pa.types.is_large_string(t) or str(t) in ("string_view", "utf8_view"):
        return col.cast(pa.large_string())
    return col


def _kind(t):
    if pa.types.is_boolean(t):
        return "bool"
    if pa.types.is_integer(t):
        return "int"
    if pa.types.is_floating(t):
        return "float"
    if pa.types.is_decimal(t):
        return "int" if t.scale == 0 else "decimal"
    return "str"  # strings, dates, timestamps


def _text(col):
    if pa.types.is_timestamp(col.type):
        col = col.cast(pa.timestamp("s", tz=col.type.tz), safe=False)
    return col if pa.types.is_large_string(col.type) else col.cast(pa.large_string())


def _np(col, fill):
    if col.null_count:
        col = pc.fill_null(col, pa.scalar(fill, type=col.type))
    return col.to_numpy(zero_copy_only=False)


def _floats(col, name):
    """Engine column as float64 (NULL filled with 0; the null mask is compared separately)."""
    t = col.type
    if pa.types.is_floating(t) or pa.types.is_integer(t):
        return _np(col.cast(pa.float64(), safe=False), 0.0)
    if pa.types.is_decimal(t):
        return np.array([0.0 if v is None else float(v) for v in col.to_pylist()], dtype=np.float64)
    if pa.types.is_large_string(t):
        s = pd.Series(col.to_numpy(zero_copy_only=False), dtype=object).fillna("0")
        try:
            return pd.to_numeric(s).to_numpy(dtype=np.float64)
        except (ValueError, TypeError) as e:
            raise Mismatch(f"{name}: text where a number is expected ({e})") from None
    raise Mismatch(f"{name}: type {t} where a number is expected")


def _decimals(col, name):
    try:
        return np.array([Decimal(0) if v is None else Decimal(v) for v in col.to_pylist()], dtype=object)
    except (InvalidOperation, ValueError, TypeError):
        raise Mismatch(f"{name}: value that is not a number") from None


def _column(ref, got, name, pandas_nulls):
    """Returns (sort_key_ref, sort_key_got, equal(ref_order, got_order) -> bool array, is_float)."""
    kind = _kind(ref.type)
    rnull = _np_mask(ref)
    gnull = _np_mask(got)
    if pandas_nulls and pa.types.is_floating(ref.type):
        rnull = rnull | np.isnan(_np(ref, 0.0))
    is_float = False

    if kind == "str":
        if not (pa.types.is_large_string(got.type) or pa.types.is_temporal(got.type) or pa.types.is_null(got.type)):
            raise Mismatch(f"{name}: type {got.type} where text is expected")
        # one dictionary over both sides gives equal strings equal codes, without making Python strings
        both = pa.concat_arrays([pc.fill_null(_text(c), pa.scalar("", pa.large_string())) for c in (ref, got)])
        codes = both.dictionary_encode().indices.to_numpy(zero_copy_only=False)
        a, b = codes[: len(ref)], codes[len(ref):]
    elif kind == "bool":
        if not (pa.types.is_boolean(got.type) or pa.types.is_null(got.type)):
            raise Mismatch(f"{name}: type {got.type} where a boolean is expected")
        a = _np(ref, False).astype(np.int8)
        b = _np(got.cast(pa.bool_()), False).astype(np.int8)
    elif pa.types.is_null(got.type):
        a, b = _floats(ref, name), np.zeros(len(got))
    elif kind == "int":
        if pa.types.is_integer(ref.type) and pa.types.is_integer(got.type):
            a = _np(ref.cast(pa.int64()), 0)
            b = _np(got.cast(pa.int64()), 0)
        else:
            a, b = _floats(ref, name), _floats(got, name)  # exact: integral values below 2^53
    elif kind == "decimal" and not pa.types.is_floating(got.type):
        da, db = _decimals(ref, name), _decimals(got, name)
        a, b = da.astype(np.float64), db.astype(np.float64)

        def eq_dec(ra, ga):
            return (rnull[ra] == gnull[ga]) & (rnull[ra] | (da[ra] == db[ga]).astype(bool))
        return a, b, eq_dec, True
    else:
        is_float = True
        a, b = _floats(ref, name), _floats(got, name)
        # a DECIMAL of scale s where DuckDB gives DOUBLE (avg): one unit in the last place
        extra = 10.0 ** -got.type.scale if kind == "float" and pa.types.is_decimal(got.type) else 0.0

        def eq_float(ra, ga):
            x, y = a[ra], b[ga]
            with np.errstate(invalid="ignore"):
                tol = np.maximum(np.maximum(REL_TOL * np.maximum(np.abs(x), np.abs(y)), ABS_TOL), extra * (1 + 1e-9))
                close = (x == y) | (np.abs(x - y) <= tol) | (np.isnan(x) & np.isnan(y))
            return (rnull[ra] == gnull[ga]) & (rnull[ra] | close)
        a = np.where(rnull, 0.0, a)
        b = np.where(gnull, 0.0, b)
        return a, b, eq_float, is_float

    def eq_exact(ra, ga):
        return (rnull[ra] == gnull[ga]) & (rnull[ra] | (a[ra] == b[ga]))
    # NULLs sort together
    ka = np.where(rnull, np.iinfo(np.int32).min, a)
    kb = np.where(gnull, np.iinfo(np.int32).min, b)
    return ka, kb, eq_exact, is_float


def _np_mask(col):
    return pc.is_null(col).to_numpy(zero_copy_only=False).astype(bool)


def order_keys(sql, names):
    """Output-column positions named by the top-level ORDER BY, or [] (no ORDER BY, or not over output names)."""
    depth, pos, low = 0, None, sql.lower()
    for m in re.finditer(r"'(?:[^']|'')*'|\(|\)|\border\s+by\b", low):
        tok = m.group(0)
        if tok == "(":
            depth += 1
        elif tok == ")":
            depth -= 1
        elif tok.startswith("order") and depth == 0:
            pos = m.end()
    if pos is None:
        return []
    tail = re.split(r"\blimit\b|;", low[pos:])[0]
    lower = [n.lower() for n in names]
    keys = []
    for item in tail.split(","):
        words = item.split()
        if not words:
            return []
        name = words[0].split(".")[-1].strip('"`')
        if name not in lower:
            return []
        keys.append(lower.index(name))
    return keys


def compare(ref, got, keys=(), pandas_nulls=False):
    """(True, '') or (False, reason). `keys`: positions of the ORDER BY columns in the output."""
    if got.num_rows != ref.num_rows:
        return False, f"row count {got.num_rows}, expected {ref.num_rows}"
    if got.num_columns != ref.num_columns:
        return False, f"column count {got.num_columns}, expected {ref.num_columns}"
    n = ref.num_rows
    if n == 0:
        return True, ""
    try:
        cols = []
        for i, name in enumerate(ref.column_names):
            r = _plain(ref.column(i)).combine_chunks()
            g = _plain(got.column(i)).combine_chunks()
            cols.append((name,) + _column(r, g, name, pandas_nulls))
        same = np.arange(n)
        for i in keys:
            name, _, _, eq, _ = cols[i]
            bad = ~eq(same, same)
            if bad.any():
                row = int(np.argmax(bad))
                return False, f"order column {name}: row {row} is {got.column(i)[row]}, expected {ref.column(i)[row]}"
        # multiset comparison: sort both by the exact columns first, then the rounded floats
        order = [c for c in cols if not c[4]] + [c for c in cols if c[4]]

        def perm(side):
            ks = []
            for c in order:
                k = c[1 + side]
                ks.append(np.round(k, 4) if c[4] else k)
            return np.lexsort(tuple(reversed(ks)))
        pr, pg = perm(0), perm(1)
        for i, (name, _, _, eq, _) in enumerate(cols):
            bad = ~eq(pr, pg)
            if bad.any():
                row = int(np.argmax(bad))
                return False, (f"column {name}: sorted row {row} is {got.column(i)[int(pg[row])]}, "
                               f"expected {ref.column(i)[int(pr[row])]}")
    except Mismatch as e:
        return False, str(e)
    except (pa.ArrowException, ValueError, TypeError, OverflowError) as e:
        return False, f"could not compare: {type(e).__name__}: {e}"[:300]
    return True, ""
