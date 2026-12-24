/**
 * kore_ffi.js — koffi-based FFI bridge to Rust kore_ffi DLL
 * Loaded by kore_fileformat.ts at runtime (no compilation needed).
 */
'use strict';

const path = require('path');
const fs   = require('fs');

// Search for the DLL in multiple locations
function findDll() {
  const name = process.platform === 'win32'
    ? 'kore_ffi.dll'
    : process.platform === 'darwin' ? 'libkore_ffi.dylib' : 'libkore_ffi.so';

  const candidates = [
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

// Validate and convert one column. Throws (naming column and type) on anything
// that cannot be stored exactly; nothing is ever dropped or coerced silently.
function packColumn(col) {
  const name = String(col.name);
  if (col.dtype !== 1 && col.dtype !== 2) {
    throw new Error(
      `column '${name}' has type ${typeName(col.dtype)}, which the Node SDK cannot store ` +
      '(supported: I64, F64); refusing to drop it');
  }
  if (!Array.isArray(col.data)) {
    throw new Error(`column '${name}' (${typeName(col.dtype)}): data must be an Array`);
  }
  if (col.data.length === 0) {
    throw new Error(`column '${name}' (${typeName(col.dtype)}): empty columns are not supported`);
  }
  if (col.dtype === 2) {
    col.data.forEach((v, i) => {
      if (typeof v !== 'number') {
        throw new Error(`column '${name}' (F64) row ${i}: expected number, got ${typeof v}`);
      }
    });
    return Float64Array.from(col.data);
  }
  const out = new BigInt64Array(col.data.length);
  col.data.forEach((v, i) => {
    let b;
    if (typeof v === 'bigint') b = v;
    else if (typeof v === 'number' && Number.isSafeInteger(v)) b = BigInt(v);
    else throw new Error(`column '${name}' (I64) row ${i}: expected a safe integer or BigInt, got ${typeof v} ${String(v)}`);
    if (b < -(2n ** 63n) || b > 2n ** 63n - 1n) {
      throw new Error(`column '${name}' (I64) row ${i}: out of int64 range`);
    }
    out[i] = b;
  });
  return out;
}

function writeFile(filePath, dataBlock) {
  const packed = dataBlock.columns.map((c) => [c, packColumn(c)]); // validate before touching the file
  const lib = getLib();
  const blockNew   = lib.func('kore_block_new',    'void *', []);
  const blockFree  = lib.func('kore_block_free',   'void',   ['void *']);
  const addF64     = lib.func('kore_block_add_f64','int',    ['void *', 'str', 'double *', 'size_t']);
  const addI64     = lib.func('kore_block_add_i64','int',    ['void *', 'str', 'int64 *',  'size_t']);
  const writeFileFn= lib.func('kore_write_file',   'int',    ['str', 'void *']);

  const handle = blockNew();
  try {
    for (const [col, arr] of packed) {
      const add = col.dtype === 2 ? addF64 : addI64;
      const rc = add(handle, col.name, Buffer.from(arr.buffer), arr.length);
      if (rc !== 0) throw new Error(`adding column '${col.name}' (${typeName(col.dtype)}) failed (rc=${rc})`);
    }
    const rc = writeFileFn(filePath, handle);
    if (rc !== 0) throw new Error(`kore_write_file failed (rc=${rc})`);
  } finally {
    blockFree(handle);
  }
}

function readFile(filePath) {
  const lib = getLib();
  const readFileFn = lib.func('kore_read_file',     'void *', ['str']);
  const blockFree  = lib.func('kore_block_free',    'void',   ['void *']);
  const numRows    = lib.func('kore_block_num_rows', 'uint64', ['void *']);
  const numCols    = lib.func('kore_block_num_cols', 'uint32', ['void *']);
  const colName    = lib.func('kore_block_col_name', 'str',    ['void *', 'size_t']);
  const colType    = lib.func('kore_block_col_type', 'int',    ['void *', 'size_t']);
  const getF64     = lib.func('kore_block_get_f64',  'int64',  ['void *', 'str', 'double *', 'uint64']);
  const getI64     = lib.func('kore_block_get_i64',  'int64',  ['void *', 'str', 'int64 *',  'uint64']);

  const handle = readFileFn(filePath);
  if (!handle) throw new Error(`kore_read_file failed: ${filePath}`);

  try {
    const nrows = Number(numRows(handle));
    const ncols = Number(numCols(handle));
    const columns = [];

    for (let ci = 0; ci < ncols; ci++) {
      const name = colName(handle, ci);
      const ty = colType(handle, ci); // native codes: 0 i64, 1 f64, 2 bool, 3 str, 4 str-dict
      if (ty === 1) {
        const buf = new Float64Array(nrows);
        const n   = Number(getF64(handle, name, Buffer.from(buf.buffer), nrows));
        if (n !== nrows) throw new Error(`column '${name}' (F64): read ${n} of ${nrows} rows`);
        columns.push({ name, dtype: 2, data: Array.from(buf) });
      } else if (ty === 0) {
        const buf = new BigInt64Array(nrows);
        const n   = Number(getI64(handle, name, Buffer.from(buf.buffer), nrows));
        if (n !== nrows) throw new Error(`column '${name}' (I64): read ${n} of ${nrows} rows`);
        const data = Array.from(buf, (v, i) => {
          if (v > MAX_SAFE || v < -MAX_SAFE) {
            throw new Error(`column '${name}' (I64) row ${i}: ${v} exceeds 2^53 and cannot be represented exactly as a JS number`);
          }
          return Number(v);
        });
        columns.push({ name, dtype: 1, data });
      } else {
        const names = ['I64', 'F64', 'BOOL', 'STR', 'STR_DICT'];
        throw new Error(
          `column '${name}' has type ${names[ty] || 'unknown(' + ty + ')'}, which the Node SDK cannot read ` +
          '(supported: I64, F64); refusing to return lossy data');
      }
    }

    return { columns, numRows: nrows };
  } finally {
    blockFree(handle);
  }
}

module.exports = { crc32, writeFile, readFile };
