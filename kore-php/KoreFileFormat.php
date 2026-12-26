<?php

/**
 * KORE File Format PHP Extension
 * ==============================
 *
 * PHP bindings to the KORE columnar format via ext-ffi.
 *
 * Features:
 *   - Read/write KORE v2 binary files
 *   - Target set of 11 ACID features (not all implemented; see README)
 *   - Native PHP arrays and objects
 *   - Type-safe API
 *
 * Example:
 *   $kore = new Kore\FileFormat();
 *   $block = new Kore\DataBlock();
 *   $block->addColumn('numbers', Kore\DataType::I64, [1, 2, 3, 4, 5]);
 *   $block->addColumn('names', Kore\DataType::STR, ['a', 'b', 'c', 'd', 'e']);
 *   $kore->writeFile('/tmp/data.kore', $block);
 *
 * Requirements:
 *   - PHP 7.4+ (for typed properties)
 *   - PHP FFI extension enabled (php.ini: ffi.enable = "preloaded")
 */

namespace Kore;

// ─────────────────────────────────────────────────────────────────────────────
// DATA TYPES & ENUMS
// ─────────────────────────────────────────────────────────────────────────────

/**
 * KORE column data types (must match Rust DType enum).
 */
abstract class DataType
{
    public const I64 = 1;          // 64-bit signed integer
    public const F64 = 2;          // 64-bit floating point
    public const BOOL = 3;         // Boolean
    public const STR = 4;          // UTF-8 string
    public const STR_DICT = 5;     // Dictionary-encoded string
    public const ARRAY = 6;        // Nested array
    public const STRUCT = 7;       // Nested struct
}

/**
 * KORE compression codecs (must match Rust Compression enum).
 */
abstract class Compression
{
    public const RAW = 0;          // No compression
    public const RLE = 1;          // Run-length encoding
    public const DELTA = 2;        // Delta encoding
    public const DICT = 3;         // Dictionary encoding
    public const NAN_RAW = 4;      // Special NaN handling
    public const DEFLATE = 5;      // Deflate/LZ4
    public const ZSTD = 6;         // ZSTD compression
}

// ─────────────────────────────────────────────────────────────────────────────
// CORE CLASSES
// ─────────────────────────────────────────────────────────────────────────────

/**
 * Column statistics for predicate pushdown.
 */
class ColumnStats
{
    public ?int $minValue = null;
    public ?int $maxValue = null;
    public ?float $minValueF = null;
    public ?float $maxValueF = null;
    public int $nullCount = 0;
    public int $cardinality = 0;
    public int $crc32 = 0;

    public function __construct(
        ?int $minValue = null,
        ?int $maxValue = null,
        ?float $minValueF = null,
        ?float $maxValueF = null,
        int $nullCount = 0,
        int $cardinality = 0,
        int $crc32 = 0
    ) {
        $this->minValue = $minValue;
        $this->maxValue = $maxValue;
        $this->minValueF = $minValueF;
        $this->maxValueF = $maxValueF;
        $this->nullCount = $nullCount;
        $this->cardinality = $cardinality;
        $this->crc32 = $crc32;
    }

    public function toArray(): array
    {
        return [
            'min_value' => $this->minValue,
            'max_value' => $this->maxValue,
            'min_value_f' => $this->minValueF,
            'max_value_f' => $this->maxValueF,
            'null_count' => $this->nullCount,
            'cardinality' => $this->cardinality,
            'crc32' => $this->crc32,
        ];
    }
}

/**
 * Single column in a data block.
 */
class Column
{
    public string $name;
    public int $dtype;
    public array $data;
    public ?ColumnStats $stats = null;

    public function __construct(string $name, int $dtype, array $data, ?ColumnStats $stats = null)
    {
        $this->name = $name;
        $this->dtype = $dtype;
        $this->data = $data;
        $this->stats = $stats;
    }

    public function toArray(): array
    {
        return [
            'name' => $this->name,
            'type' => $this->dtype,
            'data' => $this->data,
            'stats' => $this->stats ? $this->stats->toArray() : null,
        ];
    }
}

/**
 * Multi-column data structure.
 */
class DataBlock
{
    public array $columns = [];
    public int $numRows = 0;

    /**
     * Add a column to the data block.
     */
    public function addColumn(string $name, int $dtype, array $data): void
    {
        if ($this->numRows === 0) {
            $this->numRows = count($data);
        } elseif (count($data) !== $this->numRows) {
            throw new \InvalidArgumentException(
                "Column '{$name}' has " . count($data) . " rows, expected {$this->numRows}"
            );
        }

        $this->columns[] = new Column($name, $dtype, $data);
    }

    /**
     * Get column by name.
     */
    public function getColumn(string $name): ?Column
    {
        foreach ($this->columns as $col) {
            if ($col->name === $name) {
                return $col;
            }
        }
        return null;
    }

    /**
     * Get number of columns.
     */
    public function getNumColumns(): int
    {
        return count($this->columns);
    }

    public function toArray(): array
    {
        return [
            'num_rows' => $this->numRows,
            'num_columns' => $this->getNumColumns(),
            'columns' => array_map(fn ($col) => $col->toArray(), $this->columns),
        ];
    }
}

/**
 * MVCC version tracking for time travel.
 */
class VersionSnapshot
{
    public int $versionId;
    public int $timestamp;
    public int $blockOffset;
    public int $rowCount;
    public ?int $prevVersion = null;

    public function __construct(
        int $versionId,
        int $timestamp,
        int $blockOffset,
        int $rowCount,
        ?int $prevVersion = null
    ) {
        $this->versionId = $versionId;
        $this->timestamp = $timestamp;
        $this->blockOffset = $blockOffset;
        $this->rowCount = $rowCount;
        $this->prevVersion = $prevVersion;
    }

    public function toArray(): array
    {
        return [
            'version_id' => $this->versionId,
            'timestamp' => $this->timestamp,
            'block_offset' => $this->blockOffset,
            'row_count' => $this->rowCount,
            'prev_version' => $this->prevVersion,
        ];
    }
}

/**
 * Partition evolution support.
 */
class PartitionSpec
{
    public int $specId;
    public array $columns = [];
    public array $transforms = [];
    public ?int $parentSpecId = null;

    public function __construct(
        int $specId,
        array $columns = [],
        array $transforms = [],
        ?int $parentSpecId = null
    ) {
        $this->specId = $specId;
        $this->columns = $columns;
        $this->transforms = $transforms;
        $this->parentSpecId = $parentSpecId;
    }

    public function toArray(): array
    {
        return [
            'spec_id' => $this->specId,
            'columns' => $this->columns,
            'transforms' => $this->transforms,
            'parent_spec_id' => $this->parentSpecId,
        ];
    }
}

/**
 * Row-level delete bitmap for soft deletes.
 */
class DeleteVector
{
    public string $bitmap;
    public int $cardinality;
    public int $timestamp;

    public function __construct(string $bitmap = '', int $cardinality = 0, int $timestamp = 0)
    {
        $this->bitmap = $bitmap;
        $this->cardinality = $cardinality;
        $this->timestamp = $timestamp;
    }

    public function toArray(): array
    {
        return [
            'bitmap' => bin2hex($this->bitmap),
            'cardinality' => $this->cardinality,
            'timestamp' => $this->timestamp,
        ];
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// FFI BINDINGS
// ─────────────────────────────────────────────────────────────────────────────

/**
 * Main KORE FileFormat API — wired to Rust kore_ffi via PHP FFI.
 */
class FileFormat
{
    private static ?\FFI $ffi = null;

    private static function getFfi(): \FFI
    {
        if (self::$ffi !== null) {
            return self::$ffi;
        }

        $here = __DIR__;
        $candidates = [
            $here . '/../target/release/kore_ffi.dll',      // Windows
            $here . '/../target/release/libkore_ffi.so',    // Linux
            $here . '/../target/release/libkore_ffi.dylib', // macOS
        ];
        $env = getenv('KORE_FFI_PATH');
        if ($env !== false && $env !== '') {
            array_unshift($candidates, $env);
        }
        $dll = null;
        foreach ($candidates as $c) {
            if (file_exists($c)) { $dll = realpath($c); break; }
        }
        if (!$dll) {
            throw new \RuntimeException(
                'kore_ffi not found. Build: cargo build --release -p kore-ffi'
            );
        }

        self::$ffi = \FFI::cdef(<<<EOH
            typedef void KoreBlock;
            uint32_t kore_crc32(const uint8_t* data, size_t len);
            KoreBlock* kore_block_new();
            void       kore_block_free(KoreBlock* block);
            int        kore_block_add_f64(KoreBlock* block, const char* name, const double* data, size_t len);
            int        kore_block_add_i64(KoreBlock* block, const char* name, const int64_t* data, size_t len);
            int        kore_write_file(const char* path, KoreBlock* block);
            KoreBlock* kore_read_file(const char* path);
            uint8_t*   kore_write_table(const KoreBlock* block, uint32_t compat, size_t* out_len);
            KoreBlock* kore_read_table(const uint8_t* data, size_t len, const char* const* names, size_t n_names);
            void       kore_free_bytes(uint8_t* ptr, size_t len);
            uint64_t   kore_block_num_rows(const KoreBlock* block);
            uint32_t   kore_block_num_cols(const KoreBlock* block);
            char*      kore_block_col_name(const KoreBlock* block, size_t idx);
            int64_t    kore_block_get_f64(const KoreBlock* block, const char* col, double* out, uint64_t maxlen);
            int        kore_block_col_type(const KoreBlock* block, size_t idx);
            int64_t    kore_block_get_i64(const KoreBlock* block, const char* col, int64_t* out, uint64_t maxlen);
            void       kore_free_string(char* s);
            const char* kore_last_error(void);
            int        kore_block_add_f64_v(KoreBlock* block, const char* name, const double* data, const uint8_t* validity, uint64_t len);
            int        kore_block_add_i64_v(KoreBlock* block, const char* name, const int64_t* data, const uint8_t* validity, uint64_t len);
            int        kore_block_add_bool_v(KoreBlock* block, const char* name, const uint8_t* data, const uint8_t* validity, uint64_t len);
            int        kore_block_add_str_v(KoreBlock* block, const char* name, const uint32_t* offsets, const uint8_t* bytes, uint64_t bytes_len, const uint8_t* validity, uint64_t len);
            int64_t    kore_block_get_f64_v(const KoreBlock* block, size_t idx, double* out, uint8_t* validity_out, uint64_t maxlen);
            int64_t    kore_block_get_i64_v(const KoreBlock* block, size_t idx, int64_t* out, uint8_t* validity_out, uint64_t maxlen);
            int64_t    kore_block_get_bool_v(const KoreBlock* block, size_t idx, uint8_t* out, uint8_t* validity_out, uint64_t maxlen);
            int64_t    kore_block_str_bytes(const KoreBlock* block, size_t idx);
            int64_t    kore_block_get_str_v(const KoreBlock* block, size_t idx, uint32_t* offsets_out, uint8_t* bytes_out, uint64_t bytes_cap, uint8_t* validity_out);
EOH, $dll);
        return self::$ffi;
    }

    // ─────────────────────────────────────────────────────────────────────
    // HIGH-LEVEL API
    // ─────────────────────────────────────────────────────────────────────

    public static function crc32(string $data): int
    {
        $ffi = self::getFfi();
        $buf = \FFI::new("uint8_t[" . strlen($data) . "]");
        \FFI::memcpy($buf, $data, strlen($data));
        return $ffi->kore_crc32($buf, strlen($data));
    }

    private static function typeName(int $dtype): string
    {
        $names = [1 => 'I64', 2 => 'F64', 3 => 'BOOL', 4 => 'STR', 5 => 'STR_DICT', 6 => 'ARRAY', 7 => 'STRUCT'];
        return $names[$dtype] ?? "unknown($dtype)";
    }

    /** PHP FFI returns a NULL pointer result as PHP null (not CData): treat both as null. */
    private static function isNullPtr($p): bool
    {
        return $p === null || \FFI::isNull($p);
    }

    private static function lastError(): string
    {
        $p = self::getFfi()->kore_last_error();
        if ($p === null) return 'unknown error';
        // a `const char *` return is already converted to a PHP string by FFI; only CData needs FFI::string
        return is_string($p) ? $p : \FFI::string($p);
    }

    /**
     * Validate one column before anything is written. Throws (naming column and
     * type) on anything that cannot be stored exactly; never drops or coerces.
     * Null values are kept as null rows.
     */
    private static function checkWritable(Column $col): void
    {
        $tn = self::typeName($col->dtype);
        $supported = [DataType::I64, DataType::F64, DataType::BOOL, DataType::STR];
        if (!in_array($col->dtype, $supported, true)) {
            throw new \RuntimeException(
                "column '{$col->name}' has type $tn, which the PHP SDK cannot store "
                . "(supported: I64, F64, BOOL, STR); refusing to drop it"
            );
        }
        if (count($col->data) === 0) {
            throw new \RuntimeException("column '{$col->name}' ($tn): empty columns are not supported");
        }
        foreach ($col->data as $i => $v) {
            if ($v === null) {
                continue;
            }
            if ($col->dtype === DataType::I64 && !is_int($v)) {
                throw new \RuntimeException("column '{$col->name}' (I64) row $i: expected int, got " . gettype($v));
            }
            if ($col->dtype === DataType::F64 && !is_int($v) && !is_float($v)) {
                throw new \RuntimeException("column '{$col->name}' (F64) row $i: expected number, got " . gettype($v));
            }
            if ($col->dtype === DataType::BOOL && !is_bool($v)) {
                throw new \RuntimeException("column '{$col->name}' (BOOL) row $i: expected true/false, got " . gettype($v));
            }
            if ($col->dtype === DataType::STR) {
                if (!is_string($v)) {
                    throw new \RuntimeException("column '{$col->name}' (STR) row $i: expected string, got " . gettype($v));
                }
                if (preg_match('//u', $v) !== 1) {
                    throw new \RuntimeException("column '{$col->name}' (STR) row $i: invalid UTF-8");
                }
            }
        }
    }

    public static function writeFile(string $path, DataBlock $dataBlock): void
    {
        foreach ($dataBlock->columns as $col) {
            self::checkWritable($col);
        }
        $ffi    = self::getFfi();
        $handle = $ffi->kore_block_new();
        if (self::isNullPtr($handle)) throw new \RuntimeException('kore_block_new failed: ' . self::lastError());
        try {
            foreach ($dataBlock->columns as $col) {
                $vals = array_values($col->data);
                $n = count($vals);
                $validity = null;
                foreach ($vals as $i => $v) {
                    if ($v === null) {
                        if ($validity === null) {
                            $validity = \FFI::new("uint8_t[$n]");
                            for ($k = 0; $k < $n; $k++) $validity[$k] = 1;
                        }
                        $validity[$i] = 0;
                    }
                }
                if ($col->dtype === DataType::F64) {
                    $arr = \FFI::new("double[$n]");
                    foreach ($vals as $i => $v) $arr[$i] = $v === null ? 0.0 : (float)$v;
                    $rc = $ffi->kore_block_add_f64_v($handle, $col->name, $arr, $validity, $n);
                } elseif ($col->dtype === DataType::I64) {
                    $arr = \FFI::new("int64_t[$n]");
                    foreach ($vals as $i => $v) $arr[$i] = $v === null ? 0 : $v;
                    $rc = $ffi->kore_block_add_i64_v($handle, $col->name, $arr, $validity, $n);
                } elseif ($col->dtype === DataType::BOOL) {
                    $arr = \FFI::new("uint8_t[$n]");
                    foreach ($vals as $i => $v) $arr[$i] = $v === true ? 1 : 0;
                    $rc = $ffi->kore_block_add_bool_v($handle, $col->name, $arr, $validity, $n);
                } else {
                    $offsets = \FFI::new("uint32_t[" . ($n + 1) . "]");
                    $offsets[0] = 0;
                    $all = '';
                    foreach ($vals as $i => $v) {
                        if ($v !== null) $all .= $v;
                        if (strlen($all) > 0xFFFFFFFF) {
                            throw new \RuntimeException("column '{$col->name}' (STR): exceeds 4 GiB");
                        }
                        $offsets[$i + 1] = strlen($all);
                    }
                    $total = strlen($all);
                    $bytes = null;
                    if ($total > 0) {
                        $bytes = \FFI::new("uint8_t[$total]");
                        \FFI::memcpy($bytes, $all, $total);
                    }
                    $rc = $ffi->kore_block_add_str_v($handle, $col->name, $offsets, $bytes, $total, $validity, $n);
                }
                if ($rc !== 0) {
                    throw new \RuntimeException("adding column '{$col->name}' (" . self::typeName($col->dtype) . ") failed (rc=$rc): " . self::lastError());
                }
            }
            // canonical kore-3 file (KORE2 envelope + kore-store version-3 payload), the Python default writer
            $outLen = \FFI::new('size_t');
            $ptr = $ffi->kore_write_table($handle, 0, \FFI::addr($outLen));
            if (self::isNullPtr($ptr)) throw new \RuntimeException('kore_write_table failed: ' . self::lastError());
            $size = (int)$outLen->cdata;
            try {
                $bytes = \FFI::string($ptr, $size);
            } finally {
                $ffi->kore_free_bytes($ptr, $size);
            }
            if (file_put_contents($path, $bytes) !== $size) {
                throw new \RuntimeException("cannot write $path");
            }
        } finally {
            $ffi->kore_block_free($handle);
        }
    }

    /**
     * Read a KORE file. I64, F64, BOOL and STR columns are readable, null rows come back as null;
     * any other column type throws instead of being skipped or converted lossily.
     */
    public static function readFile(string $path): DataBlock
    {
        $ffi    = self::getFfi();
        // The canonical reader decodes envelope + kore-3 (all transforms), raw kore-3 payloads and the
        // older native containers; every damaged or foreign file is an error, never partial data.
        $fileBytes = file_get_contents($path);
        if ($fileBytes === false) throw new \RuntimeException("cannot read $path");
        $fileLen = strlen($fileBytes);
        if ($fileLen === 0) throw new \RuntimeException("kore: cannot read $path: empty file");
        $fileBuf = \FFI::new("uint8_t[$fileLen]");
        \FFI::memcpy($fileBuf, $fileBytes, $fileLen);
        unset($fileBytes);
        $handle = $ffi->kore_read_table($fileBuf, $fileLen, null, 0);
        if (self::isNullPtr($handle)) throw new \RuntimeException("kore: cannot read $path: " . self::lastError());
        try {
            $nrows = (int)$ffi->kore_block_num_rows($handle);
            $ncols = (int)$ffi->kore_block_num_cols($handle);
            $block = new DataBlock();
            $cap = max($nrows, 1);

            for ($ci = 0; $ci < $ncols; $ci++) {
                $rawName = $ffi->kore_block_col_name($handle, $ci);
                if (self::isNullPtr($rawName)) throw new \RuntimeException("column $ci has no readable name");
                $colName = \FFI::string($rawName);
                $ffi->kore_free_string($rawName);

                $ty = $ffi->kore_block_col_type($handle, $ci); // 0 i64, 1 f64, 2 bool, 3 str, 4 str-dict
                $valid = \FFI::new("uint8_t[$cap]");
                $data = [];
                if ($ty === 0) {
                    $buf = \FFI::new("int64_t[$cap]");
                    $n = $ffi->kore_block_get_i64_v($handle, $ci, $buf, $valid, $nrows);
                    $dtype = DataType::I64;
                    for ($i = 0; $i < $n; $i++) $data[] = $buf[$i];
                } elseif ($ty === 1) {
                    $buf = \FFI::new("double[$cap]");
                    $n = $ffi->kore_block_get_f64_v($handle, $ci, $buf, $valid, $nrows);
                    $dtype = DataType::F64;
                    for ($i = 0; $i < $n; $i++) $data[] = $buf[$i];
                } elseif ($ty === 2) {
                    $buf = \FFI::new("uint8_t[$cap]");
                    $n = $ffi->kore_block_get_bool_v($handle, $ci, $buf, $valid, $nrows);
                    $dtype = DataType::BOOL;
                    for ($i = 0; $i < $n; $i++) $data[] = $buf[$i] !== 0;
                } elseif ($ty === 3 || $ty === 4) {
                    $total = $ffi->kore_block_str_bytes($handle, $ci);
                    if ($total < 0) throw new \RuntimeException("reading column '$colName' failed: " . self::lastError());
                    $offs = \FFI::new("uint32_t[" . ($nrows + 1) . "]");
                    $bytes = \FFI::new("uint8_t[" . max($total, 1) . "]");
                    $n = $ffi->kore_block_get_str_v($handle, $ci, $offs, $bytes, $total, $valid);
                    $dtype = DataType::STR;
                    $all = $total > 0 ? \FFI::string($bytes, $total) : '';
                    for ($i = 0; $i < $n; $i++) {
                        $data[] = substr($all, $offs[$i], $offs[$i + 1] - $offs[$i]);
                    }
                } else {
                    throw new \RuntimeException(
                        "column '$colName' has unknown native type code $ty; refusing to return lossy data"
                    );
                }
                if ($n < 0) {
                    throw new \RuntimeException("reading column '$colName' failed: " . self::lastError());
                }
                for ($i = 0; $i < $n; $i++) {
                    if ($valid[$i] === 0) $data[$i] = null;
                }
                $block->columns[] = new Column($colName, $dtype, $data);
                $block->numRows = $nrows;
            }
            return $block;
        } finally {
            $ffi->kore_block_free($handle);
        }
    }

    private static function unsupported(string $name): \RuntimeException
    {
        return new \RuntimeException(
            "$name is not supported by the PHP SDK (it is not bound to the native library yet)"
        );
    }

    public static function readAtVersion(string $data, int $timestamp): DataBlock
    {
        throw self::unsupported('readAtVersion');
    }

    public static function encryptAes256(string $password, string $data): string
    {
        throw self::unsupported('encryptAes256');
    }

    public static function decryptAes256(string $password, string $encryptedData): string
    {
        throw self::unsupported('decryptAes256');
    }

    /**
     * Get statistics for a column.
     */
    public static function getColumnStats(string $data, string $columnName): ColumnStats
    {
        throw self::unsupported('getColumnStats');
    }

    /**
     * Get Bloom filter for a column.
     */
    public static function getBloomFilter(string $data, string $columnName): string
    {
        throw self::unsupported('getBloomFilter');
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// VERSION
// ─────────────────────────────────────────────────────────────────────────────

const VERSION = '2.0.0';
