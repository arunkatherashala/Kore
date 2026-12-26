// Package kore provides Go bindings to the KORE columnar format via C FFI.
//
// This module uses CGo to call the Rust kore-ffi C library.
//
// Features:
//   - Read/write KORE v2 binary files
//   - Target set of 11 ACID features (not all implemented; see README): CRC32, stats, ZSTD, nested types, Bloom filters,
//     AES-256-GCM encryption, schema evolution, append writes, MVCC/time travel,
//     partition evolution, row-level deletes
//   - Zero-copy mmap reads via Rust
//   - Automatic codec selection (RAW → LZ4 vs ZSTD)
//
// Example:
//   package main
//
//   import (
//       "fmt"
//       "log"
//       kore "github.com/arunkatherashala/kore/kore-go"
//   )
//
//   func main() {
//       // Create data block
//       block := kore.NewDataBlock()
//       block.AddColumn("numbers", kore.I64, []int64{1, 2, 3, 4, 5})
//       block.AddColumn("names", kore.STR, []string{"a", "b", "c", "d", "e"})
//
//       // Write file
//       if err := kore.WriteFile("/tmp/data.kore", block); err != nil {
//           log.Fatal(err)
//       }
//
//       // Read file
//       restored, err := kore.ReadFile("/tmp/data.kore")
//       if err != nil {
//           log.Fatal(err)
//       }
//
//       fmt.Printf("Rows: %d, Cols: %d\n", restored.NumRows, restored.NumColumns)
//   }
package kore

/*
#cgo LDFLAGS: -lkore_ffi
#include <stdint.h>
#include <stdlib.h>

typedef void* KoreBlock;

extern uint32_t kore_crc32(const uint8_t* data, size_t len);
extern int      kore_write_file(const char* path, KoreBlock block);
extern KoreBlock kore_read_file(const char* path);
extern uint8_t* kore_write_table(KoreBlock block, uint32_t compat, size_t* out_len);
extern KoreBlock kore_read_table(const uint8_t* data, size_t len, const char* const* names, size_t n_names);
extern void     kore_free_bytes(uint8_t* ptr, size_t len);
extern KoreBlock kore_block_new();
extern void     kore_block_free(KoreBlock block);
extern int      kore_block_add_f64(KoreBlock block, const char* name, const double* data, size_t len);
extern int      kore_block_add_i64(KoreBlock block, const char* name, const int64_t* data, size_t len);
extern uint64_t kore_block_num_rows(KoreBlock block);
extern uint32_t kore_block_num_cols(KoreBlock block);
extern char*    kore_block_col_name(KoreBlock block, size_t idx);
extern int64_t  kore_block_get_f64(KoreBlock block, const char* col, double* out, uint64_t maxlen);
extern int      kore_block_col_type(KoreBlock block, size_t idx);
extern int64_t  kore_block_get_i64(KoreBlock block, const char* col, int64_t* out, uint64_t maxlen);
extern void     kore_free_string(char* s);
extern const char* kore_last_error(void);
extern int      kore_block_add_f64_v(KoreBlock block, const char* name, const double* data, const uint8_t* validity, uint64_t len);
extern int      kore_block_add_i64_v(KoreBlock block, const char* name, const int64_t* data, const uint8_t* validity, uint64_t len);
extern int      kore_block_add_bool_v(KoreBlock block, const char* name, const uint8_t* data, const uint8_t* validity, uint64_t len);
extern int      kore_block_add_str_v(KoreBlock block, const char* name, const uint32_t* offsets, const uint8_t* bytes, uint64_t bytes_len, const uint8_t* validity, uint64_t len);
extern int64_t  kore_block_get_f64_v(KoreBlock block, size_t idx, double* out, uint8_t* validity_out, uint64_t maxlen);
extern int64_t  kore_block_get_i64_v(KoreBlock block, size_t idx, int64_t* out, uint8_t* validity_out, uint64_t maxlen);
extern int64_t  kore_block_get_bool_v(KoreBlock block, size_t idx, uint8_t* out, uint8_t* validity_out, uint64_t maxlen);
extern int64_t  kore_block_str_bytes(KoreBlock block, size_t idx);
extern int64_t  kore_block_get_str_v(KoreBlock block, size_t idx, uint32_t* offsets_out, uint8_t* bytes_out, uint64_t bytes_cap, uint8_t* validity_out);
*/
import "C"

import (
	"fmt"
	"os"
	"unicode/utf8"
	"unsafe"
)

// ─────────────────────────────────────────────────────────────────────────────
// DATA TYPES & ENUMS
// ─────────────────────────────────────────────────────────────────────────────

// DataType represents KORE column data types (must match Rust DType enum).
type DataType uint8

const (
	I64     DataType = 1 // 64-bit signed integer
	F64     DataType = 2 // 64-bit floating point
	BOOL    DataType = 3 // Boolean
	STR     DataType = 4 // UTF-8 string
	STR_DICT DataType = 5 // Dictionary-encoded string
	ARRAY   DataType = 6 // Nested array
	STRUCT  DataType = 7 // Nested struct
)

func (dt DataType) String() string {
	switch dt {
	case I64:
		return "I64"
	case F64:
		return "F64"
	case BOOL:
		return "BOOL"
	case STR:
		return "STR"
	case STR_DICT:
		return "STR_DICT"
	case ARRAY:
		return "ARRAY"
	case STRUCT:
		return "STRUCT"
	default:
		return fmt.Sprintf("DataType(%d)", dt)
	}
}

// Compression represents KORE compression codecs (must match Rust Compression enum).
type Compression uint8

const (
	RAW     Compression = 0 // No compression
	RLE     Compression = 1 // Run-length encoding
	DELTA   Compression = 2 // Delta encoding
	DICT    Compression = 3 // Dictionary encoding
	NAN_RAW Compression = 4 // Special NaN handling
	DEFLATE Compression = 5 // Deflate/LZ4
	ZSTD    Compression = 6 // ZSTD compression
)

func (c Compression) String() string {
	switch c {
	case RAW:
		return "RAW"
	case RLE:
		return "RLE"
	case DELTA:
		return "DELTA"
	case DICT:
		return "DICT"
	case NAN_RAW:
		return "NAN_RAW"
	case DEFLATE:
		return "DEFLATE"
	case ZSTD:
		return "ZSTD"
	default:
		return fmt.Sprintf("Compression(%d)", c)
	}
}

// ─────────────────────────────────────────────────────────────────────────────
// CORE TYPES
// ─────────────────────────────────────────────────────────────────────────────

// ColumnStats represents statistics for a column.
type ColumnStats struct {
	MinValue  *float64 `json:"min_value,omitempty"`
	MaxValue  *float64 `json:"max_value,omitempty"`
	NullCount uint64   `json:"null_count"`
	Cardinality uint64 `json:"cardinality"`
	CRC32     uint32   `json:"crc32"`
}

// Column represents a single column in a data block.
type Column struct {
	Name  string        `json:"name"`
	Type  DataType      `json:"type"`
	Data  interface{}   `json:"data"`
	Stats *ColumnStats  `json:"stats,omitempty"`
}

// DataBlock represents a multi-column data structure.
type DataBlock struct {
	Columns    []*Column `json:"columns"`
	NumRows    int64     `json:"num_rows"`
}

// NewDataBlock creates an empty data block.
func NewDataBlock() *DataBlock {
	return &DataBlock{
		Columns: make([]*Column, 0),
		NumRows: 0,
	}
}

// AddColumn adds a column to the data block.
func (db *DataBlock) AddColumn(name string, dtype DataType, data interface{}) error {
	var rowCount int64

	// Determine row count from data
	switch d := data.(type) {
	case []int64:
		rowCount = int64(len(d))
	case []float64:
		rowCount = int64(len(d))
	case []bool:
		rowCount = int64(len(d))
	case []*int64:
		rowCount = int64(len(d))
	case []*float64:
		rowCount = int64(len(d))
	case []string:
		rowCount = int64(len(d))
	case []*bool:
		rowCount = int64(len(d))
	case []*string:
		rowCount = int64(len(d))
	default:
		return fmt.Errorf("unsupported data type: %T", data)
	}

	if db.NumRows == 0 {
		db.NumRows = rowCount
	} else if rowCount != db.NumRows {
		return fmt.Errorf(
			"column %q has %d rows, expected %d",
			name, rowCount, db.NumRows,
		)
	}

	col := &Column{
		Name: name,
		Type: dtype,
		Data: data,
	}
	db.Columns = append(db.Columns, col)
	return nil
}

// GetColumn retrieves a column by name.
func (db *DataBlock) GetColumn(name string) *Column {
	for _, col := range db.Columns {
		if col.Name == name {
			return col
		}
	}
	return nil
}

// NumColumns returns the number of columns.
func (db *DataBlock) NumColumns() int {
	return len(db.Columns)
}

// VersionSnapshot represents MVCC version tracking for time travel.
type VersionSnapshot struct {
	VersionID   uint32 `json:"version_id"`
	Timestamp   uint64 `json:"timestamp"`
	BlockOffset uint64 `json:"block_offset"`
	RowCount    uint64 `json:"row_count"`
	PrevVersion *uint32 `json:"prev_version,omitempty"`
}

// PartitionSpec represents partition evolution support.
type PartitionSpec struct {
	SpecID       uint16    `json:"spec_id"`
	Columns      []uint16  `json:"columns"`
	Transforms   []string  `json:"transforms"`
	ParentSpecID *uint16   `json:"parent_spec_id,omitempty"`
}

// DeleteVector represents row-level delete bitmap for soft deletes.
type DeleteVector struct {
	Bitmap      []byte `json:"bitmap"`
	Cardinality uint32 `json:"cardinality"`
	Timestamp   uint64 `json:"timestamp"`
}

// ─────────────────────────────────────────────────────────────────────────────
// FFI FUNCTIONS
// ─────────────────────────────────────────────────────────────────────────────

// CRC32 computes CRC32 checksum.
func CRC32(data []byte) uint32 {
	if len(data) == 0 {
		return 0
	}
	cData := C.CBytes(data)
	defer C.free(cData)

	result := C.kore_crc32((*C.uint8_t)(cData), C.size_t(len(data)))
	return uint32(result)
}

// lastError returns the native library's last error text.
func lastError() string {
	p := C.kore_last_error()
	if p == nil {
		return "unknown error"
	}
	return C.GoString(p)
}

// packed is one validated column in the layout the native library takes.
type packed struct {
	kind     string // "i64", "f64", "bool", "str"
	i64      []int64
	f64      []float64
	bools    []byte
	offsets  []uint32
	bytes    []byte
	validity []byte // nil when no value is null
	n        int
}

func validityOf(nulls []bool) []byte {
	any := false
	for _, isNull := range nulls {
		if isNull {
			any = true
			break
		}
	}
	if !any {
		return nil
	}
	v := make([]byte, len(nulls))
	for i, isNull := range nulls {
		if !isNull {
			v[i] = 1
		}
	}
	return v
}

// pack validates one column and converts it. It returns an error naming the column and its
// type for anything that cannot be stored exactly; nothing is dropped or coerced.
func pack(col *Column) (*packed, error) {
	var want DataType
	switch col.Type {
	case I64, F64, BOOL, STR:
		want = col.Type
	default:
		return nil, fmt.Errorf("column %q has type %s, which the Go SDK cannot store (supported: I64, F64, BOOL, STR); refusing to drop it",
			col.Name, col.Type)
	}
	mismatch := func() error {
		return fmt.Errorf("column %q declared %s but holds %T", col.Name, col.Type, col.Data)
	}
	empty := func() error {
		return fmt.Errorf("column %q (%s): empty columns are not supported", col.Name, col.Type)
	}
	switch d := col.Data.(type) {
	case []int64:
		if want != I64 {
			return nil, mismatch()
		}
		if len(d) == 0 {
			return nil, empty()
		}
		return &packed{kind: "i64", i64: d, n: len(d)}, nil
	case []float64:
		if want != F64 {
			return nil, mismatch()
		}
		if len(d) == 0 {
			return nil, empty()
		}
		return &packed{kind: "f64", f64: d, n: len(d)}, nil
	case []*int64:
		if want != I64 {
			return nil, mismatch()
		}
		if len(d) == 0 {
			return nil, empty()
		}
		v := make([]int64, len(d))
		nulls := make([]bool, len(d))
		for i, p := range d {
			if p == nil {
				nulls[i] = true
			} else {
				v[i] = *p
			}
		}
		return &packed{kind: "i64", i64: v, validity: validityOf(nulls), n: len(d)}, nil
	case []*float64:
		if want != F64 {
			return nil, mismatch()
		}
		if len(d) == 0 {
			return nil, empty()
		}
		v := make([]float64, len(d))
		nulls := make([]bool, len(d))
		for i, p := range d {
			if p == nil {
				nulls[i] = true
			} else {
				v[i] = *p
			}
		}
		return &packed{kind: "f64", f64: v, validity: validityOf(nulls), n: len(d)}, nil
	case []bool:
		if want != BOOL {
			return nil, mismatch()
		}
		if len(d) == 0 {
			return nil, empty()
		}
		b := make([]byte, len(d))
		for i, v := range d {
			if v {
				b[i] = 1
			}
		}
		return &packed{kind: "bool", bools: b, n: len(d)}, nil
	case []*bool:
		if want != BOOL {
			return nil, mismatch()
		}
		if len(d) == 0 {
			return nil, empty()
		}
		b := make([]byte, len(d))
		nulls := make([]bool, len(d))
		for i, v := range d {
			if v == nil {
				nulls[i] = true
			} else if *v {
				b[i] = 1
			}
		}
		return &packed{kind: "bool", bools: b, validity: validityOf(nulls), n: len(d)}, nil
	case []string:
		if want != STR {
			return nil, mismatch()
		}
		if len(d) == 0 {
			return nil, empty()
		}
		ptrs := make([]*string, len(d))
		for i := range d {
			ptrs[i] = &d[i]
		}
		return packStr(col, ptrs)
	case []*string:
		if want != STR {
			return nil, mismatch()
		}
		if len(d) == 0 {
			return nil, empty()
		}
		return packStr(col, d)
	default:
		return nil, fmt.Errorf("column %q has type %s (%T), which the Go SDK cannot store (supported: []int64, []float64, []*int64, []*float64, []bool, []*bool, []string, []*string); refusing to drop it",
			col.Name, col.Type, col.Data)
	}
}

func packStr(col *Column, d []*string) (*packed, error) {
	offsets := make([]uint32, len(d)+1)
	nulls := make([]bool, len(d))
	var bytes []byte
	for i, v := range d {
		if v == nil {
			nulls[i] = true
		} else {
			if !utf8.ValidString(*v) {
				return nil, fmt.Errorf("column %q (STR) row %d: invalid UTF-8", col.Name, i)
			}
			bytes = append(bytes, *v...)
		}
		if uint64(len(bytes)) > 0xFFFFFFFF {
			return nil, fmt.Errorf("column %q (STR): exceeds 4 GiB", col.Name)
		}
		offsets[i+1] = uint32(len(bytes))
	}
	return &packed{kind: "str", offsets: offsets, bytes: bytes, validity: validityOf(nulls), n: len(d)}, nil
}

func validityPtr(v []byte) *C.uint8_t {
	if v == nil {
		return nil
	}
	return (*C.uint8_t)(unsafe.Pointer(&v[0]))
}

// WriteFile writes a DataBlock to KORE binary file via CGo kore-ffi.
//
// Storable columns: []int64 (I64), []float64 (F64), []bool or []*bool (BOOL), []string or
// []*string (STR); a nil pointer is a null row. It never drops data: any other column, or an
// empty column, makes WriteFile return an error naming the column and its type, before any
// file is written. UNVERIFIED until the SDK CI job has run it.
func WriteFile(path string, db *DataBlock) error {
	cols := make([]*packed, len(db.Columns))
	for i, col := range db.Columns {
		pk, err := pack(col)
		if err != nil {
			return err
		}
		cols[i] = pk
	}

	handle := C.kore_block_new()
	if handle == nil {
		return fmt.Errorf("kore_block_new returned null: %s", lastError())
	}
	defer C.kore_block_free(handle)

	for i, col := range db.Columns {
		pk := cols[i]
		cName := C.CString(col.Name)
		var rc C.int
		n := C.uint64_t(pk.n)
		switch pk.kind {
		case "f64":
			rc = C.kore_block_add_f64_v(handle, cName, (*C.double)(&pk.f64[0]), validityPtr(pk.validity), n)
		case "i64":
			rc = C.kore_block_add_i64_v(handle, cName, (*C.int64_t)(&pk.i64[0]), validityPtr(pk.validity), n)
		case "bool":
			rc = C.kore_block_add_bool_v(handle, cName, (*C.uint8_t)(&pk.bools[0]), validityPtr(pk.validity), n)
		case "str":
			var bp *C.uint8_t
			if len(pk.bytes) > 0 {
				bp = (*C.uint8_t)(unsafe.Pointer(&pk.bytes[0]))
			}
			rc = C.kore_block_add_str_v(handle, cName, (*C.uint32_t)(&pk.offsets[0]), bp,
				C.uint64_t(len(pk.bytes)), validityPtr(pk.validity), n)
		}
		C.free(unsafe.Pointer(cName))
		if rc != 0 {
			return fmt.Errorf("adding column %q (%s) failed (rc=%d): %s", col.Name, col.Type, int(rc), lastError())
		}
	}

	// canonical kore-3 file (KORE2 envelope + kore-store version-3 payload), the Python default writer
	var outLen C.size_t
	ptr := C.kore_write_table(handle, 0, &outLen)
	if ptr == nil {
		return fmt.Errorf("kore_write_table failed: %s", lastError())
	}
	data := C.GoBytes(unsafe.Pointer(ptr), C.int(outLen))
	C.kore_free_bytes(ptr, outLen)
	return os.WriteFile(path, data, 0o644)
}

// ReadFile reads KORE binary file into DataBlock via CGo kore-ffi.
//
// The file is decoded by the canonical reader (KORE2 envelope + kore-3 with every transform, raw
// kore-3 payloads, and the older native containers); a damaged or foreign file is an error.
//
// I64 -> []int64 (or []*int64 when the column has a null), F64 -> []float64 (or []*float64),
// BOOL -> []*bool, STR -> []*string (nil = null row). An unknown column type is an error.
// It never returns lossy data.
func ReadFile(path string) (*DataBlock, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return nil, err
	}
	if len(data) == 0 {
		return nil, fmt.Errorf("kore: cannot read %s: empty file", path)
	}
	handle := C.kore_read_table((*C.uint8_t)(unsafe.Pointer(&data[0])), C.size_t(len(data)), nil, 0)
	if handle == nil {
		return nil, fmt.Errorf("kore: cannot read %s: %s", path, lastError())
	}
	defer C.kore_block_free(handle)

	nrows := int64(C.kore_block_num_rows(handle))
	ncols := int(C.kore_block_num_cols(handle))
	db := NewDataBlock()
	db.NumRows = nrows
	capRows := nrows
	if capRows < 1 {
		capRows = 1
	}

	for ci := 0; ci < ncols; ci++ {
		cName := C.kore_block_col_name(handle, C.size_t(ci))
		if cName == nil {
			return nil, fmt.Errorf("column %d has no readable name", ci)
		}
		colName := C.GoString(cName)
		C.kore_free_string(cName)

		ty := int(C.kore_block_col_type(handle, C.size_t(ci))) // 0 i64, 1 f64, 2 bool, 3 str, 4 str-dict
		valid := make([]byte, capRows)
		vp := (*C.uint8_t)(unsafe.Pointer(&valid[0]))
		idx := C.size_t(ci)
		var err error
		switch ty {
		case 1:
			vals := make([]float64, capRows)
			n := int64(C.kore_block_get_f64_v(handle, idx, (*C.double)(&vals[0]), vp, C.uint64_t(nrows)))
			if n < 0 {
				err = fmt.Errorf("reading column %q (F64) failed: %s", colName, lastError())
			} else if hasNull(valid, n) {
				out := make([]*float64, n)
				for i := int64(0); i < n; i++ {
					if valid[i] != 0 {
						v := vals[i]
						out[i] = &v
					}
				}
				err = db.AddColumn(colName, F64, out)
			} else {
				err = db.AddColumn(colName, F64, vals[:n])
			}
		case 0:
			vals := make([]int64, capRows)
			n := int64(C.kore_block_get_i64_v(handle, idx, (*C.int64_t)(&vals[0]), vp, C.uint64_t(nrows)))
			if n < 0 {
				err = fmt.Errorf("reading column %q (I64) failed: %s", colName, lastError())
			} else if hasNull(valid, n) {
				out := make([]*int64, n)
				for i := int64(0); i < n; i++ {
					if valid[i] != 0 {
						v := vals[i]
						out[i] = &v
					}
				}
				err = db.AddColumn(colName, I64, out)
			} else {
				err = db.AddColumn(colName, I64, vals[:n])
			}
		case 2:
			raw := make([]byte, capRows)
			n := int64(C.kore_block_get_bool_v(handle, idx, (*C.uint8_t)(&raw[0]), vp, C.uint64_t(nrows)))
			if n < 0 {
				err = fmt.Errorf("reading column %q (BOOL) failed: %s", colName, lastError())
			} else {
				out := make([]*bool, n)
				for i := int64(0); i < n; i++ {
					if valid[i] != 0 {
						b := raw[i] != 0
						out[i] = &b
					}
				}
				err = db.AddColumn(colName, BOOL, out)
			}
		case 3, 4:
			total := int64(C.kore_block_str_bytes(handle, idx))
			if total < 0 {
				err = fmt.Errorf("reading column %q (STR) failed: %s", colName, lastError())
				break
			}
			offs := make([]uint32, nrows+1)
			bytes := make([]byte, total+1)
			n := int64(C.kore_block_get_str_v(handle, idx, (*C.uint32_t)(&offs[0]),
				(*C.uint8_t)(unsafe.Pointer(&bytes[0])), C.uint64_t(total), vp))
			if n < 0 {
				err = fmt.Errorf("reading column %q (STR) failed: %s", colName, lastError())
			} else {
				out := make([]*string, n)
				for i := int64(0); i < n; i++ {
					if valid[i] != 0 {
						str := string(bytes[offs[i]:offs[i+1]])
						out[i] = &str
					}
				}
				err = db.AddColumn(colName, STR, out)
			}
		default:
			err = fmt.Errorf("column %q has unknown native type code %d; refusing to return lossy data", colName, ty)
		}
		if err != nil {
			return nil, err
		}
	}
	return db, nil
}

// hasNull reports whether any of the first n rows is null.
func hasNull(valid []byte, n int64) bool {
	for i := int64(0); i < n; i++ {
		if valid[i] == 0 {
			return true
		}
	}
	return false
}

// errUnsupported is returned by APIs that are not bound to the native library.
func errUnsupported(name string) error {
	return fmt.Errorf("%s is not supported by the Go SDK (it is not bound to the native library yet)", name)
}

// ReadAtVersion reads KORE data at specific timestamp (time travel).
func ReadAtVersion(data []byte, timestamp uint64) (*DataBlock, error) {
	// TODO: Implement FFI call to kore_read_at_version
	return nil, errUnsupported("ReadAtVersion")
}

// EncryptAES256 encrypts data with AES-256-GCM.
func EncryptAES256(password string, data []byte) ([]byte, error) {
	// TODO: Implement FFI call to kore_encrypt_aes256_gcm
	return nil, errUnsupported("EncryptAES256")
}

// DecryptAES256 decrypts data with AES-256-GCM.
func DecryptAES256(password string, encryptedData []byte) ([]byte, error) {
	// TODO: Implement FFI call to kore_decrypt_aes256_gcm
	return nil, errUnsupported("DecryptAES256")
}

// GetColumnStats retrieves statistics for a column.
func GetColumnStats(data []byte, columnName string) (*ColumnStats, error) {
	// TODO: Implement FFI call to kore_get_column_stats
	return nil, errUnsupported("GetColumnStats")
}

// GetBloomFilter retrieves Bloom filter for a column.
func GetBloomFilter(data []byte, columnName string) ([]byte, error) {
	// TODO: Implement FFI call to kore_get_bloom_filter
	return nil, errUnsupported("GetBloomFilter")
}

// ─────────────────────────────────────────────────────────────────────────────
// VERSION
// ─────────────────────────────────────────────────────────────────────────────

const Version = "2.0.0"
