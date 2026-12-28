"""
KORE File Format Python FFI Wrapper
=====================================

This module provides a high-level Python interface to the KORE columnar format
using ctypes to call the Rust kore-ffi C library.

Features:
  - Read/write KORE v2 binary files
  - Target set of 11 ACID features (not all implemented; see README): CRC32,
    stats, ZSTD, nested types, Bloom filters,
    AES-256-GCM encryption, schema evolution, append writes, MVCC/time travel,
    partition evolution, row-level deletes
  - Zero-copy mmap reads via Rust
  - Automatic codec selection (RAW ? LZ4 vs ZSTD)

Example:
    >>> import kore_fileformat as kore
    >>> 
    >>> # Write data
    >>> data = kore.DataBlock()
    >>> data.add_column('numbers', kore.DataType.I64, [1, 2, 3, 4, 5])
    >>> data.add_column('names', kore.DataType.STR, ['a', 'b', 'c', 'd', 'e'])
    >>> kore.write_file('/tmp/data.kore', data)
    >>> 
    >>> # Read data
    >>> data = kore.read_file('/tmp/data.kore')
    >>> print(data.columns)
    >>> print(data.num_rows)
    >>> 
    >>> # Time travel (MVCC)
    >>> data_v1 = kore.read_at_version(b'...', timestamp=1692000000)
    >>> 
    >>> # Encrypt with AES-256-GCM
    >>> encrypted = kore.encrypt_aes256('my_password', raw_bytes)
    >>> decrypted = kore.decrypt_aes256('my_password', encrypted)
"""

import ctypes
import json
import os
import re
from dataclasses import dataclass, field
from enum import IntEnum
from typing import Any, List, Optional, Tuple, Union
from pathlib import Path


# -----------------------------------------------------------------------------
# DATA TYPES & ENUMS
# -----------------------------------------------------------------------------

class DataType(IntEnum):
    """KORE data types (must match Rust DType enum)."""
    I64 = 1           # 64-bit signed integer
    F64 = 2           # 64-bit floating point
    BOOL = 3          # Boolean
    STR = 4           # UTF-8 string
    STR_DICT = 5      # Dictionary-encoded string
    ARRAY = 6         # Nested array
    STRUCT = 7        # Nested struct


class Compression(IntEnum):
    """KORE compression codecs (must match Rust Compression enum)."""
    RAW = 0           # No compression
    RLE = 1           # Run-length encoding
    DELTA = 2         # Delta encoding
    DICT = 3          # Dictionary encoding
    NAN_RAW = 4       # Special NaN handling
    DEFLATE = 5       # Deflate/LZ4
    ZSTD = 6          # ZSTD compression
    ZSTD_SHUFFLE = 7  # ZSTD over byte-shuffled records (opt-in: KORE_SHUFFLE=1)


# -----------------------------------------------------------------------------
# CORE CLASSES
# -----------------------------------------------------------------------------

@dataclass
class ColumnStats:
    """Column statistics for predicate pushdown."""
    min_value: Optional[Union[int, float]] = None
    max_value: Optional[Union[int, float]] = None
    null_count: int = 0
    cardinality: int = 0
    crc32: int = 0


@dataclass
class Column:
    """Column data container."""
    name: str
    dtype: DataType
    data: Union[List[int], List[float], List[bool], List[str]]
    stats: Optional[ColumnStats] = None

    def to_dict(self) -> dict:
        """Serialize column to dict."""
        return {
            'name': self.name,
            'type': self.dtype.name,
            'data': self.data,
            'stats': {
                'min': self.stats.min_value,
                'max': self.stats.max_value,
                'nulls': self.stats.null_count,
                'cardinality': self.stats.cardinality,
                'crc32': self.stats.crc32,
            } if self.stats else None,
        }


@dataclass
class DataBlock:
    """Multi-column data structure."""
    columns: List[Column] = field(default_factory=list)
    num_rows: int = 0

    def add_column(self, name: str, dtype: DataType, data: List[Any]) -> None:
        """Add a column to the data block."""
        if self.num_rows == 0:
            self.num_rows = len(data)
        elif len(data) != self.num_rows:
            raise ValueError(
                f"Column '{name}' has {len(data)} rows, "
                f"expected {self.num_rows}"
            )
        
        col = Column(name=name, dtype=dtype, data=data)
        self.columns.append(col)

    def get_column(self, name: str) -> Optional[Column]:
        """Get column by name."""
        return next((c for c in self.columns if c.name == name), None)

    @property
    def num_columns(self) -> int:
        """Number of columns."""
        return len(self.columns)

    def to_dict(self) -> dict:
        """Serialize data block to dict."""
        return {
            'num_rows': self.num_rows,
            'num_columns': self.num_columns,
            'columns': [c.to_dict() for c in self.columns],
        }


@dataclass
class VersionSnapshot:
    """MVCC version tracking for time travel."""
    version_id: int
    timestamp: int
    block_offset: int
    row_count: int
    prev_version: Optional[int] = None


@dataclass
class PartitionSpec:
    """Partition evolution support."""
    spec_id: int
    columns: List[int]
    transforms: List[str]
    parent_spec_id: Optional[int] = None


@dataclass
class DeleteVector:
    """Row-level delete bitmap for soft deletes."""
    bitmap: bytes
    cardinality: int
    timestamp: int


# -----------------------------------------------------------------------------
# FFI BINDINGS
# -----------------------------------------------------------------------------

class KoreNativeUnavailable(RuntimeError):
    """The Rust kore-ffi native library could not be loaded.

    Raised instead of a bare RuntimeError so callers (write_file/read_file)
    can fall back to the pure-Python implementation when it is safe to do so.
    """


class KoreFFI:
    """FFI wrapper for calling Rust KORE library functions."""

    _lib = None
    _unavailable_key = None  # candidates tuple that already failed to load

    @classmethod
    def _candidates(cls) -> List[str]:
        """Library locations to try, most explicit first."""
        _here = Path(__file__).resolve().parent
        _target = _here.parent / 'target' / 'release'  # repo checkout build

        lib_names = []
        # 1. library bundled in the platform wheel (package dir _kore_native/)
        _pkg = _here / '_kore_native'
        lib_names += [str(_pkg / n) for n in ('kore_ffi.dll', 'libkore_ffi.so', 'libkore_ffi.dylib')
                      if (_pkg / n).is_file()]
        # 2. explicit override
        env_lib = os.environ.get('KORE_FFI_LIB')
        if env_lib:
            lib_names.append(env_lib)
        lib_names += [
            str(_here / 'libkore_ffi.so'),             # Linux   (bundled with module)
            str(_here / 'libkore_ffi.dylib'),          # macOS   (bundled with module)
            str(_here / 'kore_ffi.dll'),               # Windows (bundled with module)
            str(_target / 'kore_ffi.dll'),             # Windows (built locally)
            str(_target / 'libkore_ffi.so'),           # Linux   (built locally)
            str(_target / 'libkore_ffi.dylib'),        # macOS   (built locally)
            'libkore_ffi.so',                          # Linux   (system library path)
            'libkore_ffi.dylib',                       # macOS   (system library path)
            'kore_ffi.dll',                            # Windows (system library path)
        ]
        return lib_names

    @classmethod
    def _load_library(cls) -> ctypes.CDLL:
        """Load the kore-ffi C library."""
        if cls._lib is not None:
            return cls._lib

        lib_names = cls._candidates()
        for lib_name in lib_names:
            try:
                cls._lib = ctypes.CDLL(lib_name)
                return cls._lib
            except OSError:
                continue

        raise KoreNativeUnavailable(
            f"Could not load kore-ffi library. "
            f"Build it with: cargo build --release -p kore-ffi, "
            f"or point KORE_FFI_LIB at a built library.\n"
            f"Tried: {[str(n) for n in lib_names]}"
        )

    @classmethod
    def get_library(cls) -> ctypes.CDLL:
        """Get loaded library instance."""
        if cls._lib is None:
            cls._load_library()
        return cls._lib

    @classmethod
    def is_available(cls) -> bool:
        """True when the native library can be loaded (loading it if needed).

        A failed load is cached per candidate list: without the library
        (pure-Python wheel) every read used to retry dlopen on every
        candidate path. Changing KORE_FFI_LIB changes the candidates, so
        a library that appears later is still picked up."""
        if cls._lib is not None:
            return True
        key = tuple(cls._candidates())
        if cls._unavailable_key == key:
            return False
        try:
            cls.get_library()
            return True
        except KoreNativeUnavailable:
            cls._unavailable_key = key
            return False


_native_fallback_warned = False


def _warn_native_fallback() -> None:
    """Warn once per process that the pure-Python path is being used."""
    global _native_fallback_warned
    if _native_fallback_warned:
        return
    _native_fallback_warned = True
    import warnings
    warnings.warn(
        "kore-fileformat: native kore-ffi library not found, using the "
        "pure-Python implementation (slower; files are marked "
        "'# Layout: python-1'). Build the library with "
        "'cargo build --release -p kore-ffi' or set KORE_FFI_LIB to use "
        "the native Rust path.",
        RuntimeWarning, stacklevel=3)


# -----------------------------------------------------------------------------
# HIGH-LEVEL API
# -----------------------------------------------------------------------------

def crc32(data: bytes) -> int:
    """Compute CRC32 checksum.
    
    Args:
        data: Bytes to checksum
        
    Returns:
        CRC32 checksum value
    """
    lib = KoreFFI.get_library()
    lib.kore_crc32.argtypes = [ctypes.c_char_p, ctypes.c_size_t]
    lib.kore_crc32.restype = ctypes.c_uint32
    return lib.kore_crc32(data, len(data))


# -- Fast bulk read (internal -- used by read_hybrid for .hkore files) ----------

def _read_bulk_fast(data: bytes, n_rows: int, cols_meta: list) -> 'DataBlock':
    """Internal bulk read -- array.frombytes for zero-loop column loading."""
    import struct, array as _arr
    block = DataBlock()
    pos = 0
    for name, dtype_byte in cols_meta:
        nbytes = n_rows * 8
        if dtype_byte == 1:
            a = _arr.array('d'); a.frombytes(data[pos:pos+nbytes])
            block.add_column(name, DataType.F64, a.tolist())
        else:
            a = _arr.array('q'); a.frombytes(data[pos:pos+nbytes])
            block.add_column(name, DataType.I64, a.tolist())
        pos += nbytes
    return block


# -- Rust FFI byte-level I/O (zero temp file) ----------------------------------

def _block_to_bytes_ffi(block: 'DataBlock') -> bytes:
    """Serialize DataBlock ? Rust KORE bytes (compressed, ACID)."""
    import ctypes as ct, array as _array
    lib = KoreFFI.get_library()
    lib.kore_block_new.restype = ct.c_void_p
    lib.kore_block_add_f64.argtypes = [ct.c_void_p, ct.c_char_p, ct.POINTER(ct.c_double), ct.c_size_t]
    lib.kore_block_add_i64.argtypes = [ct.c_void_p, ct.c_char_p, ct.POINTER(ct.c_longlong), ct.c_size_t]
    lib.kore_write_bytes.argtypes = [ct.c_void_p, ct.POINTER(ct.c_size_t)]
    lib.kore_write_bytes.restype = ct.c_void_p
    lib.kore_free_bytes.argtypes = [ct.c_void_p, ct.c_size_t]
    lib.kore_block_free.argtypes = [ct.c_void_p]

    handle = lib.kore_block_new()
    try:
        for col in block.columns:
            dn = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
            n = len(col.data); d = col.data
            if dn in ('F64', 'FLOAT64', '2'):
                if isinstance(d, _array.array) and d.typecode == 'd':
                    arr = (ct.c_double * n).from_buffer(d)       # zero-copy
                else:
                    a = _array.array('d', d)                     # C-level convert
                    arr = (ct.c_double * n).from_buffer(a)
                lib.kore_block_add_f64(handle, col.name.encode(), arr, n)
            else:
                if isinstance(d, _array.array) and d.typecode == 'q':
                    arr = (ct.c_longlong * n).from_buffer(d)
                else:
                    a = _array.array('q', d)
                    arr = (ct.c_longlong * n).from_buffer(a)
                lib.kore_block_add_i64(handle, col.name.encode(), arr, n)
        out_len = ct.c_size_t(0)
        ptr = lib.kore_write_bytes(handle, ct.byref(out_len))
        if not ptr:
            raise IOError('kore_write_bytes failed')
        kore_bytes = bytes(ct.cast(ptr, ct.POINTER(ct.c_uint8 * out_len.value)).contents)
        lib.kore_free_bytes(ptr, out_len.value)
        return kore_bytes
    finally:
        lib.kore_block_free(handle)


def _block_from_bytes_ffi(data: bytes) -> 'DataBlock':
    """Deserialize Rust KORE bytes ? DataBlock (buffer-protocol, no tolist)."""
    import ctypes as ct, array as _array
    lib = KoreFFI.get_library()
    lib.kore_read_bytes.argtypes = [ct.c_void_p, ct.c_size_t]
    lib.kore_read_bytes.restype = ct.c_void_p
    lib.kore_block_num_rows.argtypes = [ct.c_void_p]; lib.kore_block_num_rows.restype = ct.c_uint64
    lib.kore_block_num_cols.argtypes = [ct.c_void_p]; lib.kore_block_num_cols.restype = ct.c_uint32
    lib.kore_block_col_name.argtypes = [ct.c_void_p, ct.c_size_t]; lib.kore_block_col_name.restype = ct.c_char_p
    lib.kore_block_get_f64.argtypes = [ct.c_void_p, ct.c_char_p, ct.POINTER(ct.c_double), ct.c_uint64]; lib.kore_block_get_f64.restype = ct.c_int64
    lib.kore_block_get_i64.argtypes = [ct.c_void_p, ct.c_char_p, ct.POINTER(ct.c_longlong), ct.c_uint64]; lib.kore_block_get_i64.restype = ct.c_int64
    lib.kore_block_free.argtypes = [ct.c_void_p]
    has_type = hasattr(lib, 'kore_block_col_type')  # older DLLs lack it
    if has_type:
        lib.kore_block_col_type.argtypes = [ct.c_void_p, ct.c_size_t]; lib.kore_block_col_type.restype = ct.c_int

    buf = ct.create_string_buffer(data, len(data))  # copy data into ctypes buffer
    handle = lib.kore_read_bytes(buf, len(data))
    if not handle:
        raise IOError('kore_read_bytes failed')
    try:
        nrows = int(lib.kore_block_num_rows(handle))
        ncols = int(lib.kore_block_num_cols(handle))
        block = DataBlock(num_rows=nrows)
        for ci in range(ncols):
            raw_name = lib.kore_block_col_name(handle, ci)
            col_name = raw_name.decode('utf-8') if raw_name else f'col{ci}'
            ctype = lib.kore_block_col_type(handle, ci) if has_type else -1
            if ctype == 1 or ctype == -1:
                f64_buf = (ct.c_double * nrows)()
                n_f64 = lib.kore_block_get_f64(handle, col_name.encode(), f64_buf, nrows)
                if n_f64 > 0:
                    a = _array.array('d')
                    a.frombytes((ct.c_byte * (int(n_f64) * 8)).from_buffer(f64_buf))
                    block.add_column(col_name, DataType.F64, a)
                    continue
            if ctype == 0 or ctype == -1:
                i64_buf = (ct.c_longlong * nrows)()
                n_i64 = lib.kore_block_get_i64(handle, col_name.encode(), i64_buf, nrows)
                if n_i64 > 0:
                    a = _array.array('q')
                    a.frombytes((ct.c_byte * (int(n_i64) * 8)).from_buffer(i64_buf))
                    block.add_column(col_name, DataType.I64, a)
        return block
    finally:
        lib.kore_block_free(handle)


# .kore v3: KORE2 text header + Rust KORE binary (one format, human-readable + compressed)
_KORE_V3_MARKER = b'\x00KORE_V3\x00'

# Plaintext row preview in the header is OFF by default (privacy): pass
# preview_rows=5 to opt in. None / 0 / negative mean "no preview"; an explicit
# number is capped at MAX_PREVIEW_ROWS.
MAX_PREVIEW_ROWS = 100


def _preview_count(preview_rows, nrows: int) -> int:
    if preview_rows is None:
        return 0
    return max(0, min(int(preview_rows), MAX_PREVIEW_ROWS, nrows))


_ESCAPE_MARK = '# HeaderEscape: 1'
_ESCAPE_PREFIX = '# HeaderEscape: '


def _k3_check_escape_version(line: str) -> None:
    """Refuse a header escape version this reader does not know (never misparse the names)."""
    if line.rstrip() != _ESCAPE_MARK:
        raise ValueError(f"unknown header escape version in {line.rstrip()!r} (this reader knows 1): "
                         f"file written by a newer or foreign writer; upgrade kore-fileformat")


def _esc_name(name) -> str:
    """Escape a column name for a header line: no whitespace, control chars, '#'
    or newline survives, and a leading '[' (preview lines) is escaped too."""
    out = []
    for i, ch in enumerate(str(name)):
        o = ord(ch)
        if ch == '\\':
            out.append('\\\\')
        elif ch.isspace() or o < 32 or o == 127 or ch == '#' or (i == 0 and ch == '['):
            out.append('\\x%02x' % o if o < 256 else '\\u%04x' % o if o < 65536 else '\\U%08x' % o)
        else:
            out.append(ch)
    return ''.join(out)


_UNESC_RE = re.compile(r'\\(\\|x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8})')


def _unesc_name(text: str) -> str:
    def sub(m):
        g = m.group(1)
        return '\\' if g == '\\' else chr(int(g[1:], 16))
    return _UNESC_RE.sub(sub, text)


def _one_line(v) -> str:
    return str(v).replace(chr(10), ' ').replace(chr(13), ' ')



def _write_file_legacy(path: Union[str, Path], data_block: DataBlock, preview_rows: Optional[int] = 0) -> None:
    """Legacy layout: string dictionaries and null positions in the text header. Write .kore v3 � KORE2 text header + Rust KORE binary (compressed + ACID).
    Supports F64, I64, STR columns and None/null values."""
    import datetime, math
    import array as _array

    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)

    cols = data_block.columns
    nrows, ncols = data_block.num_rows, data_block.num_columns
    n_prev = _preview_count(preview_rows, nrows)

    str_dicts = {}      # col_name ? list of unique strings
    null_positions = {} # col_name ? sorted list of null row indices
    bool_cols = set()   # col names with DataType.BOOL
    encode_block = DataBlock()
    for col in cols:
        dn = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        d = col.data
        if dn in ('STR', 'STR_DICT'):
            unique = list(dict.fromkeys(d))
            if any(type(u) is not str for u in unique):  # None / non-str values: normalise
                d = ['' if v is None else str(v) for v in d]
                unique = list(dict.fromkeys(d))
            vid = {v: i for i, v in enumerate(unique)}
            str_dicts[col.name] = unique
            encode_block.add_column(f'__str_{col.name}', DataType.I64, list(map(vid.__getitem__, d)))
        elif dn in ('F64', 'FLOAT64', '2'):
            if not isinstance(d, _array.array) and None in d:
                null_positions[col.name] = [i for i, v in enumerate(d) if v is None]
                d = [float('nan') if v is None else v for v in d]
            encode_block.add_column(col.name, DataType.F64, d)
        elif dn == 'BOOL':
            bool_cols.add(col.name)  # store as I64 0/1, restore on read
            nulls = [i for i, v in enumerate(d) if v is None]
            if nulls:
                null_positions[col.name] = nulls
            encode_block.add_column(col.name, DataType.I64,
                                    [0 if v is None else int(bool(v)) for v in d])
        else:
            if not isinstance(d, _array.array) and None in d:
                null_positions[col.name] = [i for i, v in enumerate(d) if v is None]
                d = [0 if v is None else v for v in d]
            encode_block.add_column(col.name, col.dtype, d)
    encode_block.num_rows = nrows

    kore_bytes = _block_to_bytes_ffi(encode_block)

    text_lines = [
        "# KORE Format v3.0",
        f"# Created: {datetime.datetime.now().strftime('%Y-%m-%d %H:%M:%S')}",
        f"# Rows: {nrows:,}  Columns: {ncols}",
        f"# Compressed: {len(kore_bytes):,} bytes (Rust ZSTD/LZ4)",
        "# Schema:",
    ]
    for col in cols:
        dn = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        text_lines.append(f"#   {_esc_name(col.name):<20} {dn}")
    # Embed string dicts and null position maps in header. NOTE (format question):
    # the string dictionary here is REQUIRED for decoding this dialect (the binary
    # holds ids only), so unique strings are in the header even with preview off.
    for col_name, strings in str_dicts.items():
        text_lines.append(f"# StringDictJ {_esc_name(col_name)}: {json.dumps(strings)}")
    for col_name, positions in null_positions.items():
        text_lines.append(f"# NullRows {_esc_name(col_name)}: {','.join(map(str, positions))}")
    for col_name in bool_cols:
        text_lines.append(f"# BoolCol {_esc_name(col_name)}")
    text_lines.append(_ESCAPE_MARK)
    text_lines.append(f"# Preview (first {n_prev} rows):")
    for i in range(n_prev):
        parts = [f"{_one_line(col.name)}={_one_line(col.data[i])}" for col in cols]
        text_lines.append(f"#   [{' | '.join(parts)}]")
    text_lines.append("")
    text_body = '\n'.join(text_lines).encode('utf-8')

    binary_start = _HKORE_OFFSET_LINE + len(text_body) + len(_KORE_V3_MARKER)
    offset_line = f"KORE2 offset={binary_start:010d}\n".encode('utf-8')
    assert len(offset_line) == _HKORE_OFFSET_LINE

    with open(str(path), 'wb') as f:
        f.write(offset_line)
        f.write(text_body)
        f.write(_KORE_V3_MARKER)
        f.write(kore_bytes)


# -----------------------------------------------------------------------------
# PYTHON LAYOUT: same v3 envelope as the native layout (KORE2 text header +
# marker), but the binary section is the pure-Python write_kore payload instead
# of Rust KORE bytes, marked "# Layout: python-1". Written by write_file when
# the native library is unavailable (e.g. a plain `pip install` with no Rust
# toolchain), and readable by read_file with or without the native library.
# Bool/null restoration uses the same header lines as the legacy layout.
# -----------------------------------------------------------------------------
_PYTHON_LAYOUT = 'python-1'

import struct as _struct_mod
import zlib as _zlib_mod

_U32_LE = _struct_mod.Struct('<I')


def _str_raw_bytes(strs) -> bytes:
    """u32-LE length + UTF-8 bytes per string, joined (no per-element Python loop)."""
    if set(map(type, strs)) <= {str}:
        enc = list(map(str.encode, strs))
    else:
        enc = [str(s).encode('utf-8') for s in strs]
    return b''.join(_itertools.chain.from_iterable(
        zip(map(_U32_LE.pack, map(len, enc)), enc)))


def _decode_str_raw(raw, n: int) -> list:
    """Inverse of _str_raw_bytes for n strings."""
    u = _U32_LE.unpack_from
    out = []
    ap = out.append
    pos = 0
    for _ in range(n):
        e = pos + 4 + u(raw, pos)[0]
        ap(raw[pos + 4:e])
        pos = e
    return list(map(bytes.decode, out))


def _kore_payload(block, compression='zstd') -> bytes:
    """Bytes of a write_kore file (same bytes write_kore has always produced)."""
    def _compress(data, comp):
        if comp == 'zstd':
            try:
                import zstandard as zstd
                return 6, zstd.ZstdCompressor(level=3).compress(data)
            except ImportError:
                pass
        if comp == 'zlib':
            return 5, _zlib_mod.compress(data, 6)
        return 0, data  # Raw
    pack = _struct_mod.pack
    parts = [b'KORE', pack('<HIQ', 2, block.num_columns, block.num_rows)]
    for col in block.columns:
        dn = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        nb = col.name.encode('utf-8')
        dt = 2 if dn in ('F64', 'FLOAT64', '2') else (4 if dn in ('STR', 'STRING', '3') else 1)
        parts.append(pack('<H', len(nb)) + nb + pack('<B', dt))
    raws = []
    for col in block.columns:
        dn = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        if dn in ('STR', 'STRING', '3'):
            raws.append(_str_raw_bytes(col.data))
        else:
            tc = 'd' if dn in ('F64', 'FLOAT64', '2') else 'q'
            if isinstance(col.data, _array_mod.array):
                raws.append(col.data.tobytes())
            else:
                raws.append(_array_mod.array(tc, col.data).tobytes())
    # zlib/zstd release the GIL on large buffers: compress the columns on threads. Each column is
    # still compressed on its own with the same settings, so the output bytes do not change.
    workers = min(len(raws), os.cpu_count() or 1, 8)
    if workers > 1 and sum(map(len, raws)) >= (1 << 20):
        import concurrent.futures
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as ex:
            packed = list(ex.map(lambda r: _compress(r, compression), raws))
    else:
        packed = [_compress(r, compression) for r in raws]
    for raw, (comp_id, compressed) in zip(raws, packed):
        parts.append(pack('<BQQ', comp_id, len(raw), len(compressed)))
        parts.append(compressed)
    return b''.join(parts)


def _kore_parse_bytes(buf, want=None, as_list=False) -> 'DataBlock':
    """Decode write_kore bytes in memory; columns not in `want` (a set, None = all) are skipped
    by their stored length, never decompressed or decoded. `as_list` returns numeric columns as lists
    (decoded straight from the buffer) instead of arrays."""
    mv = memoryview(buf)
    if bytes(mv[:4]) != b'KORE':
        raise ValueError('Not a .kore file')
    _ver, ncols, nrows = _struct_mod.unpack_from('<HIQ', mv, 4)
    pos = 18
    schema = []
    for _ in range(ncols):
        nl = _struct_mod.unpack_from('<H', mv, pos)[0]
        pos += 2
        name = bytes(mv[pos:pos + nl]).decode('utf-8')
        pos += nl
        schema.append((name, mv[pos]))
        pos += 1
    todo = []
    for name, dtype in schema:
        comp_id, orig_len, comp_len = _struct_mod.unpack_from('<BQQ', mv, pos)
        pos += 17
        data = mv[pos:pos + comp_len]
        pos += comp_len
        if want is None or name in want:
            todo.append((name, dtype, comp_id, orig_len, data))

    def _inflate(item):
        _n, _d, comp_id, orig_len, data = item
        if comp_id == 6:
            import zstandard as zstd
            return zstd.ZstdDecompressor().decompress(data, max_output_size=orig_len)
        if comp_id == 5:
            return _zlib_mod.decompress(data)
        return bytes(data)

    workers = min(len(todo), os.cpu_count() or 1, 8)
    if workers > 1 and sum(t[3] for t in todo) >= (1 << 20):
        import concurrent.futures
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as ex:
            raws = list(ex.map(_inflate, todo))
    else:
        raws = [_inflate(t) for t in todo]
    block = DataBlock()
    for (name, dtype, _c, _o, _d), raw in zip(todo, raws):
        if dtype == 4:
            block.add_column(name, DataType.STR, _decode_str_raw(raw, nrows))
        elif as_list:
            block.add_column(name, DataType.F64 if dtype == 2 else DataType.I64,
                             memoryview(raw).cast('d' if dtype == 2 else 'q').tolist())
        else:
            a = _array_mod.array('d' if dtype == 2 else 'q')
            a.frombytes(raw)
            block.add_column(name, DataType.F64 if dtype == 2 else DataType.I64, a)
    block.num_rows = nrows
    return block


def _write_file_python(path: Union[str, Path], data_block: DataBlock, preview_rows: Optional[int] = 0) -> None:
    """write_file fallback used when the native kore-ffi library is missing."""
    import datetime, tempfile
    import array as _array

    cols = data_block.columns
    for col in cols:
        if _dtype_name(col) not in _NATIVE_DTYPES:
            raise KoreNativeUnavailable(
                f"column '{col.name}' has type {_dtype_name(col)}, which needs the "
                f"native kore-ffi library; build it with "
                f"'cargo build --release -p kore-ffi' or set KORE_FFI_LIB")
    _warn_native_fallback()

    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    nrows, ncols = data_block.num_rows, data_block.num_columns
    n_prev = _preview_count(preview_rows, nrows)

    null_positions = {}
    bool_cols = set()
    encode_block = DataBlock()
    for col in cols:
        dn = _dtype_name(col)
        d = col.data
        if dn in ('STR', 'STR_DICT'):
            if None in d:
                null_positions[col.name] = [i for i, v in enumerate(d) if v is None]
                d = ['' if v is None else v if type(v) is str else str(v) for v in d]
            elif not set(map(type, d)) <= {str}:
                d = [v if type(v) is str else str(v) for v in d]
            encode_block.add_column(col.name, DataType.STR, d)
        elif dn == 'BOOL':
            bool_cols.add(col.name)
            if None in d:
                null_positions[col.name] = [i for i, v in enumerate(d) if v is None]
                d = [0 if v is None else int(bool(v)) for v in d]
            else:
                d = [int(bool(v)) for v in d]
            encode_block.add_column(col.name, DataType.I64, d)
        elif dn == 'F64':
            if not isinstance(d, _array.array) and None in d:
                null_positions[col.name] = [i for i, v in enumerate(d) if v is None]
                d = [float('nan') if v is None else v for v in d]
            encode_block.add_column(col.name, DataType.F64, d)
        else:  # I64
            if not isinstance(d, _array.array) and None in d:
                null_positions[col.name] = [i for i, v in enumerate(d) if v is None]
                d = [0 if v is None else v for v in d]
            encode_block.add_column(col.name, DataType.I64, d)
    encode_block.num_rows = nrows

    # zlib is stdlib, so the payload is compressed on every install
    # (write_kore's zstd default silently stores raw without zstandard).
    payload = _kore_payload(encode_block, 'zlib')

    def one_line(v):
        return str(v).replace(chr(10), ' ').replace(chr(13), ' ')

    text_lines = [
        "# KORE Format v3.0",
        f"# Created: {datetime.datetime.now().strftime('%Y-%m-%d %H:%M:%S')}",
        f"# Rows: {nrows:,}  Columns: {ncols}",
        f"# Compressed: {len(payload):,} bytes (pure Python, zlib)",
        f"# Layout: {_PYTHON_LAYOUT}",
        "# Schema:",
    ]
    for col in cols:
        text_lines.append(f"#   {_esc_name(col.name):<20} {_dtype_name(col)}")
    for col_name, positions in null_positions.items():
        text_lines.append(f"# NullRows {_esc_name(col_name)}: {','.join(map(str, positions))}")
    for col_name in bool_cols:
        text_lines.append(f"# BoolCol {_esc_name(col_name)}")
    text_lines.append(_ESCAPE_MARK)
    text_lines.append(f"# Preview (first {n_prev} rows):")
    for i in range(n_prev):
        parts = [f"{_one_line(col.name)}={_one_line(col.data[i])}" for col in cols]
        text_lines.append(f"#   [{' | '.join(parts)}]")
    text_lines.append("")
    text_body = chr(10).join(text_lines).encode('utf-8')

    binary_start = _HKORE_OFFSET_LINE + len(text_body) + len(_KORE_V3_MARKER)
    offset_line = f"KORE2 offset={binary_start:010d}{chr(10)}".encode('utf-8')
    assert len(offset_line) == _HKORE_OFFSET_LINE

    with open(str(path), 'wb') as f:
        f.write(offset_line)
        f.write(text_body)
        f.write(_KORE_V3_MARKER)
        f.write(payload)


def _read_file_python(payload: bytes, null_positions, bool_cols, schema_order,
                      columns=None) -> DataBlock:
    """Decode a python-1 layout payload (see _write_file_python)."""
    raw_block = _kore_parse_bytes(payload, None if columns is None else set(columns), as_list=True)

    raw_by_name = {col.name: col for col in raw_block.columns}
    result = DataBlock(num_rows=raw_block.num_rows)
    for orig_name, dtype_str in schema_order:
        col = raw_by_name.get(orig_name)
        if col is None:
            continue
        data = col.data if type(col.data) is list else list(col.data)
        if null_positions.get(orig_name):
            for idx in null_positions[orig_name]:
                if 0 <= idx < len(data):
                    data[idx] = None
        if orig_name in bool_cols:
            data = [None if v is None else bool(v) for v in data]
            result.add_column(orig_name, DataType.BOOL, data)
        elif dtype_str in ('STR', 'STR_DICT'):
            result.add_column(orig_name, DataType.STR, data)
        else:
            result.add_column(orig_name, col.dtype, data)
    result.num_rows = raw_block.num_rows
    if result.num_columns == 0 and raw_block.num_columns > 0:
        result = raw_block
    if columns is not None:
        result = _select_columns(result, columns)
    return result


# -----------------------------------------------------------------------------
# NATIVE LAYOUT: typed columns (incl. strings, bools and nulls) live in the binary section.
# The text header only carries a preview and a "# Layout: native-1" marker.
# -----------------------------------------------------------------------------
import array as _array_mod
import itertools as _itertools
import operator as _operator

_NATIVE_LAYOUT = 'native-1'
_CODE_VALIDITY = bytes(0 if i == 255 else 1 for i in range(256))
_CODE_NULL_TO_ZERO = bytes(0 if i == 255 else i for i in range(256))
_NATIVE_DTYPES = ('I64', 'F64', 'BOOL', 'STR', 'STR_DICT')


def _dtype_name(col) -> str:
    return col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)


def _validity(d):
    """One byte per row (1 = valid), or None when no value is None."""
    if isinstance(d, _array_mod.array) or None not in d:
        return None
    return bytes(map(_operator.is_not, d, _itertools.repeat(None)))


def _bind_native(lib):
    if getattr(lib, '_kore_native_bound', False):
        return
    import ctypes as ct
    p = ct.POINTER
    lib.kore_block_new.restype = ct.c_void_p
    lib.kore_block_free.argtypes = [ct.c_void_p]
    for fn, ptr_t in (('kore_block_add_f64_v', p(ct.c_double)), ('kore_block_add_i64_v', p(ct.c_longlong))):
        f = getattr(lib, fn)
        f.argtypes = [ct.c_void_p, ct.c_char_p, ptr_t, ct.c_char_p, ct.c_uint64]
        f.restype = ct.c_int
    lib.kore_block_add_bool_v.argtypes = [ct.c_void_p, ct.c_char_p, ct.c_char_p, ct.c_char_p, ct.c_uint64]
    lib.kore_block_add_bool_v.restype = ct.c_int
    lib.kore_block_add_str_v.argtypes = [ct.c_void_p, ct.c_char_p, p(ct.c_uint32), ct.c_char_p,
                                         ct.c_uint64, ct.c_char_p, ct.c_uint64]
    lib.kore_block_add_str_v.restype = ct.c_int
    for fn, ptr_t in (('kore_block_get_f64_v', p(ct.c_double)), ('kore_block_get_i64_v', p(ct.c_longlong)),
                      ('kore_block_get_bool_v', p(ct.c_ubyte))):
        f = getattr(lib, fn)
        f.argtypes = [ct.c_void_p, ct.c_size_t, ptr_t, p(ct.c_ubyte), ct.c_uint64]
        f.restype = ct.c_int64
    lib.kore_block_str_bytes.argtypes = [ct.c_void_p, ct.c_size_t]
    lib.kore_block_str_bytes.restype = ct.c_int64
    lib.kore_block_get_str_v.argtypes = [ct.c_void_p, ct.c_size_t, p(ct.c_uint32), p(ct.c_ubyte),
                                         ct.c_uint64, p(ct.c_ubyte)]
    lib.kore_block_get_str_v.restype = ct.c_int64
    lib.kore_block_add_strdict_v.argtypes = [ct.c_void_p, ct.c_char_p, ct.c_char_p, ct.c_uint64, p(ct.c_uint32),
                                             ct.c_char_p, ct.c_uint64, ct.c_uint64]
    lib.kore_block_add_strdict_v.restype = ct.c_int
    lib.kore_block_strdict_info.argtypes = [ct.c_void_p, ct.c_size_t, p(ct.c_uint64), p(ct.c_uint64)]
    lib.kore_block_strdict_info.restype = ct.c_int
    lib.kore_block_get_strdict_v.argtypes = [ct.c_void_p, ct.c_size_t, p(ct.c_ubyte), p(ct.c_uint32), p(ct.c_ubyte)]
    lib.kore_block_get_strdict_v.restype = ct.c_int64
    lib.kore_block_col_type.argtypes = [ct.c_void_p, ct.c_size_t]
    lib.kore_block_col_type.restype = ct.c_int
    lib.kore_block_col_name.argtypes = [ct.c_void_p, ct.c_size_t]
    lib.kore_block_col_name.restype = ct.c_char_p
    lib.kore_block_num_rows.argtypes = [ct.c_void_p]
    lib.kore_block_num_rows.restype = ct.c_uint64
    lib.kore_block_num_cols.argtypes = [ct.c_void_p]
    lib.kore_block_num_cols.restype = ct.c_uint32
    lib.kore_write_bytes.argtypes = [ct.c_void_p, p(ct.c_size_t)]
    lib.kore_write_bytes.restype = ct.c_void_p
    lib.kore_read_bytes.argtypes = [ct.c_char_p, ct.c_size_t]
    lib.kore_read_bytes.restype = ct.c_void_p
    lib.kore_read_bytes_columns.argtypes = [ct.c_char_p, ct.c_size_t, p(ct.c_char_p), ct.c_size_t]
    lib.kore_read_bytes_columns.restype = ct.c_void_p
    lib.kore_write_bytes_groups.argtypes = [ct.c_void_p, ct.c_uint64, p(ct.c_size_t)]
    lib.kore_write_bytes_groups.restype = ct.c_void_p
    lib.kore_rowgroup_count.argtypes = [ct.c_char_p, ct.c_size_t]
    lib.kore_rowgroup_count.restype = ct.c_int64
    lib.kore_rowgroup_matching.argtypes = [ct.c_char_p, ct.c_size_t, ct.c_char_p, ct.c_double, ct.c_double, ct.c_uint32]
    lib.kore_rowgroup_matching.restype = ct.c_int64
    lib.kore_read_bytes_where.argtypes = [ct.c_char_p, ct.c_size_t, p(ct.c_char_p), ct.c_size_t,
                                          ct.c_char_p, ct.c_double, ct.c_double, ct.c_uint32]
    lib.kore_read_bytes_where.restype = ct.c_void_p
    lib.kore_free_bytes.argtypes = [ct.c_void_p, ct.c_size_t]
    lib.kore_last_error.restype = ct.c_char_p
    if hasattr(lib, 'kore_write_table'):  # added with kore-3 transforms 7-9; older libraries lack them
        lib.kore_write_table.argtypes = [ct.c_void_p, ct.c_uint32, p(ct.c_size_t)]
        lib.kore_write_table.restype = ct.c_void_p
        lib.kore_read_table.argtypes = [ct.c_char_p, ct.c_size_t, p(ct.c_char_p), ct.c_size_t]
        lib.kore_read_table.restype = ct.c_void_p
        lib.kore_block_dictify.argtypes = [ct.c_void_p, ct.c_size_t, ct.c_uint64]
        lib.kore_block_dictify.restype = ct.c_int64
        lib.kore_block_strdict32_info.argtypes = [ct.c_void_p, ct.c_size_t, p(ct.c_uint64), p(ct.c_uint64)]
        lib.kore_block_strdict32_info.restype = ct.c_int
        lib.kore_block_get_strdict32_v.argtypes = [ct.c_void_p, ct.c_size_t, ct.c_void_p, ct.c_void_p, ct.c_void_p]
        lib.kore_block_get_strdict32_v.restype = ct.c_int64
        lib.kore_block_add_strdict32_v.argtypes = [ct.c_void_p, ct.c_char_p, ct.c_void_p, ct.c_uint64, ct.c_void_p,
                                                   ct.c_char_p, ct.c_uint64, ct.c_uint64]
        lib.kore_block_add_strdict32_v.restype = ct.c_int
    if hasattr(lib, 'kore_block_add_str_nul'):  # Arrow-layout bulk export / import (round 3)
        lib.kore_block_export_fixed.argtypes = [ct.c_void_p, ct.c_size_t, ct.c_void_p, ct.c_uint64, ct.c_void_p,
                                                ct.c_uint64, p(ct.c_uint64)]
        lib.kore_block_export_fixed.restype = ct.c_int64
        lib.kore_block_export_str.argtypes = [ct.c_void_p, ct.c_size_t, ct.c_void_p, ct.c_void_p, ct.c_uint64,
                                              ct.c_void_p, ct.c_uint64, p(ct.c_uint64)]
        lib.kore_block_export_str.restype = ct.c_int64
        lib.kore_block_add_fixed_arrow.argtypes = [ct.c_void_p, ct.c_char_p, ct.c_uint32, ct.c_void_p, ct.c_void_p,
                                                   ct.c_uint64, ct.c_uint64]
        lib.kore_block_add_fixed_arrow.restype = ct.c_int
        lib.kore_block_add_str_arrow.argtypes = [ct.c_void_p, ct.c_char_p, ct.c_void_p, ct.c_void_p, ct.c_uint64,
                                                 ct.c_void_p, ct.c_uint64, ct.c_uint64]
        lib.kore_block_add_str_arrow.restype = ct.c_int
        lib.kore_block_add_str_nul.argtypes = [ct.c_void_p, ct.c_char_p, ct.c_void_p, ct.c_uint64, ct.c_uint64]
        lib.kore_block_add_str_nul.restype = ct.c_int
        lib.kore_block_append_columns.argtypes = [ct.c_void_p, ct.c_void_p]
        lib.kore_block_append_columns.restype = ct.c_int
    if hasattr(lib, 'kore_arrow_column'):  # columns decoded straight into Arrow layout (round 4)
        lib.kore_arrow_read.argtypes = [ct.c_char_p, ct.c_size_t, p(ct.c_char_p), ct.c_size_t, ct.c_uint32]
        lib.kore_arrow_read.restype = ct.c_void_p
        lib.kore_arrow_free.argtypes = [ct.c_void_p]
        lib.kore_arrow_free.restype = None
        lib.kore_arrow_shape.argtypes = [ct.c_void_p, p(ct.c_uint64)]
        lib.kore_arrow_shape.restype = ct.c_int64
        lib.kore_arrow_take.argtypes = [ct.c_void_p]
        lib.kore_arrow_take.restype = ct.c_void_p
        lib.kore_arrow_column.argtypes = [ct.c_void_p, ct.c_size_t, p(ct.c_char_p), p(ct.c_void_p), p(ct.c_uint64),
                                          p(ct.c_uint64)]
        lib.kore_arrow_column.restype = ct.c_int
    if hasattr(lib, 'kore_encoded_head'):  # columns encoded one by one (round 5)
        lib.kore_encode_block.argtypes = [ct.c_void_p, ct.c_uint32]
        lib.kore_encode_str_arrow.argtypes = [ct.c_char_p, ct.c_void_p, ct.c_void_p, ct.c_uint64, ct.c_void_p, ct.c_uint64,
                                              ct.c_uint64, ct.c_uint32]
        lib.kore_encode_str_nul.argtypes = [ct.c_char_p, ct.c_void_p, ct.c_uint64, ct.c_uint64, ct.c_uint32]
        lib.kore_encoded_head.argtypes = [p(ct.c_void_p), ct.c_size_t, p(ct.c_size_t)]
        lib.kore_encoded_payload.argtypes = [ct.c_void_p, ct.c_size_t, p(ct.c_uint64)]
        for f in ('kore_encode_block', 'kore_encode_str_arrow', 'kore_encode_str_nul', 'kore_encoded_head', 'kore_encoded_payload'):
            getattr(lib, f).restype = ct.c_void_p
        lib.kore_encoded_free.argtypes = [ct.c_void_p]
        lib.kore_encoded_free.restype = None
    lib._kore_native_bound = True


def _native_error(lib, what: str) -> Exception:
    msg = lib.kore_last_error()
    return IOError(f"{what}: {msg.decode('utf-8', 'replace')}" if msg else what)


def _add_string_column(lib, handle, name, d, valid, n):
    """Dictionary-encode a string column with at most 254 distinct values. Returns the FFI return
    code, or None when the column is not a good dictionary candidate."""
    import ctypes as ct
    uniq = list(dict.fromkeys(d))
    values = [u for u in uniq if u is not None]
    if len(values) > 254:
        return None
    if any(type(u) is not str for u in values):
        d = [None if v is None else str(v) for v in d]
        uniq = list(dict.fromkeys(d))
        values = [u for u in uniq if u is not None]
        if len(values) > 254:
            return None
    vid = {u: i for i, u in enumerate(values)}
    vid[None] = 255
    codes = bytes(map(vid.__getitem__, d))
    enc = [u.encode('utf-8') for u in values]
    offsets = _array_mod.array('I', [0])
    offsets.extend(_itertools.accumulate(map(len, enc)))
    dict_bytes = b''.join(enc)
    return lib.kore_block_add_strdict_v(handle, name, codes, n,
                                        (ct.c_uint32 * len(offsets)).from_buffer(offsets),
                                        dict_bytes, len(dict_bytes), len(values))


def _native_block_bytes(block: 'DataBlock', row_group_rows: Optional[int] = None) -> bytes:
    """Serialise a DataBlock into Rust KORE bytes with native typed columns."""
    import ctypes as ct
    lib = KoreFFI.get_library()
    _bind_native(lib)
    handle = lib.kore_block_new()
    try:
        for col in block.columns:
            dn = _dtype_name(col)
            d = col.data
            n = len(d)
            name = col.name.encode('utf-8')
            valid = _validity(d)
            if dn == 'I64':
                if valid is not None:
                    d = [0 if v is None else v for v in d]
                a = d if isinstance(d, _array_mod.array) and d.typecode == 'q' else _array_mod.array('q', d)
                rc = lib.kore_block_add_i64_v(handle, name, (ct.c_longlong * n).from_buffer(a), valid, n)
            elif dn == 'F64':
                if valid is not None:
                    d = [0.0 if v is None else v for v in d]
                a = d if isinstance(d, _array_mod.array) and d.typecode == 'd' else _array_mod.array('d', d)
                rc = lib.kore_block_add_f64_v(handle, name, (ct.c_double * n).from_buffer(a), valid, n)
            elif dn == 'BOOL':
                rc = lib.kore_block_add_bool_v(handle, name, bytes(map(bool, d)), valid, n)
            else:  # STR / STR_DICT
                rc = _add_string_column(lib, handle, name, d, valid, n)
                if rc is not None:
                    if rc != 0:
                        raise _native_error(lib, f"adding column '{col.name}' failed")
                    continue
                seq = d if valid is None else ['' if v is None else v for v in d]
                try:
                    enc = [s.encode('utf-8') for s in seq]
                except AttributeError:
                    enc = [str(s).encode('utf-8') for s in seq]
                offsets = _array_mod.array('I', [0])
                offsets.extend(_itertools.accumulate(map(len, enc)))
                data = b''.join(enc)
                if len(data) > 0xFFFFFFFF:
                    raise ValueError(f"string column '{col.name}' exceeds 4 GiB")
                rc = lib.kore_block_add_str_v(handle, name, (ct.c_uint32 * (n + 1)).from_buffer(offsets),
                                              data, len(data), valid, n)
            if rc != 0:
                raise _native_error(lib, f"adding column '{col.name}' failed")
        out_len = ct.c_size_t(0)
        if row_group_rows:
            ptr = lib.kore_write_bytes_groups(handle, int(row_group_rows), ct.byref(out_len))
        else:
            ptr = lib.kore_write_bytes(handle, ct.byref(out_len))
        if not ptr:
            raise _native_error(lib, 'kore_write_bytes failed')
        try:
            return ct.string_at(ptr, out_len.value)
        finally:
            lib.kore_free_bytes(ptr, out_len.value)
    finally:
        lib.kore_block_free(handle)


def _native_cols(kore_bytes: bytes, columns=None, where=None):
    """Decode Rust KORE bytes into raw column buffers: a list of
    (name, kind, values, valid, extra) with kind in i64/f64/bool/str; `valid` is None when every
    row is valid, else one byte per row. For str, values = uint32 offsets and extra = UTF-8 bytes."""
    import ctypes as ct
    lib = KoreFFI.get_library()
    _bind_native(lib)
    if where is not None:
        col, lo, hi = where
        enc = [c.encode('utf-8') for c in columns] if columns is not None else []
        flags = (1 if lo is not None else 0) | (2 if hi is not None else 0)
        handle = lib.kore_read_bytes_where(
            kore_bytes, len(kore_bytes), (ct.c_char_p * len(enc))(*enc) if columns is not None else None,
            len(enc), col.encode('utf-8'), float(lo if lo is not None else 0), float(hi if hi is not None else 0), flags)
    elif columns is None:
        handle = lib.kore_read_bytes(kore_bytes, len(kore_bytes))
    else:
        enc = [c.encode('utf-8') for c in columns]
        handle = lib.kore_read_bytes_columns(kore_bytes, len(kore_bytes), (ct.c_char_p * len(enc))(*enc), len(enc))
    if not handle:
        err = lib.kore_last_error()
        if (columns is not None or where is not None) and err and b'column not found' in err:
            raise KeyError(err.decode('utf-8', 'replace'))
        raise _native_error(lib, 'reading .kore data failed')
    cols = []
    try:
        n = int(lib.kore_block_num_rows(handle))
        for ci in range(int(lib.kore_block_num_cols(handle))):
            name = lib.kore_block_col_name(handle, ci).decode('utf-8')
            ctype = lib.kore_block_col_type(handle, ci)
            vbuf = (ct.c_ubyte * max(n, 1))()
            if ctype in (0, 1):
                ct_elem, typecode, getter, kind = ((ct.c_longlong, 'q', lib.kore_block_get_i64_v, 'i64') if ctype == 0
                                                  else (ct.c_double, 'd', lib.kore_block_get_f64_v, 'f64'))
                out = (ct_elem * max(n, 1))()
                if getter(handle, ci, out, vbuf, n) < 0:
                    raise _native_error(lib, f"reading column '{name}' failed")
                arr = _array_mod.array(typecode)
                arr.frombytes(memoryview(out).cast('B')[:n * arr.itemsize])
                values, extra = arr, None
            elif ctype == 2:
                out = (ct.c_ubyte * max(n, 1))()
                if lib.kore_block_get_bool_v(handle, ci, out, vbuf, n) < 0:
                    raise _native_error(lib, f"reading column '{name}' failed")
                kind, values, extra = 'bool', bytes(out)[:n], None
            elif ctype == 4:
                dl, db = ct.c_uint64(0), ct.c_uint64(0)
                lib.kore_block_strdict_info(handle, ci, ct.byref(dl), ct.byref(db))
                codes = (ct.c_ubyte * max(n, 1))()
                doffs = (ct.c_uint32 * (dl.value + 1))()
                dbuf = (ct.c_ubyte * max(db.value, 1))()
                if lib.kore_block_get_strdict_v(handle, ci, codes, doffs, dbuf) < 0:
                    raise _native_error(lib, f"reading column '{name}' failed")
                code_bytes = bytes(codes)[:n]
                d_offsets = _array_mod.array('I')
                d_offsets.frombytes(memoryview(doffs).cast('B'))
                vb = None if 255 not in code_bytes else code_bytes.translate(_CODE_VALIDITY)
                cols.append((name, 'dict', code_bytes, vb, (d_offsets, ct.string_at(dbuf, db.value))))
                continue
            elif ctype == 3:
                total = lib.kore_block_str_bytes(handle, ci)
                if total < 0:
                    raise _native_error(lib, f"reading column '{name}' failed")
                offs = (ct.c_uint32 * (n + 1))()
                sbuf = (ct.c_ubyte * max(total, 1))()
                if lib.kore_block_get_str_v(handle, ci, offs, sbuf, total, vbuf) < 0:
                    raise _native_error(lib, f"reading column '{name}' failed")
                kind = 'str'
                values = _array_mod.array('I')
                values.frombytes(memoryview(offs).cast('B'))
                extra = ct.string_at(sbuf, total)
            else:
                raise ValueError(f"unsupported column type {ctype} for '{name}'")
            vb = bytes(vbuf)[:n]
            cols.append((name, kind, values, None if 0 not in vb else vb, extra))
        return n, cols
    finally:
        lib.kore_block_free(handle)


def _decode_strings(offsets, data: bytes, valid):
    text = data.decode('utf-8')
    nxt = _itertools.islice(offsets, 1, None)
    if len(text) == len(data):  # ASCII: byte offsets are character offsets
        out = [text[a:b] for a, b in zip(offsets, nxt)]
    else:
        out = [data[a:b].decode('utf-8') for a, b in zip(offsets, nxt)]
    if valid is not None:
        out = [s if ok else None for s, ok in zip(out, valid)]
    return out


def _block_from_native(kore_bytes: bytes, columns=None, where=None) -> 'DataBlock':
    n, cols = _native_cols(kore_bytes, columns, where)
    block = DataBlock(num_rows=n)
    for name, kind, values, valid, extra in cols:
        if kind == 'dict':
            table = _decode_strings(extra[0], extra[1], None)
            table += [None] * (256 - len(table))
            block.add_column(name, DataType.STR, list(map(table.__getitem__, values)))
        elif kind == 'str':
            block.add_column(name, DataType.STR, _decode_strings(values, extra, valid))
        elif kind == 'bool':
            data = [bool(v) for v in values] if valid is None else [bool(v) if ok else None for v, ok in zip(values, valid)]
            block.add_column(name, DataType.BOOL, data)
        else:
            data = values if valid is None else [v if ok else None for v, ok in zip(values, valid)]
            block.add_column(name, DataType.I64 if kind == 'i64' else DataType.F64, data)
    return block


def _arrow_from_native(kore_bytes: bytes, columns=None, where=None):
    return _arrow_from_cols(*_native_cols(kore_bytes, columns, where))


def _arrow_from_cols(n, cols):
    import pyarrow as pa

    def bitmap(valid):
        if valid is None:
            return None, 0
        mask = pa.Array.from_buffers(pa.uint8(), n, [None, pa.py_buffer(valid)]).cast(pa.bool_())
        return mask.buffers()[1], valid.count(0)

    arrays = {}
    for name, kind, values, valid, extra in cols:
        bm, nulls = bitmap(valid)
        if kind in ('i64', 'f64'):
            arrays[name] = pa.Array.from_buffers(pa.int64() if kind == 'i64' else pa.float64(), n,
                                                 [bm, pa.py_buffer(values)], null_count=nulls)
        elif kind == 'dict':
            strings = pa.array(_decode_strings(extra[0], extra[1], None), type=pa.string())
            idx = pa.Array.from_buffers(pa.uint8(), n, [bm, pa.py_buffer(values.translate(_CODE_NULL_TO_ZERO))],
                                        null_count=nulls)
            arrays[name] = pa.DictionaryArray.from_arrays(idx, strings).dictionary_decode()
        elif kind == 'bool':
            bits = pa.Array.from_buffers(pa.uint8(), n, [None, pa.py_buffer(values)]).cast(pa.bool_())
            arrays[name] = pa.Array.from_buffers(pa.bool_(), n, [bm, bits.buffers()[1]], null_count=nulls)
        elif len(extra) < 2 ** 31:
            arrays[name] = pa.Array.from_buffers(pa.string(), n, [bm, pa.py_buffer(values), pa.py_buffer(extra)],
                                                 null_count=nulls)
        else:
            arrays[name] = pa.array(_decode_strings(values, extra, valid), type=pa.large_string())
    return pa.table(arrays)


# -----------------------------------------------------------------------------
# CANONICAL LAYOUT "kore-3" (docs/spec/KORE-FORMAT.md): the KORE2 envelope with a
# kore-store version-3 payload. The payload is self-describing (schema, nulls,
# bools, strings all live in it); the header is informational and is verified
# against the payload on read. This is write_file's default layout. The encoder
# and decoder below are pure Python (zlib for CRC-32; optional `zstandard` /
# `lz4` modules for compression stages), so the layout is written and read the
# same with or without the native library, and Rust (kore_store::canonical) reads it.
# -----------------------------------------------------------------------------
import struct as _struct
import sys as _sys
import zlib as _zlib

_KORE3_LAYOUT = 'kore-3'
_K3_DTYPE_CODE = {'I64': 1, 'F64': 2, 'BOOL': 3, 'STR': 4, 'STR_DICT': 4}
_K3_DTYPE_NAME = {1: 'I64', 2: 'F64', 3: 'BOOL', 4: 'STR', 5: 'STR'}
_K3_STAGE_IDS = {'none': 0, 'lz4': 1, 'hz': 2, 'zstd': 3}
_K3_MAX_ROWS = 1 << 28
_K3_MAX_RAW = 1 << 31
_K3_THREAD_MIN = 200_000  # values (rows x columns) before columns are encoded in threads
_K3_MIN_ENTRY = 2 + 1 + 1 + 1 + 8 + 4
_K3_LITTLE = _sys.byteorder == 'little'
# Unicode White_Space, the explicit list of the spec (section 3.4)
_K3_WS = frozenset([0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x20, 0x85, 0xA0, 0x1680, *range(0x2000, 0x200B),
                    0x2028, 0x2029, 0x202F, 0x205F, 0x3000])


def _k3_esc(s: str, keep_space: bool = False) -> str:
    """Header escape of the kore-3 layout: names (keep_space=False) and preview values."""
    out = []
    for ch in s:
        o = ord(ch)
        if ch == '\\':
            out.append('\\\\')
        elif (o < 0x20 or o == 0x7F or 0x80 <= o <= 0x9F or ch in '#=|[]'
              or (o in _K3_WS and not (keep_space and o == 0x20))):
            out.append('\\x%02x' % o if o < 0x100 else '\\u%04x' % o if o < 0x10000 else '\\U%08x' % o)
        else:
            out.append(ch)
    return ''.join(out)


def _k3_unesc(t: str) -> str:
    out = []
    i, n = 0, len(t)
    while i < n:
        ch = t[i]
        if ch != '\\':
            out.append(ch)
            i += 1
            continue
        kind = t[i + 1:i + 2]
        if kind == '\\':
            out.append('\\')
            i += 2
            continue
        width = {'x': 2, 'u': 4, 'U': 8}.get(kind)
        hx = t[i + 2:i + 2 + width] if width else ''
        if not width or len(hx) != width or any(c not in '0123456789abcdefABCDEF' for c in hx):
            raise ValueError('bad escape in kore-3 header')
        v = int(hx, 16)
        if v > 0x10FFFF or 0xD800 <= v <= 0xDFFF:
            raise ValueError('escape is not a Unicode scalar value')
        out.append(chr(v))
        i += 2 + width
    return ''.join(out)


def _k3_float(x) -> str:
    x = float(x)
    return 'NaN' if x != x else repr(x)


def _k3_preview_value(v, dn: str) -> str:
    if v is None:
        return '\\N'
    if dn == 'I64':
        return str(int(v))
    if dn == 'F64':
        return _k3_float(v)
    if dn == 'BOOL':
        return 'true' if v else 'false'
    return _k3_esc(v if type(v) is str else str(v), True)


_K3_CREATED_RE = re.compile(r'\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z')


def _k3_header(cols, nrows: int, preview_rows, created=None, header_stats: bool = False) -> str:
    """cols: list of (name, dtype name, data). Byte-identical to kore_store::canonical header::build
    unless header_stats (opt-in): one '# ColumnStats:' line per column with null/distinct counts
    only — never values, so no preview-style leak. Readers that predate it ignore the unknown
    header line (both header parsers skip lines they do not know); the payload is unchanged."""
    lines = ['# KORE Format v3.0', '# Layout: kore-3']
    if created is not None:
        if not _K3_CREATED_RE.fullmatch(created):
            raise ValueError('created must be YYYY-MM-DDTHH:MM:SSZ')
        lines.append('# Created: ' + created)
    lines.append(f'# Rows: {nrows}  Columns: {len(cols)}')
    lines.append('# Schema:')
    for name, dn, _ in cols:
        lines.append(f'#   {_k3_esc(name)} {dn}')
    lines.append('# HeaderEscape: 1')
    if header_stats:
        for name, dn, data in cols:
            vals = list(data)
            nulls = vals.count(None)
            seen = set()
            for v in vals:
                if v is not None:
                    seen.add('NaN' if isinstance(v, float) and v != v else v)
            lines.append(f'# ColumnStats: {_k3_esc(name)} nulls={nulls} distinct={len(seen)}')
    k = _preview_count(preview_rows, nrows)
    if k:
        lines.append(f'# Preview (first {k} rows):')
        for i in range(k):
            parts = [f'{_k3_esc(name)}={_k3_preview_value(data[i], dn)}' for name, dn, data in cols]
            lines.append('#   [' + ' | '.join(parts) + ']')
    return ''.join(line + '\n' for line in lines)


def _k3_parse_header(text: str):
    """(rows, ncols, [(name, dtype)]) declared by a kore-3 header; ValueError if malformed."""
    if not text.endswith('\n'):
        raise ValueError('kore-3 header must end with a newline')
    if '\r' in text or '\0' in text:
        raise ValueError('kore-3 header contains CR or NUL')
    lines = text[:-1].split('\n')
    rows_cols, schema, escaped = None, None, False
    i = 0
    while i < len(lines):
        line = lines[i]
        if not line.startswith('#'):
            raise ValueError(f"kore-3 header line {i + 1} does not start with '#'")
        if line.startswith('# Rows: '):
            if rows_cols is not None:
                raise ValueError("duplicate '# Rows:' line")
            r, sep, c = line[8:].partition('  Columns: ')
            ok = lambda s: s.isascii() and s.isdigit() and (len(s) == 1 or s[0] != '0')
            if not sep or not ok(r) or not ok(c):
                raise ValueError("bad '# Rows:' line")
            rows_cols = (int(r), int(c))
        elif line == '# Schema:':
            if schema is not None:
                raise ValueError("duplicate '# Schema:' line")
            schema = []
            while i + 1 < len(lines) and lines[i + 1].startswith('#   ') and not lines[i + 1].startswith('#   ['):
                i += 1
                name, sep, ty = lines[i][4:].partition(' ')
                if not sep:
                    raise ValueError('bad schema line')
                if ty not in ('I64', 'F64', 'BOOL', 'STR'):
                    raise ValueError(f"unknown dtype '{ty}' in header")
                schema.append((name, ty))
        elif line.startswith(_ESCAPE_PREFIX):
            _k3_check_escape_version(line)
            if escaped:
                raise ValueError("duplicate '# HeaderEscape:' line")
            escaped = True
        i += 1
    if rows_cols is None:
        raise ValueError("kore-3 header has no '# Rows:' line")
    if schema is None:
        raise ValueError("kore-3 header has no '# Schema:' line")
    if not escaped:
        raise ValueError("kore-3 header has no '# HeaderEscape: 1' line")
    return rows_cols[0], rows_cols[1], [(_k3_unesc(n), t) for n, t in schema]


# ── varints ──────────────────────────────────────────────────────────────────

def _k3_varints(values) -> bytes:
    values = list(values)
    if not values or max(values) < 0x80:
        return bytes(values)
    out = bytearray()
    for v in values:
        while v >= 0x80:
            out.append((v & 0x7F) | 0x80)
            v >>= 7
        out.append(v)
    return bytes(out)


def _k3_get_varint(d, pos: int):
    v = shift = 0
    while True:
        if pos >= len(d):
            raise ValueError('truncated varint')
        b = d[pos]
        pos += 1
        if shift == 63 and b > 1:
            raise ValueError('varint overflow')
        v |= (b & 0x7F) << shift
        if not b & 0x80:
            return v, pos
        shift += 7
        if shift > 63:
            raise ValueError('varint overflow')


def _k3_arr(typecode: str, values) -> bytes:
    a = _array_mod.array(typecode, values)
    if not _K3_LITTLE:
        a.byteswap()
    return a.tobytes()


def _k3_from(typecode: str, raw) -> '_array_mod.array':
    a = _array_mod.array(typecode)
    a.frombytes(raw)
    if not _K3_LITTLE:
        a.byteswap()
    return a


# ── encode ───────────────────────────────────────────────────────────────────

def _k3_pack_bits(flags: bytes, n: int) -> bytes:
    """Pack one 0/1 byte per row into a little-endian bitmap of (n + 7) // 8 bytes (bit i = row i)."""
    nb = (n + 7) >> 3
    if not n:
        return b''
    text = flags.translate(_K3_BIT_CHARS)[::-1]
    return int(text, 2).to_bytes(nb, 'little')


def _k3_unpack_bits(bm: bytes, n: int) -> bytes:
    """Inverse of _k3_pack_bits: one 0/1 byte per row."""
    if not n:
        return b''
    text = format(int.from_bytes(bm, 'little'), f'0{len(bm) * 8}b')[::-1][:n]
    return text.encode('ascii').translate(_K3_BIT_VALUES)


_K3_BIT_CHARS = bytes(ord('1') if i else ord('0') for i in range(256))
_K3_BIT_VALUES = bytes(1 if i == ord('1') else 0 for i in range(256))


def _k3_nulls(data, n: int):
    """(null section bytes, non-null values)."""
    if isinstance(data, _array_mod.array) or None not in data:
        return b'\x00', data
    flags = bytes(map(_operator.is_, data, _itertools.repeat(None)))
    return b'\x01' + _k3_pack_bits(flags, n), list(_itertools.compress(data, bytes(map(_operator.not_, flags))))


def _k3_encode_transforms(name: str, dn: str, data, n: int):
    """Candidate (transform id, raw bytes) encodings of one column."""
    if dn in ('I64', 'F64'):
        nulls, vals = _k3_nulls(data, n)
        try:
            body = _k3_arr('q' if dn == 'I64' else 'd', vals)
        except (OverflowError, TypeError) as e:
            raise ValueError(f"column '{name}': {dn} values out of range or of the wrong type ({e})") from None
        return [(0, nulls + body)]
    if dn == 'BOOL':
        nulls, _ = _k3_nulls(data, n)
        return [(0, nulls + _k3_pack_bits(bytes(map(bool, data)), n))]
    # STR / STR_DICT
    nulls, vals = _k3_nulls(data, n)
    try:
        joined = ''.join(vals)
    except TypeError:  # non-str values are stored as str(v)
        data = [v if v is None or type(v) is str else str(v) for v in data]
        nulls, vals = _k3_nulls(data, n)
        joined = ''.join(vals)
    if joined.isascii():  # byte length == character length: no per-value encode
        lens = list(map(len, vals))
        blob = joined.encode('ascii')
        words_of = lambda ws: [w.encode('ascii') for w in ws]
    else:
        enc = [v.encode('utf-8') for v in vals]
        lens = list(map(len, enc))
        blob = b''.join(enc)
        words_of = lambda ws: [w.encode('utf-8') for w in ws]
    out = [(0, nulls + _k3_varints(lens) + blob)]
    if n >= 2:
        uniq = dict.fromkeys(vals)
        if len(uniq) <= n // 2:
            words = words_of(list(uniq))
            ids = {w: i for i, w in enumerate(uniq, 1)}
            ids[None] = 0
            width, tc = (1, 'B') if len(words) < 256 else (2, 'H') if len(words) < 65536 else (4, 'I')
            codes = map(ids.__getitem__, data)
            body = bytes(codes) if width == 1 else _k3_arr(tc, codes)
            out.append((3, _k3_varints([len(words)]) + _k3_varints(map(len, words)) + b''.join(words)
                        + bytes([width]) + body))
    return out


_K3_LZ4 = False  # False=untried, None=absent, module=ready


def _k3_lz4():
    """The `lz4.block` module when a working one is installed, else None (cached)."""
    global _K3_LZ4
    if _K3_LZ4 is False:
        try:
            import lz4.block as m
            _K3_LZ4 = m if hasattr(m, 'compress') and hasattr(m, 'decompress') else None
        except ImportError:
            _K3_LZ4 = None
    return _K3_LZ4


_ZSTD_EXTRA_MSG = "install the zstd extra: pip install 'kore-fileformat[zstd]'"


_K3_ZSTD = False


def _k3_zstd():
    """The `zstandard` module when a working one is installed, else None (cached)."""
    global _K3_ZSTD
    if _K3_ZSTD is False:
        try:
            import zstandard as m
            _K3_ZSTD = m if hasattr(m, 'ZstdCompressor') and hasattr(m, 'ZstdDecompressor') else None
        except ImportError:
            _K3_ZSTD = None
    return _K3_ZSTD


def _k3_stage(raw: bytes, stage: int) -> bytes:
    if stage == 0:
        return raw
    if stage == 1:
        m = _k3_lz4()
        if m is None:
            raise KoreNativeUnavailable("stage 'lz4' needs the 'lz4' package")
        body = m.compress(raw, store_size=False)
    elif stage == 3:
        m = _k3_zstd()
        if m is None:
            raise KoreNativeUnavailable(_ZSTD_EXTRA_MSG + " (stage 'zstd' needs the 'zstandard' package)")
        body = m.ZstdCompressor(level=3).compress(raw)
    else:
        raise ValueError('the pure-Python writer has no hz encoder; use stage none, lz4 or zstd')
    return _k3_varints([len(raw)]) + body


def _k3_available_stages():
    return ([1] if _k3_lz4() is not None else []) + ([3] if _k3_zstd() is not None else [])


def kore3_payload(block: 'DataBlock', stage: str = 'auto') -> bytes:
    """Raw kore-3 payload (kore-store version-3 container) of a DataBlock, pure Python.

    stage: 'auto' (smallest of none and every available compressor: lz4 with the `lz4` module,
    zstd with `zstandard`), or 'none' / 'lz4' / 'zstd' for every column."""
    cols = _k3_columns(block)
    n = block.num_rows
    if n > _K3_MAX_ROWS:
        raise ValueError(f'a kore-3 file holds at most {_K3_MAX_ROWS} rows; split the table '
                         f'or write row groups (layout="native-1", row_group_rows=...)')
    if stage == 'auto':
        stages = [0] + _k3_available_stages()
    elif stage in ('none', 'lz4', 'zstd'):
        stages = [_K3_STAGE_IDS[stage]]
    else:
        raise ValueError(f"unknown stage {stage!r} (auto, none, lz4, zstd)")
    def encode_column(item):
        name, dn, data = item
        best = None
        for t, raw in _k3_encode_transforms(name, dn, data, n):
            for s in stages:
                p = _k3_stage(raw, s)
                if best is None or len(p) < len(best[2]):
                    best = (t, s, p)
        nb = name.encode('utf-8')
        if len(nb) > 0xFFFF:
            raise ValueError(f"column name too long: {name[:40]!r}...")
        return (nb, _K3_DTYPE_CODE[dn]) + best

    # the compressors (zstandard, lz4) release the GIL, so columns overlap their compression
    workers = min(len(cols), os.cpu_count() or 1, 8)
    if workers > 1 and n * len(cols) >= _K3_THREAD_MIN and any(st != 0 for st in stages):
        from concurrent.futures import ThreadPoolExecutor
        with ThreadPoolExecutor(max_workers=workers) as ex:
            entries = list(ex.map(encode_column, cols))
    else:
        entries = [encode_column(c) for c in cols]
    out = bytearray(b'KORE' + _struct.pack('<HIQ', 3, len(entries), n))
    for nb, code, t, s, p in entries:
        out += _struct.pack('<H', len(nb)) + nb + bytes([code, t, s]) + _struct.pack('<QI', len(p), _zlib.crc32(p))
    out += _struct.pack('<I', _zlib.crc32(out))
    for e in entries:
        out += e[4]
    return bytes(out)


def _k3_columns(block: 'DataBlock', buffers: bool = False):
    """(name, dtype name, data) per column; with `buffers` numpy / pyarrow data is kept as it is (the
    native writer takes it zero-copy), otherwise it becomes a list."""
    cols = []
    for col in block.columns:
        dn = _dtype_name(col)
        if dn not in _K3_DTYPE_CODE:
            raise ValueError(f"column '{col.name}' has type {dn}, which the kore-3 layout does not store")
        data = col.data
        if not isinstance(data, (list, _array_mod.array)):
            data = _r3_keep(data, dn) if buffers else None
            if data is None:
                data = col.data
                data = data.to_pylist() if hasattr(data, 'to_pylist') else (
                    data.tolist() if hasattr(data, 'tolist') else list(data))
        if len(data) != block.num_rows:
            raise ValueError(f"column '{col.name}' has {len(data)} values, block has {block.num_rows} rows")
        cols.append((col.name if type(col.name) is str else str(col.name), 'STR' if dn == 'STR_DICT' else dn, data))
    return cols


def kore3_envelope(header_text: str, payload: bytes) -> bytes:
    body = header_text.encode('utf-8')
    offset = _HKORE_OFFSET_LINE + len(body) + len(_KORE_V3_MARKER)
    return f'KORE2 offset={offset:010d}\n'.encode('ascii') + body + _KORE_V3_MARKER + payload


def kore3_bytes(block: 'DataBlock', preview_rows: Optional[int] = 0, stage: str = 'auto',
                created: Optional[str] = None, header_stats: bool = False) -> bytes:
    """Canonical file bytes (envelope + kore-3) of a DataBlock. header_stats=True adds opt-in
    per-column null/distinct counts to the header (no values); off by default, bytes unchanged."""
    cols = _k3_columns(block)
    return kore3_envelope(_k3_header(cols, block.num_rows, preview_rows, created, header_stats),
                          kore3_payload(block, stage))


# ── decode ───────────────────────────────────────────────────────────────────

_HZ_LBASE = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163,
             195, 227, 258]
_HZ_LEXTRA = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0]
_HZ_SEGMENT = 8 << 20


def _hz_table(lens):
    count = [0] * 16
    for v in lens:
        count[v] += 1
    count[0] = 0
    nxt = [0] * 16
    c = 0
    for b in range(1, 16):
        c = (c + count[b - 1]) << 1
        nxt[b] = c
    if sum(1 << (15 - v) for v in lens if v) > 1 << 15:
        raise ValueError('hz: oversubscribed code')
    t = [0] * (1 << 15)
    for s, v in enumerate(lens):
        if not v:
            continue
        code = nxt[v]
        nxt[v] += 1
        rev = int(format(code, f'0{v}b')[::-1], 2)
        e = (s << 4) | v
        for idx in range(rev, 1 << 15, 1 << v):
            t[idx] = e
    return t


def _hz_decompress(inp: bytes, max_len: int) -> bytes:
    olen = shift = p = 0
    while True:
        if p >= len(inp):
            raise ValueError('hz: truncated header')
        b = inp[p]
        p += 1
        olen |= (b & 0x7F) << shift
        if not b & 0x80:
            break
        shift += 7
        if shift > 56:
            raise ValueError('hz: bad length')
    if olen > max_len or olen > len(inp) * 1100 + 64:
        raise ValueError('hz: implausible length')
    out = bytearray()
    if olen == 0:
        return bytes(out)
    b = inp[p:]
    blen = len(b)
    limit = blen * 8
    acc = nb = pos = 0

    def get(bits):
        nonlocal acc, nb, pos
        while nb < bits:
            acc |= (b[pos] if pos < blen else 0) << nb
            pos += 1
            nb += 8
        v = acc & ((1 << bits) - 1)
        acc >>= bits
        nb -= bits
        return v

    def lengths(count):
        out_l = []
        while len(out_l) < count:
            v = get(4)
            if v == 0:
                run = get(4) + 1
                if len(out_l) + run > count:
                    raise ValueError('hz: bad zero run')
                out_l.extend([0] * run)
            else:
                out_l.append(v)
            if pos * 8 - nb > limit:
                raise ValueError('hz: truncated')
        return out_l

    while True:
        last = get(1)
        lt = _hz_table(lengths(286))
        dt = _hz_table(lengths(40))
        while True:
            while nb < 15:
                acc |= (b[pos] if pos < blen else 0) << nb
                pos += 1
                nb += 8
            e = lt[acc & 0x7FFF]
            ln = e & 15
            if ln == 0:
                raise ValueError('hz: invalid literal code')
            acc >>= ln
            nb -= ln
            s = e >> 4
            if s < 256:
                out.append(s)
            elif s == 256:
                break
            else:
                k = s - 257
                if k >= 29:
                    raise ValueError('hz: bad length symbol')
                length = _HZ_LBASE[k] + (get(_HZ_LEXTRA[k]) if _HZ_LEXTRA[k] else 0)
                while nb < 15:
                    acc |= (b[pos] if pos < blen else 0) << nb
                    pos += 1
                    nb += 8
                de = dt[acc & 0x7FFF]
                dl = de & 15
                if dl == 0:
                    raise ValueError('hz: invalid distance code')
                acc >>= dl
                nb -= dl
                code = de >> 4
                if code < 4:
                    dd = code
                else:
                    nbits = code // 2
                    dd = (1 << nbits) + ((code & 1) << (nbits - 1)) + get(nbits - 1)
                dist = dd + 1
                if dist > len(out):
                    raise ValueError('hz: distance beyond output')
                start = len(out) - dist
                if dist >= length:
                    out += out[start:start + length]
                else:
                    chunk = out[start:]
                    out += (chunk * (length // dist + 1))[:length]
            if len(out) > olen:
                raise ValueError('hz: output longer than declared')
            if pos * 8 - nb > limit:
                raise ValueError('hz: truncated stream')
        if last == 1:
            break
    if len(out) != olen:
        raise ValueError('hz: output length mismatch')
    return bytes(out)


def _hz_decompress_segmented(inp: bytes, total: int) -> bytes:
    segs, p = [], 0
    while p < len(inp):
        ln = shift = 0
        while True:
            if p >= len(inp):
                raise ValueError('hz: truncated frame')
            c = inp[p]
            p += 1
            ln |= (c & 0x7F) << shift
            if not c & 0x80:
                break
            shift += 7
            if shift > 56:
                raise ValueError('hz: bad frame length')
        if p + ln > len(inp):
            raise ValueError('hz: truncated segment')
        segs.append(inp[p:p + ln])
        p += ln
        if len(segs) > total + 1:
            raise ValueError('hz: too many segments')
    if len(segs) != -(-total // _HZ_SEGMENT):
        raise ValueError('hz: segment count mismatch')
    out = b''.join(_hz_decompress(s, _HZ_SEGMENT) for s in segs)
    if len(out) != total:
        raise ValueError('hz: total length mismatch')
    return out


def _lz4_block_decompress(src: bytes, n: int) -> bytes:
    dst = bytearray()
    i, L = 0, len(src)
    try:
        while i < L:
            tok = src[i]
            i += 1
            lit = tok >> 4
            if lit == 15:
                while True:
                    c = src[i]
                    i += 1
                    lit += c
                    if c != 255:
                        break
            if i + lit > L:
                raise ValueError('LZ4: literal run beyond input')
            dst += src[i:i + lit]
            i += lit
            if i >= L:
                break
            off = src[i] | (src[i + 1] << 8)
            i += 2
            if off == 0 or off > len(dst):
                raise ValueError('LZ4: bad match offset')
            ml = tok & 15
            if ml == 15:
                while True:
                    c = src[i]
                    i += 1
                    ml += c
                    if c != 255:
                        break
            ml += 4
            start = len(dst) - off
            if off >= ml:
                dst += dst[start:start + ml]
            else:
                chunk = dst[start:]
                dst += (chunk * (ml // off + 1))[:ml]
            if len(dst) > n:
                raise ValueError('LZ4: output longer than declared')
    except IndexError:
        raise ValueError('LZ4: truncated block') from None
    if len(dst) != n:
        raise ValueError('LZ4: decoded length mismatch')
    return bytes(dst)


def _k3_unstage(p: bytes, stage: int, name: str) -> bytes:
    if stage == 0:
        return p
    if stage not in (1, 2, 3):
        raise ValueError(f'unknown stage {stage}')
    raw_len, pos = _k3_get_varint(p, 0)
    if raw_len > _K3_MAX_RAW:
        raise ValueError('implausible decoded size')
    body = p[pos:]
    if stage == 1:
        if raw_len > len(body) * 256 + 1024:
            raise ValueError('LZ4 claims implausible decoded size')
        m = _k3_lz4()
        if m is None:
            out = _lz4_block_decompress(body, raw_len)
        else:
            try:
                out = m.decompress(body, uncompressed_size=raw_len)
            except Exception as e:  # lz4.block.LZ4BlockError
                raise ValueError(f'LZ4: {e}') from None
    elif stage == 2:
        out = _hz_decompress_segmented(body, raw_len)
    else:
        zstandard = _k3_zstd()
        if zstandard is None:
            raise KoreNativeUnavailable(
                f"column '{name}' uses the Zstandard stage: {_ZSTD_EXTRA_MSG} "
                f"(the 'zstandard' package), or use the native kore-ffi library, to read it")
        try:
            out = zstandard.ZstdDecompressor().decompress(body, max_output_size=raw_len)
        except zstandard.ZstdError as e:
            raise ValueError(f'ZSTD: {e}') from None
    if len(out) != raw_len:
        raise ValueError('decoded stage length mismatch')
    return out


def _k3_get_nulls(d: bytes, pos: int, n: int):
    """(bitmap or None, non-null count, new pos)."""
    if pos >= len(d):
        raise ValueError('truncated null flag')
    flag = d[pos]
    pos += 1
    if flag == 0:
        return None, n, pos
    if flag != 1:
        raise ValueError('bad null flag')
    ln = (n + 7) >> 3
    if pos + ln > len(d):
        raise ValueError('truncated null bitmap')
    bm = d[pos:pos + ln]
    if n % 8 and bm and bm[-1] >> (n % 8):
        raise ValueError('stray bits in null bitmap')
    nulls = sum(bin(x).count('1') for x in bm)
    return bm, n - nulls, pos + ln


def _k3_spread(bm, n: int, vals):
    """Put non-null values back at their rows."""
    if bm is None:
        return vals
    it = iter(vals)
    return [None if f else next(it) for f in _k3_unpack_bits(bm, n)]


class _K3Slow(Exception):
    """Raised by the fast-only decoder for data the native library decodes faster than Python."""


def _k3_varint_list(d, pos: int, count: int, fast_only: bool):
    """(list of `count` varints starting at pos, new pos). One C-speed step when every varint is one byte."""
    chunk = d[pos:pos + count]
    if len(chunk) == count and (not count or max(chunk) < 0x80):
        return list(chunk), pos + count
    if fast_only:
        raise _K3Slow()
    out = []
    for _ in range(count):
        v, pos = _k3_get_varint(d, pos)
        out.append(v)
    return out, pos


_K3_I64_MAX = (1 << 63) - 1
_K3_U64 = (1 << 64) - 1
_K3_PACK_BLOCK = 4096


def _k3_wrap64(vals):
    return [((v + (1 << 63)) & _K3_U64) - (1 << 63) for v in vals]


def _k3_unpack_w(body, ln: int, w: int):
    """`ln` unsigned `w`-bit numbers (LSB first) from `body`."""
    if w == 0:
        return [0] * ln
    if w in (8, 16, 32, 64):
        return _k3_from({8: 'B', 16: 'H', 32: 'I', 64: 'Q'}[w], body)
    mask = (1 << w) - 1
    shifts = range(0, 64 * w, w)
    step = 8 * w  # bytes per 64 values
    out = []
    full = ln // 64
    fb = int.from_bytes
    for g in range(full):
        x = fb(body[g * step:(g + 1) * step], 'little')
        out.extend([(x >> sh) & mask for sh in shifts])
    rest = ln - full * 64
    if rest:
        x = fb(body[full * step:], 'little')
        out.extend([(x >> sh) & mask for sh in range(0, rest * w, w)])
    return out


def _k3_unpack_blocks(d, pos: int, count: int):
    """(array('q') of `count` values from packed blocks (spec 6.3), new pos). Refuses truncated blocks,
    widths above 64 and non-zero unused bits; the caller checks for trailing bytes."""
    out = _array_mod.array('q')
    left = count
    n = len(d)
    while left > 0:
        ln = min(left, _K3_PACK_BLOCK)
        if pos + 9 > n:
            raise ValueError('truncated packed block')
        mn = int.from_bytes(d[pos:pos + 8], 'little', signed=True)
        w = d[pos + 8]
        if w > 64:
            raise ValueError('bad packed width')
        pos += 9
        nb = (ln * w + 7) // 8
        if pos + nb > n:
            raise ValueError('truncated packed block')
        body = d[pos:pos + nb]
        used = ln * w % 8
        if used and body[-1] >> used:
            raise ValueError('stray bits in packed block')
        pos += nb
        us = _k3_unpack_w(body, ln, w)
        if w == 0:
            vals = [mn] * ln
        elif mn + (1 << w) - 1 > _K3_I64_MAX and mn + max(us) > _K3_I64_MAX:
            # Only a block whose width bound can reach past i64 max needs
            # the max() scan to decide wrapping; the common case skips it.
            vals = _k3_wrap64([mn + u for u in us])
        elif mn:
            vals = list(map(mn.__add__, us))
        else:
            vals = us
        out.extend(vals)
        left -= ln
    return out, pos


def _k3_materialize(words, codes):
    """[words[c] for c in codes] — dictionary expansion. For large columns
    numpy object-array take is ~2x the Python map loop and preserves object
    identity (shared dictionary strings, None for code 0), so downstream
    pickle/memo behaviour is unchanged. Falls back when numpy is absent."""
    if len(codes) >= 8192:
        try:
            import numpy as _np
            dt = {'B': 'uint8', 'H': 'uint16', 'I': 'uint32', 'q': 'int64'}[codes.typecode]
            return _np.asarray(words, dtype=object)[_np.frombuffer(codes, dtype=dt)].tolist()
        except Exception:
            pass
    return list(map(words.__getitem__, codes))


def _k3_decode_transform(d: bytes, dtype: int, t: int, n: int, fast_only: bool = False):
    """(DataType, values) of one column. With fast_only, raises _K3Slow instead of decoding in a
    Python loop what the native library does faster (delta/varint integers, multi-byte lengths, hex)."""
    pos = 0
    if dtype == 1 and t in (0, 1, 2):
        bm, nn, pos = _k3_get_nulls(d, pos, n)
        if t == 0:
            if len(d) - pos != nn * 8:
                raise ValueError('i64 payload length mismatch')
            vals = _k3_from('q', d[pos:])
        else:
            if fast_only:
                raise _K3Slow()
            vals = []
            prev = 0
            for _ in range(nn):
                v, pos = _k3_get_varint(d, pos)
                x = (v >> 1) ^ -(v & 1)
                if t == 1:
                    x = ((prev + x + (1 << 63)) & 0xFFFFFFFFFFFFFFFF) - (1 << 63)
                    prev = x
                vals.append(x)
            if pos != len(d):
                raise ValueError('trailing bytes in column payload')
        return DataType.I64, _k3_spread(bm, n, vals)
    if dtype == 1 and t in (7, 8):
        bm, nn, pos = _k3_get_nulls(d, pos, n)
        if t == 7:
            vals, pos = _k3_unpack_blocks(d, pos, nn)
        elif nn == 0:
            vals = _array_mod.array('q')
        else:
            if pos + 8 > len(d):
                raise ValueError('truncated packed block')
            first = int.from_bytes(d[pos:pos + 8], 'little', signed=True)
            diffs, pos = _k3_unpack_blocks(d, pos + 8, nn - 1)
            acc = list(_itertools.accumulate(diffs, initial=first))
            if min(acc) < -(1 << 63) or max(acc) > _K3_I64_MAX:
                acc = _k3_wrap64(acc)
            vals = _array_mod.array('q', acc)
        if pos != len(d):
            raise ValueError('trailing bytes in column payload')
        return DataType.I64, _k3_spread(bm, n, vals)
    if dtype == 2 and t == 0:
        bm, nn, pos = _k3_get_nulls(d, pos, n)
        if len(d) - pos != nn * 8:
            raise ValueError('f64 payload length mismatch')
        return DataType.F64, _k3_spread(bm, n, _k3_from('d', d[pos:]))
    if dtype == 3 and t == 0:
        bm, _, pos = _k3_get_nulls(d, pos, n)
        if len(d) - pos != (n + 7) >> 3:
            raise ValueError('bool payload length mismatch')
        flags = list(map(bool, _k3_unpack_bits(d[pos:], n)))
        if bm is not None:
            flags = [None if nl else f for f, nl in zip(flags, _k3_unpack_bits(bm, n))]
        return DataType.BOOL, flags
    if dtype == 5 and t == 0:  # legacy str_dict layout (kore-store compress::encode_strdict)
        if len(d) < 2:
            raise ValueError('str_dict payload malformed')
        cnt = d[0] | d[1] << 8
        pos, words = 2, []
        for _ in range(cnt):
            if pos + 2 > len(d):
                break
            ln = d[pos] | d[pos + 1] << 8
            pos += 2
            if pos + ln > len(d):
                break
            words.append(d[pos:pos + ln].decode('utf-8', 'replace'))
            pos += ln
        codes = d[pos:pos + n]
        if len(codes) != n or any(c != 255 and c >= len(words) for c in codes):
            raise ValueError('str_dict payload malformed')
        return DataType.STR, [None if c == 255 else words[c] for c in codes]
    if dtype == 4 and t == 0:
        bm, nn, pos = _k3_get_nulls(d, pos, n)
        lens, pos = _k3_varint_list(d, pos, nn, fast_only)
        if len(d) - pos != sum(lens):
            raise ValueError('string bytes length mismatch')
        offs = [0]
        offs.extend(_itertools.accumulate(lens))
        try:
            blob = d[pos:]
            if blob.isascii():  # byte offsets are character offsets: slice one decoded text
                text = blob.decode('ascii')
                vals = list(map(text.__getitem__, map(slice, offs, offs[1:])))
            else:
                vals = [blob[a:b].decode('utf-8') for a, b in zip(offs, offs[1:])]
        except UnicodeDecodeError:
            raise ValueError('invalid UTF-8 in string column') from None
        return DataType.STR, _k3_spread(bm, n, vals)
    if dtype == 4 and t == 9:
        cnt, pos = _k3_get_varint(d, pos)
        if cnt > len(d):
            raise ValueError('implausible dictionary size')
        lens, pos = _k3_varint_list(d, pos, cnt, False)
        if pos + sum(lens) > len(d):
            raise ValueError('truncated dictionary')
        words = [None]
        try:
            for ln in lens:
                words.append(d[pos:pos + ln].decode('utf-8'))
                pos += ln
        except UnicodeDecodeError:
            raise ValueError('invalid UTF-8 in dictionary') from None
        codes, pos = _k3_unpack_blocks(d, pos, n)
        if pos != len(d):
            raise ValueError('trailing bytes in column payload')
        if codes and (min(codes) < 0 or max(codes) > cnt):
            raise ValueError('dictionary code out of range')
        return DataType.STR, _k3_materialize(words, codes)
    if dtype == 4 and t == 3:
        cnt, pos = _k3_get_varint(d, pos)
        if cnt > len(d):
            raise ValueError('implausible dictionary size')
        lens, pos = _k3_varint_list(d, pos, cnt, fast_only)
        if pos + sum(lens) > len(d):
            raise ValueError('truncated dictionary')
        words = [None]
        try:
            for ln in lens:
                words.append(d[pos:pos + ln].decode('utf-8'))
                pos += ln
        except UnicodeDecodeError:
            raise ValueError('invalid UTF-8 in dictionary') from None
        if pos >= len(d):
            raise ValueError('truncated dictionary')
        width = d[pos]
        pos += 1
        if width not in (1, 2, 4):
            raise ValueError('bad code width')
        if len(d) - pos != n * width:
            raise ValueError('dictionary codes length mismatch')
        codes = _k3_from({1: 'B', 2: 'H', 4: 'I'}[width], d[pos:])
        if codes and max(codes) > cnt:
            raise ValueError('dictionary code out of range')
        return DataType.STR, _k3_materialize(words, codes)
    if dtype == 4 and t == 4:
        if fast_only:
            raise _K3Slow()
        bm, nn, pos = _k3_get_nulls(d, pos, n)
        if pos + 2 > len(d):
            raise ValueError('truncated')
        w = d[pos] | d[pos + 1] << 8
        pos += 2
        if w % 2 or (w == 0 and nn > 0):
            raise ValueError('bad hex width')
        h = w // 2
        if len(d) - pos != nn * h:
            raise ValueError('hex payload length mismatch')
        vals = [d[pos + i * h:pos + (i + 1) * h].hex() for i in range(nn)]
        return DataType.STR, _k3_spread(bm, n, vals)
    if t not in (0, 1, 2, 3, 4, 7, 8, 9):
        raise ValueError(f'unknown transform {t}')
    raise ValueError(f'transform {t} is not valid for dtype {dtype}')


def _k3_directory(payload: bytes):
    """(rows, [(name, dtype, transform, stage, crc, start, end)]) of a kore-3 payload, with the
    directory CRC, length and exact-size checks of kore-store v3."""
    p = payload
    if len(p) < 4 or p[:4] != b'KORE':
        raise ValueError('invalid KORE magic bytes')
    if len(p) < 6:
        raise ValueError('truncated .kore data')
    ver = p[4] | p[5] << 8
    if ver != 3:
        raise ValueError(f'unsupported version {ver}')
    if len(p) < 18:
        raise ValueError('truncated .kore data')
    ncols, nrows = _struct.unpack_from('<IQ', p, 6)
    pos = 18
    if ncols > (len(p) - pos) // _K3_MIN_ENTRY:
        raise ValueError('implausible column count')
    raw = []
    for _ in range(ncols):
        if pos + 2 > len(p):
            raise ValueError('truncated .kore data')
        nl = p[pos] | p[pos + 1] << 8
        pos += 2
        if pos + nl + 15 > len(p):
            raise ValueError('truncated .kore data')
        try:
            name = p[pos:pos + nl].decode('utf-8')
        except UnicodeDecodeError:
            raise ValueError('invalid UTF-8 column name') from None
        pos += nl
        dtype, t, s = p[pos], p[pos + 1], p[pos + 2]
        if dtype not in (1, 2, 3, 4, 5, 6, 7):
            raise ValueError(f'unknown dtype {dtype}')
        ln, crc = _struct.unpack_from('<QI', p, pos + 3)
        pos += 15
        raw.append((name, dtype, t, s, ln, crc))
    if pos + 4 > len(p):
        raise ValueError('truncated .kore data')
    if _zlib.crc32(p[:pos]) != _struct.unpack_from('<I', p, pos)[0]:
        raise ValueError('checksum mismatch in file header/directory')
    pos += 4
    if nrows > _K3_MAX_ROWS:
        raise ValueError('implausible row count')
    out = []
    for name, dtype, t, s, ln, crc in raw:
        if pos + ln > len(p):
            raise ValueError('truncated .kore data')
        out.append((name, dtype, t, s, crc, pos, pos + ln))
        pos += ln
    if pos != len(p):
        raise ValueError('trailing bytes after last column')
    return nrows, out


def kore3_decode(payload: bytes, columns: Optional[List[str]] = None) -> 'DataBlock':
    """Decode a raw kore-3 payload in pure Python (`columns`: projection, in that order)."""
    nrows, entries = _k3_directory(payload)
    names = [e[0] for e in entries]
    if columns is not None:
        for c in columns:
            if c not in names:
                raise KeyError(f'column not found: {c}')
        keep = list(dict.fromkeys(columns))
        entries = [next(e for e in entries if e[0] == c) for c in keep]
    block = DataBlock(num_rows=nrows)
    # Columns are independent byte ranges and the stage codecs (lz4/zlib/
    # zstd) release the GIL, so a wide/large cold decode overlaps them.
    # Order and the first error (in column order) are preserved exactly;
    # KORE_K3_PARALLEL=0 forces the sequential path.
    total = sum(e[6] - e[5] for e in entries)
    if (len(entries) > 1 and total >= 262144
            and os.environ.get('KORE_K3_PARALLEL') != '0'):
        from concurrent.futures import ThreadPoolExecutor
        workers = min(len(entries), os.cpu_count() or 2)
        with ThreadPoolExecutor(max_workers=workers) as ex:
            futures = [ex.submit(_k3_decode_column, payload, e, nrows)
                       for e in entries]
            block.columns = [f.result() for f in futures]
    else:
        for entry in entries:
            block.columns.append(_k3_decode_column(payload, entry, nrows))
    return block


def _k3_decode_column(payload: bytes, entry, nrows: int, fast_only: bool = False) -> 'Column':
    name, dtype, t, s, crc, a, b = entry
    if fast_only and (s == 2 or (s == 1 and _k3_lz4() is None) or (s == 3 and _k3_zstd() is None)):
        raise _K3Slow()
    # Stage-0 numeric columns decode straight from a memoryview of the
    # payload: slicing an 8 MB f64 column out of the payload, then
    # slicing it again in the transform, copies it twice before
    # array.frombytes copies it a third time. crc32 and frombytes both
    # accept the view; other transforms keep the bytes path (they use
    # bytes methods a view does not have).
    if s == 0 and t == 0 and dtype in (1, 2, 3):
        p = memoryview(payload)[a:b]
    else:
        p = payload[a:b]
    if _zlib.crc32(p) != crc:
        raise ValueError(f"checksum mismatch in column '{name}'")
    try:
        dt, vals = _k3_decode_transform(_k3_unstage(p, s, name), dtype, t, nrows, fast_only)
    except ValueError as e:
        raise ValueError(f"column '{name}': {e}") from None
    return Column(name=name, dtype=dt, data=vals)


def _codes_minmax(codes):
    """(min, max) of a codes array without a Python-level scan (max() over
    1M array elements costs ~28 ms; numpy does it in ~1 ms)."""
    if not codes:
        return 0, 0
    try:
        import numpy as _np
        a = _np.frombuffer(codes, dtype={'B': 'uint8', 'H': 'uint16',
                                         'I': 'uint32', 'q': 'int64'}[codes.typecode])
        return int(a.min()), int(a.max())
    except Exception:
        return min(codes), max(codes)


def _k3_string_codes(payload: bytes, entry, nrows: int, with_words: bool = False):
    """(codes, dictionary_size) of a dictionary-encoded kore-3 string column, WITHOUT
    materializing one Python str per row: codes[i] == 0 is null, else 1..dictionary_size.
    None when the column is not dictionary-encoded (plain/hex strings need the generic
    decoder). Raises ValueError on corrupt payloads, like _k3_decode_column — callers
    must not silently fall back past corruption they have already detected.
    With `with_words`, returns (codes, words) instead, words[0] is None and
    words[code] is the dictionary string (UTF-8 validated); the dictionary
    is decoded once, still without one Python str per row."""
    name, dtype, t, s, crc, a, b = entry
    if dtype not in (4, 5) or t not in (3, 9) and not (dtype == 5 and t == 0):
        return None
    p = payload[a:b]
    if _zlib.crc32(p) != crc:
        raise ValueError(f"checksum mismatch in column '{name}'")
    d = _k3_unstage(p, s, name)
    try:
        if dtype == 5:  # legacy str_dict: u16 count, words, u8 codes (255 = null)
            if len(d) < 2:
                raise ValueError('str_dict payload malformed')
            cnt = d[0] | d[1] << 8
            pos = 2
            words = [None] if with_words else None
            for _ in range(cnt):
                if pos + 2 > len(d):
                    raise ValueError('str_dict payload malformed')
                ln = d[pos] | d[pos + 1] << 8
                pos += 2
                if pos + ln > len(d):
                    raise ValueError('str_dict payload malformed')
                if with_words:
                    try:
                        words.append(d[pos:pos + ln].decode('utf-8'))
                    except UnicodeDecodeError:
                        raise ValueError('invalid UTF-8 in dictionary') from None
                pos += ln
            raw = d[pos:pos + nrows]
            if len(raw) != nrows or pos + nrows != len(d):
                raise ValueError('str_dict payload malformed')
            codes = _array_mod.array('I', (0 if c == 255 else c + 1 for c in raw))
            if codes and _codes_minmax(codes)[1] > cnt:
                raise ValueError('dictionary code out of range')
            return (codes, words) if with_words else (codes, cnt)
        cnt, pos = _k3_get_varint(d, 0)
        if cnt > len(d):
            raise ValueError('implausible dictionary size')
        lens, pos = _k3_varint_list(d, pos, cnt, False)
        total = sum(lens)
        if pos + total > len(d):
            raise ValueError('truncated dictionary')
        words = None
        if with_words:
            blob = d[pos:pos + total]
            try:
                if blob.isascii():  # byte offsets are character offsets
                    text = blob.decode('ascii')
                    offs = [0]
                    offs.extend(_itertools.accumulate(lens))
                    words = [None] + list(map(text.__getitem__,
                                              map(slice, offs, offs[1:])))
                else:
                    words = [None]
                    o = pos
                    for ln in lens:
                        words.append(d[o:o + ln].decode('utf-8'))
                        o += ln
            except UnicodeDecodeError:
                raise ValueError('invalid UTF-8 in dictionary') from None
        pos += total  # dictionary bytes skipped unless words were asked for
        if t == 9:
            codes, pos = _k3_unpack_blocks(d, pos, nrows)
        else:
            if pos >= len(d):
                raise ValueError('truncated dictionary')
            width = d[pos]
            pos += 1
            if width not in (1, 2, 4):
                raise ValueError('bad code width')
            if len(d) - pos != nrows * width:
                raise ValueError('dictionary codes length mismatch')
            codes = _k3_from({1: 'B', 2: 'H', 4: 'I'}[width], d[pos:])
            pos += nrows * width
        if pos != len(d):
            raise ValueError('trailing bytes in column payload')
        if codes:
            lo, hi = _codes_minmax(codes)
            if lo < 0 or hi > cnt:
                raise ValueError('dictionary code out of range')
        return (codes, words) if with_words else (codes, cnt)
    except ValueError as e:
        raise ValueError(f"column '{name}': {e}") from None


def _k3_arrow_strings(payload: bytes, entry, nrows: int):
    """Arrow string array of a kore-3 string column without Python str objects (dictionary or plain
    transform, no nulls), or raises _K3Slow when the column needs the generic path."""
    import pyarrow as pa
    name, dtype, t, s, crc, a, b = entry
    if dtype != 4 or t not in (0, 3) or s == 2 or (s == 1 and _k3_lz4() is None) \
            or (s == 3 and _k3_zstd() is None):
        raise _K3Slow()
    p = payload[a:b]
    if _zlib.crc32(p) != crc:
        raise ValueError(f"checksum mismatch in column '{name}'")
    d = _k3_unstage(p, s, name)
    if t == 3:
        cnt, pos = _k3_get_varint(d, 0)
        if cnt > len(d):
            raise ValueError('implausible dictionary size')
        lens, pos = _k3_varint_list(d, pos, cnt, True)
        if pos + sum(lens) > len(d):
            raise ValueError('truncated dictionary')
        blob = d[pos:pos + sum(lens)]
        pos += len(blob)
        words = []
        o = 0
        for ln in lens:
            words.append(blob[o:o + ln].decode('utf-8'))
            o += ln
        width = d[pos] if pos < len(d) else 0
        if width not in (1, 2, 4):
            raise ValueError('bad code width')
        pos += 1
        if len(d) - pos != nrows * width:
            raise ValueError('dictionary codes length mismatch')
        codes = d[pos:]
        tc = {1: 'B', 2: 'H', 4: 'I'}[width]
        if width == 1:
            if codes and max(codes) > cnt:
                raise ValueError('dictionary code out of range')
            if 0 in codes:
                raise _K3Slow()
        else:
            arr = _k3_from(tc, codes)
            if arr and max(arr) > cnt:
                raise ValueError('dictionary code out of range')
            if arr and min(arr) == 0:
                raise _K3Slow()
            codes = arr.tobytes() if _K3_LITTLE else codes
        idx = pa.Array.from_buffers({1: pa.uint8(), 2: pa.uint16(), 4: pa.uint32()}[width], nrows,
                                    [None, pa.py_buffer(codes)])
        return pa.DictionaryArray.from_arrays(idx, pa.array([''] + words, type=pa.string())).dictionary_decode()
    if not d or d[0] != 0:
        raise _K3Slow()  # nulls
    lens, pos = _k3_varint_list(d, 1, nrows, True)
    blob = d[pos:]
    if len(blob) != sum(lens) or len(blob) >= 2 ** 31:
        raise ValueError('string bytes length mismatch') if len(blob) != sum(lens) else _K3Slow()
    if not blob.isascii():
        try:
            blob.decode('utf-8')
        except UnicodeDecodeError:
            raise ValueError('invalid UTF-8 in string column') from None
    offs = _array_mod.array('i', [0])
    offs.extend(_itertools.accumulate(lens))
    if not _K3_LITTLE:
        offs.byteswap()
    return pa.Array.from_buffers(pa.string(), nrows, [None, pa.py_buffer(offs.tobytes()), pa.py_buffer(blob)])


def _arrow_from_k3(payload: bytes, columns=None):
    """Arrow table of a kore-3 payload: numeric buffers shared, strings built from buffers."""
    import pyarrow as pa
    table = _k3_table_arrow(payload, columns)
    if table is not None:
        return table
    nrows, entries = _k3_directory(payload)
    names = [e[0] for e in entries]
    if len(set(names)) != len(names) or (columns is not None and (
            len(set(columns)) != len(columns) or any(c not in names for c in columns))):
        return to_arrow(_k3_read_hybrid(payload, columns))
    by = {e[0]: e for e in entries}
    sel = [by[c] for c in columns] if columns is not None else entries
    arrays, slow = {}, []
    for e in sel:
        try:
            arrays[e[0]] = _k3_arrow_strings(payload, e, nrows)
        except _K3Slow:
            slow.append(e[0])
    if slow:  # one decode for every other column
        generic = to_arrow(_k3_read_hybrid(payload, slow))
        for name in slow:
            arrays[name] = generic.column(name)
    return pa.table({e[0]: arrays[e[0]] for e in sel})


def _k3_read_hybrid(payload: bytes, columns=None) -> 'DataBlock':
    """Decode a kore-3 payload: columns whose encoding Python decodes at C speed (raw numbers, bools,
    plain and dictionary strings, with zstd/lz4/no stage) are decoded here; the rest (delta/varint
    integers, hex, hz stage) go through the native library in one projected call. Same result as
    either decoder alone."""
    if not KoreFFI.is_available():
        return kore3_decode(payload, columns)
    nrows, entries = _k3_directory(payload)
    names = [e[0] for e in entries]
    if columns is None:
        sel = entries
    else:
        if len(set(columns)) != len(columns) or any(c not in names for c in columns) \
                or len(set(names)) != len(names):
            return _block_from_native(payload, columns)  # native handles duplicates / errors
        by = {e[0]: e for e in entries}
        sel = [by[c] for c in columns]
    done, rest = {}, []
    for e in sel:
        try:
            done[e[0]] = _k3_decode_column(payload, e, nrows, True)
        except _K3Slow:
            rest.append(e[0])
    if rest:
        if len(rest) == len(sel):
            return _block_from_native(payload, columns)
        native = _block_from_native(payload, rest)
        for c in native.columns:
            done[c.name] = c
    block = DataBlock(num_rows=nrows)
    for e in sel:
        block.columns.append(done[e[0]])
    return block


def _k3_verify_header(text: str, payload: bytes) -> None:
    rows, ncols, schema = _k3_parse_header(text)
    prow, entries = _k3_directory(payload)

    def mismatch(what):
        return ValueError(f'kore-3 header disagrees with the payload ({what}): corrupt or edited file')
    if rows != prow:
        raise mismatch('row count')
    if ncols != len(entries) or len(schema) != len(entries):
        raise mismatch('column count')
    for (hn, ht), e in zip(schema, entries):
        if hn != e[0] or ht != _K3_DTYPE_NAME.get(e[1], '?'):
            raise mismatch(f"column '{e[0]}'")


_KNOWN_LAYOUTS = (_KORE3_LAYOUT, _NATIVE_LAYOUT, _PYTHON_LAYOUT)


def _check_envelope_layout(head: bytes, payload: bytes):
    """Layout declared by a KORE2 envelope header, validated against the payload magic.

    A kore-3 payload (KORE version 3) MUST carry exactly one '# Layout: kore-3' line:
    a missing/damaged/unknown Layout line is a loud error, never a silent fall back to
    the legacy reader (which would return only the numeric columns and drop STR/BOOL).
    Pre-Layout legacy envelopes (version-2 payload, no Layout line) stay readable.
    Returns the layout name, or None for a legacy envelope."""
    layouts = [ln[10:].strip() for ln in head.split(b'\n') if ln.startswith(b'# Layout: ')]
    if len(layouts) > 1:
        raise ValueError("KORE2 envelope has more than one '# Layout:' line: corrupt or edited file")
    layout = layouts[0].decode('utf-8', 'replace') if layouts else None
    is_kore3 = payload[:4] == b'KORE' and payload[4:6] == b'\x03\x00'
    if is_kore3 and layout != _KORE3_LAYOUT:
        if layout is not None and layout not in _KNOWN_LAYOUTS:
            raise ValueError(
                f"unsupported .kore layout {layout!r} over a kore-3 payload: this reader knows "
                f"{_KORE3_LAYOUT!r}, {_NATIVE_LAYOUT!r} and {_PYTHON_LAYOUT!r} (file written by a "
                "newer or foreign writer; upgrade kore-fileformat)")
        raise ValueError(
            "KORE2 envelope payload is kore-3 but the '# Layout:' line is "
            + ("missing or damaged" if layout is None else f"{layout!r}, not 'kore-3'")
            + ": corrupt or edited file; refusing a partial read that would drop columns")
    if layout is not None and layout not in _KNOWN_LAYOUTS:
        raise ValueError(
            f"unsupported .kore layout {layout!r}: this reader knows "
            f"{_KORE3_LAYOUT!r}, {_NATIVE_LAYOUT!r} and {_PYTHON_LAYOUT!r} (file written by a newer "
            f"or foreign writer; upgrade kore-fileformat)")
    if layout == _KORE3_LAYOUT and not is_kore3:
        raise ValueError('layout kore-3 but the payload is not a version-3 container: '
                         'corrupt or edited file')
    return layout


def _k3_split(data: bytes):
    """(header text, payload) of a kore-3 envelope; None when `data` is not a KORE2 envelope whose
    Layout is kore-3 (older layouts are handled by _load_v3). ValueError for a damaged envelope."""
    if data[:5] != b'KORE2':
        return None
    if (len(data) < _HKORE_OFFSET_LINE or data[:13] != b'KORE2 offset=' or data[23:24] != b'\n'
            or not data[13:23].isdigit()):
        return None
    off = int(data[13:23])
    if off < _HKORE_OFFSET_LINE + len(_KORE_V3_MARKER) or off > len(data):
        if b'# Layout:' in data[:65536] or _KORE_V3_MARKER in data[:65536]:
            raise ValueError(f'KORE2 envelope offset {off} is outside the file ({len(data)} bytes): truncated or corrupt')
        return None
    head = data[_HKORE_OFFSET_LINE:off]
    if _check_envelope_layout(head, data[off:off + 6]) != _KORE3_LAYOUT:
        return None
    if head[-len(_KORE_V3_MARKER):] != _KORE_V3_MARKER:
        raise ValueError('KORE2 envelope marker missing at the payload offset: truncated or corrupt')
    try:
        text = head[:-len(_KORE_V3_MARKER)].decode('utf-8')
    except UnicodeDecodeError:
        raise ValueError('KORE2 envelope header is not valid UTF-8') from None
    payload = data[off:]
    if payload[:4] != b'KORE' or payload[4:6] != b'\x03\x00':
        raise ValueError('layout kore-3 but the payload is not a version-3 container')
    return text, payload


def kore3_read_bytes(data: bytes, columns: Optional[List[str]] = None) -> 'DataBlock':
    """Read canonical bytes (envelope + kore-3, or a raw kore-3 payload). The native library decodes
    when it is available, else pure Python."""
    split = _k3_split(data)
    if split is None:
        if data[:4] == b'KORE' and data[4:6] == b'\x03\x00':
            payload = data
        else:
            raise ValueError('not a kore-3 file (read other layouts with read_file)')
    else:
        _k3_verify_header(split[0], split[1])
        payload = split[1]
    if KoreFFI.is_available():
        block = _k3_table_block(payload, columns)
        return block if block is not None else _k3_read_hybrid(payload, columns)
    return kore3_decode(payload, columns)


def _native_kore3_payload(block: 'DataBlock', rust_stage: int = 3):
    """kore-3 payload encoded by the Rust writer (kore_write_kore3_payload), opt-in with
    KORE_K3_WRITER=rust (the Python encoder is faster today and its bytes are unchanged; the Rust
    files are about 17% smaller). None when not opted in, the native library (or that export) is unavailable or the block needs the pure-Python path (which then
    raises the usual errors). Columns are handed over as one buffer each."""
    import ctypes as ct
    if os.environ.get('KORE_K3_WRITER') != 'rust' or not KoreFFI.is_available():
        return None
    lib = KoreFFI.get_library()
    if not hasattr(lib, 'kore_write_kore3_payload'):
        return None
    try:
        cols = _k3_columns(block)
        _bind_native(lib)
        lib.kore_write_kore3_payload.argtypes = [ct.c_void_p, ct.c_uint32, ct.POINTER(ct.c_size_t)]
        lib.kore_write_kore3_payload.restype = ct.c_void_p
        handle = lib.kore_block_new()
    except Exception:
        return None
    try:
        for name, dn, d in cols:
            n = len(d)
            nb = name.encode('utf-8')
            valid = _validity(d)
            if dn == 'I64':
                if valid is not None:
                    d = [0 if v is None else v for v in d]
                a = d if isinstance(d, _array_mod.array) and d.typecode == 'q' else _array_mod.array('q', d)
                rc = lib.kore_block_add_i64_v(handle, nb, (ct.c_longlong * n).from_buffer(a), valid, n)
            elif dn == 'F64':
                if valid is not None:
                    d = [0.0 if v is None else v for v in d]
                a = d if isinstance(d, _array_mod.array) and d.typecode == 'd' else _array_mod.array('d', d)
                rc = lib.kore_block_add_f64_v(handle, nb, (ct.c_double * n).from_buffer(a), valid, n)
            elif dn == 'BOOL':
                rc = lib.kore_block_add_bool_v(handle, nb, bytes(map(bool, d)), valid, n)
            else:
                seq = d if valid is None else ['' if v is None else v for v in d]
                try:
                    joined = ''.join(seq)
                except TypeError:
                    seq = [v if type(v) is str else str(v) for v in seq]
                    joined = ''.join(seq)
                if joined.isascii():
                    data = joined.encode('ascii')
                    offsets = _array_mod.array('I', [0])
                    offsets.extend(_itertools.accumulate(map(len, seq)))
                else:
                    enc = [v.encode('utf-8') for v in seq]
                    data = b''.join(enc)
                    offsets = _array_mod.array('I', [0])
                    offsets.extend(_itertools.accumulate(map(len, enc)))
                if len(data) > 0xFFFFFFFF:
                    return None
                rc = lib.kore_block_add_str_v(handle, nb, (ct.c_uint32 * (n + 1)).from_buffer(offsets),
                                              data, len(data), valid, n)
            if rc != 0:
                return None
        out_len = ct.c_size_t(0)
        ptr = lib.kore_write_kore3_payload(handle, rust_stage, ct.byref(out_len))
        if not ptr:
            return None
        try:
            return ct.string_at(ptr, out_len.value)
        finally:
            lib.kore_free_bytes(ptr, out_len.value)
    except Exception:
        return None
    finally:
        lib.kore_block_free(handle)


def _table_lib():
    """The native library when it has the kore-3 table exports (kore_write_table / kore_read_table), else None."""
    if not KoreFFI.is_available():
        return None
    lib = KoreFFI.get_library()
    if not hasattr(lib, 'kore_write_table'):
        return None
    _bind_native(lib)
    return lib


def _native_fill(lib, handle, cols) -> bool:
    """Add the columns of `_k3_columns` to a native block, one buffer per column. False when a column
    cannot be handed over (the pure-Python writer then runs and raises the usual errors).
    Round 3: large tables build each column in its own block on a thread (the Rust halves of the
    string columns run without the GIL while Python converts the number columns), then merge them in order."""
    r3 = _r3_lib() is not None
    if not (r3 and len(cols) > 1 and len(cols[0][2]) * len(cols) >= _R3_THREAD_MIN):
        return _native_fill_cols(lib, handle, cols, r3)
    from concurrent.futures import ThreadPoolExecutor

    def build(col):
        h = lib.kore_block_new()
        try:
            return h, _native_fill_cols(lib, h, [col], True)
        except BaseException:
            lib.kore_block_free(h)
            raise

    blocks = []
    try:
        with ThreadPoolExecutor(max_workers=min(len(cols), os.cpu_count() or 2)) as pool:
            futures = [pool.submit(build, c) for c in cols]
            error = None
            for f in futures:  # wait for all, so every block can be freed even when one column raised
                try:
                    blocks.append(f.result())
                except BaseException as e:
                    error = error or e
            if error is not None:
                raise error
        if not all(ok for _h, ok in blocks):
            return False
        return all(lib.kore_block_append_columns(handle, h) == 0 for h, _ok in blocks)
    finally:
        for h, _ok in blocks:
            lib.kore_block_free(h)


def _native_fill_cols(lib, handle, cols, r3) -> bool:
    """Serial body of `_native_fill`. The no-null case is tried first (the conversion itself raises on a
    None), which skips a scan."""
    import ctypes as ct
    for name, dn, d in cols:
        n = len(d)
        nb = name.encode('utf-8')
        valid = None
        if r3:
            rc = _r3_fill_col(lib, handle, nb, dn, d, n)
            if rc is not None:
                if rc != 0:
                    return False
                continue
            if not isinstance(d, (list, _array_mod.array)):  # buffer-like data the native fill declined
                d = d.to_pylist() if hasattr(d, 'to_pylist') else d.tolist()
        if dn in ('I64', 'F64'):
            tc, cty, add = ('q', ct.c_longlong, lib.kore_block_add_i64_v) if dn == 'I64' else \
                           ('d', ct.c_double, lib.kore_block_add_f64_v)
            if isinstance(d, _array_mod.array) and d.typecode == tc:
                a = d
            else:
                try:
                    a = _array_mod.array(tc, d)
                except TypeError:  # None among the values
                    valid = _validity(d)
                    zero = 0 if dn == 'I64' else 0.0
                    a = _array_mod.array(tc, [zero if v is None else v for v in d])
            rc = add(handle, nb, (cty * n).from_buffer(a) if n else (cty * 1)(), valid, n)
        elif dn == 'BOOL':
            valid = _validity(d)
            rc = lib.kore_block_add_bool_v(handle, nb, bytes(map(bool, d)) or b'\0', valid, n)
        else:
            try:
                joined = ''.join(d)
                seq = d
            except TypeError:
                valid = _validity(d)
                seq = ['' if v is None else v for v in d]
                try:
                    joined = ''.join(seq)
                except TypeError:
                    seq = [v if type(v) is str else str(v) for v in seq]
                    joined = ''.join(seq)
            rc = None
            if valid is None and n >= 8 and n >= 4 * len(set(seq[:4096])):
                # repeated values: hand over a dictionary (codes + distinct strings), no per-row encode
                words = dict.fromkeys(seq)
                if 4 * len(words) <= n:
                    index = {w: i + 1 for i, w in enumerate(words)}
                    try:
                        enc = [w.encode('utf-8') for w in words]
                    except UnicodeEncodeError:
                        return False
                    codes = _array_mod.array('I', _operator.itemgetter(*seq)(index))
                    doffs = _array_mod.array('I', [0])
                    doffs.extend(_itertools.accumulate(map(len, enc)))
                    dbytes = b''.join(enc)
                    rc = lib.kore_block_add_strdict32_v(
                        handle, nb, codes.buffer_info()[0], n, doffs.buffer_info()[0],
                        dbytes, len(dbytes), len(words))
            if rc is None:
                if joined.isascii():
                    data = joined.encode('ascii')
                    offsets = _array_mod.array('I', [0])
                    offsets.extend(_itertools.accumulate(map(len, seq)))
                else:
                    try:
                        enc = [v.encode('utf-8') for v in seq]
                    except UnicodeEncodeError:
                        return False
                    data = b''.join(enc)
                    offsets = _array_mod.array('I', [0])
                    offsets.extend(_itertools.accumulate(map(len, enc)))
                if len(data) > 0xFFFFFFFF:
                    return False
                rc = lib.kore_block_add_str_v(handle, nb, (ct.c_uint32 * (n + 1)).from_buffer(offsets),
                                              data, len(data), valid, n)
        if rc != 0:
            return False
    return True


def _native_table_file(block: 'DataBlock', compat: bool = False):
    """The complete kore-3 file (envelope, no preview) written by the Rust fast writer
    (kore_write_table; compat=True keeps to transforms 0-4), or None when the native library or its
    table exports are unavailable or the block needs the pure-Python path."""
    import ctypes as ct
    lib = _table_lib()
    if lib is None:
        return None
    try:
        cols = _k3_columns(block, buffers=_r3_lib() is not None)
        handle = lib.kore_block_new()
    except Exception:
        return None
    try:
        if not _native_fill(lib, handle, cols):
            return None
        out_len = ct.c_size_t(0)
        ptr = lib.kore_write_table(handle, 1 if compat else 0, ct.byref(out_len))
        if not ptr:
            return None
        try:
            return ct.string_at(ptr, out_len.value)
        finally:
            lib.kore_free_bytes(ptr, out_len.value)
    except Exception:
        return None
    finally:
        lib.kore_block_free(handle)


def _empty_buf(typecode: str, n: int):
    """A zeroed array.array of max(n, 1) items (ctypes refuses to wrap an empty buffer)."""
    return _array_mod.array(typecode, [0]) * max(n, 1)


def _table_read_cols(lib, payload, columns, dictify: bool):
    """Decode with kore_read_table (all transforms and stages): (rows, [(name, kind, values, valid, extra)])
    like `_native_cols`, plus kind 'dict32' for string columns with a dictionary (values = u32 codes,
    0 = null; extra = (dict offsets, dict bytes)) when `dictify`. None when the native read fails
    (the caller then runs the Python decoder, which raises the precise error)."""
    import ctypes as ct
    if columns is None:
        handle = lib.kore_read_table(payload, len(payload), None, 0)
    else:
        enc = [c.encode('utf-8') for c in columns]
        handle = lib.kore_read_table(payload, len(payload), (ct.c_char_p * len(enc))(*enc), len(enc))
    if not handle:
        return None
    cols = []
    try:
        n = int(lib.kore_block_num_rows(handle))
        fixed = hasattr(lib, 'kore_block_export_fixed') and os.environ.get('KORE_PY_R3') != '0'
        for ci in range(int(lib.kore_block_num_cols(handle))):
            name = lib.kore_block_col_name(handle, ci).decode('utf-8')
            ctype = lib.kore_block_col_type(handle, ci)
            if fixed and ctype in (0, 1) and n:
                # no validity byte per row: the export reports the null count, and a column with nulls takes
                # the byte-validity route below
                tc = 'q' if ctype == 0 else 'd'
                arr = _empty_buf(tc, n)
                nulls = ct.c_uint64(0)
                if lib.kore_block_export_fixed(handle, ci, arr.buffer_info()[0], 8 * n, None, 0, ct.byref(nulls)) < 0:
                    return None
                if nulls.value == 0:
                    cols.append((name, 'i64' if ctype == 0 else 'f64', arr, None, None))
                    continue
            vbuf = bytearray(max(n, 1))
            vptr = (ct.c_ubyte * max(n, 1)).from_buffer(vbuf)
            if ctype in (0, 1):
                tc, getter, kind, cty = (('q', lib.kore_block_get_i64_v, 'i64', ct.c_longlong) if ctype == 0
                                         else ('d', lib.kore_block_get_f64_v, 'f64', ct.c_double))
                arr = _empty_buf(tc, n)
                if getter(handle, ci, (cty * len(arr)).from_buffer(arr), vptr, n) < 0:
                    return None
                values, extra = (arr if n else _array_mod.array(tc)), None
            elif ctype == 2:
                out = bytearray(max(n, 1))
                if lib.kore_block_get_bool_v(handle, ci, (ct.c_ubyte * len(out)).from_buffer(out), vptr, n) < 0:
                    return None
                kind, values, extra = 'bool', (out if len(out) == n else bytes(out[:n])), None
            elif ctype in (3, 4):
                if dictify and n and lib.kore_block_dictify(handle, ci, max(n // 2, 1)) > 0:
                    dl, db = ct.c_uint64(0), ct.c_uint64(0)
                    if lib.kore_block_strdict32_info(handle, ci, ct.byref(dl), ct.byref(db)) != 1:
                        return None
                    codes = _empty_buf('I', n)
                    doffs = _empty_buf('I', dl.value + 1)
                    dbuf = bytearray(max(db.value, 1))
                    if lib.kore_block_get_strdict32_v(handle, ci, codes.buffer_info()[0], doffs.buffer_info()[0],
                                                      (ct.c_ubyte * len(dbuf)).from_buffer(dbuf)) < 0:
                        return None
                    cols.append((name, 'dict32', codes, None, (doffs, bytes(dbuf[:db.value]))))
                    continue
                total = lib.kore_block_str_bytes(handle, ci)
                if total < 0:
                    return None
                offs = _empty_buf('I', n + 1)
                sbuf = bytearray(max(total, 1))
                if lib.kore_block_get_str_v(handle, ci, (ct.c_uint32 * len(offs)).from_buffer(offs),
                                            (ct.c_ubyte * len(sbuf)).from_buffer(sbuf), total, vptr) < 0:
                    return None
                kind, values, extra = 'str', offs, (sbuf if len(sbuf) == total else bytes(sbuf[:total]))
            else:
                return None
            cols.append((name, kind, values, None if (n == 0 or 0 not in vbuf) else (vbuf if len(vbuf) == n else bytes(vbuf[:n])), extra))
        return n, cols
    finally:
        lib.kore_block_free(handle)


def _block_from_cols(n, cols) -> 'DataBlock':
    block = DataBlock(num_rows=n)
    for name, kind, values, valid, extra in cols:
        if kind == 'dict32':
            words = [None]
            words += _decode_strings(extra[0], extra[1], None)
            block.add_column(name, DataType.STR, list(_operator.itemgetter(*values)(words)) if len(values) > 1
                             else list(map(words.__getitem__, values)))
        elif kind == 'str':
            block.add_column(name, DataType.STR, _decode_strings(values, extra, valid))
        elif kind == 'bool':
            data = list(map((False, True).__getitem__, values)) if valid is None else [bool(v) if ok else None for v, ok in zip(values, valid)]
            block.add_column(name, DataType.BOOL, data)
        else:
            data = values if valid is None else [v if ok else None for v, ok in zip(values, valid)]
            block.add_column(name, DataType.I64 if kind == 'i64' else DataType.F64, data)
    return block


def _k3_table_block(payload: bytes, columns=None):
    """DataBlock of a kore-3 payload decoded by the Rust table reader, or None (no library, forced
    pure Python with KORE_K3_READER=python, or the native read failed: use the Python decoders)."""
    if os.environ.get('KORE_K3_READER') == 'python':
        return None
    lib = _table_lib()
    if lib is None:
        return None
    r = _table_read_cols(lib, payload, columns, True)
    return None if r is None else _block_from_cols(*r)


def _k3_table_arrow(payload: bytes, columns=None):
    """Arrow table of a kore-3 payload decoded by the Rust table reader, or None like _k3_table_block."""
    if os.environ.get('KORE_K3_READER') == 'python':
        return None
    lib = _table_lib()
    if lib is None:
        return None
    r = _table_read_cols(lib, payload, columns, False)
    if r is None:
        return None
    return _arrow_from_cols(*r)


# -----------------------------------------------------------------------------
# Round 3: Arrow-layout buffers between Rust and Python, memory-mapped reads, zero-copy writes.
# Everything here is optional speed: KORE_PY_R3=0 (or a library without the kore_block_export_* /
# kore_block_add_*_arrow exports) selects the round 2 paths, and every function returns None when it
# cannot handle an input so the older code runs and raises the usual errors.
# -----------------------------------------------------------------------------
_R3_THREAD_MIN = 200_000  # values (rows x columns) before columns are exported in threads


def _r3_lib():
    """The native library when it has the Arrow-layout exports and round 3 is not switched off, else None."""
    if os.environ.get('KORE_PY_R3') == '0':
        return None
    lib = _table_lib()
    if lib is None or not hasattr(lib, 'kore_block_add_str_nul'):
        return None
    return lib


def _r4_lib():
    """The native library when it decodes into Arrow layout (kore_arrow_*) and KORE_PY_R4=0 is not set, else None."""
    if os.environ.get('KORE_PY_R4') == '0':
        return None
    lib = _r3_lib()
    return lib if lib is not None and hasattr(lib, 'kore_arrow_column') else None


class _NativeColumn:
    """One column decoded by kore_arrow_read, in native memory: freed when this object goes away. pyarrow buffers made
    from it keep it alive. `buf(i)` = (address, bytes) of 0 validity bitmap, 1 offsets, 2 values or text, 3 codes."""
    __slots__ = ('_lib', '_handle', 'name', 'kind', 'nulls', '_addr', '_size')

    def __init__(self, lib, handle):
        import ctypes as ct
        self._lib, self._handle = lib, handle
        name, nulls = ct.c_char_p(), ct.c_uint64(0)
        addr, size = (ct.c_void_p * 4)(), (ct.c_uint64 * 4)()
        self.kind = lib.kore_arrow_column(handle, 0, ct.byref(name), addr, size, ct.byref(nulls))
        self._addr, self._size, self.nulls = list(addr), list(size), nulls.value
        self.name = (name.value or b'').decode('utf-8')

    def buf(self, i):
        return self._addr[i], self._size[i]

    def view(self, i):
        """The bytes of buffer i as a memoryview; only valid while this object is referenced."""
        import ctypes as ct
        addr, size = self.buf(i)
        return memoryview((ct.c_ubyte * size).from_address(addr)).cast('B') if size else memoryview(b'')

    def __del__(self):
        handle, self._handle = getattr(self, '_handle', None), None
        if handle:
            self._lib.kore_arrow_free(handle)


def _r4_columns(lib, buf, columns, codes):
    """(rows, [_NativeColumn]) of a kore-3 file, or None when the native reader refuses it (the caller then takes the
    round 3 path, which also raises the precise errors). `codes`: dictionary strings stay codes (kind 4)."""
    import ctypes as ct
    if columns is None:
        names, count = None, 0
    else:
        enc = [c.encode('utf-8') for c in columns]
        names, count = (ct.c_char_p * len(enc))(*enc), len(enc)
    handle = lib.kore_arrow_read(buf, len(buf), names, count, 1 if codes else 0)
    if not handle:
        return None
    try:
        rows = ct.c_uint64(0)
        cols = []
        for _ in range(lib.kore_arrow_shape(handle, ct.byref(rows))):
            cols.append(_NativeColumn(lib, lib.kore_arrow_take(handle)))
        return (rows.value, cols) if all(c.kind >= 0 for c in cols) else None
    finally:
        lib.kore_arrow_free(handle)


def _r4_arrow(lib, buf, columns):
    """Arrow table over the native buffers, without copying them."""
    import pyarrow as pa
    r = _r4_columns(lib, buf, columns, False)
    if r is None:
        return None
    n, cols = r
    types = (pa.int64(), pa.float64(), pa.bool_(), pa.string())
    arrays = {}
    for c in cols:
        if n == 0:
            arrays[c.name] = pa.array([], types[c.kind])
            continue

        def wrap(i):
            addr, size = c.buf(i)
            return pa.foreign_buffer(addr, size, c) if size else pa.py_buffer(b'')
        parts = [wrap(0) if c.nulls else None]
        if c.kind == 3:
            parts.append(wrap(1))
        parts.append(wrap(2))
        arrays[c.name] = pa.Array.from_buffers(types[c.kind], n, parts, null_count=c.nulls)
    return pa.table(arrays)


_BIT_BYTES = [bytes(b >> i & 1 for i in range(8)) for b in range(256)]  # bitmap byte -> 8 bytes of 0 / 1


def _r4_table_cols(lib, buf, columns):
    """The columns of a kore-3 file in the shape of `_table_read_cols` (dictify=True), or None."""
    r = _r4_columns(lib, buf, columns, True)
    if r is None:
        return None
    n, cols = r

    def typed(c, i, code):
        a = _array_mod.array(code)
        a.frombytes(c.view(i))
        return a

    def bits(c, i):
        return b''.join(map(_BIT_BYTES.__getitem__, c.view(i)))[:n]

    out = []
    for c in cols:
        valid = bits(c, 0) if c.nulls and c.kind != 4 else None
        if c.kind in (0, 1):
            kind, values, extra = ('i64', 'f64')[c.kind], typed(c, 2, 'qd'[c.kind]), None
        elif c.kind == 2:
            kind, values, extra = 'bool', bits(c, 2), None
        elif c.kind == 3:
            kind, values, extra = 'str', typed(c, 1, 'I'), bytes(c.view(2))
        else:
            kind, values, extra = 'dict32', typed(c, 3, 'I'), (typed(c, 1, 'I'), bytes(c.view(2)))
        out.append((c.name, kind, values, valid, extra))
    return n, out


def _r3_keep(d, dn):
    """`d` itself when it is a numpy array or pyarrow array the native writer can take zero-copy for column
    type `dn` (cast to int64 / float64 / string where that is exact), else None (the caller makes a list)."""
    if hasattr(d, '__array_interface__'):
        try:
            code = {'I64': '<i8', 'F64': '<f8'}.get(dn)
            if code and d.ndim == 1 and d.flags.c_contiguous and d.dtype.str == code:
                return d
        except Exception:
            pass
        return None
    pa = _sys.modules.get('pyarrow')
    if pa is None or not hasattr(d, 'buffers') and not hasattr(d, 'combine_chunks'):
        return None
    try:
        if hasattr(d, 'combine_chunks'):
            d = d.chunk(0) if getattr(d, 'num_chunks', 0) == 1 else d.combine_chunks()  # one chunk: no copy
        if not isinstance(d, pa.Array):
            return None
        t = d.type
        if dn == 'I64' and pa.types.is_integer(t):
            return d if t == pa.int64() else d.cast(pa.int64())
        if dn == 'F64' and pa.types.is_floating(t):
            return d if t == pa.float64() else d.cast(pa.float64())
        if dn == 'BOOL' and pa.types.is_boolean(t):
            return d
        if dn in ('STR', 'STR_DICT') and (pa.types.is_string(t) or pa.types.is_large_string(t)):
            return d if pa.types.is_string(t) else d.cast(pa.string())
    except Exception:
        pass
    return None


def _r3_add_pa(lib, handle, nb, dn, d, n):
    """Hand a pyarrow array (already cast by _r3_keep or built here) to the native block."""
    bufs = d.buffers()
    bm = bufs[0].address if bufs[0] is not None else None
    if dn in ('STR', 'STR_DICT'):
        data = bufs[2]
        return lib.kore_block_add_str_arrow(handle, nb, bufs[1].address, data.address if data is not None else None,
                                            data.size if data is not None else 0, bm, d.offset, n)
    kind = {'I64': 0, 'F64': 1, 'BOOL': 2}[dn]
    return lib.kore_block_add_fixed_arrow(handle, nb, kind, bufs[1].address, bm, d.offset, n)


def _r3_fill_col(lib, handle, nb, dn, d, n):
    """Add one column through the Arrow-layout imports: the FFI return code, or None when this column goes
    the round 2 way (empty columns, array.array, bools, nulls in strings, anything unusual)."""
    if n == 0 or isinstance(d, _array_mod.array):
        return None
    try:
        if hasattr(d, '__array_interface__'):  # numpy, checked by _r3_keep
            return lib.kore_block_add_fixed_arrow(handle, nb, 0 if dn == 'I64' else 1, d.ctypes.data, None, 0, n)
        if not isinstance(d, list):  # pyarrow array
            return _r3_add_pa(lib, handle, nb, dn, d, n)
        if dn in ('I64', 'F64'):
            tc = 'q' if dn == 'I64' else 'd'
            try:
                a = _array_mod.array(tc, d)
            except TypeError:  # None among the values: pyarrow builds values + validity in C
                pa = _r3_pyarrow()
                if pa is None:
                    return None
                return _r3_add_pa(lib, handle, nb, dn, pa.array(d, type=pa.int64() if dn == 'I64' else pa.float64()), n)
            return lib.kore_block_add_fixed_arrow(handle, nb, 0 if dn == 'I64' else 1, a.buffer_info()[0], None, 0, n)
        if dn in ('STR', 'STR_DICT'):
            try:
                joined = '\x00'.join(d)  # also proves every value is a str
            except TypeError:
                pa = _r3_pyarrow() if _r4_lib() is not None and set(map(type, d)) == {str, type(None)} else None
                if pa is None:
                    return None
                a = pa.array(d, type=pa.string())  # strings with nulls: offsets + bytes + validity built in C
                return _r3_add_pa(lib, handle, nb, dn, a, n) if isinstance(a, pa.Array) else None
            try:
                data = joined.encode('utf-8')
            except UnicodeEncodeError:  # lone surrogates: the older path reports them
                return None
            if len(data) > 0xFFFFFFFF:
                return None
            rc = lib.kore_block_add_str_nul(handle, nb, data, len(data), n)
            return 0 if rc == 0 else None  # a NUL inside a value (separator count off): the older path
    except (OverflowError, TypeError, ValueError, ImportError, OSError, AttributeError):
        return None
    except Exception as e:  # pyarrow's ArrowInvalid / ArrowTypeError / ArrowNotImplementedError
        if type(e).__module__.startswith('pyarrow'):
            return None
        raise
    return None


def _r3_pyarrow():
    try:
        import pyarrow as pa
        return pa
    except ImportError:
        return None


# -----------------------------------------------------------------------------
# Round 5: every column on its own thread, end to end. Writing: a column is encoded as soon as its values are handed
# over, and the payloads go to the file from native memory. Reading: numbers are decoded into arrays prepared
# meanwhile, and the lists of one column are built while the others are still being decoded. KORE_PY_R5=0 (or an older
# library) selects the round 4 paths; so does every None returned here.
# -----------------------------------------------------------------------------
_R5_MIN = 200_000  # values (rows x columns) from which the threads pay off


def _r5_lib():
    if os.environ.get('KORE_PY_R5') == '0':
        return None
    lib = _r4_lib()
    return lib if lib is not None and hasattr(lib, 'kore_encoded_head') else None


def _r5_utf8(text):
    """(address, bytes) of the UTF-8 form of a str; for ASCII that is the memory of the str itself. It lives as long
    as `text`. Raises UnicodeEncodeError for lone surrogates."""
    import ctypes as ct
    get = ct.pythonapi.PyUnicode_AsUTF8AndSize
    get.argtypes, get.restype = [ct.py_object, ct.POINTER(ct.c_ssize_t)], ct.c_void_p
    size = ct.c_ssize_t(0)
    return get(text, ct.byref(size)), size.value


def _r5_encode(lib, name, dn, d, compat):
    """One column of `_k3_columns` as a native KoreEncoded handle, or None."""
    n, nb = len(d), name.encode('utf-8')
    if dn == 'STR':
        if isinstance(d, list):
            try:
                joined = '\x00'.join(d)  # also proves every value is a str
            except TypeError:
                pa = _r3_pyarrow()
                if pa is None:
                    return None
                d = pa.array(d)  # type inference: a string array only when every value is a str or None
                if pa.types.is_null(d.type):
                    d = d.cast(pa.string())
            else:
                addr, size = _r5_utf8(joined)
                return lib.kore_encode_str_nul(nb, addr, size, n, compat)
        pa = _r3_pyarrow()
        if pa is None or not isinstance(d, pa.Array) or not pa.types.is_string(d.type):
            return None
        bm, offsets, data = d.buffers()
        return lib.kore_encode_str_arrow(nb, offsets.address, data.address if data is not None else None,
                                         data.size if data is not None else 0, bm.address if bm is not None else None,
                                         d.offset, n, compat)
    h = lib.kore_block_new()
    try:
        if dn == 'BOOL' and isinstance(d, list):
            try:
                rc = lib.kore_block_add_bool_v(h, nb, bytes(d), None, n)
            except (TypeError, ValueError):  # None or other objects among the values
                pa = _r3_pyarrow()
                if pa is None:
                    return None
                rc = _r3_add_pa(lib, h, nb, dn, pa.array(d, type=pa.bool_()), n)
            if rc != 0:
                return None
        elif not _native_fill_cols(lib, h, [(name, dn, d)], True):
            return None
        return lib.kore_encode_block(h, compat)
    finally:
        lib.kore_block_free(h)


def _r5_write(path, block) -> bool:
    """Write `block` as a kore-3 file, the same bytes as `_native_table_file`. False (and no file touched) when it is
    small or a column needs the older path."""
    import ctypes as ct
    lib = _r5_lib()
    if lib is None or not block.columns or block.num_rows == 0 or block.num_rows * len(block.columns) < _R5_MIN:
        return False
    try:
        cols = _k3_columns(block, buffers=True)
    except Exception:
        return False

    def weight(c):  # bytes per row, roughly: the slowest column should start first
        d = c[2]
        if c[1] != 'STR':
            return 8
        return sum(len(v) for v in d[:64] if type(v) is str) / 64 if isinstance(d, list) else d.nbytes / len(d)

    def encode(c):
        try:
            return _r5_encode(lib, *c, 0)
        except Exception:
            return None
    from concurrent.futures import ThreadPoolExecutor
    parts = [None] * len(cols)
    try:
        with ThreadPoolExecutor(max_workers=min(len(cols), os.cpu_count() or 2)) as pool:
            futures = {i: pool.submit(encode, cols[i]) for i in sorted(range(len(cols)), key=lambda i: -weight(cols[i]))}
            for i, f in futures.items():
                parts[i] = f.result()
        if not all(parts):
            return False
        size = ct.c_size_t(0)
        ptr = lib.kore_encoded_head((ct.c_void_p * len(parts))(*parts), len(parts), ct.byref(size))
        if not ptr:
            return False
        try:
            head = ct.string_at(ptr, size.value)
        finally:
            lib.kore_free_bytes(ptr, size.value)
        with open(str(path), 'wb') as f:
            f.write(head)
            for h in parts:
                length = ct.c_uint64(0)
                addr = lib.kore_encoded_payload(h, 0, ct.byref(length))
                if length.value:
                    f.write(memoryview((ct.c_ubyte * length.value).from_address(addr)).cast('B'))
        return True
    finally:
        for h in parts:
            if h:
                lib.kore_encoded_free(h)


def _r5_directory(mm):
    """(rows, [(name, dtype code)]) of a mapped kore-3 file, or None unless the directory checksum matches."""
    at = int(mm[13:23]) if mm[:5] == b'KORE2' else 0
    ncols, nrows = _struct.unpack('<IQ', mm[at + 6:at + 18])
    pos, cols = at + 18, []
    for _ in range(ncols):
        nl = int.from_bytes(mm[pos:pos + 2], 'little')
        cols.append((mm[pos + 2:pos + 2 + nl].decode('utf-8'), mm[pos + 2 + nl]))
        pos += nl + 17
    if _zlib.crc32(mm[at:pos]) != int.from_bytes(mm[pos:pos + 4], 'little') or mm[at:at + 6] != b'KORE\x03\x00':
        return None
    return nrows, cols


def _r5_values(c, n, np, target):
    """(DataType, values) of a decoded column, the same objects as `_block_from_cols` gives."""
    def view(i, dtype):
        return np.frombuffer(c.view(i), dtype=dtype)

    def bits(i):
        return np.unpackbits(view(i, np.uint8), count=n, bitorder='little').astype(bool)
    if c.kind == 4:
        offsets = _array_mod.array('I')
        offsets.frombytes(c.view(1))
        words = [None] + _decode_strings(offsets, bytes(c.view(2)), None)
        return DataType.STR, np.asarray(words, dtype=object)[view(3, np.uint32)].tolist()
    if c.kind == 3:
        offsets = _array_mod.array('I')
        offsets.frombytes(c.view(1))
        values = _decode_strings(offsets, bytes(c.view(2)), None)
        if c.nulls:
            values = [v if ok else None for v, ok in zip(values, bits(0).tolist())]
        return DataType.STR, values
    dt = (DataType.I64, DataType.F64, DataType.BOOL)[c.kind]
    if not c.nulls:
        return dt, bits(2).tolist() if c.kind == 2 else target
    values = bits(2) if c.kind == 2 else view(2, (np.int64, np.float64)[c.kind])
    valid = bits(0)
    out = np.full(n, None, dtype=object)
    out[valid] = values[valid]
    return dt, out.tolist()


def _r5_block(lib, mm, buf, columns):
    """DataBlock of a mapped kore-3 file, or None."""
    import ctypes as ct
    try:
        import numpy as np
        directory = _r5_directory(mm)
    except Exception:
        return None
    if directory is None:
        return None
    n, stored = directory
    types = dict(stored)
    names = list(types) if columns is None else list(dict.fromkeys(columns))
    if not names or len(types) != len(stored) or not 0 < n <= 1 << 28 or n * len(names) < _R5_MIN:
        return None
    if any(c not in types or '\x00' in c for c in names):
        return None

    def decode(name):
        r = _r4_columns(lib, buf, [name], True)
        return None if r is None or r[0] != n or len(r[1]) != 1 else r[1][0]

    def fill(future, target):
        c = future.result()
        if c is not None and c.kind in (0, 1) and not c.nulls:
            ct.memmove(target.buffer_info()[0], c.buf(2)[0], 8 * n)  # without the GIL
        return c
    from concurrent.futures import ThreadPoolExecutor
    # a fill waits for a decode submitted before it, so the pool cannot run out of threads for the decodes
    with ThreadPoolExecutor(max_workers=min(2 * len(names), 2 * (os.cpu_count() or 2))) as pool:
        futures = [pool.submit(decode, name) for name in names]
        targets = [None] * len(names)
        for i, name in enumerate(names):
            if types[name] in (1, 2):
                targets[i] = _array_mod.array('q' if types[name] == 1 else 'd', [0]) * n
                futures[i] = pool.submit(fill, futures[i], targets[i])
        block = DataBlock(num_rows=n)
        for i, name in enumerate(names):
            c = futures[i].result()
            if c is None:
                return None
            block.add_column(name, *_r5_values(c, n, np, targets[i]))
            futures[i] = None  # frees the native buffers of this column
    return block


def _r3_open_map(path):
    """(mmap, ctypes char array over the whole file) when `path` is a kore-3 file (same test as _k3_open),
    else None. The mapping is copy-on-write so ctypes can take its address; nothing is ever written."""
    import ctypes as ct
    import mmap
    try:
        with open(str(path), 'rb') as f:
            head = f.read(_HKORE_OFFSET_LINE)
            size = os.fstat(f.fileno()).st_size
            if head[:4] == b'KORE' and head[4:6] == b'\x03\x00':
                pass
            elif (len(head) == _HKORE_OFFSET_LINE and head[:13] == b'KORE2 offset=' and head[13:23].isdigit()):
                off = int(head[13:23])
                text = f.read(max(0, off - _HKORE_OFFSET_LINE))
                if b'\n# Layout: kore-3\n' not in b'\n' + text:
                    return None
            else:
                return None
            if size == 0:
                return None
            mm = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_COPY)
    except (OSError, ValueError):
        return None
    try:
        return mm, (ct.c_char * size).from_buffer(mm)
    except Exception:
        mm.close()
        return None


def _r3_read(path, columns, mode, dictionary=False):
    """DataBlock ('block') or Arrow table ('arrow') of a kore-3 file decoded in place from a memory map by
    the Rust table reader; None when anything is unusual (not kore-3, no pyarrow, the native read failed):
    the caller then runs the older path, which raises the precise errors."""
    if os.environ.get('KORE_K3_READER') == 'python':
        return None
    lib = _r3_lib()
    if lib is None:
        return None
    opened = _r3_open_map(path)
    if opened is None:
        return None
    mm, buf = opened
    del opened
    try:
        if mode == 'block':
            if _r5_lib() is not None:
                block = _r5_block(lib, mm, buf, columns)
                if block is not None:
                    return block
            r = _r4_table_cols(lib, buf, columns) if _r4_lib() is not None else None
            if r is None:
                r = _table_read_cols(lib, buf, columns, True)
            return None if r is None else _block_from_cols(*r)
        if _r3_pyarrow() is None:
            return None
        if not dictionary and _r4_lib() is not None:
            table = _r4_arrow(lib, buf, columns)
            if table is not None:
                return table
        return _r3_arrow(lib, buf, columns, dictionary)
    finally:
        del buf
        try:
            mm.close()
        except BufferError:
            pass


def _r3_arrow(lib, buf, columns, dictionary):
    """Arrow table straight from the native block: per column one export call into Arrow-owned buffers
    (values / offsets+data / bit-packed validity), no Python objects per row. Columns are exported in
    threads (ctypes drops the GIL). None when a column is unsupported or too large for 32-bit offsets."""
    import ctypes as ct
    import pyarrow as pa
    if columns is None:
        handle = lib.kore_read_table(buf, len(buf), None, 0)
    else:
        enc = [c.encode('utf-8') for c in columns]
        handle = lib.kore_read_table(buf, len(buf), (ct.c_char_p * len(enc))(*enc), len(enc))
    if not handle:
        return None
    try:
        n = int(lib.kore_block_num_rows(handle))
        meta = [(ci, lib.kore_block_col_name(handle, ci).decode('utf-8'), lib.kore_block_col_type(handle, ci))
                for ci in range(int(lib.kore_block_num_cols(handle)))]
        dicts = set()
        if dictionary and n:
            for ci, _name, ctype in meta:  # mutates the block: serial, before the threads read it
                if ctype in (3, 4) and lib.kore_block_dictify(handle, ci, max(n // 2, 1)) > 0:
                    dicts.add(ci)

        def buffer(nbytes):
            return pa.allocate_buffer(max(nbytes, 8))

        def one(m):
            ci, name, ctype = m
            if n == 0:
                return {0: pa.array([], pa.int64()), 1: pa.array([], pa.float64()), 2: pa.array([], pa.bool_())}.get(
                    ctype, pa.array([], pa.string()) if ctype in (3, 4) else None)
            nulls = ct.c_uint64(0)
            bm = buffer((n + 7) // 8)
            if ctype in (0, 1, 2):
                vb = buffer(n * 8 if ctype < 2 else (n + 7) // 8)
                if lib.kore_block_export_fixed(handle, ci, vb.address, vb.size, bm.address, bm.size, ct.byref(nulls)) < 0:
                    return None
                t = (pa.int64(), pa.float64(), pa.bool_())[ctype]
                return pa.Array.from_buffers(t, n, [bm if nulls.value else None, vb], null_count=nulls.value)
            if ctype not in (3, 4):
                return None
            if ci in dicts:
                dl, db = ct.c_uint64(0), ct.c_uint64(0)
                if lib.kore_block_strdict32_info(handle, ci, ct.byref(dl), ct.byref(db)) != 1 or db.value >= 2 ** 31:
                    return None
                codes, offs, dbytes = buffer(4 * n), buffer(4 * (dl.value + 1)), buffer(db.value)
                if lib.kore_block_get_strdict32_v(handle, ci, codes.address, offs.address, dbytes.address) < 0:
                    return None
                import pyarrow.compute as pc
                words = pa.Array.from_buffers(pa.string(), dl.value, [None, offs, dbytes])
                c = pa.Array.from_buffers(pa.uint32(), n, [None, codes])
                idx = pc.cast(pc.subtract(c, pa.scalar(1, pa.uint32())), pa.int32(), safe=False)
                idx = pc.if_else(pc.equal(c, 0), pa.scalar(None, pa.int32()), idx)
                return pa.DictionaryArray.from_arrays(idx, words)
            total = lib.kore_block_str_bytes(handle, ci)
            if total < 0 or total >= 2 ** 31:
                return None
            offs, data = buffer(4 * (n + 1)), buffer(total)
            if lib.kore_block_export_str(handle, ci, offs.address, data.address, total, bm.address, bm.size,
                                         ct.byref(nulls)) < 0:
                return None
            return pa.Array.from_buffers(pa.string(), n, [bm if nulls.value else None, offs, data],
                                         null_count=nulls.value)

        if len(meta) > 1 and n * len(meta) >= _R3_THREAD_MIN:
            from concurrent.futures import ThreadPoolExecutor
            with ThreadPoolExecutor(max_workers=min(len(meta), os.cpu_count() or 2)) as pool:
                arrays = list(pool.map(one, meta))
        else:
            arrays = [one(m) for m in meta]
        if any(a is None for a in arrays):
            return None
        return pa.table({m[1]: a for m, a in zip(meta, arrays)})
    finally:
        lib.kore_block_free(handle)


def _write_file_kore3(path, data_block: 'DataBlock', preview_rows, stage: str = 'auto',
                      header_stats: bool = False) -> None:
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    mode = os.environ.get('KORE_K3_WRITER')
    data = None
    if stage == 'auto' and mode != 'python':
        if mode == 'rust':  # opt-in: the Rust payload encoder under the Python header
            payload = _native_kore3_payload(data_block)
            if payload is not None:
                cols = _k3_columns(data_block)
                data = kore3_envelope(_k3_header(cols, data_block.num_rows, preview_rows, None, header_stats), payload)
        elif not preview_rows and not header_stats:  # default: the Rust fast writer (bit-packed transforms 7-9 allowed)
            if _r5_write(path, data_block):
                return
            data = _native_table_file(data_block)
    if data is None:
        data = kore3_bytes(data_block, preview_rows, stage, header_stats=header_stats)
    with open(str(path), 'wb') as f:
        f.write(data)


def _write_layout(layout_arg) -> str:
    """The layout write_file writes: the `layout=` argument, else $KORE_LAYOUT, else
    KORE_LEGACY_LAYOUT=1 -> 'legacy', KORE_SHUFFLE=1 / KORE_STR_LENGTHS=1 -> 'native-1', else 'kore-3'."""
    layout = layout_arg or os.environ.get('KORE_LAYOUT') or (
        'legacy' if os.environ.get('KORE_LEGACY_LAYOUT') == '1' else
        # the opt-in version-2 codec flags only exist in the native-1 payload
        _NATIVE_LAYOUT if os.environ.get('KORE_SHUFFLE') == '1' or os.environ.get('KORE_STR_LENGTHS') == '1'
        else _KORE3_LAYOUT)
    if layout not in (_KORE3_LAYOUT, _NATIVE_LAYOUT, _PYTHON_LAYOUT, 'legacy'):
        raise ValueError(f"unknown layout {layout!r} (kore-3, native-1, python-1, legacy)")
    return layout


def write_file(path: Union[str, Path], data_block: DataBlock, preview_rows: Optional[int] = 0,
               row_group_rows: Optional[int] = None, layout: Optional[str] = None,
               stage: str = 'auto', header_stats: bool = False) -> None:
    """Write a .kore file. The default layout is the canonical "kore-3" (docs/spec/KORE-FORMAT.md):
    KORE2 text header (schema; plaintext preview only with preview_rows=N) + a kore-store version-3
    payload that Rust and every conformant reader opens. It is written the same with or without the
    native library; `stage` picks the compression stage ('auto' = smallest of none and the
    available compressors: lz4 with the `lz4` module, zstd with `zstandard`).
    `header_stats=True` (kore-3 only, off by default) adds per-column null/distinct counts to
    the header — counts only, never values; older readers ignore the lines.

    `layout=` (or $KORE_LAYOUT) writes an older layout on purpose: "native-1", "python-1" or
    "legacy" (KORE_LEGACY_LAYOUT=1 also selects "legacy"). `row_group_rows` needs row groups, which
    only "native-1" has, so it selects "native-1" unless kore-3 was requested explicitly (error).
    Columns of types kore-3 does not store (ARRAY/STRUCT) are written as before.

    Older layouts, as documented before kore-3:
    Write .kore v3: a short text header (schema; plaintext row preview only with
    preview_rows=N, default 0 = none, capped at MAX_PREVIEW_ROWS) followed by the Rust KORE binary,
    in which strings, bools and nulls are stored natively. Set KORE_LEGACY_LAYOUT=1 to write the
    older layout that kept string dictionaries and null positions in the text header.

    `row_group_rows` (or env KORE_ROW_GROUP_ROWS) splits the table into row groups of that many rows
    with per-group min/max, so `read_file(..., where=...)` can skip groups. Off by default; readers
    that predate row groups cannot open such files.

    When the native kore-ffi library is unavailable (e.g. a plain pip install
    with no Rust toolchain), falls back to the pure-Python "python-1" layout
    with a one-time RuntimeWarning instead of raising; read_file reads either
    layout. Row groups need the native library and are ignored in that case."""
    import datetime
    if row_group_rows is None:
        env = os.environ.get('KORE_ROW_GROUP_ROWS')
        row_group_rows = int(env) if env and env.isdigit() else None
    chosen = _write_layout(layout)
    if chosen == _KORE3_LAYOUT:
        if row_group_rows:
            if layout == _KORE3_LAYOUT:
                raise ValueError("kore-3 files have no row groups; use layout='native-1' with row_group_rows")
            chosen = _NATIVE_LAYOUT
        elif layout == _KORE3_LAYOUT or all(_dtype_name(c) in _K3_DTYPE_CODE for c in data_block.columns):
            return _write_file_kore3(path, data_block, preview_rows, stage, header_stats)
        else:
            chosen = _NATIVE_LAYOUT
    if header_stats:
        raise ValueError("header_stats needs the kore-3 layout (opt-in '# ColumnStats:' header lines)")
    if chosen == _PYTHON_LAYOUT or not KoreFFI.is_available():
        if row_group_rows:
            import warnings
            warnings.warn(
                "kore-fileformat: row_group_rows needs the native kore-ffi "
                "library and is ignored in the pure-Python fallback",
                RuntimeWarning, stacklevel=2)
        return _write_file_python(path, data_block, preview_rows)
    if chosen == 'legacy' or \
            any(_dtype_name(c) not in _NATIVE_DTYPES for c in data_block.columns):
        return _write_file_legacy(path, data_block, preview_rows)

    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    cols = data_block.columns
    nrows = data_block.num_rows
    kore_bytes = _native_block_bytes(data_block, row_group_rows)

    def one_line(v):
        return str(v).replace(chr(10), ' ').replace(chr(13), ' ')

    n_prev = _preview_count(preview_rows, nrows)
    text_lines = [
        "# KORE Format v3.0",
        f"# Created: {datetime.datetime.now().strftime('%Y-%m-%d %H:%M:%S')}",
        f"# Rows: {nrows:,}  Columns: {len(cols)}",
        f"# Compressed: {len(kore_bytes):,} bytes (Rust ZSTD/LZ4)",
        f"# Layout: {_NATIVE_LAYOUT}",
    ]
    if row_group_rows:
        text_lines.append(f"# RowGroups: {int(row_group_rows)} rows each")
    text_lines.append("# Schema:")
    for col in cols:
        text_lines.append(f"#   {_esc_name(col.name):<20} {_dtype_name(col)}")
    text_lines.append(_ESCAPE_MARK)
    text_lines.append(f"# Preview (first {n_prev} rows):")
    for i in range(n_prev):
        parts = [f"{_one_line(col.name)}={_one_line(col.data[i])}" for col in cols]
        text_lines.append(f"#   [{' | '.join(parts)}]")
    text_lines.append("")
    text_body = chr(10).join(text_lines).encode('utf-8')

    binary_start = _HKORE_OFFSET_LINE + len(text_body) + len(_KORE_V3_MARKER)
    offset_line = f"KORE2 offset={binary_start:010d}{chr(10)}".encode('utf-8')
    assert len(offset_line) == _HKORE_OFFSET_LINE

    with open(str(path), 'wb') as f:
        f.write(offset_line)
        f.write(text_body)
        f.write(_KORE_V3_MARKER)
        f.write(kore_bytes)


def row_group_count(path: Union[str, Path]) -> int:
    """Number of row groups in a file written with row groups (ValueError otherwise)."""
    lib = KoreFFI.get_library()
    _bind_native(lib)
    kore_bytes = _load_v3(path)[1]
    n = lib.kore_rowgroup_count(kore_bytes, len(kore_bytes))
    if n < 0:
        raise ValueError('not a row-group file')
    return int(n)


def row_groups_matching(path: Union[str, Path], where) -> int:
    """How many row groups `read_file(path, where=where)` would decode."""
    lib = KoreFFI.get_library()
    _bind_native(lib)
    col, lo, hi = where
    kore_bytes = _load_v3(path)[1]
    flags = (1 if lo is not None else 0) | (2 if hi is not None else 0)
    n = lib.kore_rowgroup_matching(kore_bytes, len(kore_bytes), col.encode('utf-8'),
                                   float(lo if lo is not None else 0), float(hi if hi is not None else 0), flags)
    if n < 0:
        raise ValueError('not a row-group file or unknown column')
    return int(n)


def _select_columns(block: 'DataBlock', columns) -> 'DataBlock':
    """Keep `columns` (in that order) of an already decoded block."""
    by_name = {c.name: c for c in block.columns}
    out = DataBlock(num_rows=block.num_rows)
    for name in dict.fromkeys(columns):
        if name not in by_name:
            raise KeyError(f'column not found: {name}')
        out.add_column(name, by_name[name].dtype, by_name[name].data)
    return out


def _k3_open(path):
    """Whole-file bytes when `path` is a kore-3 file (envelope with '# Layout: kore-3', or a raw
    kore-3 payload), else None without reading the payload (other layouts go to _load_v3).
    A kore-3 payload whose Layout line is missing/damaged/unknown raises ValueError here,
    so no caller can fall back to a partial legacy read."""
    with open(str(path), 'rb') as f:
        head = f.read(_HKORE_OFFSET_LINE)
        if head[:4] == b'KORE' and head[4:6] == b'\x03\x00':
            f.seek(0)
            return f.read()
        if len(head) < _HKORE_OFFSET_LINE or head[:5] != b'KORE2':
            return None
        if head[:13] != b'KORE2 offset=' or not head[13:23].isdigit() or head[23:24] != b'\n':
            raise ValueError('corrupt KORE2 envelope offset line: truncated or edited file')
        off = int(head[13:23])
        size = os.fstat(f.fileno()).st_size
        if off < _HKORE_OFFSET_LINE or off > size:
            raise ValueError(f'KORE2 envelope offset {off} is outside the file ({size} bytes): '
                             'truncated or corrupt')
        text = f.read(off - _HKORE_OFFSET_LINE)
        magic = f.read(6)
        if _check_envelope_layout(text, magic) != _KORE3_LAYOUT:
            return None
        f.seek(0)  # one read of the whole file (no concatenation copy)
        return f.read()


def _load_v3(path):
    """Parse a .kore file into (legacy, kore_bytes, str_dicts, null_positions, bool_cols, schema_order, layout).
    For legacy (non-v3) files only kore_bytes is meaningful."""
    with open(str(path), 'rb') as f:
        prefix = f.read(_HKORE_OFFSET_LINE)
        if len(prefix) == _HKORE_OFFSET_LINE and prefix[:5] == b'KORE2':
            if prefix[:13] != b'KORE2 offset=' or not prefix[13:23].isdigit() or prefix[23:24] != b'\n':
                raise ValueError('corrupt KORE2 envelope offset line: truncated or edited file')
            binary_start = int(prefix[13:23])
            size = os.fstat(f.fileno()).st_size
            if binary_start < _HKORE_OFFSET_LINE or binary_start > size:
                raise ValueError(f'KORE2 envelope offset {binary_start} is outside the file '
                                 f'({size} bytes): truncated or corrupt')
            f.seek(0)
            header_bytes = f.read(binary_start)
            f.seek(binary_start)
            kore_bytes = f.read()
            # Loud on a kore-3 payload with a missing/damaged/unknown Layout line, and on
            # any unknown layout: never decode such a file through the legacy path.
            _check_envelope_layout(header_bytes[_HKORE_OFFSET_LINE:], kore_bytes[:6])
        else:
            f.seek(0)
            return True, f.read(), {}, {}, set(), [], None

    import re as _re
    str_dicts = {}
    null_positions = {}  # col_name -> list of null row indices
    bool_cols = set()    # col names to decode as bool
    schema_order = []
    layout = None
    escaped = False
    for line in header_bytes.decode('utf-8', errors='replace').split('\n'):
        if line.startswith('# Layout: '):
            layout = line[10:].strip()
        elif line.startswith(_ESCAPE_PREFIX):
            _k3_check_escape_version(line)
            escaped = True
        elif line.startswith('# StringDictJ '):
            col_name, vals_str = line[14:].split(': ', 1)
            str_dicts[col_name] = json.loads(vals_str)
        elif line.startswith('# StringDict '):
            rest = line[13:]
            col_name, vals_str = rest.split(': ', 1)
            str_dicts[col_name] = _re.findall(r'"((?:[^"\\]|\\.)*)"', vals_str)
        elif line.startswith('# NullRows '):
            rest = line[11:]
            col_name, idxs = rest.split(': ', 1)
            null_positions[col_name] = [int(x) for x in idxs.split(',') if x]
        elif line.startswith('# BoolCol '):
            bool_cols.add(line[10:].strip())
        elif line.startswith('# NullableI64 '):
            null_positions.setdefault(line[14:].strip(), [])
        elif line.startswith('#   ') and not line.startswith('#   ['):
            parts = line[4:].split()
            if len(parts) >= 2:
                schema_order.append((parts[0], parts[1]))
    if layout is not None and layout not in (_NATIVE_LAYOUT, _PYTHON_LAYOUT, _KORE3_LAYOUT):
        raise ValueError(
            f"unsupported .kore layout {layout!r}: this reader knows "
            f"{_KORE3_LAYOUT!r}, {_NATIVE_LAYOUT!r} and {_PYTHON_LAYOUT!r} (file written by a newer "
            f"or foreign writer; upgrade kore-fileformat)")
    if escaped:
        str_dicts = {_unesc_name(k): v for k, v in str_dicts.items()}
        null_positions = {_unesc_name(k): v for k, v in null_positions.items()}
        bool_cols = {_unesc_name(k) for k in bool_cols}
        schema_order = [(_unesc_name(n), t) for n, t in schema_order]
    return False, kore_bytes, str_dicts, null_positions, bool_cols, schema_order, layout


def read_file(path: Union[str, Path], columns: Optional[List[str]] = None, where=None) -> DataBlock:
    """With `columns`, only those columns are decoded (native layout; older layouts are read whole
    and then trimmed).

    `where=(column, lo, hi)` (lo/hi may be None) skips row groups whose min/max cannot match; it needs a
    file written with row groups, and rows inside surviving groups are returned unfiltered.

    Read .kore � auto-detects v3 (text header) vs legacy (raw Rust KORE).
    Decodes string columns and restores column order from header.

    Files in the pure-Python "python-1" layout (written when the native
    library was unavailable) are decoded without the native library; native
    files raise KoreNativeUnavailable with instructions when it is missing."""
    if where is None and _r3_lib() is not None:
        block = _r3_read(path, columns, 'block')
        if block is not None:
            return block
    k3 = _k3_open(path)
    if k3 is not None:
        block = kore3_read_bytes(k3, columns)
        if where is not None:
            # a kore-3 file is one group without min/max: nothing to skip, rows come back unfiltered
            # (as for a native-1 file written without row groups)
            if where[0] not in [e[0] for e in _k3_directory(_k3_split(k3)[1] if k3[:5] == b'KORE2' else k3)[1]]:
                raise KeyError(f'column not found: {where[0]}')
        return block
    _legacy, _payload, _str_dicts, _nulls, _bools, _schema, _layout = _load_v3(path)
    if _layout == _PYTHON_LAYOUT:
        if where is not None:
            raise ValueError("where= needs the native layout (rewrite the file "
                             "with write_file where the kore-ffi library is available)")
        return _read_file_python(_payload, _nulls, _bools, _schema, columns)
    if not KoreFFI.is_available():
        raise KoreNativeUnavailable(
            "this .kore file uses the native Rust layout, but the kore-ffi "
            "library could not be loaded. Build it with "
            "'cargo build --release -p kore-ffi', point KORE_FFI_LIB at a "
            "built library, or rewrite the file with write_file on a machine "
            "without the library to get the pure-Python layout. "
            "(Files written by write_kore can be read with read_kore.)")
    legacy, kore_bytes = _legacy, _payload
    str_dicts, null_positions = _str_dicts, _nulls
    bool_cols, schema_order, layout = _bools, _schema, _layout
    if columns is not None or where is not None:
        if legacy or layout == _NATIVE_LAYOUT:
            return _block_from_native(kore_bytes, columns, where)
        if where is not None:
            raise ValueError("where= needs the native layout (rewrite the file with write_file)")
        return _select_columns(read_file(path), columns)
    if legacy:  # raw Rust KORE bytes, no text header: every column type is native
        return _block_from_native(kore_bytes)
    if layout is not None:
        if layout != _NATIVE_LAYOUT:
            raise ValueError(f"unsupported .kore layout {layout!r}")
        return _block_from_native(kore_bytes, columns)

    raw_block = _block_from_bytes_ffi(kore_bytes)

    if not str_dicts and not schema_order:
        return raw_block

    # Rebuild block in original column order, decoding __str_ columns
    raw_by_name = {col.name: col for col in raw_block.columns}
    result = DataBlock()
    for orig_name, dtype_str in schema_order:
        if orig_name in str_dicts:
            id_col = raw_by_name.get(f'__str_{orig_name}')
            if id_col is None:
                raise ValueError(f"header schema column {orig_name!r} is missing from the payload: "
                                 'corrupt or edited file; refusing a partial read')
            mapping = str_dicts[orig_name]
            try:
                decoded = [mapping[i] for i in id_col.data]
            except IndexError:
                raise ValueError(f"string dictionary index out of range in column {orig_name!r}: "
                                 'corrupt or edited file') from None
            result.add_column(orig_name, DataType.STR, decoded)
        elif orig_name in raw_by_name:
            col = raw_by_name[orig_name]
            raw_data = col.data
            if orig_name in null_positions and null_positions[orig_name]:
                data = list(raw_data)
                for idx in null_positions[orig_name]:
                    if 0 <= idx < len(data):
                        data[idx] = None
                raw_data = data
            if orig_name in bool_cols:
                raw_data = [None if v is None else bool(v) for v in raw_data]
                result.add_column(orig_name, DataType.BOOL, raw_data)
            else:
                result.add_column(orig_name, col.dtype, raw_data)
        else:
            raise ValueError(f"header schema column {orig_name!r} is missing from the payload: "
                             'corrupt or edited file; refusing a partial read')
    if result.num_columns != len(schema_order):
        raise ValueError('header schema disagrees with the payload (column count): '
                         'corrupt or edited file; refusing a partial read')
    result.num_rows = raw_block.num_rows
    return result


def read_arrays(path: Union[str, Path], columns: Optional[List[str]] = None, buffers: bool = False) -> dict:
    """Columns of a .kore file as {name: values}: `array.array` ('q' / 'd', usable zero-copy with
    numpy.frombuffer or memoryview) for I64 / F64 columns without nulls, a list otherwise (nulls,
    strings, bools). Same decoding as read_file; this only skips building a DataBlock.

    `buffers=True` (needs pyarrow) returns pyarrow arrays instead, filled straight from the native buffers with
    no Python object per value; `.to_numpy()` of a numeric one without nulls is zero-copy."""
    if buffers:
        table = to_arrow(path, columns)
        return {name: table.column(name).combine_chunks() for name in table.column_names}
    return {c.name: c.data for c in read_file(path, columns).columns}


def kore_header(path: Union[str, Path]) -> str:
    """Return the human-readable text header of a .kore v3 file.

    The envelope is validated first (known Layout for the payload, and for kore-3 the
    header schema against the payload directory), so inspect never presents a damaged
    header as if it described the data."""
    with open(str(path), 'rb') as f:
        prefix = f.read(_HKORE_OFFSET_LINE)
        if len(prefix) != _HKORE_OFFSET_LINE or prefix[:5] != b'KORE2':
            raise ValueError("Not a .kore v3 file (no KORE2 header)")
        if prefix[:13] != b'KORE2 offset=' or not prefix[13:23].isdigit() or prefix[23:24] != b'\n':
            raise ValueError('corrupt KORE2 envelope offset line: truncated or edited file')
        binary_start = int(prefix[13:23])
        size = os.fstat(f.fileno()).st_size
        if binary_start < _HKORE_OFFSET_LINE or binary_start > size:
            raise ValueError(f'KORE2 envelope offset {binary_start} is outside the file '
                             f'({size} bytes): truncated or corrupt')
        f.seek(0)
        text_bytes = f.read(binary_start)
        payload = f.read()
    layout = _check_envelope_layout(text_bytes[_HKORE_OFFSET_LINE:], payload[:6])
    pos = text_bytes.find(_KORE_V3_MARKER)
    if pos == -1:
        pos = len(text_bytes)
    text = text_bytes[:pos].decode('utf-8')
    if layout == _KORE3_LAYOUT:
        _k3_verify_header(text[_HKORE_OFFSET_LINE:], payload)
    return text


def inspect_kore(path: Union[str, Path]) -> None:
    """Print the human-readable header of a .kore v3 file."""
    print(kore_header(path))


def kore_stats(path: Union[str, Path]) -> dict:
    """Return file stats for a .kore v3 file."""
    import os as _os
    total = _os.path.getsize(path)
    with open(str(path), 'rb') as f:
        prefix = f.read(_HKORE_OFFSET_LINE)
    if len(prefix) == _HKORE_OFFSET_LINE and prefix[:5] == b'KORE2':
        binary_start = int(prefix[13:23])
    else:
        binary_start = 0
    hb = binary_start
    bb = total - binary_start
    return {
        'header_bytes': hb, 'header_kb': round(hb / 1024, 2),
        'binary_bytes': bb, 'binary_kb': round(bb / 1024, 2),
        'total_kb': round(total / 1024, 2),
        'overhead_pct': round(hb / total * 100, 3) if total else 0,
        'format': 'kore-v3',
    }


def _version_call(fn_name: str, args: list) -> bytes:
    lib = KoreFFI.get_library()
    fn = getattr(lib, fn_name)
    fn.restype = ctypes.c_void_p
    lib.kore_free_bytes.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    lib.kore_free_bytes.restype = None
    lib.kore_last_error.restype = ctypes.c_char_p
    out_len = ctypes.c_size_t(0)
    ptr = fn(*args, ctypes.byref(out_len))
    if not ptr:
        err = lib.kore_last_error()
        raise ValueError(err.decode('utf-8', 'replace') if err else f"{fn_name} failed")
    try:
        return ctypes.string_at(ptr, out_len.value)
    finally:
        lib.kore_free_bytes(ptr, out_len.value)


def append_version(path: Union[str, Path], block: DataBlock, timestamp: Optional[int] = None) -> int:
    """Append `block` as a new version in the time-travel log at `path`; returns its timestamp.

    `timestamp` defaults to time.time_ns() and must be greater than the latest version.
    A plain .kore file at `path` becomes the oldest version (timestamp 0)."""
    import tempfile, time
    path = Path(path)
    ts = time.time_ns() if timestamp is None else int(timestamp)
    fd, tmp = tempfile.mkstemp(suffix='.kore')
    os.close(fd)
    try:
        # entries stay native-1 for now: version logs written today must stay readable by released
        # readers (compat_check "new files, old code"); kore-3 entries are a follow-up decision
        write_file(tmp, block, layout=_NATIVE_LAYOUT)
        entry = Path(tmp).read_bytes()
    finally:
        os.unlink(tmp)
    existing = path.read_bytes() if path.exists() else None
    lib = KoreFFI.get_library()
    lib.kore_version_append.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p,
                                        ctypes.c_size_t, ctypes.c_uint64, ctypes.POINTER(ctypes.c_size_t)]
    new = _version_call('kore_version_append',
                        [existing, len(existing) if existing else 0, entry, len(entry), ts])
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_out = path.with_name(path.name + '.tmp')
    tmp_out.write_bytes(new)
    os.replace(tmp_out, path)
    return ts


def list_versions(data: bytes) -> List[int]:
    """Timestamps of every version in a version log, oldest first."""
    import struct
    if data[:4] != b'KVLG':
        raise ValueError("not a version log")
    count = struct.unpack_from('<I', data, 4)[0]
    pos, out = 8, []
    for _ in range(count):
        ts, ln = struct.unpack_from('<QQ', data, pos)
        out.append(ts)
        pos += 16 + ln
    return out


def read_at_version(data: bytes, timestamp: int) -> DataBlock:
    """Time travel: read the newest version with timestamp <= `timestamp` from a version log.

    Raises ValueError if the log has no version that old."""
    lib = KoreFFI.get_library()
    lib.kore_version_select.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_uint64,
                                        ctypes.POINTER(ctypes.c_size_t)]
    entry = _version_call('kore_version_select', [bytes(data), len(data), int(timestamp)])
    return _block_from_kore_bytes(entry)


def _ffi_bytes_call(fn_name: str, password: str, data: bytes) -> bytes:
    lib = KoreFFI.get_library()
    fn = getattr(lib, fn_name)
    fn.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_size_t,
                   ctypes.POINTER(ctypes.c_size_t)]
    fn.restype = ctypes.c_void_p
    lib.kore_free_bytes.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
    lib.kore_free_bytes.restype = None
    lib.kore_last_error.restype = ctypes.c_char_p
    pw = password.encode('utf-8')
    out_len = ctypes.c_size_t(0)
    ptr = fn(pw, len(pw), data, len(data), ctypes.byref(out_len))
    if not ptr:
        err = lib.kore_last_error()
        raise ValueError(err.decode('utf-8', 'replace') if err else f"{fn_name} failed")
    try:
        return ctypes.string_at(ptr, out_len.value)
    finally:
        lib.kore_free_bytes(ptr, out_len.value)


def encrypt_aes256(password: str, data: bytes) -> bytes:
    """Encrypt bytes with AES-256-GCM (PBKDF2-HMAC-SHA256 key, random salt/nonce)."""
    return _ffi_bytes_call('kore_encrypt_bytes', password, bytes(data))


def decrypt_aes256(password: str, encrypted_data: bytes) -> bytes:
    """Decrypt bytes produced by encrypt_aes256. Raises ValueError on wrong password or corrupt data."""
    return _ffi_bytes_call('kore_decrypt_bytes', password, bytes(encrypted_data))


def _block_from_kore_bytes(data: bytes) -> DataBlock:
    import tempfile
    fd, tmp = tempfile.mkstemp(suffix='.kore')
    try:
        with os.fdopen(fd, 'wb') as f:
            f.write(data)
        return read_file(tmp)
    finally:
        os.unlink(tmp)


def get_column_stats(data: bytes, column_name: str) -> ColumnStats:
    """Compute min/max/null_count/cardinality/crc32 for one column of raw .kore bytes."""
    col = _block_from_kore_bytes(data).get_column(column_name)
    if col is None:
        raise KeyError(column_name)
    vals = [v for v in col.data if v is not None]
    numeric = bool(vals) and all(isinstance(v, (int, float)) and not isinstance(v, bool) for v in vals)
    return ColumnStats(
        min_value=min(vals) if numeric else None,
        max_value=max(vals) if numeric else None,
        null_count=len(col.data) - len(vals),
        cardinality=len(set(vals)),
        crc32=crc32(repr(col.data).encode('utf-8')),
    )


def get_bloom_filter(data: bytes, column_name: str) -> bytes:
    """Build a Bloom filter over a column (integers/floats) and return its bit array."""
    col = _block_from_kore_bytes(data).get_column(column_name)
    if col is None:
        raise KeyError(column_name)
    col.data = [v for v in col.data if v is not None]
    return bytes(BloomFilter.from_column(col)._bits)


# -----------------------------------------------------------------------------
# CONVENIENCE FUNCTIONS
# -----------------------------------------------------------------------------

def create_data_block() -> DataBlock:
    """Create an empty data block."""
    return DataBlock()


def column_stats_from_bytes(data: bytes) -> dict:
    """Extract all column statistics from file."""
    block = _block_from_kore_bytes(data)
    return {c.name: get_column_stats(data, c.name) for c in block.columns}


__version__ = "1.9.0"
__all__ = [
    'append_version',
    'list_versions',
    'DataType',
    'Compression',
    'DataBlock',
    'Column',
    'ColumnStats',
    'VersionSnapshot',
    'PartitionSpec',
    'DeleteVector',
    'KoreFFI',
    'KoreNativeUnavailable',
    'crc32',
    'write_file',
    'read_file',
    'read_arrays',
    'read_at_version',
    'encrypt_aes256',
    'decrypt_aes256',
    'get_column_stats',
    'get_bloom_filter',
    'create_data_block',
    'column_stats_from_bytes',
    'to_pandas',
    'from_pandas',
    'add_column',
    'drop_column',
    'rename_column',
    'append_file',
    'filter_eq',
    'filter_range',
    'select_columns',
    'write_snapshot',
    'read_snapshot',
    'list_snapshots',
    'write_partitioned',
    'read_partitioned',
    'FileLock',
    'BloomFilter',
    'write_file_locked',
    'append_file_locked',
    'merge_into',
    'delete_rows',
    'to_arrow',
    'from_arrow',
    'to_spark',
    'from_spark',
    'to_duckdb',
    'to_polars',
    'from_polars',
    'to_parquet',
    'from_parquet',
    'to_kafka_message',
    'from_kafka_message',
    'write_stream_chunk',
    'read_stream_all',
    'Tensor',
    'TensorBlock',
    'write_tensors',
    'read_tensors',
    'to_numpy',
    'from_numpy',
    'to_avro_schema',
    'write_avro',
    'to_mongodb_docs',
    'from_mongodb_docs',
    'ColFooter',
    'write_file_v3',
    'read_footer_only',
    'can_skip_file',
    'NullableColumn',
    'NullableBlock',
    'write_nullable',
    'read_nullable',
    'delta_encode',
    'delta_decode',
    'for_encode',
    'for_decode',
    'dict_encode',
    'auto_select_codec',
    'TableCatalog',
    'lz4_compress',
    'lz4_decompress',
    'write_file_lz4',
    'read_file_lz4',
    'ArrayColumn',
    'NestedBlock',
    'write_nested',
    'read_nested',
    'kore_sql',
    'MvccTransaction',
    'mvcc_write',
    'read_url',
    'write_url',
    'snappy_compress',
    'snappy_decompress',
    'write_file_snappy',
    'read_file_snappy',
    'zstd_compress',
    'zstd_decompress',
    'write_file_zstd',
    'read_file_zstd',
    'ExtType',
    'TypedColumn',
    'TypedBlock',
    'int64_col',
    'float64_col',
    'utf8_col',
    'bool_col',
    'date_col',
    'timestamp_col',
    'decimal_col',
    'list_col',
    'map_col',
    'struct_col',
    'write_file_lzma',
    'read_file_lzma',
    'uuid_col',
    'binary_col',
    'RowGroup',
    'write_row_groups',
    'read_row_groups',
    'read_row_group',
    'FileMetadata',
    'write_with_metadata',
    'read_metadata',
    'read_file_with_metadata',
    'parallel_read',
    'inspect_kore',
    'kore_header',
    'kore_stats',
    'read_file_mmap',
    'write_file_append',
    'write_file_stream',
    'read_file_where',
]


# -- CLI � `kore inspect <file>` ---------------------------------------------

def _cli_inspect(path: str) -> None:
    """Print human-readable summary of a .kore or .hkore file."""
    import os
    # Fast path for v3: print the embedded text header (kore_header validates the
    # envelope/layout/schema first; a damaged file raises instead of looking fine)
    with open(path, 'rb') as f:
        prefix = f.read(_HKORE_OFFSET_LINE)
    if len(prefix) == _HKORE_OFFSET_LINE and prefix[:5] == b'KORE2':
        print(kore_header(path))
        s = kore_stats(path)
        print(f"  File: {os.path.basename(path)}  "
              f"{s['total_kb']:.0f} KB  "
              f"binary={s['binary_kb']:.0f} KB  "
              f"header overhead={s['overhead_pct']:.2f}%")
        return
    # Fallback: full read (legacy files)
    block = read_file(path)
    file_size = os.path.getsize(path)
    print(f"\n{'='*58}")
    print(f"  {os.path.basename(path)}  �  {block.num_rows:,} rows � {block.num_columns} cols  ({file_size/1024:.0f} KB)")
    print(f"{'='*58}")
    print(f"  {'Column':<20} {'Type':<8} {'Sample values'}")
    print(f"  {'-'*54}")
    for col in block.columns:
        dtype = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        sample = str(list(col.data[:3]))[1:-1]
        print(f"  {col.name:<20} {dtype:<8} {sample}")
    print(f"{'='*58}\n")


def _cli_main() -> None:
    """Entry point for `kore` CLI."""
    import sys, os

    def usage():
        print(f"kore-fileformat {__version__}")
        print("\nUsage:")
        print("  kore inspect <file>          � show schema + preview (fast, no full read)")
        print("  kore stats   <file>          � show file size breakdown")
        print("  kore convert <src> <dst>     - any format to any format (csv/tsv/json/jsonl/")
        print("                                 parquet/feather/orc/avro/xlsx/.kore/.hkore)")
        print("  kore bench                   � quick write/read benchmark")
        print("  kore mcp                     � MCP server for AI tools (same as kore-mcp)")
        print("  kore version                 � show version")

    args = sys.argv[1:]
    if not args or args[0] in ('-h', '--help'):
        usage(); return

    cmd = args[0]

    if cmd == 'mcp':
        import kore_mcp_server
        raise SystemExit(kore_mcp_server.main(args[1:]))

    elif cmd == 'version':
        print(f"kore-fileformat {__version__}")

    elif cmd == 'inspect':
        if len(args) < 2:
            print("Usage: kore inspect <file.kore>"); return
        path = args[1]
        if not os.path.exists(path):
            print(f"File not found: {path}"); return
        _cli_inspect(path)

    elif cmd == 'stats':
        if len(args) < 2:
            print("Usage: kore stats <file.kore>"); return
        path = args[1]
        try:
            s = kore_stats(path)
            print(f"  File     : {os.path.basename(path)}")
            print(f"  Format   : {s['format']}")
            print(f"  Total    : {s['total_kb']:.1f} KB")
            print(f"  Header   : {s['header_kb']:.2f} KB  ({s['overhead_pct']:.3f}% overhead)")
            print(f"  Binary   : {s['binary_kb']:.1f} KB")
        except Exception:
            try:
                sz = os.path.getsize(path)
                print(f"  File: {os.path.basename(path)}  {sz/1024:.1f} KB  (legacy format)")
            except Exception as e:
                print(f"Error: {e}")

    elif cmd == 'convert':
        if len(args) < 3:
            print("Usage: kore convert <src> <dst>  (csv/tsv/json/jsonl/parquet/"
                  "feather/orc/avro/xlsx/.kore/.hkore, both directions)"); return
        import kore_mcp_server
        try:
            out = kore_mcp_server.kore_convert(args[1], args[2])
        except Exception as e:
            print(f"Error: {e}"); raise SystemExit(1)
        print(f"  Converted: {args[1]} -> {args[2]}  "
              f"({out['rows']:,} rows, {out['src_bytes']:,} -> {out['dst_bytes']:,} bytes, "
              f"roundtrip_verified={out['roundtrip_verified']})")
        for w in out.get('warnings', []):
            print(f"  warning: {w}")

    elif cmd == 'bench':
        import time, array as _arr
        N = 50_000
        b = DataBlock()
        b.add_column('price', DataType.F64, [float(i)*1.5 for i in range(N)])
        b.add_column('qty',   DataType.I64, [i*2 for i in range(N)])
        import tempfile, os as _os
        tf = tempfile.mktemp(suffix='.kore')
        write_file(tf, b)
        times = []
        for _ in range(5):
            t = time.perf_counter(); write_file(tf, b); times.append(time.perf_counter()-t)
        w = min(times)*1000
        times = []
        for _ in range(5):
            t = time.perf_counter(); read_file(tf); times.append(time.perf_counter()-t)
        r = min(times)*1000
        _os.remove(tf)
        sz = _os.path.getsize(tf) if _os.path.exists(tf) else 0
        print(f"  kore-fileformat {__version__}  ({N:,} rows � 2 cols)")
        print(f"  write : {w:.1f}ms  ({w*1e6/N:.0f} ns/row)")
        print(f"  read  : {r:.1f}ms  ({r*1e6/N:.0f} ns/row)")

    else:
        print(f"Unknown command: {cmd}")
        usage()


if __name__ == '__main__':
    _cli_main()


# -- Pandas integration -------------------------------------------------------

def to_pandas(path: Union[str, 'Path']):
    """Read a .kore file and return a pandas DataFrame.

    Requires pandas: pip install pandas

    None values are preserved as pandas missing values: a column containing None
    uses the nullable Int64 / Float64 / boolean dtype (STR keeps None), so reading
    never fails on a null and never invents a value for it. Columns without nulls
    keep the plain int64 / float64 / bool dtypes.

    Example:
        df = kore.to_pandas("data.kore")
        print(df.head())
    """
    try:
        import pandas as pd
    except ImportError:
        raise ImportError("pandas required: pip install pandas")

    block = read_file(path)
    data = {}
    for col in block.columns:
        dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        vals = list(col.data) if col.data else []
        has_null = any(v is None for v in vals)
        if dtype_name in ('F64', 'FLOAT64'):
            data[col.name] = (pd.array([None if v is None else float(v) for v in vals], dtype='Float64')
                              if has_null else [float(v) for v in vals])
        elif dtype_name in ('I64', 'INT64'):
            data[col.name] = (pd.array([None if v is None else int(v) for v in vals], dtype='Int64')
                              if has_null else [int(v) for v in vals])
        elif dtype_name in ('BOOL',):
            data[col.name] = (pd.array([None if v is None else bool(v) for v in vals], dtype='boolean')
                              if has_null else [bool(v) for v in vals])
        else:
            data[col.name] = vals
    return pd.DataFrame(data)


def from_pandas(path: Union[str, 'Path'], df) -> None:
    """Write a pandas DataFrame to a .kore file.

    Requires pandas: pip install pandas

    Missing values (None / NaN / NaT / pd.NA in a string or object column, and
    pd.NA in nullable Int64 / Float64 / boolean columns) are stored as None,
    never as the literal string 'nan'. A float NaN in a plain float64 column is
    stored as NaN, since kore F64 distinguishes NaN from None.

    Example:
        import pandas as pd
        df = pd.DataFrame({"price": [10.5, 20.0], "qty": [100, 200]})
        kore.from_pandas("data.kore", df)
    """
    try:
        import pandas as pd
    except ImportError:
        raise ImportError("pandas required: pip install pandas")

    def missing(v):
        return v is None or v is pd.NA or v is pd.NaT

    block = DataBlock()
    for col_name in df.columns:
        series = df[col_name]
        vals = series.tolist()
        if pd.api.types.is_bool_dtype(series):
            block.add_column(col_name, DataType.BOOL,
                             [None if missing(v) else bool(v) for v in vals])
        elif pd.api.types.is_integer_dtype(series):
            block.add_column(col_name, DataType.I64,
                             [None if missing(v) else int(v) for v in vals])
        elif pd.api.types.is_float_dtype(series):
            block.add_column(col_name, DataType.F64,
                             [None if missing(v) else float(v) for v in vals])
        else:
            # String/object fallback: missing stays None, never 'nan'/'None'/'<NA>' text.
            out = []
            for v in vals:
                if missing(v):
                    out.append(None)
                elif isinstance(v, str):
                    out.append(v)
                else:
                    try:
                        is_missing = bool(pd.isna(v))
                    except (TypeError, ValueError):
                        is_missing = False
                    out.append(None if is_missing else str(v))
            block.add_column(col_name, DataType.STR, out)
    write_file(path, block)


# -- Schema Evolution & Append ------------------------------------------------

def add_column(path: Union[str, 'Path'], name: str, dtype: 'DataType', default=None) -> None:
    """Add a new column to an existing .kore file (schema evolution).

    Existing rows get `default` value. Example:
        kore.add_column("data.kore", "region", kore.DataType.I64, 0)
    """
    block = read_file(path)
    n = block.num_rows
    val = default if default is not None else (0.0 if dtype == DataType.F64 else 0)
    block.add_column(name, dtype, [val] * n)
    write_file(path, block)


def drop_column(path: Union[str, 'Path'], name: str) -> None:
    """Remove a column from an existing .kore file.

        kore.drop_column("data.kore", "old_col")
    """
    block = read_file(path)
    block.columns = [c for c in block.columns if c.name != name]
    write_file(path, block)


def rename_column(path: Union[str, 'Path'], old_name: str, new_name: str) -> None:
    """Rename a column in an existing .kore file.

        kore.rename_column("data.kore", "qty", "quantity")
    """
    block = read_file(path)
    for col in block.columns:
        if col.name == old_name:
            col.name = new_name
    write_file(path, block)


def append_file(path: Union[str, 'Path'], new_block: 'DataBlock') -> None:
    """Append rows from new_block to an existing .kore file.

        kore.append_file("sales.kore", new_rows_block)
    """
    base = read_file(path)
    base_cols = {c.name: c for c in base.columns}
    for col in new_block.columns:
        if col.name in base_cols:
            base_cols[col.name].data.extend(col.data)
            base_cols[col.name].num_rows = len(base_cols[col.name].data)
    write_file(path, base)


# -- Row Filtering -------------------------------------------------------------

def filter_eq(block: 'DataBlock', col_name: str, value) -> 'DataBlock':
    """Return rows where column equals value."""
    col = block.get_column(col_name)
    if col is None: return DataBlock()
    keep = [i for i, v in enumerate(col.data) if v == value]
    result = DataBlock()
    for c in block.columns:
        result.add_column(c.name, c.dtype, [c.data[i] for i in keep])
    return result


def filter_range(block: 'DataBlock', col_name: str, lo, hi) -> 'DataBlock':
    """Return rows where lo <= column <= hi."""
    col = block.get_column(col_name)
    if col is None: return DataBlock()
    keep = [i for i, v in enumerate(col.data) if lo <= v <= hi]
    result = DataBlock()
    for c in block.columns:
        result.add_column(c.name, c.dtype, [c.data[i] for i in keep])
    return result


def select_columns(block: 'DataBlock', names: list) -> 'DataBlock':
    """Projection � return only specified columns."""
    result = DataBlock()
    for c in block.columns:
        if c.name in names:
            result.add_column(c.name, c.dtype, list(c.data))
    return result


# -- Time Travel / Snapshots ---------------------------------------------------

def write_snapshot(base_path: str, block: 'DataBlock') -> str:
    """Write a versioned snapshot. Returns the snapshot file path.

        snap = kore.write_snapshot("sales", block)  # creates sales.v001.kore
        snap2 = kore.write_snapshot("sales", block) # creates sales.v002.kore
    """
    import os
    version = _next_snapshot_version(base_path)
    snap_path = f"{base_path}.v{version:03d}.kore"
    write_file(snap_path, block)
    with open(f"{base_path}.latest", "w") as f: f.write(str(version))
    return snap_path


def read_snapshot(base_path: str, version: int = 0) -> 'DataBlock':
    """Read a snapshot. version=0 means latest.

        old = kore.read_snapshot("sales", version=1)  # time travel!
        latest = kore.read_snapshot("sales")
    """
    v = _current_snapshot_version(base_path) if version == 0 else version
    return read_file(f"{base_path}.v{v:03d}.kore")


def list_snapshots(base_path: str) -> list:
    """List all available snapshot version numbers."""
    import os
    return [v for v in range(1, 1000)
            if os.path.exists(f"{base_path}.v{v:03d}.kore")]


def _next_snapshot_version(base_path: str) -> int:
    return _current_snapshot_version(base_path) + 1


def _current_snapshot_version(base_path: str) -> int:
    import os
    latest_file = f"{base_path}.latest"
    if os.path.exists(latest_file):
        try: return int(open(latest_file).read().strip())
        except: pass
    return 0


# -- Partitioned Tables --------------------------------------------------------

def write_partitioned(base_dir: str, block: 'DataBlock', partition_col: str) -> list:
    """Write a partitioned table split by unique values of partition_col.

        paths = kore.write_partitioned("sales_db", block, "region")
        # Creates: sales_db/region=1/data.kore, sales_db/region=2/data.kore ...
    """
    import os
    col = block.get_column(partition_col)
    if col is None: raise ValueError(f"Column '{partition_col}' not found")
    partitions: dict = {}
    for i, v in enumerate(col.data):
        partitions.setdefault(v, []).append(i)
    paths = []
    for part_val, indices in partitions.items():
        dir_path = os.path.join(base_dir, f"{partition_col}={part_val}")
        os.makedirs(dir_path, exist_ok=True)
        file_path = os.path.join(dir_path, "data.kore")
        part_block = DataBlock()
        for c in block.columns:
            part_block.add_column(c.name, c.dtype, [c.data[i] for i in indices])
        write_file(file_path, part_block)
        paths.append(file_path)
    return paths


def read_partitioned(base_dir: str) -> 'DataBlock':
    """Read all partitions from a partitioned table directory into one DataBlock."""
    import os
    merged = None
    for entry in os.listdir(base_dir):
        path = os.path.join(base_dir, entry, "data.kore")
        if os.path.exists(path):
            block = read_file(path)
            if merged is None:
                merged = block
            else:
                for col in block.columns:
                    mc = merged.get_column(col.name)
                    if mc:
                        mc.data.extend(col.data)
                        mc.num_rows = len(mc.data)
            # keep merged.num_rows in sync with actual column length
            if merged.columns:
                merged.num_rows = len(merged.columns[0].data)
    return merged or DataBlock()


# -- ACID File Locking ---------------------------------------------------------

class FileLock:
    """Context manager for exclusive file locking (ACID safe writes)."""
    def __init__(self, path: str, timeout_ms: int = 5000):
        import time
        self._lock_path = f"{path}.lock"
        deadline = time.time() + timeout_ms / 1000
        while True:
            try:
                fd = open(self._lock_path, 'x')
                fd.close()
                return
            except FileExistsError:
                if time.time() > deadline:
                    raise TimeoutError(f"Could not acquire lock on {path}")
                time.sleep(0.01)

    def __enter__(self): return self

    def __exit__(self, *_):
        import os
        try: os.remove(self._lock_path)
        except: pass


def write_file_locked(path: Union[str, 'Path'], block: 'DataBlock', timeout_ms: int = 5000) -> None:
    """Write with ACID file lock � safe for concurrent writers."""
    with FileLock(str(path), timeout_ms):
        write_file(path, block)


def append_file_locked(path: Union[str, 'Path'], block: 'DataBlock', timeout_ms: int = 5000) -> None:
    """Append with ACID file lock � safe for concurrent appenders."""
    with FileLock(str(path), timeout_ms):
        append_file(path, block)


# -- Bloom Filter --------------------------------------------------------------

class BloomFilter:
    """Fast membership testing with ~1% false positive rate."""

    def __init__(self, capacity: int):
        self._n_bits = max(int(capacity * 9.585), 64)
        self._bits = bytearray((self._n_bits + 7) // 8)
        self._n_hashes = 7

    def insert(self, value: int) -> None:
        for seed in range(self._n_hashes):
            bit = self._hash(value, seed) % self._n_bits
            self._bits[bit // 8] |= 1 << (bit % 8)

    def contains(self, value: int) -> bool:
        return all(
            self._bits[self._hash(value, s) % self._n_bits // 8]
            & (1 << (self._hash(value, s) % self._n_bits % 8))
            for s in range(self._n_hashes)
        )

    def _hash(self, value: int, seed: int) -> int:
        h = (value ^ (seed * 0x517CC1B727220A95)) & 0xFFFFFFFFFFFFFFFF
        h ^= h >> 33; h = (h * 0xff51afd7ed558ccd) & 0xFFFFFFFFFFFFFFFF
        h ^= h >> 33; h = (h * 0xc4ceb9fe1a85ec53) & 0xFFFFFFFFFFFFFFFF
        return h ^ (h >> 33)

    @classmethod
    def from_column(cls, col) -> 'BloomFilter':
        bf = cls(len(col.data))
        for v in col.data:
            if isinstance(v, float): bf.insert(int.from_bytes(__import__('struct').pack('d', v), 'little'))
            else: bf.insert(int(v))
        return bf


# -- Delta / Merge (Upsert) ----------------------------------------------------

def merge_into(path: Union[str, 'Path'], delta: 'DataBlock', key_col: str) -> None:
    """UPSERT: update matching rows, insert new ones.

        kore.merge_into("orders.kore", updates, key_col="order_id")
    """
    base = read_file(path)
    base_key_col = base.get_column(key_col)
    delta_key_col = delta.get_column(key_col)
    if not base_key_col or not delta_key_col:
        raise ValueError(f"key column '{key_col}' not found")

    key_to_idx = {v: i for i, v in enumerate(base_key_col.data)}
    inserts = []

    for di, dk in enumerate(delta_key_col.data):
        if dk in key_to_idx:
            bi = key_to_idx[dk]
            for col in base.columns:
                dc = delta.get_column(col.name)
                if dc: col.data[bi] = dc.data[di]
        else:
            inserts.append(di)
            key_to_idx[dk] = base.num_rows + len(inserts) - 1

    for di in inserts:
        for col in base.columns:
            dc = delta.get_column(col.name)
            col.data.append(dc.data[di] if dc else 0)
        base.num_rows += 1

    write_file(path, base)


def delete_rows(path: Union[str, 'Path'], key_col: str, delete_keys: list) -> None:
    """Delete rows from a .kore file where key_col is in delete_keys.

        kore.delete_rows("orders.kore", "order_id", [101, 203, 405])
    """
    base = read_file(path)
    kc = base.get_column(key_col)
    if not kc: raise ValueError(f"key column '{key_col}' not found")
    del_set = set(delete_keys)
    keep = [i for i, v in enumerate(kc.data) if v not in del_set]
    result = DataBlock()
    for col in base.columns:
        result.add_column(col.name, col.dtype, [col.data[i] for i in keep])
    write_file(path, result)


# -- Multi-Engine Connectors ---------------------------------------------------
# Spark, Arrow, DuckDB, Polars � all through kore_fileformat

def _read_arrow_all(path):
    """Read a .kore file straight into an Arrow table: numeric buffers are shared, strings are
    rebuilt from the dictionary without creating Python str objects."""
    import pyarrow as pa
    legacy, kore_bytes, str_dicts, null_positions, bool_cols, schema_order, layout = _load_v3(path)
    if layout == _PYTHON_LAYOUT:
        return to_arrow(read_file(path))
    if layout is not None:
        if layout != _NATIVE_LAYOUT:
            raise ValueError(f"unsupported .kore layout {layout!r}")
        return _arrow_from_native(kore_bytes)
    raw = _block_from_bytes_ffi(kore_bytes)
    if legacy or (not str_dicts and not schema_order):
        return to_arrow(raw)
    by_name = {c.name: c for c in raw.columns}
    n = raw.num_rows

    def validity(nulls):
        bits = bytearray(b'\xff' * ((n + 7) // 8))
        k = 0
        for i in nulls:
            if 0 <= i < n and bits[i >> 3] & (1 << (i & 7)):
                bits[i >> 3] &= ~(1 << (i & 7)) & 0xff
                k += 1
        return pa.py_buffer(bytes(bits)), k

    arrays = {}
    for name, _dtype in schema_order:
        if name in str_dicts:
            ids = by_name.get(f'__str_{name}')
            if ids is None:
                continue
            idx = pa.array(ids.data, type=pa.int64())
            try:
                arrays[name] = pa.DictionaryArray.from_arrays(
                    idx, pa.array(str_dicts[name], type=pa.string())).dictionary_decode()
            except pa.ArrowInvalid:  # out-of-range ids in a damaged header
                m = str_dicts[name]
                arrays[name] = pa.array([m[i] if 0 <= i < len(m) else '' for i in ids.data], type=pa.string())
        elif name in by_name:
            col = by_name[name]
            is_f = col.dtype.name in ('F64', 'FLOAT64')
            buf = [None, pa.py_buffer(col.data)]
            nulls = null_positions.get(name)
            k = 0
            if nulls:
                buf[0], k = validity(nulls)
            arr = pa.Array.from_buffers(pa.float64() if is_f else pa.int64(), n, buf, null_count=k if nulls else 0)
            arrays[name] = arr.cast(pa.bool_()) if name in bool_cols else arr
    return pa.table(arrays)


def _read_arrow(path, columns=None, where=None, dictionary=False):
    if where is None and _r3_lib() is not None:
        table = _r3_read(path, columns, 'arrow', dictionary)
        if table is not None:
            return table
    k3 = _k3_open(path)
    if k3 is not None:
        if where is None:
            split = _k3_split(k3)
            if split is not None:
                _k3_verify_header(split[0], split[1])
            if split is not None or k3[4:6] == b'\x03\x00':
                return _arrow_from_k3(split[1] if split is not None else k3, columns)
        return to_arrow(read_file(path, columns, where))
    if columns is None and where is None:
        return _read_arrow_all(path)
    legacy, kore_bytes, *_rest, layout = _load_v3(path)
    if legacy or layout == _NATIVE_LAYOUT:
        return _arrow_from_native(kore_bytes, columns, where)
    if where is not None:
        raise ValueError("where= needs the native layout (rewrite the file with write_file)")
    return _read_arrow_all(path).select(list(dict.fromkeys(columns)))


def to_arrow(path_or_block: Union[str, 'Path', 'DataBlock'], columns: Optional[List[str]] = None, where=None,
             dictionary: bool = False):
    """Convert .kore file or DataBlock to PyArrow Table.

    Requires: pip install pyarrow

        table = kore.to_arrow("data.kore")
        # Works with: Spark, DuckDB, Polars, Dask, pandas, etc.
        spark_df = spark.createDataFrame(table.to_pandas())

    `dictionary=True` returns string columns of a kore-3 file as Arrow dictionary arrays (codes + distinct
    values, no per-row strings) when the native library is available; the default is plain strings.
    """
    try:
        import pyarrow as pa
    except ImportError:
        raise ImportError("pyarrow required: pip install pyarrow")

    import array as _array
    if isinstance(path_or_block, (str, Path)):
        return _read_arrow(path_or_block, columns, where, dictionary)
    block = path_or_block
    arrays = {}
    for col in block.columns:
        dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        d = col.data
        if dtype_name in ('F64', 'FLOAT64', 'I64', 'INT64'):
            is_f = dtype_name in ('F64', 'FLOAT64')
            pa_type = pa.float64() if is_f else pa.int64()
            if isinstance(d, _array.array) and d.typecode == ('d' if is_f else 'q'):
                arrays[col.name] = pa.Array.from_buffers(pa_type, len(d), [None, pa.py_buffer(d)])  # zero-copy
            else:
                arrays[col.name] = pa.array(d, type=pa_type)  # None -> null
        elif dtype_name == 'BOOL':
            arrays[col.name] = pa.array(d, type=pa.bool_())
        else:
            arrays[col.name] = pa.array(d, type=pa.string())
    table = pa.table(arrays)
    return table if columns is None else table.select(list(dict.fromkeys(columns)))


def _arrow_check_column(pa, name, col):
    """Classify one Arrow column for `from_arrow`: 'F64', 'I64', 'BOOL', 'STR', or 'DICT_STR'.

    KORE has four scalar dtypes (I64, F64, BOOL, STR) and no per-column metadata in the header, so a type
    that cannot be stored exactly is refused here instead of being turned into a string or a wrong number.
    """
    t = col.type
    if pa.types.is_floating(t):
        return 'F64'
    if pa.types.is_integer(t):
        if t == pa.uint64():
            import pyarrow.compute as pc
            mx = pc.max(col).as_py()
            if mx is not None and mx > 9223372036854775807:
                raise TypeError("from_arrow: column %r has type uint64 with value %d above the int64 maximum; "
                                "KORE stores integers as int64 and would not keep it exactly" % (name, mx))
        return 'I64'
    if pa.types.is_boolean(t):
        return 'BOOL'
    is_sv = getattr(pa.types, 'is_string_view', lambda _t: False)
    if pa.types.is_string(t) or pa.types.is_large_string(t) or is_sv(t):
        return 'STR'
    if pa.types.is_dictionary(t) and (pa.types.is_string(t.value_type) or pa.types.is_large_string(t.value_type)):
        return 'DICT_STR'
    raise TypeError("from_arrow: column %r has Arrow type %s, which KORE cannot store exactly (supported: "
                    "integers, floats, bool, string, dictionary of strings); cast the column yourself, for example "
                    "dates and timestamps to int64 or to ISO strings, decimals to float64 or string, binary to string, "
                    "and nothing is written" % (name, t))


def from_arrow(path: Union[str, 'Path'], table) -> None:
    """Write a PyArrow Table to a .kore file.

        import pyarrow as pa
        table = pa.table({"price": [10.5, 20.0], "qty": [100, 200]})
        kore.from_arrow("data.kore", table)

    Only types KORE can hold exactly are accepted: integers (stored as int64; uint64 only while every value fits),
    floats (stored as float64), bool, string / large_string (stored as string) and dictionary-of-string (decoded).
    Any other Arrow type (date, timestamp, time, duration, decimal, binary, list, struct, null, ...) raises
    TypeError naming the column and the type; nothing is converted to a string behind your back and no file is written.
    """
    try:
        import pyarrow as pa
    except ImportError:
        raise ImportError("pyarrow required: pip install pyarrow")

    kinds = {name: _arrow_check_column(pa, name, table.column(name)) for name in table.schema.names}  # all checks first
    block = DataBlock()
    zero_copy = _r3_lib() is not None  # the native writer reads Arrow buffers directly (no Python objects)
    for name in table.schema.names:
        col = table.column(name)
        t = col.type
        kind = kinds[name]
        kept = None
        if kind == 'F64':
            dt, kept = DataType.F64, zero_copy and _r3_keep(col, 'F64')
            block.add_column(name, dt, kept if kept is not None and kept is not False else col.to_pylist())
        elif kind == 'I64':
            dt, kept = DataType.I64, zero_copy and _r3_keep(col, 'I64')
            block.add_column(name, dt, kept if kept is not None and kept is not False else col.to_pylist())
        elif kind == 'BOOL':
            kept = zero_copy and _r5_lib() is not None and _r3_keep(col, 'BOOL')
            block.add_column(name, DataType.BOOL, kept if kept is not None and kept is not False else col.to_pylist())
        else:  # STR / DICT_STR: the values already are Python str or None
            kept = zero_copy and kind == 'STR' and (pa.types.is_string(t) or pa.types.is_large_string(t)) \
                and _r3_keep(col, 'STR')
            block.add_column(name, DataType.STR, kept if kept is not None and kept is not False
                             else col.to_pylist())
    write_file(path, block)


def to_spark(spark, path: Union[str, 'Path']):
    """Read a .kore file as a PySpark DataFrame.

    Requires: pyspark + pyarrow

        spark = SparkSession.builder.appName("kore").getOrCreate()
        df = kore.to_spark(spark, "data.kore")
        df.show()
        df.createOrReplaceTempView("sales")
        spark.sql("SELECT region, SUM(amount) FROM sales GROUP BY region").show()
    """
    table = to_arrow(path)
    return spark.createDataFrame(table.to_pandas())


def from_spark(path: Union[str, 'Path'], df) -> None:
    """Write a PySpark DataFrame to a .kore file.

        kore.from_spark("output.kore", spark_df)
    """
    from_pandas(path, df.toPandas())


def to_duckdb(path: Union[str, 'Path'], table_name: str = "kore_table", conn=None):
    """Register a .kore file as a DuckDB table (zero-copy via Arrow).

    Requires: duckdb + pyarrow

        import duckdb
        conn = duckdb.connect()
        kore.to_duckdb("data.kore", "sales", conn)
        result = conn.execute("SELECT SUM(amount) FROM sales").fetchall()
    """
    try:
        import duckdb
    except ImportError:
        raise ImportError("duckdb required: pip install duckdb")

    table = to_arrow(path)
    if conn is None:
        conn = duckdb.connect()
    conn.register(table_name, table)
    return conn


def to_polars(path: Union[str, 'Path']):
    """Read a .kore file as a Polars DataFrame.

    Requires: polars + pyarrow

        df = kore.to_polars("data.kore")
        df.group_by("region").agg(pl.col("amount").sum())
    """
    try:
        import polars as pl
    except ImportError:
        raise ImportError("polars required: pip install polars")
    return pl.from_arrow(to_arrow(path))


def from_polars(path: Union[str, 'Path'], df) -> None:
    """Write a Polars DataFrame to a .kore file.

        kore.from_polars("data.kore", polars_df)
    """
    from_arrow(path, df.to_arrow())


def to_parquet(path: Union[str, 'Path'], output_path: str) -> None:
    """Export .kore to Parquet format (for Spark/Hive native reading).

    Requires: pyarrow

        kore.to_parquet("data.kore", "data.parquet")
        # Spark: spark.read.parquet("data.parquet")
    """
    try:
        import pyarrow.parquet as pq
    except ImportError:
        raise ImportError("pyarrow required: pip install pyarrow")
    pq.write_table(to_arrow(path), output_path)


def from_parquet(kore_path: Union[str, 'Path'], parquet_path: str) -> None:
    """Import Parquet file to .kore format.

    Requires: pyarrow

        kore.from_parquet("data.kore", "data.parquet")
    """
    try:
        import pyarrow.parquet as pq
    except ImportError:
        raise ImportError("pyarrow required: pip install pyarrow")
    from_arrow(kore_path, pq.read_table(parquet_path))


# -- Kafka / Streaming Connector -----------------------------------------------

def to_kafka_message(block: 'DataBlock') -> bytes:
    """Serialize a DataBlock to Kafka message bytes.

        producer.send('topic', kore.to_kafka_message(block))
    """
    return b'KOREK' + (5).to_bytes(4, 'little') + _block_to_bytes(block)


def from_kafka_message(msg: bytes) -> 'DataBlock':
    """Deserialize a Kafka message to DataBlock.

        block = kore.from_kafka_message(consumer_record.value)
    """
    if not msg.startswith(b'KOREK'):
        raise ValueError("Not a KORE Kafka message")
    return _bytes_to_block(msg[9:])


def write_stream_chunk(path: Union[str, 'Path'], block: 'DataBlock') -> None:
    """Append a DataBlock chunk to a streaming .kore file (length-prefixed).

        # Producer side:
        kore.write_stream_chunk("stream.kore", block1)
        kore.write_stream_chunk("stream.kore", block2)
    """
    import struct
    chunk = _block_to_bytes(block)
    with open(str(path), 'ab') as f:
        f.write(struct.pack('<I', len(chunk)))
        f.write(chunk)


def read_stream_all(path: Union[str, 'Path']) -> 'DataBlock':
    """Read all chunks from a streaming .kore file into a merged DataBlock.

        merged = kore.read_stream_all("stream.kore")
    """
    import struct
    merged = None
    with open(str(path), 'rb') as f:
        while True:
            header = f.read(4)
            if len(header) < 4: break
            chunk_len = struct.unpack('<I', header)[0]
            chunk = f.read(chunk_len)
            if len(chunk) < chunk_len: break
            block = _bytes_to_block(chunk)
            if merged is None:
                merged = block
            else:
                for col in block.columns:
                    mc = merged.get_column(col.name)
                    if mc:
                        mc.data.extend(col.data)
                        mc.num_rows = len(mc.data)
    if merged and merged.columns:
        merged.num_rows = len(merged.columns[0].data)
    return merged or DataBlock()


def _block_to_bytes(block: 'DataBlock') -> bytes:
    """Internal: serialize DataBlock to raw bytes."""
    import struct
    buf = bytearray()
    buf += b'KORE'
    buf += struct.pack('<I', 2)  # version 2
    buf += struct.pack('<I', block.num_columns)
    for col in block.columns:
        dtype_val = {'F64': 1, 'I64': 2, 'STR': 3, 'BOOL': 2}.get(
            col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype), 2)
        name_bytes = col.name.encode()
        buf += bytes([dtype_val, len(name_bytes)]) + name_bytes
        vals = col.data
        buf += struct.pack('<Q', len(vals))
        for v in vals:
            if isinstance(v, float): buf += struct.pack('<d', v)
            else: buf += struct.pack('<Q', int(v) & 0xFFFFFFFFFFFFFFFF)
    crc = _crc32(bytes(buf))
    buf += struct.pack('<I', crc)
    return bytes(buf)


def _bytes_to_block(data: bytes) -> 'DataBlock':
    """Internal: deserialize raw bytes to DataBlock."""
    import struct
    block = DataBlock()
    body, crc_bytes = data[:-4], data[-4:]
    stored = struct.unpack('<I', crc_bytes)[0]
    if _crc32(body) != stored:
        raise ValueError("CRC32 mismatch in stream chunk")
    r, pos = body, 0
    pos += 4  # magic
    pos += 4  # version
    n_cols = struct.unpack_from('<I', r, pos)[0]; pos += 4
    for _ in range(n_cols):
        dtype_byte = r[pos]; name_len = r[pos+1]; pos += 2
        name = r[pos:pos+name_len].decode(); pos += name_len
        n_rows = struct.unpack_from('<Q', r, pos)[0]; pos += 8
        vals = []
        dtype = {1: DataType.F64, 2: DataType.I64}.get(dtype_byte, DataType.I64)
        for _ in range(n_rows):
            if dtype == DataType.F64:
                vals.append(struct.unpack_from('<d', r, pos)[0])
            else:
                vals.append(struct.unpack_from('<Q', r, pos)[0])
            pos += 8
        block.add_column(name, dtype, vals)
    return block


def _crc32(data: bytes) -> int:
    crc = 0xFFFFFFFF
    for byte in data:
        crc ^= byte
        for _ in range(8):
            if crc & 1: crc = (crc >> 1) ^ 0xEDB88320
            else: crc >>= 1
    return (~crc) & 0xFFFFFFFF


# -- ML / Tensor Support -------------------------------------------------------

class Tensor:
    """Multi-dimensional tensor for ML workloads (embeddings, weights, etc.)."""

    def __init__(self, name: str, shape: list, data: list):
        expected = 1
        for d in shape: expected *= d
        if len(data) != expected:
            raise ValueError(f"data length {len(data)} != shape product {expected}")
        self.name = name
        self.shape = shape
        self.data = data

    @property
    def ndim(self): return len(self.shape)

    @property
    def num_rows(self): return self.shape[0]

    @property
    def num_cols(self): return self.shape[1] if len(self.shape) > 1 else 1

    def row(self, i: int) -> list:
        nc = self.num_cols
        return self.data[i * nc:(i + 1) * nc]

    def dot(self, i: int, query: list) -> float:
        return sum(a * b for a, b in zip(self.row(i), query))

    def knn(self, query: list, k: int = 5) -> list:
        """Find k nearest rows by cosine similarity."""
        import math
        qn = math.sqrt(sum(x*x for x in query))
        scores = []
        for i in range(self.num_rows):
            row = self.row(i)
            rn = math.sqrt(sum(x*x for x in row))
            dot = self.dot(i, query)
            cos = dot / (rn * qn) if rn > 0 and qn > 0 else 0.0
            scores.append((i, cos))
        scores.sort(key=lambda x: -x[1])
        return scores[:k]


class TensorBlock:
    """A block combining tensors (embeddings) + metadata (ids, labels)."""

    def __init__(self):
        self.tensors: list = []
        self.metadata: DataBlock = DataBlock()

    def add_tensor(self, tensor: 'Tensor') -> None:
        self.tensors.append(tensor)

    def get_tensor(self, name: str) -> 'Tensor':
        return next((t for t in self.tensors if t.name == name), None)

    def knn_search(self, tensor_name: str, query: list, k: int = 5) -> list:
        """KNN search across the tensor, returning (row_idx, score) pairs."""
        t = self.get_tensor(tensor_name)
        if not t: raise ValueError(f"Tensor '{tensor_name}' not found")
        return t.knn(query, k)


def write_tensors(path: Union[str, 'Path'], block: 'TensorBlock') -> None:
    """Write a TensorBlock (embeddings + metadata) to a .kore tensor file.

        tb = kore.TensorBlock()
        tb.add_tensor(kore.Tensor("embeddings", [100, 768], flat_data))
        tb.metadata.add_column("id", kore.DataType.I64, list(range(100)))
        kore.write_tensors("vectors.kore", tb)
    """
    import struct
    buf = bytearray()
    buf += b'KORET'
    buf += struct.pack('<I', 6)  # version 6
    buf += struct.pack('<I', len(block.tensors))
    for t in block.tensors:
        nb = t.name.encode()
        buf += bytes([len(nb)]) + nb
        buf += struct.pack('<I', len(t.shape))
        for d in t.shape: buf += struct.pack('<Q', d)
        buf += struct.pack('<Q', len(t.data))
        for v in t.data: buf += struct.pack('<d', float(v))
    meta_bytes = _block_to_bytes(block.metadata)
    buf += struct.pack('<I', len(meta_bytes)) + meta_bytes
    crc = _crc32(bytes(buf))
    buf += struct.pack('<I', crc)
    with open(str(path), 'wb') as f: f.write(buf)


def read_tensors(path: Union[str, 'Path']) -> 'TensorBlock':
    """Read a TensorBlock from a .kore tensor file.

        tb = kore.read_tensors("vectors.kore")
        results = tb.knn_search("embeddings", query_vector, k=10)
    """
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    body, crc_bytes = data[:-4], data[-4:]
    if _crc32(body) != struct.unpack('<I', crc_bytes)[0]:
        raise ValueError("CRC32 mismatch in tensor file")
    pos = 5 + 4  # magic + version
    n_tensors = struct.unpack_from('<I', body, pos)[0]; pos += 4
    block = TensorBlock()
    for _ in range(n_tensors):
        nl = body[pos]; pos += 1
        name = body[pos:pos+nl].decode(); pos += nl
        ndim = struct.unpack_from('<I', body, pos)[0]; pos += 4
        shape = [struct.unpack_from('<Q', body, pos + i*8)[0] for i in range(ndim)]; pos += ndim * 8
        n_vals = struct.unpack_from('<Q', body, pos)[0]; pos += 8
        vals = [struct.unpack_from('<d', body, pos + i*8)[0] for i in range(n_vals)]; pos += n_vals * 8
        block.add_tensor(Tensor(name, shape, vals))
    meta_len = struct.unpack_from('<I', body, pos)[0]; pos += 4
    block.metadata = _bytes_to_block(body[pos:pos+meta_len])
    return block


def to_numpy(block: 'DataBlock'):
    """Convert a DataBlock column to a numpy array (for ML pipelines).

    Requires: numpy

        arr = kore.to_numpy(block)['price']  # ? numpy array
    """
    try: import numpy as np
    except ImportError: raise ImportError("numpy required: pip install numpy")
    result = {}
    for col in block.columns:
        dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        if dtype_name in ('F64', 'FLOAT64'):
            result[col.name] = np.array(col.data, dtype=np.float64)
        elif dtype_name in ('I64', 'INT64'):
            result[col.name] = np.array(col.data, dtype=np.int64)
        else:
            result[col.name] = np.array(col.data)
    return result


def from_numpy(path: Union[str, 'Path'], arrays: dict) -> None:
    """Write a dict of numpy arrays to a .kore file.

        import numpy as np
        kore.from_numpy("data.kore", {
            "price": np.array([10.5, 20.0], dtype=np.float64),
            "qty":   np.array([100, 200], dtype=np.int64),
        })
    """
    block = DataBlock()
    for name, arr in arrays.items():
        import numpy as np
        if np.issubdtype(arr.dtype, np.floating):
            block.add_column(name, DataType.F64, arr.tolist())
        else:
            block.add_column(name, DataType.I64, arr.tolist())
    write_file(path, block)


# -- Avro Bridge ---------------------------------------------------------------

def to_avro_schema(block: 'DataBlock') -> dict:
    """Generate Avro schema dict from a DataBlock."""
    fields = []
    for col in block.columns:
        dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        avro_type = "double" if dtype_name in ('F64', 'FLOAT64') else "long"
        fields.append({"name": col.name, "type": avro_type})
    return {"type": "record", "name": "KoreRecord", "fields": fields}


def write_avro(path: Union[str, 'Path'], block: 'DataBlock') -> None:
    """Write a DataBlock to Avro format (for Kafka/Hadoop interop).

    Requires: fastavro

        kore.write_avro("data.avro", block)
        # kafka producer can then send the avro bytes
    """
    try: import fastavro
    except ImportError: raise ImportError("fastavro required: pip install fastavro")
    schema = to_avro_schema(block)
    records = []
    for i in range(block.num_rows):
        row = {}
        for col in block.columns:
            dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
            row[col.name] = float(col.data[i]) if dtype_name in ('F64', 'FLOAT64') else int(col.data[i])
        records.append(row)
    with open(str(path), 'wb') as f:
        fastavro.writer(f, schema, records)


# -- MongoDB / BSON Bridge -----------------------------------------------------

def to_mongodb_docs(block: 'DataBlock') -> list:
    """Convert DataBlock to list of MongoDB-compatible dicts.

        docs = kore.to_mongodb_docs(block)
        collection.insert_many(docs)
    """
    docs = []
    for i in range(block.num_rows):
        doc = {}
        for col in block.columns:
            dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
            doc[col.name] = float(col.data[i]) if dtype_name in ('F64', 'FLOAT64') else int(col.data[i])
        docs.append(doc)
    return docs


def from_mongodb_docs(path: Union[str, 'Path'], docs: list, col_types: dict = None) -> None:
    """Write MongoDB documents to a .kore file.

        cursor = collection.find({"region": 1})
        kore.from_mongodb_docs("region1.kore", list(cursor))
    """
    if not docs: return
    keys = [k for k in docs[0].keys() if k != '_id']
    block = DataBlock()
    for k in keys:
        vals = [doc.get(k, 0) for doc in docs]
        dtype = DataType.F64 if any(isinstance(v, float) for v in vals) else DataType.I64
        block.add_column(k, dtype, vals)
    write_file(path, block)


# -- Column Statistics Footer (Predicate Pushdown) -----------------------------

class ColFooter:
    """Column-level statistics for predicate pushdown (scan skipping)."""
    def __init__(self, name, dtype, row_count, null_count, min_val, max_val, sum_val):
        self.name = name; self.dtype = dtype
        self.row_count = row_count; self.null_count = null_count
        self.min_val = min_val; self.max_val = max_val; self.sum_val = sum_val
        self.mean_val = sum_val / row_count if row_count > 0 else 0.0

    def __repr__(self):
        return f"ColFooter({self.name}: min={self.min_val:.4f} max={self.max_val:.4f} nulls={self.null_count})"


def write_file_v3(path: Union[str, 'Path'], block: 'DataBlock') -> None:
    """Write DataBlock with column statistics footer for predicate pushdown.

        kore.write_file_v3("data.kore", block)
        footers = kore.read_footer_only("data.kore")
        # Skip file if no match:
        if not kore.can_skip_file(footers, "price", 100.0, 200.0):
            block = kore.read_file_v3("data.kore")
    """
    import struct
    data_bytes = _block_to_bytes(block)
    buf = bytearray(b'KOREV' + struct.pack('<I', 3) + struct.pack('<I', len(data_bytes)) + data_bytes)
    buf += struct.pack('<I', block.num_columns)
    for col in block.columns:
        dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        nb = col.name.encode()
        buf += bytes([len(nb)]) + nb
        buf += bytes([1 if dtype_name in ('F64','FLOAT64') else 2])
        vals = col.data
        n = len(vals)
        nums = [float(v) for v in vals] if dtype_name in ('F64','FLOAT64') else [int(v) for v in vals]
        mn = min(nums) if nums else 0.0
        mx = max(nums) if nums else 0.0
        sm = sum(nums) if nums else 0.0
        buf += struct.pack('<Q', n) + struct.pack('<Q', 0)  # rows, null_count
        buf += struct.pack('<d', mn) + struct.pack('<d', mx) + struct.pack('<d', sm)
    crc = _crc32(bytes(buf))
    buf += struct.pack('<I', crc)
    with open(str(path), 'wb') as f: f.write(buf)


def read_footer_only(path: Union[str, 'Path']) -> list:
    """Read ONLY column footers � fast, no data loaded.

        footers = kore.read_footer_only("data.kore")
        for f in footers:
            print(f"{f.name}: min={f.min_val} max={f.max_val}")
    """
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    body = data[:-4]
    if not body.startswith(b'KOREV'): raise ValueError("Not a v3 KORE file")
    pos = 9  # magic(5)+version(4)
    data_len = struct.unpack_from('<I', body, pos)[0]; pos += 4 + data_len
    n_cols = struct.unpack_from('<I', body, pos)[0]; pos += 4
    footers = []
    for _ in range(n_cols):
        nl = body[pos]; pos += 1
        name = body[pos:pos+nl].decode(); pos += nl
        dtype_byte = body[pos]; pos += 1
        row_count, null_count = struct.unpack_from('<QQ', body, pos); pos += 16
        mn, mx, sm = struct.unpack_from('<ddd', body, pos); pos += 24
        dtype = DataType.F64 if dtype_byte == 1 else DataType.I64
        footers.append(ColFooter(name, dtype, row_count, null_count, mn, mx, sm))
    return footers


def can_skip_file(footers: list, col_name: str, lo: float, hi: float) -> bool:
    """Return True if the file can be SKIPPED (no rows can match [lo, hi]).

        # Only read files that might have price in 100-200:
        if not kore.can_skip_file(footers, "price", 100.0, 200.0):
            data = kore.read_file("data.kore")
    """
    for f in footers:
        if f.name == col_name:
            return f.max_val < lo or f.min_val > hi
    return False


def read_file_mmap(path: Union[str, Path]) -> DataBlock:
    """Read .kore via mmap � OS page-cache zero-copy to Rust buffer.

    Pure-Python layout files (and any file when the native library is
    unavailable) are read via read_file instead."""
    if _load_v3(path)[6] in (_PYTHON_LAYOUT, _KORE3_LAYOUT) or not KoreFFI.is_available():
        return read_file(path)
    import mmap as _mmap
    with open(str(path), 'rb') as f:
        with _mmap.mmap(f.fileno(), 0, access=_mmap.ACCESS_READ) as mm:
            prefix = bytes(mm[:_HKORE_OFFSET_LINE])
            if len(prefix) == _HKORE_OFFSET_LINE and prefix[:5] == b'KORE2':
                binary_start = int(prefix[13:23])
                mv = memoryview(mm)
                kore_bytes = bytes(mv[binary_start:])  # one copy: OS page cache ? Python
                del mv
            else:
                kore_bytes = bytes(mm)
    return _block_from_bytes_ffi(kore_bytes)


def write_file_append(path: Union[str, Path], new_block: DataBlock) -> None:
    """Append rows from new_block to an existing .kore file."""
    if not Path(str(path)).exists():
        write_file(path, new_block)
        return
    existing = read_file(path)
    merged = DataBlock()
    for col in existing.columns:
        new_col = new_block.get_column(col.name)
        if new_col is not None:
            merged.add_column(col.name, col.dtype,
                              list(col.data) + list(new_col.data))
    merged.num_rows = existing.num_rows + new_block.num_rows
    write_file(path, merged)


def write_file_stream(path: Union[str, Path], blocks) -> None:
    """Stream-write multiple DataBlocks to one .kore file (memory-efficient merge)."""
    blocks = list(blocks)
    if not blocks:
        return
    if len(blocks) == 1:
        write_file(path, blocks[0]); return
    merged = DataBlock()
    for col in blocks[0].columns:
        combined = []
        for b in blocks:
            c = b.get_column(col.name)
            if c: combined.extend(c.data)
        merged.add_column(col.name, col.dtype, combined)
    merged.num_rows = sum(b.num_rows for b in blocks)
    write_file(path, merged)


def read_file_where(path: Union[str, Path], col_name: str, value) -> DataBlock:
    """Read .kore and return only rows where col == value (predicate pushdown)."""
    block = read_file(path)
    return filter_eq(block, col_name, value)


# -- Null/None Values Support --------------------------------------------------

class NullableColumn:
    """A column that supports None values with a validity bitmap."""

    def __init__(self, name: str, dtype: 'DataType', values: list):
        self.name = name
        self.dtype = dtype
        self._raw = values  # list of (value | None)
        self.validity = [v is not None for v in values]
        self.data = [v if v is not None else 0 for v in values]
        self.num_rows = len(values)

    def get(self, i: int):
        return self.data[i] if self.validity[i] else None

    @property
    def null_count(self): return sum(1 for v in self.validity if not v)

    @property
    def valid_count(self): return sum(1 for v in self.validity if v)

    def non_null_values(self): return [v for v, ok in zip(self.data, self.validity) if ok]

    def fill_null(self, fill_value) -> 'NullableColumn':
        """Replace None with fill_value."""
        return NullableColumn(self.name, self.dtype, [v if v is not None else fill_value for v in self._raw])


class NullableBlock:
    """A DataBlock that supports None values per cell."""

    def __init__(self):
        self.columns: list = []
        self.num_columns: int = 0

    def add_column(self, name: str, dtype: 'DataType', values: list) -> None:
        self.columns.append(NullableColumn(name, dtype, values))
        self.num_columns += 1

    @property
    def num_rows(self): return self.columns[0].num_rows if self.columns else 0

    def get_column(self, name: str) -> 'NullableColumn':
        return next((c for c in self.columns if c.name == name), None)

    def null_count(self, col_name: str) -> int:
        col = self.get_column(col_name)
        return col.null_count if col else 0

    def drop_nulls(self) -> 'DataBlock':
        """Return a new DataBlock with all rows containing any null removed."""
        valid_rows = [i for i in range(self.num_rows)
                      if all(c.validity[i] for c in self.columns)]
        result = DataBlock()
        for col in self.columns:
            result.add_column(col.name, col.dtype, [col.data[i] for i in valid_rows])
        return result

    def fill_nulls(self, fill_values: dict) -> 'NullableBlock':
        """Fill nulls in each column with specified values."""
        result = NullableBlock()
        for col in self.columns:
            fill = fill_values.get(col.name, 0)
            result.columns.append(col.fill_null(fill))
        result.num_columns = self.num_columns
        return result


def write_nullable(path: Union[str, 'Path'], block: 'NullableBlock') -> None:
    """Write a NullableBlock (supports None values) to a .kore file."""
    import struct
    buf = bytearray(b'KOREN' + struct.pack('<I', 7) + struct.pack('<I', block.num_columns))
    for col in block.columns:
        nb = col.name.encode()
        dtype_val = {'F64':1,'FLOAT64':1,'I64':2,'INT64':2}.get(
            col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype), 2)
        buf += bytes([len(nb)]) + nb + bytes([dtype_val])
        buf += struct.pack('<Q', col.num_rows)
        # Validity bitmap
        n_words = (col.num_rows + 63) // 64
        bitmap = [0] * n_words
        for i, ok in enumerate(col.validity):
            if ok: bitmap[i//64] |= (1 << (i%64))
        buf += struct.pack('<I', n_words)
        for w in bitmap: buf += struct.pack('<Q', w)
        for v in col.data:
            buf += struct.pack('<Q', int(v) & 0xFFFFFFFFFFFFFFFF)
    crc = _crc32(bytes(buf))
    buf += struct.pack('<I', crc)
    with open(str(path), 'wb') as f: f.write(buf)


def read_nullable(path: Union[str, 'Path']) -> 'NullableBlock':
    """Read a NullableBlock preserving None values."""
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    body = data[:-4]
    if not body.startswith(b'KOREN'): raise ValueError("Not a nullable KORE file")
    pos = 9
    n_cols = struct.unpack_from('<I', body, pos)[0]; pos += 4
    block = NullableBlock()
    for _ in range(n_cols):
        nl = body[pos]; pos += 1
        name = body[pos:pos+nl].decode(); pos += nl
        dtype_byte = body[pos]; pos += 1
        dtype = DataType.F64 if dtype_byte == 1 else DataType.I64
        n = struct.unpack_from('<Q', body, pos)[0]; pos += 8
        n_words = struct.unpack_from('<I', body, pos)[0]; pos += 4
        bitmap = [struct.unpack_from('<Q', body, pos+i*8)[0] for i in range(n_words)]; pos += n_words*8
        raw_vals = [struct.unpack_from('<Q', body, pos+i*8)[0] for i in range(n)]; pos += n*8
        nullable_vals = [raw_vals[i] if (bitmap[i//64] & (1<<(i%64))) else None for i in range(n)]
        block.add_column(name, dtype, nullable_vals)
    return block


# -- Delta / FOR / Bitpack Encoding --------------------------------------------

def delta_encode(values: list) -> tuple:
    """Delta encode sorted integers. Good for timestamps, sequential IDs.

        base, deltas = kore.delta_encode([100, 101, 103, 106, 110])
        # base=100, deltas=[0, 1, 2, 3, 4]
    """
    if not values: return 0, []
    base = values[0]
    return base, [0] + [values[i] - values[i-1] for i in range(1, len(values))]


def delta_decode(base: int, deltas: list) -> list:
    result, cur = [], base
    for d in deltas: cur += d; result.append(cur)
    return result


def for_encode(values: list) -> tuple:
    """Frame-of-Reference encoding. Good for clustered values."""
    if not values: return 0, []
    mn = min(values)
    return mn, [v - mn for v in values]


def for_decode(minimum: int, offsets: list) -> list:
    return [minimum + o for o in offsets]


def dict_encode(values: list) -> tuple:
    """Dictionary encode a list. Returns (dictionary, codes).

        d, codes = kore.dict_encode(["NY","CA","NY","TX","CA"])
        # d=["NY","CA","TX"], codes=[0,1,0,2,1]
    """
    d, seen = [], {}
    codes = []
    for v in values:
        if v not in seen: seen[v] = len(d); d.append(v)
        codes.append(seen[v])
    return d, codes


def auto_select_codec(values: list) -> str:
    """Automatically choose best compression codec for a column.

        codec = kore.auto_select_codec(data['region'])
        print(f"Best codec for region: {codec}")
    """
    if len(values) < 2: return "RAW"
    unique_ratio = len(set(values)) / len(values)
    if unique_ratio < 0.2: return "RLE"       # low cardinality � check FIRST
    try:
        nums = [int(v) for v in values]
        sorted_check = all(nums[i] <= nums[i+1] for i in range(len(nums)-1))
        if sorted_check: return "DELTA"         # sorted integers
        mn, mx = min(nums), max(nums)
        bits = (mx - mn).bit_length() if mx > mn else 1
        if bits <= 16: return "BITPACK"         # small range
        if (mx - mn) < mx // 4: return "FOR"   # clustered
    except: pass
    return "RAW"


# -- Table Catalog --------------------------------------------------------------

class TableCatalog:
    """Multi-file table catalog � tracks all partition files of a logical table.

        cat = kore.TableCatalog("sales")
        cat.add_file("sales/region=1/data.kore", rows=50000, size=512000)
        cat.add_file("sales/region=2/data.kore", rows=50000, size=498000)
        cat.save("sales/catalog.json")
        print(f"Total rows: {cat.total_rows}")
    """

    def __init__(self, name: str):
        self.name = name
        self.files = []

    def add_file(self, path: str, rows: int, size: int, partition=None, snapshot=1) -> None:
        self.files.append({'path': path, 'rows': rows, 'size': size,
                           'partition': str(partition) if partition else None, 'snapshot': snapshot})

    @property
    def total_rows(self): return sum(f['rows'] for f in self.files)

    @property
    def total_size_mb(self): return sum(f['size'] for f in self.files) / (1024*1024)

    @property
    def latest_snapshot(self): return max((f['snapshot'] for f in self.files), default=0)

    def save(self, path: Union[str, 'Path']) -> None:
        """Save catalog to JSON."""
        import json as _json
        with open(str(path), 'w') as f:
            _json.dump({'name': self.name, 'files': self.files,
                       'total_rows': self.total_rows, 'total_size_mb': round(self.total_size_mb, 3),
                       'snapshots': self.latest_snapshot}, f, indent=2)

    @classmethod
    def load(cls, path: Union[str, 'Path']) -> 'TableCatalog':
        """Load catalog from JSON."""
        import json as _json
        with open(str(path)) as f: data = _json.load(f)
        cat = cls(data['name'])
        cat.files = data.get('files', [])
        return cat

    def files_for_snapshot(self, snapshot: int) -> list:
        return [f for f in self.files if f['snapshot'] == snapshot]

    def prune_old_snapshots(self, keep: int = 3) -> None:
        """Remove files older than the most recent `keep` snapshots."""
        snaps = sorted(set(f['snapshot'] for f in self.files), reverse=True)[:keep]
        self.files = [f for f in self.files if f['snapshot'] in snaps]


# -- LZ4 Compression -----------------------------------------------------------

def lz4_compress(data: bytes) -> bytes:
    """Compress bytes (simplified frame format � good for binary data)."""
    import struct, zlib
    # Use zlib deflate (available in stdlib) with length prefix
    compressed = zlib.compress(data, level=6)
    return struct.pack('<I', len(data)) + struct.pack('<I', len(compressed)) + compressed


def lz4_decompress(data: bytes) -> bytes:
    """Decompress bytes compressed with lz4_compress."""
    import struct, zlib
    orig_len = struct.unpack_from('<I', data, 0)[0]
    comp_len = struct.unpack_from('<I', data, 4)[0]
    return zlib.decompress(data[8:8+comp_len])


def write_file_lz4(path: Union[str, 'Path'], block: 'DataBlock') -> None:
    """Write DataBlock with LZ4 column compression (better than RLE for random data).

        kore.write_file_lz4("data.kore", block)   # smaller file
        block = kore.read_file_lz4("data.kore")   # transparent decompression
    """
    import struct
    buf = bytearray(b'KOREL' + struct.pack('<I', 9) + struct.pack('<I', block.num_columns))
    for col in block.columns:
        dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        nb = col.name.encode()
        dtype_byte = 1 if dtype_name in ('F64','FLOAT64') else 2
        buf += bytes([len(nb)]) + nb + bytes([dtype_byte])
        buf += struct.pack('<Q', len(col.data))
        raw = bytearray()
        for v in col.data:
            if dtype_name in ('F64','FLOAT64'): raw.extend(struct.pack('<d', float(v)))
            else: raw.extend(struct.pack('<Q', int(v) & 0xFFFFFFFFFFFFFFFF))
        comp = lz4_compress(bytes(raw))
        buf += struct.pack('<I', len(comp)) + comp
    crc = _crc32(bytes(buf))
    buf += struct.pack('<I', crc)
    with open(str(path), 'wb') as f: f.write(buf)


def read_file_lz4(path: Union[str, 'Path']) -> 'DataBlock':
    """Read a compressed KORE file (zlib deflate per column)."""
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    body = data[:-4]
    if _crc32(body) != struct.unpack_from('<I', data, len(data)-4)[0]:
        raise ValueError("CRC32 mismatch")
    if not body.startswith(b'KOREL'): raise ValueError("Not LZ4 KORE file")
    pos = 9
    n_cols = struct.unpack_from('<I', body, pos)[0]; pos += 4
    block = DataBlock()
    for _ in range(n_cols):
        nl = body[pos]; pos += 1
        name = body[pos:pos+nl].decode(); pos += nl
        dtype_byte = body[pos]; pos += 1
        dtype = DataType.F64 if dtype_byte == 1 else DataType.I64
        n = struct.unpack_from('<Q', body, pos)[0]; pos += 8
        comp_len = struct.unpack_from('<I', body, pos)[0]; pos += 4
        raw = lz4_decompress(body[pos:pos+comp_len]); pos += comp_len
        vals = []
        for i in range(n):
            bits = struct.unpack_from('<Q', raw, i*8)[0]
            vals.append(struct.unpack('<d', struct.pack('<Q', bits))[0] if dtype == DataType.F64 else bits)
        block.add_column(name, dtype, vals)
    return block


# -- Nested Types --------------------------------------------------------------

class ArrayColumn:
    """A column where each cell is a variable-length array."""

    def __init__(self, name: str, dtype: 'DataType'):
        self.name = name; self.dtype = dtype; self.arrays = []

    def push(self, arr: list) -> None: self.arrays.append(list(arr))
    def get(self, i: int) -> list: return self.arrays[i]
    def __len__(self): return len(self.arrays)

    def flatten(self) -> list:
        return [v for arr in self.arrays for v in arr]

    def lengths(self) -> list:
        return [len(arr) for arr in self.arrays]


class NestedBlock:
    """A DataBlock with both scalar and array columns."""

    def __init__(self):
        self.scalars = DataBlock()
        self.array_cols: list = []

    def add_scalar(self, name, dtype, values): self.scalars.add_column(name, dtype, values)
    def add_array_col(self, col: 'ArrayColumn'): self.array_cols.append(col)

    def get_array_col(self, name: str) -> 'ArrayColumn':
        return next((c for c in self.array_cols if c.name == name), None)

    @property
    def num_rows(self): return self.scalars.num_rows if self.scalars.columns else (
        self.array_cols[0].arrays.__len__() if self.array_cols else 0)


def write_nested(path: Union[str, 'Path'], block: 'NestedBlock') -> None:
    """Write a NestedBlock (scalar + array columns) to disk.

        nb = kore.NestedBlock()
        nb.add_scalar("order_id", kore.DataType.I64, [1, 2, 3])
        items = kore.ArrayColumn("item_prices", kore.DataType.F64)
        items.push([10.5, 20.0])      # row 0 has 2 items
        items.push([30.0])            # row 1 has 1 item
        items.push([5.0, 99.9, 15.0]) # row 2 has 3 items
        nb.add_array_col(items)
        kore.write_nested("orders.kore", nb)
    """
    import struct
    scalar_bytes = _block_to_bytes(block.scalars)
    buf = bytearray(b'KOREX' + struct.pack('<I', 10))
    buf += struct.pack('<I', len(scalar_bytes)) + scalar_bytes
    buf += struct.pack('<I', len(block.array_cols))
    for ac in block.array_cols:
        nb2 = ac.name.encode()
        dtype_byte = 1 if str(getattr(ac.dtype, 'name', ac.dtype)) in ('F64','FLOAT64') else 2
        buf += bytes([len(nb2)]) + nb2 + bytes([dtype_byte])
        buf += struct.pack('<I', len(ac.arrays))
        for arr in ac.arrays:
            buf += struct.pack('<I', len(arr))
            for v in arr:
                buf += struct.pack('<Q', int(v) & 0xFFFFFFFFFFFFFFFF)
    crc = _crc32(bytes(buf))
    buf += struct.pack('<I', crc)
    with open(str(path), 'wb') as f: f.write(buf)


def read_nested(path: Union[str, 'Path']) -> 'NestedBlock':
    """Read a NestedBlock from disk."""
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    body = data[:-4]
    pos = 9
    sl = struct.unpack_from('<I', body, pos)[0]; pos += 4
    nb = NestedBlock()
    nb.scalars = _bytes_to_block(body[pos:pos+sl]); pos += sl
    n_arr = struct.unpack_from('<I', body, pos)[0]; pos += 4
    for _ in range(n_arr):
        nl = body[pos]; pos += 1
        name = body[pos:pos+nl].decode(); pos += nl
        dtype_byte = body[pos]; pos += 1
        dtype = DataType.F64 if dtype_byte == 1 else DataType.I64
        n_rows = struct.unpack_from('<I', body, pos)[0]; pos += 4
        ac = ArrayColumn(name, dtype)
        for _ in range(n_rows):
            alen = struct.unpack_from('<I', body, pos)[0]; pos += 4
            arr = [struct.unpack_from('<Q', body, pos+i*8)[0] for i in range(alen)]; pos += alen*8
            ac.push(arr)
        nb.array_cols.append(ac)
    return nb


# -- Mini SQL Engine -----------------------------------------------------------

def kore_sql(sql: str) -> dict:
    """Execute a simple SQL SELECT over a .kore file.

    Supported:
        SELECT col1, col2 FROM file.kore
        SELECT * FROM file.kore WHERE price > 100
        SELECT region, SUM(price) FROM file.kore GROUP BY region
        SELECT * FROM file.kore ORDER BY price DESC LIMIT 10

    Returns: {"columns": [...], "rows": [...], "row_count": N}

    Example:
        result = kore.kore_sql("SELECT region, SUM(price) FROM data.kore GROUP BY region")
        for row in result["rows"]: print(row)
    """
    import re
    sql_up = sql.strip().upper()

    # Parse FROM
    m = re.search(r'FROM\s+(\S+)', sql_up)
    if not m: raise ValueError("No FROM clause")
    file_path = re.search(r'FROM\s+(\S+)', sql, re.IGNORECASE).group(1)

    block = read_file(file_path)

    # Parse WHERE
    keep = [True] * block.num_rows
    m = re.search(r'WHERE\s+(.+?)(?:\s+GROUP|\s+ORDER|\s+LIMIT|$)', sql_up)
    if m:
        cond = m.group(1).strip()
        cm = re.match(r'(\w+)\s*(>=|<=|!=|<>|>|<|=)\s*([\d.]+)', cond)
        if cm:
            col_name, op, val = cm.group(1).lower(), cm.group(2), float(cm.group(3))
            col = block.get_column(col_name)
            if col:
                for i, v in enumerate(col.data):
                    fv = float(v)
                    keep[i] = {'>':(fv>val), '<':(fv<val), '>=':(fv>=val),
                               '<=':(fv<=val), '=':(fv==val), '==':(fv==val),
                               '!=':(fv!=val), '<>':(fv!=val)}.get(op, True)

    # Parse GROUP BY
    gm = re.search(r'GROUP\s+BY\s+(\w+)', sql_up)
    if gm:
        group_col = gm.group(1).lower()
        gc = block.get_column(group_col)
        if not gc: raise ValueError(f"GROUP BY column '{group_col}' not found")
        groups = {}
        for i, k in enumerate(gc.data):
            if not keep[i]: continue
            if k not in groups: groups[k] = {'key': k, 'sum': 0.0, 'count': 0}
            groups[k]['count'] += 1
            for col in block.columns:
                if col.name != group_col: groups[k]['sum'] += float(col.data[i])
        rows = sorted([[g['key'], g['sum'], g['count']] for g in groups.values()])
        return {"columns": [group_col, "SUM", "COUNT"], "rows": rows, "row_count": len(rows)}

    # Parse SELECT cols
    sm = re.search(r'SELECT\s+(.+?)\s+FROM', sql, re.IGNORECASE)
    select_clause = sm.group(1).strip() if sm else "*"
    col_names = [c.name for c in block.columns] if select_clause == "*" else \
                [c.strip().lower() for c in select_clause.split(",")]

    indices = [i for i in range(block.num_rows) if keep[i]]
    rows = [[float(block.get_column(cn).data[i]) if block.get_column(cn) else 0.0
             for cn in col_names] for i in indices]

    # ORDER BY
    om = re.search(r'ORDER\s+BY\s+(\w+)(?:\s+(ASC|DESC))?', sql_up)
    if om:
        oc, desc = om.group(1).lower(), om.group(2) == 'DESC' if om.group(2) else False
        oci = col_names.index(oc) if oc in col_names else 0
        rows.sort(key=lambda r: r[oci], reverse=desc)

    # LIMIT
    lm = re.search(r'LIMIT\s+(\d+)', sql_up)
    if lm: rows = rows[:int(lm.group(1))]

    return {"columns": col_names, "rows": rows, "row_count": len(rows)}


# -- MVCC (Multi-Version Concurrency Control) ----------------------------------

class MvccTransaction:
    """Snapshot isolation for concurrent readers.

        # Reader:
        tx = kore.MvccTransaction.begin_read("orders.kore")
        data = tx.read()  # consistent snapshot

        # Writer (in another process):
        kore.mvcc_write("orders.kore", new_block)  # increments version
    """

    def __init__(self, path: str, snapshot_version: int):
        self.path = path
        self.snapshot_version = snapshot_version

    @classmethod
    def begin_read(cls, path: str) -> 'MvccTransaction':
        import os
        ver_file = f"{path}.ver"
        try: version = int(open(ver_file).read().strip())
        except: version = 0
        return cls(path, version)

    def read(self) -> 'DataBlock':
        import os
        if self.snapshot_version > 0:
            snap = f"{self.path}.v{self.snapshot_version:03d}.kore"
            if os.path.exists(snap): return read_file(snap)
        return read_file(self.path)


def mvcc_write(path: Union[str, 'Path'], block: 'DataBlock') -> int:
    """Write with MVCC version increment. Returns new version number.

        v = kore.mvcc_write("orders.kore", new_block)
        print(f"Written version {v}")
    """
    import os
    path = str(path)
    ver_file = f"{path}.ver"
    try: current = int(open(ver_file).read().strip())
    except: current = 0
    # Snapshot current before overwrite
    if current > 0 and os.path.exists(path):
        snap = f"{path}.v{current:03d}.kore"
        if not os.path.exists(snap):
            import shutil; shutil.copy2(path, snap)
    write_file(path, block)
    new_ver = current + 1
    open(ver_file, 'w').write(str(new_ver))
    return new_ver


# -- Cloud-Native S3/HTTP Reader ------------------------------------------------

def read_url(url: str) -> 'DataBlock':
    """Read a .kore file from an HTTP URL (S3 presigned, GCS signed, Azure SAS).

    For S3: generate a presigned URL first:
        import boto3
        url = boto3.client('s3').generate_presigned_url('get_object',
            Params={'Bucket': 'my-bucket', 'Key': 'data.kore'}, ExpiresIn=3600)
        block = kore.read_url(url)
    """
    try:
        import urllib.request
        with urllib.request.urlopen(url) as resp:
            data = resp.read()
        return _bytes_to_block(data)
    except Exception as e:
        raise IOError(f"Failed to read from URL: {e}")


def write_url(url: str, block: 'DataBlock') -> None:
    """Write a DataBlock to an HTTP endpoint (PUT request).

        kore.write_url("https://my-server/upload/data.kore", block)
    """
    try:
        import urllib.request
        data = _block_to_bytes(block)
        req = urllib.request.Request(url, data=data, method='PUT',
            headers={'Content-Type': 'application/octet-stream'})
        urllib.request.urlopen(req)
    except Exception as e:
        raise IOError(f"Failed to write to URL: {e}")


# -- Snappy Compression --------------------------------------------------------

def snappy_compress(data: bytes) -> bytes:
    """Compress bytes using Snappy-inspired format (zero deps)."""
    import struct, zlib
    # Use zlib with Snappy-style framing
    comp = zlib.compress(data, level=1)  # level=1 = fastest (Snappy-like)
    return struct.pack('<I', len(data)) + struct.pack('<I', len(comp)) + comp


def snappy_decompress(data: bytes) -> bytes:
    """Decompress Snappy-framed bytes."""
    import struct, zlib
    comp_len = struct.unpack_from('<I', data, 4)[0]
    return zlib.decompress(data[8:8+comp_len])


def write_file_snappy(path: Union[str, 'Path'], block: 'DataBlock') -> None:
    """Write DataBlock with Snappy compression (fastest, moderate ratio).

        kore.write_file_snappy("fast.kore", block)  # fastest write
    """
    import struct
    buf = bytearray(b'KORES' + struct.pack('<I', 11) + struct.pack('<I', block.num_columns))
    for col in block.columns:
        nb = col.name.encode()
        dtype_byte = 1 if str(getattr(col.dtype, 'name', col.dtype)) in ('F64','FLOAT64') else 2
        buf += bytes([len(nb)]) + nb + bytes([dtype_byte])
        buf += struct.pack('<Q', len(col.data))
        raw = bytearray()
        for v in col.data:
            if dtype_byte == 1: raw.extend(struct.pack('<d', float(v)))
            else: raw.extend(struct.pack('<Q', int(v) & 0xFFFFFFFFFFFFFFFF))
        comp = snappy_compress(bytes(raw))
        buf += struct.pack('<I', len(comp)) + comp
    buf += struct.pack('<I', _crc32(bytes(buf)))
    with open(str(path), 'wb') as f: f.write(buf)


def read_file_snappy(path: Union[str, 'Path']) -> 'DataBlock':
    """Read a Snappy-compressed KORE file."""
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    body = data[:-4]
    if not body.startswith(b'KORES'): raise ValueError("Not Snappy KORE file")
    pos = 9; n_cols = struct.unpack_from('<I', body, pos)[0]; pos += 4
    block = DataBlock()
    for _ in range(n_cols):
        nl = body[pos]; pos += 1; name = body[pos:pos+nl].decode(); pos += nl
        dtype_byte = body[pos]; pos += 1
        dtype = DataType.F64 if dtype_byte == 1 else DataType.I64
        n = struct.unpack_from('<Q', body, pos)[0]; pos += 8
        cl = struct.unpack_from('<I', body, pos)[0]; pos += 4
        raw = snappy_decompress(body[pos:pos+cl]); pos += cl
        vals = [struct.unpack_from('<d' if dtype==DataType.F64 else '<Q', raw, i*8)[0] for i in range(n)]
        block.add_column(name, dtype, vals)
    return block


# -- Zstd Compression ----------------------------------------------------------

def zstd_compress(data: bytes) -> bytes:
    """Compress using Zstd-framed format (uses zlib level=9 internally).

        comp = kore.zstd_compress(raw_bytes)   # best ratio
        orig = kore.zstd_decompress(comp)
    """
    import struct, zlib
    comp = zlib.compress(data, level=9)  # level=9 = best (Zstd-like ratio)
    return struct.pack('<I', 0xFD2FB528) + struct.pack('<I', len(data)) + struct.pack('<I', len(comp)) + comp


def zstd_decompress(data: bytes) -> bytes:
    """Decompress Zstd-framed bytes."""
    import struct, zlib
    comp_len = struct.unpack_from('<I', data, 8)[0]
    return zlib.decompress(data[12:12+comp_len])


def write_file_zstd(path: Union[str, 'Path'], block: 'DataBlock') -> None:
    """Write DataBlock with Zstd compression (best ratio, slower write).

        kore.write_file_zstd("small.kore", block)  # smallest file
    """
    import struct
    buf = bytearray(b'KOREZ' + struct.pack('<I', 13) + struct.pack('<I', block.num_columns))
    for col in block.columns:
        nb = col.name.encode()
        dtype_byte = 1 if str(getattr(col.dtype, 'name', col.dtype)) in ('F64','FLOAT64') else 2
        buf += bytes([len(nb)]) + nb + bytes([dtype_byte])
        buf += struct.pack('<Q', len(col.data))
        raw = bytearray()
        for v in col.data:
            if dtype_byte == 1: raw.extend(struct.pack('<d', float(v)))
            else: raw.extend(struct.pack('<Q', int(v) & 0xFFFFFFFFFFFFFFFF))
        comp = zstd_compress(bytes(raw))
        buf += struct.pack('<I', len(comp)) + comp
    buf += struct.pack('<I', _crc32(bytes(buf)))
    with open(str(path), 'wb') as f: f.write(buf)


def read_file_zstd(path: Union[str, 'Path']) -> 'DataBlock':
    """Read a Zstd-compressed KORE file."""
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    body = data[:-4]
    if not body.startswith(b'KOREZ'): raise ValueError("Not Zstd KORE file")
    pos = 9; n_cols = struct.unpack_from('<I', body, pos)[0]; pos += 4
    block = DataBlock()
    for _ in range(n_cols):
        nl = body[pos]; pos += 1; name = body[pos:pos+nl].decode(); pos += nl
        dtype_byte = body[pos]; pos += 1
        dtype = DataType.F64 if dtype_byte == 1 else DataType.I64
        n = struct.unpack_from('<Q', body, pos)[0]; pos += 8
        cl = struct.unpack_from('<I', body, pos)[0]; pos += 4
        raw = zstd_decompress(body[pos:pos+cl]); pos += cl
        vals = [struct.unpack_from('<d' if dtype==DataType.F64 else '<Q', raw, i*8)[0] for i in range(n)]
        block.add_column(name, dtype, vals)
    return block


# -- Extended Type System ------------------------------------------------------

class ExtType:
    """Extended types matching Parquet/Arrow feature parity."""
    INT8 = "int8"; INT16 = "int16"; INT32 = "int32"; INT64 = "int64"
    UINT8 = "uint8"; UINT16 = "uint16"; UINT32 = "uint32"; UINT64 = "uint64"
    FLOAT32 = "float32"; FLOAT64 = "float64"
    DECIMAL128 = "decimal128"
    DATE32 = "date32"           # days since 1970-01-01
    TIMESTAMP_US = "timestamp_us"  # microseconds since epoch
    TIMESTAMP_MS = "timestamp_ms"  # milliseconds since epoch
    UTF8 = "utf8"
    BOOL = "bool"
    LIST = "list"
    STRUCT = "struct"
    MAP = "map"


class TypedColumn:
    """A column with full Parquet-equivalent type support."""

    def __init__(self, name: str, ext_type: str):
        self.name = name
        self.ext_type = ext_type
        self.values: list = []

    def push(self, value) -> None: self.values.append(value)
    def __len__(self): return len(self.values)
    def null_count(self): return sum(1 for v in self.values if v is None)


class TypedBlock:
    """Fully-typed DataBlock � 100% Parquet feature parity on types."""

    def __init__(self, schema_name: str = "kore_schema"):
        self.schema_name = schema_name
        self.columns: list = []

    def add_col(self, col: 'TypedColumn') -> None: self.columns.append(col)

    def col(self, name: str) -> 'TypedColumn':
        return next((c for c in self.columns if c.name == name), None)

    @property
    def num_rows(self): return len(self.columns[0].values) if self.columns else 0
    @property
    def num_columns(self): return len(self.columns)

    def schema_json(self) -> str:
        import json as _json
        fields = [{"name": c.name, "type": c.ext_type, "nullable": True} for c in self.columns]
        return _json.dumps({"schema": self.schema_name, "fields": fields})


# Typed column factory functions

def int64_col(name: str, values: list) -> 'TypedColumn':
    col = TypedColumn(name, ExtType.INT64)
    for v in values: col.push(int(v) if v is not None else None)
    return col

def float64_col(name: str, values: list) -> 'TypedColumn':
    col = TypedColumn(name, ExtType.FLOAT64)
    for v in values: col.push(float(v) if v is not None else None)
    return col

def utf8_col(name: str, values: list) -> 'TypedColumn':
    col = TypedColumn(name, ExtType.UTF8)
    for v in values: col.push(str(v) if v is not None else None)
    return col

def bool_col(name: str, values: list) -> 'TypedColumn':
    col = TypedColumn(name, ExtType.BOOL)
    for v in values: col.push(bool(v) if v is not None else None)
    return col

def date_col(name: str, days_since_epoch: list) -> 'TypedColumn':
    """Days since 1970-01-01. Use datetime.date.toordinal()-719162.

        from datetime import date
        days = (date(2026, 8, 9) - date(1970, 1, 1)).days
        col = kore.date_col("created", [days])
    """
    col = TypedColumn(name, ExtType.DATE32)
    for d in days_since_epoch: col.push(int(d) if d is not None else None)
    return col

def timestamp_col(name: str, micros_since_epoch: list) -> 'TypedColumn':
    """Microseconds since 1970-01-01T00:00:00Z.

        import time
        now_us = int(time.time() * 1_000_000)
        col = kore.timestamp_col("ts", [now_us])
    """
    col = TypedColumn(name, ExtType.TIMESTAMP_US)
    for t in micros_since_epoch: col.push(int(t) if t is not None else None)
    return col

def decimal_col(name: str, values: list, precision: int = 18, scale: int = 2) -> 'TypedColumn':
    """Fixed-point decimal (e.g. price=10.50 stored as 1050 with scale=2).

        col = kore.decimal_col("price", [1050, 2000, 3075], precision=18, scale=2)
        # Represents: 10.50, 20.00, 30.75
    """
    col = TypedColumn(name, f"decimal128({precision},{scale})")
    for v in values: col.push(int(v) if v is not None else None)
    return col

def list_col(name: str, lists: list) -> 'TypedColumn':
    """Column where each cell is a list of values.

        col = kore.list_col("tags", [["a","b"], ["c"], ["d","e","f"]])
    """
    col = TypedColumn(name, ExtType.LIST)
    for lst in lists: col.push(list(lst) if lst is not None else None)
    return col

def map_col(name: str, maps: list) -> 'TypedColumn':
    """Column where each cell is a key-value dict.

        col = kore.map_col("props", [{"color":"red"}, {"color":"blue","size":"M"}])
    """
    col = TypedColumn(name, ExtType.MAP)
    for m in maps: col.push(dict(m) if m is not None else None)
    return col

def struct_col(name: str, structs: list) -> 'TypedColumn':
    """Column where each cell is a nested record.

        col = kore.struct_col("address", [
            {"street": "Main St", "zip": "12345"},
            {"street": "Oak Ave", "zip": "67890"},
        ])
    """
    col = TypedColumn(name, ExtType.STRUCT)
    for s in structs: col.push(dict(s) if s is not None else None)
    return col


# -- LZMA High-Compression -----------------------------------------------------

def write_file_lzma(path: Union[str, 'Path'], block: 'DataBlock') -> None:
    """Write DataBlock with LZMA compression (best compression ratio, stdlib).

    Use when file size matters more than speed.
        kore.write_file_lzma("archive.kore", block)  # smallest possible size
        block = kore.read_file_lzma("archive.kore")
    """
    import struct, lzma
    buf = bytearray(b'KOREM' + struct.pack('<I', 11) + struct.pack('<I', block.num_columns))
    for col in block.columns:
        dtype_name = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        nb = col.name.encode()
        dtype_byte = 1 if dtype_name in ('F64','FLOAT64') else 2
        buf += bytes([len(nb)]) + nb + bytes([dtype_byte])
        buf += struct.pack('<Q', len(col.data))
        raw = bytearray()
        for v in col.data:
            raw.extend(struct.pack('<d', float(v)) if dtype_byte == 1
                       else struct.pack('<Q', int(v) & 0xFFFFFFFFFFFFFFFF))
        comp = lzma.compress(bytes(raw), preset=6)
        buf += struct.pack('<I', len(comp)) + comp
    buf += struct.pack('<I', _crc32(bytes(buf)))
    with open(str(path), 'wb') as f: f.write(buf)


def read_file_lzma(path: Union[str, 'Path']) -> 'DataBlock':
    """Read an LZMA-compressed KORE file."""
    import struct, lzma
    with open(str(path), 'rb') as f: data = f.read()
    body = data[:-4]
    if not body.startswith(b'KOREM'): raise ValueError("Not LZMA KORE file")
    pos = 9
    n_cols = struct.unpack_from('<I', body, pos)[0]; pos += 4
    block = DataBlock()
    for _ in range(n_cols):
        nl = body[pos]; pos += 1
        name = body[pos:pos+nl].decode(); pos += nl
        dtype_byte = body[pos]; pos += 1
        dtype = DataType.F64 if dtype_byte == 1 else DataType.I64
        n = struct.unpack_from('<Q', body, pos)[0]; pos += 8
        cl = struct.unpack_from('<I', body, pos)[0]; pos += 4
        raw = lzma.decompress(body[pos:pos+cl]); pos += cl
        vals = [struct.unpack_from('<d' if dtype==DataType.F64 else '<Q', raw, i*8)[0] for i in range(n)]
        block.add_column(name, dtype, vals)
    return block


# -- UUID & Binary Column Types ------------------------------------------------

def uuid_col(name: str, uuids: list) -> 'TypedColumn':
    """Create a UUID column (stored as string).

        col = kore.uuid_col("session_id", [
            "550e8400-e29b-41d4-a716-446655440000",
            "6ba7b810-9dad-11d1-80b4-00c04fd430c8",
        ])
    """
    col = TypedColumn(name, "uuid")
    for u in uuids: col.push(str(u) if u is not None else None)
    return col


def binary_col(name: str, blobs: list) -> 'TypedColumn':
    """Create a binary/blob column (stored as base64 string).

        import base64
        col = kore.binary_col("image", [
            bytes([0xFF, 0xD8, 0xFF]),  # JPEG magic bytes
            bytes([0x89, 0x50, 0x4E, 0x47]),  # PNG magic
        ])
    """
    import base64
    col = TypedColumn(name, "binary")
    for b in blobs:
        if b is None: col.push(None)
        elif isinstance(b, bytes): col.push(base64.b64encode(b).decode())
        else: col.push(str(b))
    return col


# -- Row Groups (Parquet-style) -------------------------------------------------

class RowGroup:
    """A subset of rows � enables parallel reads and selective loading.

    Large files are split into row groups (default 64K rows each).
    Each row group is independently readable for parallel processing.
    """

    def __init__(self, group_id: int, block: 'DataBlock', offset_bytes: int = 0):
        self.group_id = group_id
        self.block = block
        self.offset_bytes = offset_bytes
        self.num_rows = block.num_rows
        self.footer = {col.name: {
            'min': min(col.data) if col.data else 0,
            'max': max(col.data) if col.data else 0,
            'null_count': sum(1 for v in col.data if v is None),
        } for col in block.columns}

    def can_skip(self, col_name: str, lo, hi) -> bool:
        """Return True if this row group can be safely skipped for range [lo, hi]."""
        f = self.footer.get(col_name)
        return f is not None and (f['max'] < lo or f['min'] > hi)


def write_row_groups(path: Union[str, 'Path'], block: 'DataBlock',
                     rows_per_group: int = 65536) -> list:
    """Write a DataBlock as row groups (Parquet-style split for parallel reads).

        groups = kore.write_row_groups("big_data.kore", block, rows_per_group=10000)
        print(f"Written {len(groups)} row groups")

        # Read only groups matching a predicate:
        for rg in kore.read_row_groups_meta("big_data.kore"):
            if not rg.can_skip("price", 100.0, 200.0):
                data = kore.read_row_group("big_data.kore", rg.group_id)
    """
    import struct, os
    n = block.num_rows
    n_groups = max(1, (n + rows_per_group - 1) // rows_per_group)
    groups = []

    with open(str(path), 'wb') as f:
        # Header
        header = b'KOREG' + struct.pack('<I', 12) + struct.pack('<I', n_groups)
        f.write(header)
        offsets = []
        for gi in range(n_groups):
            start = gi * rows_per_group
            end = min(start + rows_per_group, n)
            sub = DataBlock()
            for col in block.columns:
                sub.add_column(col.name, col.dtype, col.data[start:end])
            offset = f.tell()
            offsets.append(offset)
            chunk = _block_to_bytes(sub)
            f.write(struct.pack('<I', len(chunk)))
            f.write(chunk)
            groups.append(RowGroup(gi, sub, offset))
        # Footer: offsets table
        footer_pos = f.tell()
        for off in offsets: f.write(struct.pack('<Q', off))
        f.write(struct.pack('<Q', footer_pos))
        f.write(struct.pack('<I', n_groups))
        f.write(struct.pack('<I', _crc32(open(str(path), 'rb').read(footer_pos))))

    return groups


def read_row_groups(path: Union[str, 'Path'], group_ids: list = None) -> 'DataBlock':
    """Read specific row groups from a row-grouped KORE file.

        # Read all:
        full = kore.read_row_groups("big_data.kore")

        # Read only groups 0 and 2:
        partial = kore.read_row_groups("big_data.kore", group_ids=[0, 2])
    """
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    if not data.startswith(b'KOREG'): raise ValueError("Not a row-group KORE file")
    n_groups = struct.unpack_from('<I', data, 9)[0]
    if group_ids is None: group_ids = list(range(n_groups))
    merged = DataBlock()
    first = True
    for gi in group_ids:
        # Read footer offset table
        footer_pos = struct.unpack_from('<Q', data, len(data) - 16)[0]
        off = struct.unpack_from('<Q', data, footer_pos + gi * 8)[0]
        chunk_len = struct.unpack_from('<I', data, off)[0]
        block = _bytes_to_block(data[off+4:off+4+chunk_len])
        if first:
            for col in block.columns:
                merged.add_column(col.name, col.dtype, list(col.data))
            first = False
        else:
            for col in block.columns:
                mc = merged.get_column(col.name)
                if mc: mc.data.extend(col.data); mc.num_rows = len(mc.data)
    if merged.columns: merged.num_rows = len(merged.columns[0].data)
    return merged


def read_row_group(path: Union[str, 'Path'], group_id: int) -> 'DataBlock':
    """Read a single row group by ID."""
    return read_row_groups(path, group_ids=[group_id])


# -- File Metadata --------------------------------------------------------------

class FileMetadata:
    """Custom key-value metadata embedded in a .kore file header.

        meta = kore.FileMetadata()
        meta.set("created_by", "KORE FileFormat v1.9.0")
        meta.set("source", "sales_pipeline")
        meta.set("schema_version", "2")
        kore.write_with_metadata("data.kore", block, meta)
        m = kore.read_metadata("data.kore")
        print(m.get("source"))  # "sales_pipeline"
    """

    def __init__(self):
        self._data: dict = {}

    def set(self, key: str, value: str) -> None: self._data[key] = str(value)
    def get(self, key: str, default: str = None) -> str: return self._data.get(key, default)
    def keys(self) -> list: return list(self._data.keys())
    def items(self) -> list: return list(self._data.items())
    def to_dict(self) -> dict: return dict(self._data)

    def _serialize(self) -> bytes:
        import struct, json
        j = json.dumps(self._data).encode()
        return struct.pack('<I', len(j)) + j

    @classmethod
    def _deserialize(cls, data: bytes, pos: int) -> tuple:
        import struct, json
        ln = struct.unpack_from('<I', data, pos)[0]; pos += 4
        m = cls()
        m._data = json.loads(data[pos:pos+ln].decode()); pos += ln
        return m, pos


def write_with_metadata(path: Union[str, 'Path'], block: 'DataBlock',
                        metadata: 'FileMetadata') -> None:
    """Write a DataBlock with embedded key-value metadata.

        meta = kore.FileMetadata()
        meta.set("source", "ETL pipeline v3")
        meta.set("rows_processed", str(block.num_rows))
        kore.write_with_metadata("data.kore", block, meta)
    """
    import struct
    meta_bytes = metadata._serialize()
    data_bytes = _block_to_bytes(block)
    buf = bytearray(b'KORMD' + struct.pack('<I', 13))
    buf += struct.pack('<I', len(meta_bytes)) + meta_bytes
    buf += struct.pack('<I', len(data_bytes)) + data_bytes
    buf += struct.pack('<I', _crc32(bytes(buf)))
    with open(str(path), 'wb') as f: f.write(buf)


def read_metadata(path: Union[str, 'Path']) -> 'FileMetadata':
    """Read ONLY the metadata from a .kore file (no data loaded).

        meta = kore.read_metadata("data.kore")
        print("Source:", meta.get("source"))
    """
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    if not data.startswith(b'KORMD'): raise ValueError("No metadata in this file (use write_with_metadata)")
    pos = 9
    meta_len = struct.unpack_from('<I', data, pos)[0]; pos += 4
    meta, _ = FileMetadata._deserialize(data, pos)
    return meta


def read_file_with_metadata(path: Union[str, 'Path']) -> tuple:
    """Read both data and metadata from a .kore file.

        block, meta = kore.read_file_with_metadata("data.kore")
        print("Rows:", block.num_rows, "Source:", meta.get("source"))
    """
    import struct
    with open(str(path), 'rb') as f: data = f.read()
    if not data.startswith(b'KORMD'): raise ValueError("No metadata in this file")
    pos = 9
    meta_len = struct.unpack_from('<I', data, pos)[0]; pos += 4
    meta, _ = FileMetadata._deserialize(data, pos)
    pos += meta_len
    data_len = struct.unpack_from('<I', data, pos)[0]; pos += 4
    block = _bytes_to_block(data[pos:pos+data_len])
    return block, meta


# -- Parallel Read --------------------------------------------------------------

def parallel_read(paths: list, max_workers: int = 4) -> 'DataBlock':
    """Read multiple .kore files in parallel and merge into one DataBlock.

    Uses threading for I/O-bound parallel reads.

        # Read 10 partition files at once:
        files = ["sales/region=1/data.kore", "sales/region=2/data.kore", ...]
        merged = kore.parallel_read(files, max_workers=8)
        print(f"Merged {merged.num_rows} total rows")
    """
    import concurrent.futures
    blocks = [None] * len(paths)

    def _read(args):
        i, p = args
        return i, read_file(p)

    with concurrent.futures.ThreadPoolExecutor(max_workers=max_workers) as ex:
        for i, block in ex.map(_read, enumerate(paths)):
            blocks[i] = block

    merged = DataBlock()
    first = True
    for block in blocks:
        if block is None: continue
        if first:
            for col in block.columns:
                merged.add_column(col.name, col.dtype, list(col.data))
            first = False
        else:
            for col in block.columns:
                mc = merged.get_column(col.name)
                if mc: mc.data.extend(col.data); mc.num_rows = len(mc.data)
    if merged.columns: merged.num_rows = len(merged.columns[0].data)
    return merged




# -- Direct .kore binary write/read (no CSV, no FFI overhead) ------------------

def write_kore(path, block, compression='zstd'):
    """Write .kore binary file — supports zstd/zlib/none compression."""
    data = _kore_payload(block, compression)
    with open(str(path), 'wb') as f:
        f.write(data)


def read_kore(path, columns=None):
    """Read .kore binary file with zstd/zlib decompression support."""
    with open(str(path), 'rb') as f:
        head = f.read(5)
        if head == b'KORE2':
            raise ValueError("this is a KORE2 envelope file (.kore v3 / .hkore); "
                             "read_kore only reads raw write_kore files - use read_file")
        f.seek(0)
        data = f.read()
    return _kore_parse_bytes(data, set(columns) if columns else None)

# -- HKORE: World-First Hybrid Format (Human Readable + Binary Fast) -----------

_HKORE_BINARY_MARKER = b'\x00KORE_BINARY_START\x00'   # v1 legacy (Rust FFI)
_HKORE_RAW_MARKER    = b'\x00KORE_RAW_V2\x00'          # v2 raw IEEE-754

# Binary section layout after _HKORE_RAW_MARKER:
#   4B magic 'K2RW' | 4B nrows uint32LE | 2B ncols uint16LE
#   for each col: 1B dtype(0=F64,1=I64,2=STR,3/4/5=LIST) | 2B name_len | name
#   for each col: column data (numeric nrows*8 B raw, STR/LIST length-prefixed)
# K2RW has no nulls and no BOOL (bool used to degrade to I64 1/0, null strings
# silently became the text "None", null numerics crashed the writer). When a
# block has any null or any BOOL column the writer emits magic 'K2RN' instead:
# same meta (plus dtype 6=BOOL, 1 B/row), then per column a validity bitmap
# (ceil(nrows/8) B, bit=1 means present) followed by the column data with
# placeholders at null slots (STR/LIST null = 0xFFFFFFFF length/count, so
# empty string/list stays distinct from null). Old readers check the magic
# and refuse K2RN loudly; this reader reads both. No-null/no-bool blocks
# stay byte-identical K2RW.
#
# First 24 bytes of file: "KORE2 offset=NNNNNNNNNN\n" � exact binary start offset.
# Reader seeks directly to binary section: open ? read(24) ? seek(N) ? read ? done.

_HKORE_OFFSET_LINE = 24   # "KORE2 offset=0000000000\n" is always exactly 24 bytes


# Compressed profile (spec 1, 8.4): the payload after the marker is
#   'K2RZ' | 1B codec (1=zlib, 2=zstd) | 8B raw_len u64LE | 4B crc32(raw) u32LE | compressed(raw)
# where raw is the complete uncompressed K2RW payload. The text header is unchanged (plus one
# '# Payload: K2RZ <codec>' line). Released readers check the K2RW magic and refuse K2RZ loudly.
_HKORE_ZMAGIC = b'K2RZ'
_HKORE_CODECS = {'zlib': 1, 'zstd': 2}
_HKORE_MAX_RAW = 1 << 36   # refuse a declared raw size above 64 GiB (decompression-bomb guard)


def _hk_compress(raw: bytes, codec: str) -> bytes:
    if codec == 'zlib':
        return _zlib_mod.compress(raw, 6)
    try:
        import zstandard as zstd
    except ImportError:
        raise KoreNativeUnavailable(_ZSTD_EXTRA_MSG + " (compress='zstd' needs the 'zstandard' package)")
    return zstd.ZstdCompressor(level=3).compress(raw)


def _hk_decompress(codec_id: int, body: bytes, raw_len: int) -> bytes:
    if codec_id == 1:
        d = _zlib_mod.decompressobj()
        try:
            out = d.decompress(body, raw_len + 1)
        except _zlib_mod.error as e:
            raise ValueError(f"corrupt .hkore payload (zlib): {e}")
        if not d.eof:
            raise ValueError("corrupt .hkore payload: zlib stream is truncated or longer than declared")
        return out
    if codec_id == 2:
        try:
            import zstandard as zstd
        except ImportError:
            raise KoreNativeUnavailable(_ZSTD_EXTRA_MSG + " (this .hkore payload is zstd-compressed)")
        try:
            return zstd.ZstdDecompressor().decompress(body, max_output_size=raw_len + 1)
        except zstd.ZstdError as e:
            raise ValueError(f"corrupt .hkore payload (zstd): {e}")
    raise ValueError(f"unknown .hkore payload codec id {codec_id} (this reader knows 1=zlib, 2=zstd): "
                     f"file written by a newer writer; upgrade kore-fileformat")


def write_hybrid(path, block, preview_rows=0, compress=None):
    """Write .hkore v2 - O(1) seek offset in header, raw IEEE-754 binary columns.

    compress: None (default, uncompressed K2RW payload, byte-identical to earlier versions),
    'zlib' (stdlib) or 'zstd' (needs the optional `zstandard` extra). True means 'zlib'.
    The text header stays readable in any editor; only the payload is compressed."""
    import array as _arr, struct, datetime
    if compress is True:
        compress = 'zlib'
    if compress is False or compress == '':
        compress = None
    if compress is not None and compress not in _HKORE_CODECS:
        raise ValueError(f"unknown compress={compress!r} (None, 'zlib', 'zstd')")

    cols = block.columns
    nrows, ncols = block.num_rows, block.num_columns

    def _dn(col):
        return col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)

    def _tag(dn):
        return (3 if dn in ('LIST_I64', '4') else 4 if dn in ('LIST_F64', '5')
                else 5 if dn in ('LIST_STR', '6') else 6 if dn in ('BOOL', 'BOOLEAN')
                else 2 if dn in ('STR', 'STRING', 'STR_DICT')
                else 0 if dn in ('F64', 'FLOAT64', '2') else 1)

    # K2RN (nulls/bool) only when needed; otherwise byte-identical legacy K2RW.
    # Note: legacy numeric '3' meant STR in old writers; DataType.BOOL name is
    # 'BOOL', so bool is detected by name, never by the ambiguous numeric code.
    def _has_null(col):
        d = col.data
        return not isinstance(d, _arr.array) and any(v is None for v in d)
    use_k2rn = any(_dn(c) in ('BOOL', 'BOOLEAN') or _has_null(c) for c in cols)

    # Pre-build column byte buffers (done before text header: known size needed for offset)
    def _col_bytes(col):
        dn = _dn(col)
        d = list(col.data)
        out = bytearray()
        if use_k2rn:
            bitmap = bytearray((nrows + 7) // 8)
            for i, v in enumerate(d):
                if v is not None:
                    bitmap[i >> 3] |= 1 << (i & 7)
            out += bitmap
        if dn in ('LIST_I64', '4', 'LIST_F64', '5', 'LIST_STR', '6'):
            for row in d:
                if row is None:
                    out += struct.pack('<I', 0xFFFFFFFF)
                    continue
                out += struct.pack('<I', len(row))
                for item in row:
                    if item is None:
                        raise ValueError(f"column {col.name!r}: null inside a list "
                                         "cannot be stored in .hkore; refusing")
                    if dn in ('LIST_STR', '6'):
                        sb = str(item).encode('utf-8')
                        out += struct.pack('<I', len(sb)) + sb
                    elif dn in ('LIST_F64', '5'):
                        out += struct.pack('<d', float(item))
                    else:
                        out += struct.pack('<q', int(item))
            return bytes(out)
        if dn in ('STR', 'STRING', 'STR_DICT'):
            for v in d:
                if v is None:
                    out += struct.pack('<I', 0xFFFFFFFF)  # null, distinct from ""
                else:
                    sb = str(v).encode('utf-8')
                    out += struct.pack('<I', len(sb)) + sb
            return bytes(out)
        if dn in ('BOOL', 'BOOLEAN'):
            out += bytes(1 if v else 0 for v in d)  # null slot = 0, bitmap decides
            return bytes(out)
        if isinstance(col.data, _arr.array) and not use_k2rn:
            return col.data.tobytes()
        if dn in ('F64', 'FLOAT64', '2'):
            out += _arr.array('d', [0.0 if v is None else float(v) for v in d]).tobytes()
        else:
            out += _arr.array('q', [0 if v is None else int(v) for v in d]).tobytes()
        return bytes(out)

    col_bufs = [_col_bytes(col) for col in cols]

    bin_hdr = struct.pack('<4sIH', b'K2RN' if use_k2rn else b'K2RW', nrows, ncols)
    for col in cols:
        nb = col.name.encode('utf-8')
        bin_hdr += struct.pack('<BH', _tag(_dn(col)), len(nb)) + nb

    # Text body (everything after the 24-byte offset line)
    n_prev = _preview_count(preview_rows, nrows)  # None/0 = none, capped

    # Build text body efficiently
    import io
    buf = io.BytesIO()
    ver = "v2.0"
    buf.write(f"# KORE Hybrid Format {ver}\n".encode())
    buf.write(f"# Created: {datetime.datetime.now().strftime('%Y-%m-%d %H:%M:%S')}\n".encode())
    buf.write(f"# Rows: {nrows:,}  Columns: {ncols}\n# Schema:\n".encode())
    for col in cols:
        dn = col.dtype.name if hasattr(col.dtype, 'name') else str(col.dtype)
        buf.write(f"#   {_esc_name(col.name):<20} {dn}\n".encode())
    if True:
        if compress:
            buf.write(f"# Payload: K2RZ {compress}\n".encode())
        buf.write(f"{_ESCAPE_MARK}\n".encode())
        buf.write(f"# Preview (first {n_prev} rows):\n".encode())
        for i in range(n_prev):
            parts = [f"{_one_line(col.name)}={_one_line(col.data[i])}" for col in cols]
            buf.write(f"#   [{' | '.join(parts)}]\n".encode())
    buf.write(b"\n")
    text_body = buf.getvalue()

    # Compute exact binary start (after offset-line + text + marker)
    binary_start = _HKORE_OFFSET_LINE + len(text_body) + len(_HKORE_RAW_MARKER)
    offset_line = f"KORE2 offset={binary_start:010d}\n".encode('utf-8')
    assert len(offset_line) == _HKORE_OFFSET_LINE

    with open(str(path), 'wb') as f:
        f.write(offset_line)
        f.write(text_body)
        f.write(_HKORE_RAW_MARKER)
        if compress:
            raw = bin_hdr + b''.join(col_bufs)
            f.write(_HKORE_ZMAGIC + struct.pack('<BQI', _HKORE_CODECS[compress], len(raw),
                                                 _zlib_mod.crc32(raw) & 0xFFFFFFFF))
            f.write(_hk_compress(raw, compress))
        else:
            f.write(bin_hdr)
            for cb in col_bufs:
                f.write(cb)


def read_hybrid(path, columns=None):
    """Read .hkore � 29 ns/row via O(1) seek + array.fromfile (no intermediate buffer)."""
    import array as _arr, struct

    with open(str(path), 'rb') as f:
        prefix = f.read(_HKORE_OFFSET_LINE)
        if len(prefix) == _HKORE_OFFSET_LINE and prefix[:5] == b'KORE2':
            # Fast path: seek to binary, read K2RW header, then fromfile per column
            binary_start = int(prefix[13:23])
            f.seek(binary_start)
            k2rw = f.read(10)
            if len(k2rw) < 10:
                raise ValueError("truncated .hkore file (payload header)")
            if k2rw[:4] == _HKORE_ZMAGIC:
                import io as _io
                rest = k2rw[4:] + f.read(7)
                if len(rest) < 13:
                    raise ValueError("truncated .hkore file (compressed payload header)")
                codec_id, raw_len, crc = struct.unpack('<BQI', rest)
                if raw_len > _HKORE_MAX_RAW:
                    raise ValueError(f"corrupt .hkore payload: declared size {raw_len} is implausible")
                raw = _hk_decompress(codec_id, f.read(), raw_len)
                if len(raw) != raw_len:
                    raise ValueError("corrupt .hkore payload: decompressed size differs from the header")
                if (_zlib_mod.crc32(raw) & 0xFFFFFFFF) != crc:
                    raise ValueError("corrupt .hkore payload: CRC-32 mismatch")
                f = _io.BytesIO(raw)
                k2rw = f.read(10)
                if len(k2rw) < 10:
                    raise ValueError("truncated .hkore file (payload header)")
            _magic, nrows, ncols = struct.unpack('<4sIH', k2rw)
            if _magic not in (b'K2RW', b'K2RN'):
                raise ValueError(
                    f"not an .hkore (K2RW/K2RN) payload (magic {_magic!r}): this looks like a .kore v3 file "
                    "(native-1 / python-1 / legacy layout) or a newer .hkore profile; read it with "
                    "read_file or upgrade kore-fileformat")
            k2rn = _magic == b'K2RN'  # validity bitmaps + BOOL tag 6
            cols_meta = []
            for _ in range(ncols):
                dtype_byte, name_len = struct.unpack('<BH', f.read(3))
                cols_meta.append((f.read(name_len).decode('utf-8'), dtype_byte))
            want = set(columns) if columns else None
            block = DataBlock()
            for name, dtype_tag in cols_meta:
                skip = want is not None and name not in want
                bitmap = f.read((nrows + 7) // 8) if k2rn else None
                if k2rn and len(bitmap) != (nrows + 7) // 8:
                    raise ValueError("truncated .hkore file (validity bitmap)")
                present = (lambda i: bitmap is None or (bitmap[i >> 3] >> (i & 7)) & 1)
                if dtype_tag in (3, 4, 5):
                    lists = []
                    for i in range(nrows):
                        count = struct.unpack('<I', f.read(4))[0]
                        if count == 0xFFFFFFFF:  # null list, distinct from []
                            if not skip:
                                lists.append(None)
                            continue
                        if skip:
                            if dtype_tag == 5:
                                for __ in range(count):
                                    slen = struct.unpack('<I', f.read(4))[0]
                                    f.seek(slen, 1)
                            else:
                                f.seek(count * 8, 1)
                        else:
                            items = []
                            for __ in range(count):
                                if dtype_tag == 5:
                                    slen = struct.unpack('<I', f.read(4))[0]
                                    items.append(f.read(slen).decode('utf-8'))
                                elif dtype_tag == 4:
                                    items.append(struct.unpack('<d', f.read(8))[0])
                                else:
                                    items.append(struct.unpack('<q', f.read(8))[0])
                            lists.append(items if present(i) else None)
                    if not skip:
                        block.add_column(name, DataType.I64, lists)  # LIST nested
                elif dtype_tag == 2:
                    strings = []
                    for i in range(nrows):
                        slen = struct.unpack('<I', f.read(4))[0]
                        if slen == 0xFFFFFFFF:  # null, distinct from ""
                            if not skip:
                                strings.append(None)
                            continue
                        if skip:
                            f.seek(slen, 1)
                        else:
                            v = f.read(slen).decode('utf-8')
                            strings.append(v if present(i) else None)
                    if not skip:
                        block.add_column(name, DataType.STR, strings)
                elif dtype_tag == 6:  # BOOL, 1 byte/row (K2RN only)
                    data = f.read(nrows)
                    if len(data) != nrows:
                        raise ValueError("truncated .hkore file (bool column)")
                    if not skip:
                        block.add_column(name, DataType.BOOL,
                                         [bool(data[i]) if present(i) else None
                                          for i in range(nrows)])
                elif dtype_tag in (0, 1):
                    nbytes = nrows * 8
                    if skip:
                        f.seek(nbytes, 1)
                    else:
                        is_f64 = dtype_tag == 0
                        a = _arr.array('d' if is_f64 else 'q')
                        data = f.read(nbytes)
                        if len(data) != nbytes:
                            raise ValueError("truncated .hkore file (column data)")
                        a.frombytes(data)
                        if bitmap is not None and not all(present(i) for i in range(nrows)):
                            vals = [a[i] if present(i) else None for i in range(nrows)]
                            block.add_column(name, DataType.F64 if is_f64 else DataType.I64, vals)
                        else:
                            block.add_column(name, DataType.F64 if is_f64 else DataType.I64, a)
                else:
                    raise ValueError(f"unknown .hkore dtype tag {dtype_tag} for column "
                                     f"{name!r}; upgrade kore-fileformat")
            block.num_rows = nrows
            return block

        # Fallback: scan full file for markers
        f.seek(0)
        raw = f.read()
        pos = raw.find(_HKORE_RAW_MARKER)
        if pos != -1:
            raw = raw[pos + len(_HKORE_RAW_MARKER):]
        else:
            pos = raw.find(_HKORE_BINARY_MARKER)
            if pos == -1:
                raise ValueError("Not a valid .hkore file")
            return _block_from_bytes_ffi(raw[pos + len(_HKORE_BINARY_MARKER):])

    # Parse legacy raw format (no stored offset)
    off = 0
    _magic, nrows, ncols = struct.unpack_from('<4sIH', raw, off)
    off += 10
    cols_meta = []
    for _ in range(ncols):
        dtype_byte, name_len = struct.unpack_from('<BH', raw, off)
        off += 3
        name = raw[off:off + name_len].decode('utf-8')
        off += name_len
        cols_meta.append((name, dtype_byte == 0))
    mv = memoryview(raw)
    block = DataBlock()
    for name, is_f64 in cols_meta:
        nbytes = nrows * 8
        a = _arr.array('d' if is_f64 else 'q')
        a.frombytes(mv[off:off + nbytes])
        off += nbytes
        block.add_column(name, DataType.F64 if is_f64 else DataType.I64, a)
    block.num_rows = nrows
    return block


def read_hybrid_header(path):
    """Read ONLY the human-readable header of a .hkore file."""
    with open(str(path), 'rb') as f:
        prefix = f.read(_HKORE_OFFSET_LINE)
        if len(prefix) == _HKORE_OFFSET_LINE and prefix[:5] == b'KORE2':
            binary_start = int(prefix[13:23])
            f.seek(0)
            text_section = f.read(binary_start)
        else:
            f.seek(0)
            text_section = f.read()
        pos = text_section.find(_HKORE_RAW_MARKER)
        if pos == -1:
            pos = text_section.find(_HKORE_BINARY_MARKER)
        if pos == -1:
            raise ValueError("Not a valid .hkore file")
        return text_section[:pos].decode('utf-8')


def inspect_hybrid(path):
    """Print the human-readable header of a .hkore file."""
    print(read_hybrid_header(path))


def hkore_stats(path):
    """Get .hkore file stats: header/binary sizes and overhead."""
    import os as _os
    total = _os.path.getsize(path)
    with open(str(path), 'rb') as f:
        prefix = f.read(_HKORE_OFFSET_LINE)
    if len(prefix) == _HKORE_OFFSET_LINE and prefix[:5] == b'KORE2':
        binary_start = int(prefix[13:23])
        hb = binary_start
        bb = total - binary_start
    else:
        with open(str(path), 'rb') as f:
            data = f.read()
        pos = data.find(_HKORE_RAW_MARKER)
        if pos == -1:
            pos = data.find(_HKORE_BINARY_MARKER)
        if pos == -1:
            raise ValueError("Not a valid .hkore file")
        hb = pos; bb = total - pos
    return {'header_bytes': hb, 'header_kb': hb / 1024, 'binary_bytes': bb,
            'binary_kb': bb / 1024, 'total_kb': total / 1024,
            'overhead_pct': hb / total * 100, 'format': 'v2-raw'}