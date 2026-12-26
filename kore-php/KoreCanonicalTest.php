<?php

namespace Kore\Tests;

/**
 * Exit tests S1-S5 (docs/reviews/PR_SDK_CANONICAL.md): canonical kore-3 read and write.
 * Needs ext-ffi and the native library (KORE_FFI_PATH or ../target/release).
 * UNVERIFIED until the SDK CI job has run them (no PHP toolchain on the build machine).
 */

use PHPUnit\Framework\TestCase;
use Kore\Column;
use Kore\DataBlock;
use Kore\DataType;
use Kore\FileFormat;

class CanonicalTest extends TestCase
{
    private const ROOT = __DIR__ . '/..';

    private static function canon(): string { return self::ROOT . '/tests/fixtures/canonical'; }
    private static function conf2(): string { return self::ROOT . '/tests/conformance-v2'; }

    /** 'rows N;name type nulls hex;...' (FNV-1a 64 scheme of conformance/README.md) */
    private static function digest(DataBlock $b): string
    {
        $out = ['rows ' . $b->numRows];
        foreach ($b->columns as $c) {
            $h = hash_init('fnv1a64');
            $nulls = 0;
            foreach ($c->data as $v) {
                if ($v === null) {
                    $nulls++;
                    hash_update($h, "\x00");
                    continue;
                }
                hash_update($h, "\x01");
                if ($c->dtype === DataType::I64) {
                    hash_update($h, pack('P', $v));
                } elseif ($c->dtype === DataType::F64) {
                    hash_update($h, is_nan($v) ? pack('P', 0x7FF8000000000001) : pack('e', $v));
                } elseif ($c->dtype === DataType::BOOL) {
                    hash_update($h, $v ? "\x01" : "\x00");
                } else {
                    hash_update($h, pack('V', strlen($v)) . $v);
                }
            }
            $ty = $c->dtype === DataType::I64 ? 'i64' : ($c->dtype === DataType::F64 ? 'f64'
                : ($c->dtype === DataType::BOOL ? 'bool' : 'str'));
            $out[] = "{$c->name} $ty $nulls " . hash_final($h);
        }
        return implode(';', $out);
    }

    private static function utf8chr(int $cp): string
    {
        if ($cp < 0x80) return chr($cp);
        if ($cp < 0x800) return chr(0xC0 | ($cp >> 6)) . chr(0x80 | ($cp & 0x3F));
        if ($cp < 0x10000) return chr(0xE0 | ($cp >> 12)) . chr(0x80 | (($cp >> 6) & 0x3F)) . chr(0x80 | ($cp & 0x3F));
        return chr(0xF0 | ($cp >> 18)) . chr(0x80 | (($cp >> 12) & 0x3F)) . chr(0x80 | (($cp >> 6) & 0x3F)) . chr(0x80 | ($cp & 0x3F));
    }

    private static function unescapeName(string $s): string
    {
        return preg_replace_callback('/\\\\(\\\\|x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8})/', function ($m) {
            return $m[1] === '\\' ? '\\' : self::utf8chr((int)hexdec(substr($m[1], 1)));
        }, $s);
    }

    /** file name => digest text, from an expected.txt */
    private static function expectedDigests(string $file): array
    {
        $res = [];
        $cur = '';
        foreach (explode("\n", str_replace("\r\n", "\n", file_get_contents($file))) as $l) {
            if ($l === '' || $l[0] === '#') continue;
            if (strncmp($l, '== ', 3) === 0) {
                $cur = preg_split('/\s+/', $l)[1];
                $res[$cur] = '';
            } elseif (strncmp($l, 'rows ', 5) === 0) {
                $res[$cur] = $l;
            } else {
                $f = preg_split('/\s+/', $l);
                $res[$cur] .= ';' . self::unescapeName($f[0]) . " {$f[1]} {$f[2]} {$f[3]}";
            }
        }
        return $res;
    }

    private static function readTsv(string $file): array
    {
        $lines = array_values(array_filter(explode("\n", str_replace("\r\n", "\n", file_get_contents($file))), fn($l) => $l !== ''));
        $head = explode("\t", $lines[0]);
        $rows = [];
        foreach (array_slice($lines, 1) as $l) {
            $f = explode("\t", $l);
            $m = [];
            foreach ($head as $i => $h) $m[$h] = $f[$i] ?? '';
            $rows[] = $m;
        }
        return $rows;
    }

    /** [ok, digest-or-error-message] */
    private static function attempt(string $file): array
    {
        try {
            return [true, self::digest(FileFormat::readFile($file))];
        } catch (\Throwable $e) {
            return [false, $e->getMessage()];
        }
    }

    // S1a / S4 (manifest rows)
    public function testManifestRows(): void
    {
        $digests = [];
        foreach (self::readTsv(self::conf2() . '/digests.tsv') as $r) $digests[$r['id']] = $r['digest'];
        $checked = 0;
        foreach (self::readTsv(self::conf2() . '/manifest.tsv') as $row) {
            $ideal = $row['sdk'];
            if ($ideal === 'na') continue;
            [$ok, $got] = self::attempt(self::conf2() . '/' . $row['fixture']);
            if (in_array('sdk', explode(',', $row['known_fail']), true)) {
                if (!$ok && $ideal === 'refuse') $this->fail("{$row['fixture']}: known_fail sdk now refuses (XPASS), remove the entry");
                continue;
            }
            if ($ideal === 'ok') {
                $this->assertTrue($ok, "{$row['fixture']}: expected to decode, got: $got");
                $this->assertSame($digests[$row['digest']], $got, $row['fixture']);
            } elseif ($ideal === 'refuse') {
                $this->assertFalse($ok, "{$row['fixture']}: must refuse loudly");
            } elseif ($ideal === 'either') {
                if ($ok) $this->assertSame($digests[$row['digest']], $got, $row['fixture']);
            } else {
                $this->fail("bad sdk expectation $ideal");
            }
            $checked++;
        }
        $this->assertGreaterThanOrEqual(28, $checked);
    }

    // S1b
    public function testCanonicalFixtureDigests(): void
    {
        $n = 0;
        foreach ([self::canon() . '/expected.txt', self::canon() . '/sdk/expected.txt'] as $exp) {
            foreach (self::expectedDigests($exp) as $file => $want) {
                [$ok, $got] = self::attempt(dirname($exp) . '/' . $file);
                $this->assertTrue($ok, "$file: $got");
                $this->assertSame($want, $got, $file);
                $n++;
            }
        }
        $this->assertGreaterThanOrEqual(11, $n);
    }

    // S4
    public function testRefusalFixturesRaise(): void
    {
        $files = glob(self::canon() . '/refusals/*.kore');
        $this->assertGreaterThanOrEqual(6, count($files));
        foreach ($files as $f) {
            [$ok, $got] = self::attempt($f);
            $this->assertFalse($ok, basename($f) . ' must refuse (decoded: ' . substr($got, 0, 80) . ')');
        }
    }

    private static function stdBlock(): DataBlock
    {
        $b = new DataBlock();
        $b->addColumn('i', DataType::I64, [0, 1, null, -1, (2 ** 53) + 1, PHP_INT_MAX, PHP_INT_MIN]);
        $b->addColumn('f', DataType::F64, [1.5, null, -0.0, 3.141592653589793, 1e300, -2.5e-300, null]);
        $b->addColumn('b', DataType::BOOL, [true, false, null, true, false, true, null]);
        $b->addColumn('s', DataType::STR, ['', 'a', null, "h\u{e9}llo \u{20ac}", "\u{65e5}\u{672c}\u{8a9e}", "line\nbreak", 'x']);
        return $b;
    }

    private function assertStd(DataBlock $r): void
    {
        $want = self::stdBlock();
        $this->assertSame(7, $r->numRows);
        $this->assertSame(array_map(fn($c) => $c->name, $want->columns), array_map(fn($c) => $c->name, $r->columns));
        $this->assertSame(array_map(fn($c) => $c->dtype, $want->columns), array_map(fn($c) => $c->dtype, $r->columns));
        foreach ($want->columns as $ci => $w) {
            $g = $r->columns[$ci];
            foreach ($w->data as $i => $v) {
                if (is_float($v)) {
                    $this->assertTrue(is_float($g->data[$i]) && pack('e', $g->data[$i]) === pack('e', $v), "{$w->name}[$i]");
                } else {
                    $this->assertSame($v, $g->data[$i], "{$w->name}[$i]");
                }
            }
        }
        $this->assertSame(self::digest($want), self::digest($r));
    }

    // S2 + S3 (SDK writes)
    public function testWriteIsCanonicalAndRoundTrips(): void
    {
        $p = tempnam(sys_get_temp_dir(), 'kore_canon_');
        try {
            FileFormat::writeFile($p, self::stdBlock());
            $raw = file_get_contents($p);
            $head = substr($raw, 0, 400);
            $this->assertSame('KORE2 offset=', substr($head, 0, 13), 'canonical envelope expected');
            $this->assertStringContainsString("# Layout: kore-3\n", $head);
            $this->assertStd(FileFormat::readFile($p));
            $out = getenv('KORE_SDK_OUT_DIR');
            if ($out !== false && $out !== '') copy($p, $out . '/php_written.kore');
        } finally {
            if (file_exists($p)) unlink($p);
        }
    }

    // S3 (Python writes)
    public function testReadsFileWrittenByPython(): void
    {
        $this->assertStd(FileFormat::readFile(self::canon() . '/sdk/py_written.kore'));
    }

    // S4: damaged copies of an SDK-written file are refused
    public function testDamagedSdkFileRefused(): void
    {
        $p = tempnam(sys_get_temp_dir(), 'kore_canon_');
        try {
            FileFormat::writeFile($p, self::stdBlock());
            $raw = file_get_contents($p);
            file_put_contents($p, substr($raw, 0, strlen($raw) - 9));
            try {
                FileFormat::readFile($p);
                $this->fail('truncated file must be refused');
            } catch (\RuntimeException $e) {
                $this->assertStringContainsString('cannot read', $e->getMessage());
            }
            $bad = $raw;
            $bad[strlen($bad) - 3] = chr(ord($bad[strlen($bad) - 3]) ^ 0xFF);
            file_put_contents($p, $bad);
            try {
                FileFormat::readFile($p);
                $this->fail('corrupted file must be refused');
            } catch (\RuntimeException $e) {
                $this->assertStringContainsString('cannot read', $e->getMessage());
            }
        } finally {
            if (file_exists($p)) unlink($p);
        }
    }

    // S5
    public function testUnsupportedTypesStillRaiseAndCreateNoFile(): void
    {
        $p = sys_get_temp_dir() . '/kore_canon_unsupported_' . uniqid() . '.kore';
        $b = new DataBlock();
        $b->addColumn('weird_col', DataType::ARRAY, [1, 2]);
        try {
            FileFormat::writeFile($p, $b);
            $this->fail('ARRAY column must raise');
        } catch (\RuntimeException $e) {
            $this->assertStringContainsString('weird_col', $e->getMessage());
        }
        $this->assertFileDoesNotExist($p);
    }
}
