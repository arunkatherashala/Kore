/**
 * Exit tests S1-S5 (docs/reviews/PR_SDK_CANONICAL.md): canonical kore-3 read and write.
 * Needs the native library (KORE_FFI_PATH or ../target/release).
 * UNVERIFIED until the SDK CI job has run them (no Node toolchain on the build machine).
 */
import * as kore from './kore_fileformat';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { strict as assert } from 'assert';

const ROOT = path.join(__dirname, '..');
const CANON = path.join(ROOT, 'tests', 'fixtures', 'canonical');
const CONF2 = path.join(ROOT, 'tests', 'conformance-v2');
const MASK = (1n << 64n) - 1n;

function tmpFile(): string {
  return path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'kore-node-canon-')), 'x.kore');
}

function blockOf(...cols: Array<[string, number, any[]]>): kore.DataBlock {
  const b = new kore.DataBlock();
  for (const [n, t, d] of cols) {
    b.columns.push(new kore.Column(n, t as kore.DataType, d));
    b.numRows = d.length;
  }
  return b;
}

// 'rows N;name type nulls hex;...' (FNV-1a 64 scheme of conformance/README.md)
function digest(block: kore.DataBlock): string {
  const out = [`rows ${block.numRows}`];
  const f64 = new Float64Array(1);
  const u64 = new BigUint64Array(f64.buffer);
  for (const c of block.columns) {
    let h = 0xcbf29ce484222325n;
    let nulls = 0;
    const put = (bytes: ArrayLike<number>) => {
      for (let i = 0; i < bytes.length; i++) h = ((h ^ BigInt(bytes[i])) * 0x100000001b3n) & MASK;
    };
    const le = (v: bigint, width: number) => {
      const b = new Array<number>(width);
      for (let i = 0; i < width; i++) b[i] = Number((v >> BigInt(8 * i)) & 0xffn);
      return b;
    };
    for (const v of c.data as any[]) {
      if (v === null || v === undefined) {
        nulls++;
        put([0]);
        continue;
      }
      put([1]);
      if (c.dtype === kore.DataType.I64) {
        put(le(BigInt.asUintN(64, BigInt(v)), 8));
      } else if (c.dtype === kore.DataType.F64) {
        f64[0] = v;
        put(le(Number.isNaN(v) ? 0x7ff8000000000001n : u64[0], 8));
      } else if (c.dtype === kore.DataType.BOOL) {
        put([v ? 1 : 0]);
      } else {
        const b = Buffer.from(v as string, 'utf8');
        put(le(BigInt(b.length), 4));
        put(b);
      }
    }
    const ty = c.dtype === kore.DataType.I64 ? 'i64' : c.dtype === kore.DataType.F64 ? 'f64'
      : c.dtype === kore.DataType.BOOL ? 'bool' : 'str';
    out.push(`${c.name} ${ty} ${nulls} ${h.toString(16).padStart(16, '0')}`);
  }
  return out.join(';');
}

function unescapeName(s: string): string {
  return s.replace(/\\(\\|x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8})/g, (m) =>
    m === '\\\\' ? '\\' : String.fromCodePoint(parseInt(m.slice(2), 16)));
}

function expectedDigests(file: string): Map<string, string> {
  const res = new Map<string, string>();
  let cur = '';
  for (const l of fs.readFileSync(file, 'utf8').replace(/\r\n/g, '\n').split('\n')) {
    if (l === '' || l.startsWith('#')) continue;
    if (l.startsWith('== ')) {
      cur = l.split(/\s+/)[1];
      res.set(cur, '');
    } else if (l.startsWith('rows ')) {
      res.set(cur, l);
    } else {
      const f = l.split(/\s+/);
      res.set(cur, `${res.get(cur)};${unescapeName(f[0])} ${f[1]} ${f[2]} ${f[3]}`);
    }
  }
  return res;
}

function readTsv(file: string): Array<Record<string, string>> {
  const lines = fs.readFileSync(file, 'utf8').replace(/\r\n/g, '\n').split('\n').filter((l) => l !== '');
  const head = lines[0].split('\t');
  return lines.slice(1).map((l) => {
    const f = l.split('\t');
    const m: Record<string, string> = {};
    head.forEach((h, i) => { m[h] = f[i] ?? ''; });
    return m;
  });
}

async function attempt(file: string): Promise<{ ok: boolean; text: string }> {
  try {
    return { ok: true, text: digest(await kore.readFile(file)) };
  } catch (e: any) {
    return { ok: false, text: String(e && e.message ? e.message : e) };
  }
}

const BIG = 2n ** 53n + 1n;
const stdBlock = () => blockOf(
  ['i', kore.DataType.I64, [0, 1, null, -1, BIG, 2n ** 63n - 1n, -(2n ** 63n)]],
  ['f', kore.DataType.F64, [1.5, null, -0, 3.141592653589793, 1e300, -2.5e-300, null]],
  ['b', kore.DataType.BOOL, [true, false, null, true, false, true, null]],
  ['s', kore.DataType.STR, ['', 'a', null, 'h\u00e9llo \u20ac', '\u65e5\u672c\u8a9e', 'line\nbreak', 'x']],
);

function assertStd(r: kore.DataBlock): void {
  const want = stdBlock();
  assert.equal(r.numRows, 7);
  assert.deepStrictEqual(r.columns.map((c) => c.name), want.columns.map((c) => c.name));
  assert.deepStrictEqual(r.columns.map((c) => c.dtype), want.columns.map((c) => c.dtype));
  for (let i = 0; i < want.columns.length; i++) {
    assert.deepStrictEqual(r.columns[i].data, want.columns[i].data, want.columns[i].name);
  }
  assert.ok(Object.is((r.getColumn('f')!.data as any[])[2], -0), '-0.0 keeps its sign');
}

describe('canonical kore-3 (Node)', () => {
  it('S1a/S4: manifest rows', async () => {
    const digests = new Map(readTsv(path.join(CONF2, 'digests.tsv')).map((r) => [r.id, r.digest]));
    let checked = 0;
    for (const row of readTsv(path.join(CONF2, 'manifest.tsv'))) {
      const ideal = row.sdk;
      if (ideal === 'na') continue;
      const r = await attempt(path.join(CONF2, row.fixture));
      if (row.known_fail.split(',').includes('sdk')) {
        if (!r.ok && ideal === 'refuse') assert.fail(`${row.fixture}: known_fail sdk now refuses (XPASS), remove the entry`);
        continue;
      }
      if (ideal === 'ok') {
        assert.ok(r.ok, `${row.fixture}: expected to decode, got: ${r.text}`);
        assert.equal(r.text, digests.get(row.digest), row.fixture);
      } else if (ideal === 'refuse') {
        assert.ok(!r.ok, `${row.fixture}: must refuse loudly`);
      } else if (ideal === 'either') {
        if (r.ok) assert.equal(r.text, digests.get(row.digest), row.fixture);
      } else {
        assert.fail(`bad sdk expectation ${ideal}`);
      }
      checked++;
    }
    assert.ok(checked >= 28, `only ${checked} manifest rows checked`);
  });

  it('S1b: canonical fixture digests', async () => {
    let n = 0;
    for (const exp of [path.join(CANON, 'expected.txt'), path.join(CANON, 'sdk', 'expected.txt')]) {
      for (const [file, want] of expectedDigests(exp)) {
        const r = await attempt(path.join(path.dirname(exp), file));
        assert.ok(r.ok, `${file}: ${r.text}`);
        assert.equal(r.text, want, file);
        n++;
      }
    }
    assert.ok(n >= 11, `only ${n} fixtures checked`);
  });

  it('S4: refusal fixtures raise', async () => {
    const dir = path.join(CANON, 'refusals');
    const files = fs.readdirSync(dir).filter((f) => f.endsWith('.kore'));
    assert.ok(files.length >= 6);
    for (const f of files) {
      const r = await attempt(path.join(dir, f));
      assert.ok(!r.ok, `${f} must refuse (decoded: ${r.text.slice(0, 80)})`);
    }
  });

  it('S2/S3: write is canonical and round trips exactly', async () => {
    const p = tmpFile();
    await kore.writeFile(p, stdBlock());
    const raw = fs.readFileSync(p);
    const head = raw.subarray(0, 400).toString('latin1');
    assert.ok(head.startsWith('KORE2 offset='), 'canonical envelope expected');
    assert.ok(head.includes('# Layout: kore-3\n'));
    assertStd(await kore.readFile(p));
    const out = process.env.KORE_SDK_OUT_DIR;
    if (out) fs.copyFileSync(p, path.join(out, 'node_written.kore'));
  });

  it('S3: reads the file written by Python', async () => {
    assertStd(await kore.readFile(path.join(CANON, 'sdk', 'py_written.kore')));
  });

  it('S4: damaged copies of an SDK-written file are refused', async () => {
    const p = tmpFile();
    await kore.writeFile(p, stdBlock());
    const raw = fs.readFileSync(p);
    fs.writeFileSync(p, raw.subarray(0, raw.length - 9));
    await assert.rejects(kore.readFile(p));
    const bad = Buffer.from(raw);
    bad[bad.length - 3] ^= 0xff;
    fs.writeFileSync(p, bad);
    await assert.rejects(kore.readFile(p));
  });

  it('S5: unsupported types still raise and create no file', async () => {
    const p = tmpFile();
    await assert.rejects(kore.writeFile(p, blockOf(['weird_col', kore.DataType.ARRAY, [1, 2]])), /weird_col/);
    assert.ok(!fs.existsSync(p));
  });
});
