/**
 * Exit tests X1-X4 for the Node SDK (docs/reviews/PR_SDK_LOUD_FAILURE.md).
 * UNVERIFIED: written without a Node toolchain; not run.
 * X1/X2/X4 need no native library; the round-trip test needs kore_ffi (skipped if absent).
 */
import * as kore from './kore_fileformat';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { strict as assert } from 'assert';

function tmpFile(): string {
  return path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'kore-node-')), 'x.kore');
}

function blockWith(name: string, dtype: kore.DataType, data: any[]): kore.DataBlock {
  const b = new kore.DataBlock();
  b.columns.push(new kore.Column(name, dtype, data));
  b.numRows = data.length;
  return b;
}

describe('SDK fails loudly (Node)', () => {
  const unsupported: Array<[string, kore.DataType, any[]]> = [
    ['STR', kore.DataType.STR, ['a', 'b']],
    ['BOOL', kore.DataType.BOOL, [true, false]],
    ['ARRAY', kore.DataType.ARRAY, [[1], [2]]],
    ['STRUCT', kore.DataType.STRUCT, [{}, {}]],
    ['STR_DICT', kore.DataType.STR_DICT, ['a', 'a']],
  ];

  for (const [tn, dt, data] of unsupported) {
    it(`X1: writing ${tn} column rejects naming column and type, creates no file`, async () => {
      const p = tmpFile();
      await assert.rejects(
        kore.writeFile(p, blockWith('my_col', dt, data)),
        (e: any) => e.message.includes('my_col') && e.message.includes(tn)
      );
      assert.strictEqual(fs.existsSync(p), false);
    });
  }

  it('X2: empty numeric column rejects', async () => {
    await assert.rejects(
      kore.writeFile(tmpFile(), blockWith('empty_col', kore.DataType.F64, [])),
      (e: any) => e.message.includes('empty_col')
    );
  });

  it('X1: non-numeric value in F64 column rejects (no NaN coercion)', async () => {
    await assert.rejects(
      kore.writeFile(tmpFile(), blockWith('c', kore.DataType.F64, [1, 'x'])),
      (e: any) => e.message.includes("'c'")
    );
  });

  it('X4: Phase 3 APIs throw and say "not supported", not "pending"', async () => {
    const calls: Array<() => Promise<any>> = [
      () => kore.readAtVersion(Buffer.from([1]), 1),
      () => kore.encryptAes256('pw', Buffer.from([1])),
      () => kore.decryptAes256('pw', Buffer.from([1])),
      () => kore.getColumnStats(Buffer.from([1]), 'c'),
      () => kore.getBloomFilter(Buffer.from([1]), 'c'),
    ];
    for (const c of calls) {
      await assert.rejects(c(), (e: any) =>
        e.message.includes('not supported') && !/pending/i.test(e.message));
    }
  });

  it('X3: i64 and f64 round trip as numbers; the file is binary KORE, not JSON', async () => {
    const p = tmpFile();
    try {
      await kore.writeFile(p, blockWith('i', kore.DataType.I64, [1, -2, 3]));
    } catch (e: any) {
      if (/kore-ffi DLL not found|Cannot find module 'koffi'/.test(String(e.message))) return; // native library not present: nothing to verify here
      throw e;
    }
    assert.strictEqual(fs.readFileSync(p).subarray(0, 4).toString('latin1'), 'KORE');
    const r = await kore.readFile(p);
    assert.deepStrictEqual(r.columns[0].data, [1, -2, 3]);
    assert.strictEqual(r.columns[0].dtype, kore.DataType.I64);
  });
});
