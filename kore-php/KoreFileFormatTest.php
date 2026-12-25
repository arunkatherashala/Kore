<?php

namespace Kore\Tests;

use PHPUnit\Framework\TestCase;
use Kore\DataType;
use Kore\Compression;
use Kore\ColumnStats;
use Kore\Column;
use Kore\DataBlock;
use Kore\VersionSnapshot;
use Kore\PartitionSpec;
use Kore\DeleteVector;
use Kore\FileFormat;

class DataTypesTest extends TestCase
{
    public function testDataTypeConstants(): void
    {
        $this->assertEquals(1, DataType::I64);
        $this->assertEquals(2, DataType::F64);
        $this->assertEquals(3, DataType::BOOL);
        $this->assertEquals(4, DataType::STR);
        $this->assertEquals(5, DataType::STR_DICT);
        $this->assertEquals(6, DataType::ARRAY);
        $this->assertEquals(7, DataType::STRUCT);
    }

    public function testCompressionConstants(): void
    {
        $this->assertEquals(0, Compression::RAW);
        $this->assertEquals(1, Compression::RLE);
        $this->assertEquals(2, Compression::DELTA);
        $this->assertEquals(3, Compression::DICT);
        $this->assertEquals(4, Compression::NAN_RAW);
        $this->assertEquals(5, Compression::DEFLATE);
        $this->assertEquals(6, Compression::ZSTD);
    }
}

class DataBlockTest extends TestCase
{
    public function testCreateEmptyDataBlock(): void
    {
        $block = new DataBlock();

        $this->assertEquals(0, $block->numRows);
        $this->assertEquals(0, $block->getNumColumns());
        $this->assertEmpty($block->columns);
    }

    public function testAddSingleColumn(): void
    {
        $block = new DataBlock();
        $data = [1, 2, 3, 4, 5];
        $block->addColumn('numbers', DataType::I64, $data);

        $this->assertEquals(5, $block->numRows);
        $this->assertEquals(1, $block->getNumColumns());
        $this->assertNotNull($block->getColumn('numbers'));
    }

    public function testAddMultipleColumns(): void
    {
        $block = new DataBlock();
        $block->addColumn('numbers', DataType::I64, [1, 2, 3]);
        $block->addColumn('names', DataType::STR, ['a', 'b', 'c']);

        $this->assertEquals(3, $block->numRows);
        $this->assertEquals(2, $block->getNumColumns());
    }

    public function testAddColumnWithMismatchedRowsThrows(): void
    {
        $block = new DataBlock();
        $block->addColumn('numbers', DataType::I64, [1, 2, 3]);

        $this->expectException(\InvalidArgumentException::class);
        $this->expectExceptionMessage('has 2 rows, expected 3');

        $block->addColumn('names', DataType::STR, ['a', 'b']);
    }

    public function testGetColumnByName(): void
    {
        $block = new DataBlock();
        $data = [10, 20, 30];
        $block->addColumn('test', DataType::I64, $data);

        $col = $block->getColumn('test');
        $this->assertNotNull($col);
        $this->assertEquals('test', $col->name);
        $this->assertEquals(DataType::I64, $col->dtype);
        $this->assertEquals($data, $col->data);
    }

    public function testGetNonexistentColumnReturnsNull(): void
    {
        $block = new DataBlock();
        $block->addColumn('test', DataType::I64, [1, 2, 3]);

        $col = $block->getColumn('nonexistent');
        $this->assertNull($col);
    }

    public function testDataBlockToArray(): void
    {
        $block = new DataBlock();
        $block->addColumn('numbers', DataType::I64, [1, 2]);

        $arr = $block->toArray();
        $this->assertEquals(2, $arr['num_rows']);
        $this->assertEquals(1, $arr['num_columns']);
        $this->assertEquals('numbers', $arr['columns'][0]['name']);
    }
}

class ColumnStatsTest extends TestCase
{
    public function testCreateColumnStats(): void
    {
        $stats = new ColumnStats(
            minValue: 1,
            maxValue: 100,
            nullCount: 0,
            cardinality: 50,
            crc32: 0xdeadbeef
        );

        $this->assertEquals(1, $stats->minValue);
        $this->assertEquals(100, $stats->maxValue);
        $this->assertEquals(0, $stats->nullCount);
        $this->assertEquals(50, $stats->cardinality);
        $this->assertEquals(0xdeadbeef, $stats->crc32);
    }

    public function testColumnStatsToArray(): void
    {
        $stats = new ColumnStats(
            minValue: 5,
            maxValue: 95,
            cardinality: 20
        );

        $arr = $stats->toArray();
        $this->assertEquals(5, $arr['min_value']);
        $this->assertEquals(95, $arr['max_value']);
        $this->assertEquals(20, $arr['cardinality']);
    }
}

class ColumnTest extends TestCase
{
    public function testCreateColumn(): void
    {
        $data = [1, 2, 3];
        $col = new Column('test', DataType::I64, $data);

        $this->assertEquals('test', $col->name);
        $this->assertEquals(DataType::I64, $col->dtype);
        $this->assertEquals($data, $col->data);
        $this->assertNull($col->stats);
    }

    public function testColumnWithStats(): void
    {
        $stats = new ColumnStats(minValue: 1, maxValue: 3);
        $col = new Column('test', DataType::I64, [1, 2, 3], $stats);

        $this->assertEquals($stats, $col->stats);
    }

    public function testColumnToArray(): void
    {
        $col = new Column('test', DataType::I64, [1, 2]);

        $arr = $col->toArray();
        $this->assertEquals('test', $arr['name']);
        $this->assertEquals(DataType::I64, $arr['type']);
        $this->assertEquals([1, 2], $arr['data']);
    }
}

class VersionSnapshotTest extends TestCase
{
    public function testCreateVersionSnapshot(): void
    {
        $version = new VersionSnapshot(
            versionId: 1,
            timestamp: 1234567890,
            blockOffset: 100,
            rowCount: 1000
        );

        $this->assertEquals(1, $version->versionId);
        $this->assertEquals(1234567890, $version->timestamp);
        $this->assertEquals(100, $version->blockOffset);
        $this->assertEquals(1000, $version->rowCount);
        $this->assertNull($version->prevVersion);
    }

    public function testCreateVersionSnapshotWithPrevious(): void
    {
        $version = new VersionSnapshot(
            versionId: 2,
            timestamp: 1234567900,
            blockOffset: 200,
            rowCount: 2000,
            prevVersion: 1
        );

        $this->assertEquals(2, $version->versionId);
        $this->assertEquals(1, $version->prevVersion);
    }
}

class PartitionSpecTest extends TestCase
{
    public function testCreatePartitionSpec(): void
    {
        $spec = new PartitionSpec(
            specId: 1,
            columns: [0, 1],
            transforms: ['year', 'month']
        );

        $this->assertEquals(1, $spec->specId);
        $this->assertEquals([0, 1], $spec->columns);
        $this->assertEquals(['year', 'month'], $spec->transforms);
    }
}

class DeleteVectorTest extends TestCase
{
    public function testCreateDeleteVector(): void
    {
        $bitmap = "\xff\x00";
        $dv = new DeleteVector($bitmap, 8, 1234567890);

        $this->assertEquals($bitmap, $dv->bitmap);
        $this->assertEquals(8, $dv->cardinality);
        $this->assertEquals(1234567890, $dv->timestamp);
    }
}

class WriteFileTest extends TestCase
{
    public function testWriteFileProducesBinaryKoreNotJson(): void
    {
        $block = new DataBlock();
        $block->addColumn('numbers', DataType::I64, [1, 2, 3]);

        $tmpFile = tempnam(sys_get_temp_dir(), 'kore_test_');
        try {
            FileFormat::writeFile($tmpFile, $block);

            $this->assertFileExists($tmpFile);
            $this->assertSame('KORE', substr(file_get_contents($tmpFile), 0, 4));
            $back = FileFormat::readFile($tmpFile);
            $this->assertSame([1, 2, 3], $back->getColumn('numbers')->data);
        } finally {
            if (file_exists($tmpFile)) {
                unlink($tmpFile);
            }
        }
    }
}

class PhaseThreeTest extends TestCase
{
    public function testUnsupportedApisSayNotSupportedNotPending(): void
    {
        $calls = [
            fn () => FileFormat::readAtVersion('d', 1),
            fn () => FileFormat::encryptAes256('password', 'data'),
            fn () => FileFormat::decryptAes256('password', 'data'),
            fn () => FileFormat::getColumnStats('', 'column_name'),
            fn () => FileFormat::getBloomFilter('', 'column_name'),
        ];
        foreach ($calls as $call) {
            try {
                $call();
                $this->fail('expected RuntimeException');
            } catch (\RuntimeException $e) {
                $this->assertStringContainsString('not supported', $e->getMessage());
                $this->assertStringNotContainsStringIgnoringCase('pending', $e->getMessage());
            }
        }
    }
}

/**
 * Exit tests X1-X3 (docs/reviews/PR_SDK_LOUD_FAILURE.md).
 * UNVERIFIED: written without a PHP toolchain; not run.
 * Validation tests fail before touching the native library.
 */
class LoudFailureTest extends TestCase
{
    /** @dataProvider unsupportedTypes */
    public function testUnsupportedColumnThrowsNamingColumnAndType(int $dtype, string $typeName, array $data): void
    {
        $block = new DataBlock();
        $block->addColumn('my_col', $dtype, $data);
        $path = sys_get_temp_dir() . '/kore_php_loud_' . uniqid() . '.kore';
        try {
            FileFormat::writeFile($path, $block);
            $this->fail('expected RuntimeException (column silently dropped)');
        } catch (\RuntimeException $e) {
            $this->assertStringContainsString('my_col', $e->getMessage());
            $this->assertStringContainsString($typeName, $e->getMessage());
        }
        $this->assertFileDoesNotExist($path);
    }

    public static function unsupportedTypes(): array
    {
        return [
            'array' => [DataType::ARRAY, 'ARRAY', [[1], [2]]],
            'struct' => [DataType::STRUCT, 'STRUCT', [[], []]],
            'dict' => [DataType::STR_DICT, 'STR_DICT', ['a', 'a']],
        ];
    }

    public function testEmptyNumericColumnThrows(): void
    {
        $block = new DataBlock();
        $block->addColumn('empty_col', DataType::F64, []);
        $this->expectException(\RuntimeException::class);
        $this->expectExceptionMessage('empty_col');
        FileFormat::writeFile(sys_get_temp_dir() . '/kore_php_empty.kore', $block);
    }

    public function testNonNumericValueInF64ColumnThrows(): void
    {
        $block = new DataBlock();
        $block->addColumn('c', DataType::F64, [1.5, 'x']);
        $this->expectException(\RuntimeException::class);
        $this->expectExceptionMessage("'c'");
        FileFormat::writeFile(sys_get_temp_dir() . '/kore_php_nonnum.kore', $block);
    }
}

/**
 * Typed-column tests T1-T4 (docs/reviews/PR_SDK_CI.md), mirroring kore-ruby R1-R4.
 * UNVERIFIED until the SDK CI job has run them.
 */
class TypedColumnsTest extends TestCase
{
    private function tmp(): string
    {
        return sys_get_temp_dir() . '/kore_php_typed_' . uniqid() . '.kore';
    }

    public function testT1RoundTripAllTypesWithNulls(): void
    {
        $b = new DataBlock();
        $b->addColumn('i', DataType::I64, [1, null, 3]);
        $b->addColumn('f', DataType::F64, [1.5, 2.5, null]);
        $b->addColumn('b', DataType::BOOL, [true, false, null]);
        $b->addColumn('s', DataType::STR, ['a', null, "h\u{e9}llo"]);
        $p = $this->tmp();
        FileFormat::writeFile($p, $b);
        $r = FileFormat::readFile($p);
        $this->assertSame(['i', 'f', 'b', 's'], array_map(fn ($c) => $c->name, $r->columns));
        $this->assertSame([DataType::I64, DataType::F64, DataType::BOOL, DataType::STR],
            array_map(fn ($c) => $c->dtype, $r->columns));
        $this->assertSame([1, null, 3], $r->getColumn('i')->data);
        $this->assertSame([1.5, 2.5, null], $r->getColumn('f')->data);
        $this->assertSame([true, false, null], $r->getColumn('b')->data);
        $this->assertSame(['a', null, "h\u{e9}llo"], $r->getColumn('s')->data);
        unlink($p);
    }

    public function testT2Int64BeyondTwoPow53IsExact(): void
    {
        $vals = [9007199254740993, PHP_INT_MAX, PHP_INT_MIN, 0];
        $b = new DataBlock();
        $b->addColumn('big', DataType::I64, $vals);
        $p = $this->tmp();
        FileFormat::writeFile($p, $b);
        $this->assertSame($vals, FileFormat::readFile($p)->getColumn('big')->data);
        unlink($p);
    }

    public function testT3UnsupportedTypesThrowNamingColumnAndType(): void
    {
        foreach ([DataType::ARRAY => 'ARRAY', DataType::STRUCT => 'STRUCT', DataType::STR_DICT => 'STR_DICT'] as $t => $tn) {
            $b = new DataBlock();
            $b->addColumn('good', DataType::I64, [1, 2]);
            $b->addColumn('weird_col', $t, [1, 2]);
            $p = $this->tmp();
            try {
                FileFormat::writeFile($p, $b);
                $this->fail("expected an error for $tn");
            } catch (\RuntimeException $e) {
                $this->assertStringContainsString('weird_col', $e->getMessage());
                $this->assertStringContainsString($tn, $e->getMessage());
            }
            $this->assertFileDoesNotExist($p);
        }
    }

    public function testT4UnknownDtypeAndMismatchedDataThrow(): void
    {
        $cases = [['c1', 99, [1]], ['c2', DataType::I64, ['x']], ['c3', DataType::I64, [2 ** 64]]];
        foreach ($cases as [$name, $t, $data]) {
            $b = new DataBlock();
            $b->addColumn($name, $t, $data);
            $p = $this->tmp();
            try {
                FileFormat::writeFile($p, $b);
                $this->fail("expected an error for $name");
            } catch (\RuntimeException $e) {
                $this->assertStringContainsString($name, $e->getMessage());
            }
            $this->assertFileDoesNotExist($p);
        }
    }
}
