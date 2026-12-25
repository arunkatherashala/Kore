/**
 * Typed-column tests T1-T4 for the Node SDK (docs/reviews/PR_SDK_CI.md), mirroring
 * kore-ruby/test_loud_failure.rb R1-R4. Needs the native library (KORE_FFI_PATH or
 * ../target/release). UNVERIFIED until the SDK CI job has run them.
 */
import * as kore from './kore_fileformat';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { strict as assert } from 'assert';

function tmpFile(): string {
  return path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'kore-node-typed-')), 'x.kore');
}

function blockOf(...cols: Array<[string, number, any[]]>): kore.DataBlock {
  const b = new kore.DataBlock();
  for (const [n, t, d] of cols) {
    b.columns.push(new kore.Column(n, t as kore.DataType, d));
    b.numRows = d.length;
  }
  return b;
}

describe('typed columns (Node)', () => {
  it('T1: I64, F64, BOOL, STR round trip with nulls', async () => {
    const p = tmpFile();
    await kore.writeFile(p, blockOf(
      ['i', kore.DataType.I64, [1, null, 3]],
      ['f', kore.DataType.F64, [1.5, 2.5, null]],
      ['b', kore.DataType.BOOL, [true, false, null]],
      ['s', kore.DataType.STR, ['a', null, 'h\u00e9llo']],
    ));
    const r = await kore.readFile(p);
    assert.deepStrictEqual(r.columns.map((c) => c.name), ['i', 'f', 'b', 's']);
    assert.deepStrictEqual(r.columns.map((c) => c.dtype),
      [kore.DataType.I64, kore.DataType.F64, kore.DataType.BOOL, kore.DataType.STR]);
    assert.deepStrictEqual(r.getColumn('i')!.data, [1, null, 3]);
    assert.deepStrictEqual(r.getColumn('f')!.data, [1.5, 2.5, null]);
    assert.deepStrictEqual(r.getColumn('b')!.data, [true, false, null]);
    assert.deepStrictEqual(r.getColumn('s')!.data, ['a', null, 'h\u00e9llo']);
  });

  it('T2: int64 beyond 2^53 is exact (BigInt)', async () => {
    const p = tmpFile();
    const vals = [2n ** 53n + 1n, 2n ** 63n - 1n, -(2n ** 63n), 0n];
    await kore.writeFile(p, blockOf(['big', kore.DataType.I64, vals]));
    const got = (await kore.readFile(p)).getColumn('big')!.data;
    // 0 is within the safe range and comes back as a number; larger magnitudes as bigint.
    assert.deepStrictEqual(got, [2n ** 53n + 1n, 2n ** 63n - 1n, -(2n ** 63n), 0]);
  });

  it('T3: ARRAY, STRUCT, STR_DICT reject naming column and type, no file', async () => {
    const cases: Array<[string, kore.DataType]> = [
      ['ARRAY', kore.DataType.ARRAY], ['STRUCT', kore.DataType.STRUCT], ['STR_DICT', kore.DataType.STR_DICT]];
    for (const [tn, dt] of cases) {
      const p = tmpFile();
      await assert.rejects(
        kore.writeFile(p, blockOf(['good', kore.DataType.I64, [1, 2]], ['weird_col', dt, [1, 2]])),
        (e: any) => e.message.includes('weird_col') && e.message.includes(tn));
      assert.strictEqual(fs.existsSync(p), false);
    }
  });

  it('T4: unknown dtype and mismatched data reject naming the column', async () => {
    const p = tmpFile();
    await assert.rejects(kore.writeFile(p, blockOf(['c1', 99, [1]])), (e: any) => e.message.includes('c1'));
    await assert.rejects(kore.writeFile(p, blockOf(['c2', kore.DataType.I64, ['x']])), (e: any) => e.message.includes('c2'));
    await assert.rejects(kore.writeFile(p, blockOf(['c3', kore.DataType.I64, [2n ** 64n]])), (e: any) => e.message.includes('c3'));
    assert.strictEqual(fs.existsSync(p), false);
  });
});
