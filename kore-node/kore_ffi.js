/**
 * kore_ffi.js — koffi-based FFI bridge to Rust kore_ffi DLL
 * Loaded by kore_fileformat.ts at runtime (no compilation needed).
 *
 * Typed columns (I64, F64, BOOL, STR) use the validity-aware kore-ffi functions, the same
 * ones the Ruby SDK uses, so null rows are kept. int64 values beyond 2^53 are read as BigInt.
 * UNVERIFIED until the SDK CI job has run it.
 */
'use strict';

const path = require('path');
const fs   = require('fs');

// Search for the DLL in multiple locations (KORE_FFI_PATH wins)
function findDll() {
  const name = process.platform === 'win32'
    ? 'kore_ffi.dll'
    : process.platform === 'darwin' ? 'libkore_ffi.dylib' : 'libkore_ffi.so';

  const candidates = [
    ...(process.env.KORE_FFI_PATH ? [process.env.KORE_FFI_PATH] : []),
    path.join(__dirname, '..', 'target', 'release', name),
    path.join(__dirname, name),
    name,
  ];
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  throw new Error(
    `kore-ffi DLL not found. Build with: cargo build --release -p kore-ffi\nTried: ${candidates.join(', ')}`
  );
}

let _lib = null;
let _koffi = null;

function getLib() {
  if (_lib) return _lib;
  _koffi = require('koffi');
  const dllPath = findDll();
  _lib = _koffi.load(dllPath);
  return _lib;
}

// ── Exported FFI functions ────────────────────────────────────────────────────

function crc32(data) {
  const lib = getLib();
  const fn = lib.func('kore_crc32', 'uint32', ['uint8 *', 'size_t']);
  const buf = Buffer.isBuffer(data) ? data : Buffer.from(data);
  return fn(buf, buf.length);
}

const TYPE_NAMES = { 1: 'I64', 2: 'F64', 3: 'BOOL', 4: 'STR', 5: 'STR_DICT', 6: 'ARRAY', 7: 'STRUCT' };
const typeName = (t) => TYPE_NAMES[t] || `unknown(${t})`;
const MAX_SAFE = BigInt(Number.MAX_SAFE_INTEGER);
const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/;
const isNull = (v) => v === null || v === undefined;

// Validate and convert one column. Throws (naming column and type) on anything
// that cannot be stored exactly; nothing is ever dropped or coerced silently.
// Returns { kind, ... } with a validity buffer (null when no value is null).
function packColumn(col) {
  const name = String(col.name);
  if (![1, 2, 3, 4].includes(col.dtype)) {
    throw new Error(
      `column '${name}' has type ${typeName(col.dtype)}, which the Node SDK cannot store ` +
      '(supported: I64, F64, BOOL, STR); refusing to drop it');
  }
  const tn = typeName(col.dtype);
  if (!Array.isArray(col.data)) {
    throw new Error(`column '${name}' (${tn}): data must be an Array`);
  }
  const data = col.data;
  if (data.length === 0) {
    throw new Error(`column '${name}' (${tn}): empty columns are not supported`);
  }
  const hasNull = data.some(isNull);
  const validity = hasNull ? Buffer.from(Uint8Array.from(data, (v) => (isNull(v) ? 0 : 1))) : null;

  if (col.dtype === 2) {
    const out = new Float64Array(data.length);
    data.forEach((v, i) => {
      if (isNull(v)) return;
      if (typeof v !== 'number') {
        throw new Error(`column '${name}' (F64) row ${i}: expected number, got ${typeof v}`);
      }
      out[i] = v;
    });
    return { kind: 'f64', values: Buffer.from(out.buffer), validity };
  }
  if (col.dtype === 1) {
    const out = new BigInt64Array(data.length);
    data.forEach((v, i) => {
      if (isNull(v)) return;
      let b;
      if (typeof v === 'bigint') b = v;
      else if (typeof v === 'number' && Number.isSafeInteger(v)) b = BigInt(v);
      else throw new Error(`column '${name}' (I64) row ${i}: expected a safe integer or BigInt, got ${typeof v} ${String(v)}`);
      if (b < -(2n ** 63n) || b > 2n ** 63n - 1n) {
        throw new Error(`column '${name}' (I64) row ${i}: out of int64 range`);
      }
      out[i] = b;
    });
    return { kind: 'i64', values: Buffer.from(out.buffer), validity };
  }
  if (col.dtype === 3) {
    const out = new Uint8Array(data.length);
    data.forEach((v, i) => {
      if (isNull(v)) return;
      if (typeof v !== 'boolean') {
        throw new Error(`column '${name}' (BOOL) row ${i}: expected true/false, got ${typeof v}`);
      }
      out[i] = v ? 1 : 0;
    });
    return { kind: 'bool', values: Buffer.from(out.buffer), validity };
  }
  // STR
  const offsets = new Uint32Array(data.length + 1);
  const chunks = [];
  let total = 0;
  data.forEach((v, i) => {
    if (!isNull(v)) {
      if (typeof v !== 'string') {
        throw new Error(`column '${name}' (STR) row ${i}: expected string, got ${typeof v}`);
      }
      if (LONE_SURROGATE.test(v)) {
        throw new Error(`column '${name}' (STR) row ${i}: invalid UTF-8 (lone surrogate)`);
      }
      const b = Buffer.from(v, 'utf8');
      chunks.push(b);
      total += b.length;
      if (total > 0xFFFFFFFF) throw new Error(`column '${name}' (STR): exceeds 4 GiB`);
    }
    offsets[i + 1] = total;
  });
  return {
    kind: 'str',
    offsets: Buffer.from(offsets.buffer),
    bytes: total === 0 ? null : Buffer.concat(chunks, total),
    bytesLen: total,
    validity,
  };
}

function writeFile(filePath, dataBlock) {
  const packed = dataBlock.columns.map((c) => [c, packColumn(c)]); // validate before touching the file
  const lib = getLib();
  const blockNew   = lib.func('kore_block_new',    'void *', []);
  const blockFree  = lib.func('kore_block_free',   'void',   ['void *']);
  const lastError  = lib.func('kore_last_error',   'str',    []);
  const addNum = {
    f64:  lib.func('kore_block_add_f64_v',  'int', ['void *', 'str', 'void *', 'void *', 'uint64']),
    i64:  lib.func('kore_block_add_i64_v',  'int', ['void *', 'str', 'void *', 'void *', 'uint64']),
    bool: lib.func('kore_block_add_bool_v', 'int', ['void *', 'str', 'void *', 'void *', 'uint64']),
  };
  const addStr = lib.func('kore_block_add_str_v', 'int',
    ['void *', 'str', 'void *', 'void *', 'uint64', 'void *', 'uint64']);
  // canonical kore-3 file (KORE2 envelope + kore-store version-3 payload), the Python default writer
  const writeTable = lib.func('kore_write_table', 'void *', ['void *', 'uint32', 'void *']);
  const freeBytes  = lib.func('kore_free_bytes',  'void',   ['void *', 'size_t']);

  const handle = blockNew();
  if (!handle) throw new Error(`kore_block_new failed: ${lastError()}`);
  try {
    for (const [col, pk] of packed) {
      const n = col.data.length;
      const rc = pk.kind === 'str'
        ? addStr(handle, col.name, pk.offsets, pk.bytes, pk.bytesLen, pk.validity, n)
        : addNum[pk.kind](handle, col.name, pk.values, pk.validity, n);
      if (rc !== 0) throw new Error(`adding column '${col.name}' (${typeName(col.dtype)}) failed (rc=${rc}): ${lastError()}`);
    }
    const lenBuf = Buffer.alloc(8);
    const out = writeTable(handle, 0, lenBuf);
    if (!out) throw new Error(`kore_write_table failed: ${lastError()}`);
    const outLen = Number(lenBuf.readBigUInt64LE(0));
    let bytes;
    try {
      bytes = typeof _koffi.view === 'function'
        ? Buffer.from(new Uint8Array(_koffi.view(out, outLen)))
        : Buffer.from(_koffi.decode(out, 'uint8_t', outLen));
    } finally {
      freeBytes(out, outLen);
    }
    fs.writeFileSync(filePath, bytes);
  } finally {
    blockFree(handle);
  }
}

function readFile(filePath) {
  const lib = getLib();
  // canonical reader: KORE2 envelope + kore-3 (all transforms), raw kore-3 payloads, older native
  // containers; every damaged or foreign file is an error, never partial data.
  const readTable  = lib.func('kore_read_table',    'void *', ['void *', 'size_t', 'void *', 'size_t']);
  const blockFree  = lib.func('kore_block_free',    'void',   ['void *']);
  const numRows    = lib.func('kore_block_num_rows', 'uint64', ['void *']);
  const numCols    = lib.func('kore_block_num_cols', 'uint32', ['void *']);
  const colName    = lib.func('kore_block_col_name', 'str',    ['void *', 'size_t']);
  const colType    = lib.func('kore_block_col_type', 'int',    ['void *', 'size_t']);
  const lastError  = lib.func('kore_last_error',     'str',    []);
  const getV = {
    f64:  lib.func('kore_block_get_f64_v',  'int64', ['void *', 'size_t', 'void *', 'void *', 'uint64']),
    i64:  lib.func('kore_block_get_i64_v',  'int64', ['void *', 'size_t', 'void *', 'void *', 'uint64']),
    bool: lib.func('kore_block_get_bool_v', 'int64', ['void *', 'size_t', 'void *', 'void *', 'uint64']),
  };
  const strBytes = lib.func('kore_block_str_bytes', 'int64', ['void *', 'size_t']);
  const getStr   = lib.func('kore_block_get_str_v', 'int64',
    ['void *', 'size_t', 'void *', 'void *', 'uint64', 'void *']);

  const fileBytes = fs.readFileSync(filePath);
  if (fileBytes.length === 0) throw new Error(`kore: cannot read ${filePath}: empty file`);
  const handle = readTable(fileBytes, fileBytes.length, null, 0);
  if (!handle) throw new Error(`kore: cannot read ${filePath}: ${lastError()}`);

  try {
    const nrows = Number(numRows(handle));
    const ncols = Number(numCols(handle));
    const columns = [];
    const cap = Math.max(nrows, 1);

    for (let ci = 0; ci < ncols; ci++) {
      // koffi decodes the 'str' return value; the native copy is not freed here (a few bytes per column).
      const name = colName(handle, ci);
      const ty = colType(handle, ci); // native codes: 0 i64, 1 f64, 2 bool, 3 str, 4 str-dict
      const validity = Buffer.alloc(cap);
      let data;
      let dtype;
      let n;
      if (ty === 0) {
        const buf = new BigInt64Array(cap);
        n = Number(getV.i64(handle, ci, Buffer.from(buf.buffer), validity, nrows));
        if (n < 0) throw new Error(`reading column '${name}' (I64) failed: ${lastError()}`);
        // Values within +-2^53 come back as numbers; anything larger as BigInt, never rounded.
        data = Array.from(buf.subarray(0, n), (v) => (v > MAX_SAFE || v < -MAX_SAFE ? v : Number(v)));
        dtype = 1;
      } else if (ty === 1) {
        const buf = new Float64Array(cap);
        n = Number(getV.f64(handle, ci, Buffer.from(buf.buffer), validity, nrows));
        if (n < 0) throw new Error(`reading column '${name}' (F64) failed: ${lastError()}`);
        data = Array.from(buf.subarray(0, n));
        dtype = 2;
      } else if (ty === 2) {
        const buf = Buffer.alloc(cap);
        n = Number(getV.bool(handle, ci, buf, validity, nrows));
        if (n < 0) throw new Error(`reading column '${name}' (BOOL) failed: ${lastError()}`);
        data = Array.from(buf.subarray(0, n), (x) => x !== 0);
        dtype = 3;
      } else if (ty === 3 || ty === 4) {
        const total = Number(strBytes(handle, ci));
        if (total < 0) throw new Error(`reading column '${name}' (STR) failed: ${lastError()}`);
        const offs = new Uint32Array(nrows + 1);
        const bytes = Buffer.alloc(Math.max(total, 1));
        n = Number(getStr(handle, ci, Buffer.from(offs.buffer), bytes, total, validity));
        if (n < 0) throw new Error(`reading column '${name}' (STR) failed: ${lastError()}`);
        data = [];
        for (let i = 0; i < n; i++) data.push(bytes.toString('utf8', offs[i], offs[i + 1]));
        dtype = 4;
      } else {
        throw new Error(
          `column '${name}' has unknown native type code ${ty}; refusing to return lossy data`);
      }
      for (let i = 0; i < n; i++) if (validity[i] === 0) data[i] = null;
      columns.push({ name, dtype, data });
    }

    return { columns, numRows: nrows };
  } finally {
    blockFree(handle);
  }
}

module.exports = { crc32, writeFile, readFile };
