// Node test (CI): node docs/kore-header.test.js
// Runs docs/kore-header.js over every fixture and compares with tests/fixtures/viewer_golden.json
// (written by scripts/viewer_header_py.py, an independent Python implementation). Not run in the authoring environment
// (node was not installed there); the same module was exercised in a headless browser instead.
'use strict';
const fs = require('fs'), path = require('path'), assert = require('assert');
const { parseKoreHeader } = require('./kore-header.js');
const root = path.resolve(__dirname, '..');
const golden = JSON.parse(fs.readFileSync(path.join(root, 'tests/fixtures/viewer_golden.json'), 'utf8'));

function norm(r) {
  const o = JSON.parse(JSON.stringify(r));
  o.schema = r.schema.map(c => [c.name, c.type]);
  o.preview = r.preview.map(row => row.map(c => [c.name, c.value]));
  return o;
}
let n = 0;
for (const [rel, want] of Object.entries(golden)) {
  const buf = fs.readFileSync(path.join(root, rel));
  const head = new Uint8Array(buf.buffer, buf.byteOffset, Math.min(buf.length, 8 * 1048576));
  assert.deepStrictEqual(norm(parseKoreHeader(head, buf.length)), want, rel);
  n++;
}
// XSS-shaped input must come back as plain strings (the page renders with textContent)
const evil = Buffer.concat([Buffer.from('KORE2 offset=0000000000\n# Layout: kore-3\n# Rows: 1  Columns: 1\n# Schema:\n#   <img\\x20src=x> I64\n# HeaderEscape: 1\n'), Buffer.from('\0KORE_V3\0')]);
const P = evil.length; evil.write(String(P).padStart(10, '0'), 13);
const r = parseKoreHeader(new Uint8Array(evil));
assert.strictEqual(r.schema[0].name, '<img src=x>');
console.log('ok', n, 'fixtures');
