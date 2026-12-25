package kore

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// ─────────────────────────────────────────────────────────────────────────────
// DATA TYPES
// ─────────────────────────────────────────────────────────────────────────────

func TestDataTypeValues(t *testing.T) {
	tests := []struct {
		name     string
		dataType DataType
		expected uint8
	}{
		{"I64", I64, 1},
		{"F64", F64, 2},
		{"BOOL", BOOL, 3},
		{"STR", STR, 4},
		{"STR_DICT", STR_DICT, 5},
		{"ARRAY", ARRAY, 6},
		{"STRUCT", STRUCT, 7},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			if uint8(tt.dataType) != tt.expected {
				t.Errorf("got %d, want %d", tt.dataType, tt.expected)
			}
		})
	}
}

func TestCompressionValues(t *testing.T) {
	tests := []struct {
		name        string
		compression Compression
		expected    uint8
	}{
		{"RAW", RAW, 0},
		{"RLE", RLE, 1},
		{"DELTA", DELTA, 2},
		{"DICT", DICT, 3},
		{"NAN_RAW", NAN_RAW, 4},
		{"DEFLATE", DEFLATE, 5},
		{"ZSTD", ZSTD, 6},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			if uint8(tt.compression) != tt.expected {
				t.Errorf("got %d, want %d", tt.compression, tt.expected)
			}
		})
	}
}

func TestDataTypeString(t *testing.T) {
	tests := []struct {
		dataType DataType
		expected string
	}{
		{I64, "I64"},
		{F64, "F64"},
		{BOOL, "BOOL"},
		{STR, "STR"},
		{STR_DICT, "STR_DICT"},
		{ARRAY, "ARRAY"},
		{STRUCT, "STRUCT"},
	}

	for _, tt := range tests {
		t.Run(tt.expected, func(t *testing.T) {
			if tt.dataType.String() != tt.expected {
				t.Errorf("got %s, want %s", tt.dataType.String(), tt.expected)
			}
		})
	}
}

// ─────────────────────────────────────────────────────────────────────────────
// DATA BLOCK
// ─────────────────────────────────────────────────────────────────────────────

func TestNewDataBlock(t *testing.T) {
	db := NewDataBlock()

	if db == nil {
		t.Fatal("NewDataBlock returned nil")
	}
	if db.NumRows != 0 {
		t.Errorf("got NumRows %d, want 0", db.NumRows)
	}
	if db.NumColumns() != 0 {
		t.Errorf("got NumColumns %d, want 0", db.NumColumns())
	}
}

func TestAddColumn(t *testing.T) {
	db := NewDataBlock()

	// Add first column
	data := []int64{1, 2, 3, 4, 5}
	if err := db.AddColumn("numbers", I64, data); err != nil {
		t.Fatalf("AddColumn failed: %v", err)
	}

	if db.NumRows != 5 {
		t.Errorf("got NumRows %d, want 5", db.NumRows)
	}
	if db.NumColumns() != 1 {
		t.Errorf("got NumColumns %d, want 1", db.NumColumns())
	}

	// Add second column with same row count
	names := []string{"a", "b", "c", "d", "e"}
	if err := db.AddColumn("names", STR, names); err != nil {
		t.Fatalf("AddColumn failed: %v", err)
	}

	if db.NumColumns() != 2 {
		t.Errorf("got NumColumns %d, want 2", db.NumColumns())
	}
}

func TestAddColumnMismatchedRows(t *testing.T) {
	db := NewDataBlock()

	// Add first column with 5 rows
	if err := db.AddColumn("numbers", I64, []int64{1, 2, 3, 4, 5}); err != nil {
		t.Fatalf("AddColumn failed: %v", err)
	}

	// Try to add column with 3 rows (should fail)
	if err := db.AddColumn("names", STR, []string{"a", "b", "c"}); err == nil {
		t.Error("AddColumn should have failed with mismatched row count")
	}
}

func TestGetColumn(t *testing.T) {
	db := NewDataBlock()

	data := []int64{10, 20, 30}
	if err := db.AddColumn("test", I64, data); err != nil {
		t.Fatalf("AddColumn failed: %v", err)
	}

	col := db.GetColumn("test")
	if col == nil {
		t.Fatal("GetColumn returned nil")
	}

	if col.Name != "test" {
		t.Errorf("got Name %q, want test", col.Name)
	}
	if col.Type != I64 {
		t.Errorf("got Type %d, want %d", col.Type, I64)
	}
}

func TestGetColumnNotFound(t *testing.T) {
	db := NewDataBlock()
	db.AddColumn("test", I64, []int64{1, 2, 3})

	col := db.GetColumn("nonexistent")
	if col != nil {
		t.Errorf("GetColumn should return nil for nonexistent column, got %v", col)
	}
}

// ─────────────────────────────────────────────────────────────────────────────
// COLUMN STATS
// ─────────────────────────────────────────────────────────────────────────────

func TestColumnStats(t *testing.T) {
	minVal := 1.0
	maxVal := 100.0

	stats := &ColumnStats{
		MinValue:    &minVal,
		MaxValue:    &maxVal,
		NullCount:   0,
		Cardinality: 50,
		CRC32:       0xdeadbeef,
	}

	if *stats.MinValue != 1.0 {
		t.Errorf("got MinValue %f, want 1.0", *stats.MinValue)
	}
	if *stats.MaxValue != 100.0 {
		t.Errorf("got MaxValue %f, want 100.0", *stats.MaxValue)
	}
	if stats.NullCount != 0 {
		t.Errorf("got NullCount %d, want 0", stats.NullCount)
	}
}

// ─────────────────────────────────────────────────────────────────────────────
// CRC32
// ─────────────────────────────────────────────────────────────────────────────

func TestCRC32(t *testing.T) {
	// Test with simple data
	data := []byte{1, 2, 3, 4, 5}
	crc := CRC32(data)

	if crc == 0 {
		t.Error("CRC32 returned 0")
	}

	// CRC32 of same data should be consistent
	crc2 := CRC32(data)
	if crc != crc2 {
		t.Errorf("CRC32 not consistent: got %d and %d", crc, crc2)
	}
}

func TestCRC32Empty(t *testing.T) {
	crc := CRC32([]byte{})
	if crc != 0 {
		t.Errorf("CRC32 of empty slice should be 0, got %d", crc)
	}
}

// ─────────────────────────────────────────────────────────────────────────────
// VERSION
// ─────────────────────────────────────────────────────────────────────────────

func TestVersion(t *testing.T) {
	if Version != "2.0.0" {
		t.Errorf("got Version %s, want 2.0.0", Version)
	}
}

// ─────────────────────────────────────────────────────────────────────────────
// LOUD FAILURE (exit tests X1-X4, docs/reviews/PR_SDK_LOUD_FAILURE.md)
// UNVERIFIED: written without a Go toolchain; not run.
// ─────────────────────────────────────────────────────────────────────────────

func TestWriteUnsupportedColumnErrorsAndWritesNothing(t *testing.T) {
	cases := []struct {
		name string
		dt   DataType
		data interface{}
	}{
		{"ARRAY", ARRAY, []int64{1, 2}},
		{"STRUCT", STRUCT, []int64{1, 2}},
		{"STR_DICT", STR_DICT, []string{"a", "a"}},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			db := NewDataBlock()
			if err := db.AddColumn("my_col", c.dt, c.data); err != nil {
				t.Fatal(err)
			}
			path := filepath.Join(t.TempDir(), "x.kore")
			err := WriteFile(path, db)
			if err == nil {
				t.Fatal("expected an error, got nil (column silently dropped)")
			}
			if !strings.Contains(err.Error(), "my_col") || !strings.Contains(err.Error(), c.name) {
				t.Errorf("error must name column and type, got: %v", err)
			}
			if _, statErr := os.Stat(path); statErr == nil {
				t.Error("no file may be created")
			}
		})
	}
}

func TestWriteEmptyNumericColumnErrors(t *testing.T) {
	db := NewDataBlock()
	_ = db.AddColumn("empty_col", F64, []float64{})
	err := WriteFile(filepath.Join(t.TempDir(), "x.kore"), db)
	if err == nil || !strings.Contains(err.Error(), "empty_col") {
		t.Errorf("expected error naming empty_col, got %v", err)
	}
}

func TestInt64RoundTripExact(t *testing.T) {
	vals := []int64{1<<53 + 1, 1<<63 - 1, -(1 << 63), 0}
	db := NewDataBlock()
	_ = db.AddColumn("big", I64, vals)
	path := filepath.Join(t.TempDir(), "x.kore")
	if err := WriteFile(path, db); err != nil {
		t.Fatal(err)
	}
	r, err := ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	got, ok := r.GetColumn("big").Data.([]int64)
	if !ok {
		t.Fatalf("expected []int64, got %T", r.GetColumn("big").Data)
	}
	for i := range vals {
		if got[i] != vals[i] {
			t.Errorf("row %d: got %d want %d", i, got[i], vals[i])
		}
	}
}

func TestPhase3APIsSayNotSupported(t *testing.T) {
	_, e1 := ReadAtVersion(nil, 1)
	_, e2 := EncryptAES256("pw", nil)
	_, e3 := DecryptAES256("pw", nil)
	_, e4 := GetColumnStats(nil, "c")
	_, e5 := GetBloomFilter(nil, "c")
	for _, err := range []error{e1, e2, e3, e4, e5} {
		if err == nil || !strings.Contains(err.Error(), "not supported") || strings.Contains(strings.ToLower(err.Error()), "pending") {
			t.Errorf("bad error: %v", err)
		}
	}
}

// ─────────────────────────────────────────────────────────────────────────────
// TYPED COLUMNS T1-T4 (docs/reviews/PR_SDK_CI.md), mirroring kore-ruby R1-R4.
// UNVERIFIED until the SDK CI job has run them.
// ─────────────────────────────────────────────────────────────────────────────

func strp(s string) *string { return &s }
func boolp(b bool) *bool    { return &b }

func TestT1TypedRoundTripWithNulls(t *testing.T) {
	db := NewDataBlock()
	_ = db.AddColumn("i", I64, []int64{1, 2, 3})
	_ = db.AddColumn("f", F64, []float64{1.5, 2.5, 3.5})
	_ = db.AddColumn("b", BOOL, []*bool{boolp(true), boolp(false), nil})
	_ = db.AddColumn("s", STR, []*string{strp("a"), nil, strp("h\u00e9llo")})
	path := filepath.Join(t.TempDir(), "x.kore")
	if err := WriteFile(path, db); err != nil {
		t.Fatal(err)
	}
	r, err := ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	wantTypes := []DataType{I64, F64, BOOL, STR}
	for i, c := range r.Columns {
		if c.Type != wantTypes[i] {
			t.Errorf("column %s: type %s want %s", c.Name, c.Type, wantTypes[i])
		}
	}
	if got := r.GetColumn("i").Data.([]int64); got[0] != 1 || got[2] != 3 {
		t.Errorf("i: %v", got)
	}
	if got := r.GetColumn("f").Data.([]float64); got[0] != 1.5 || got[2] != 3.5 {
		t.Errorf("f: %v", got)
	}
	b := r.GetColumn("b").Data.([]*bool)
	if b[0] == nil || !*b[0] || b[1] == nil || *b[1] || b[2] != nil {
		t.Errorf("b: %v", b)
	}
	s := r.GetColumn("s").Data.([]*string)
	if s[0] == nil || *s[0] != "a" || s[1] != nil || s[2] == nil || *s[2] != "h\u00e9llo" {
		t.Errorf("s: %v", s)
	}
}

func TestT2Int64BeyondTwoPow53Exact(t *testing.T) {
	TestInt64RoundTripExact(t)
}

func TestT3UnsupportedTypesNameColumnAndType(t *testing.T) {
	TestWriteUnsupportedColumnErrorsAndWritesNothing(t)
}

func TestT4UnknownDtypeAndMismatchedDataError(t *testing.T) {
	path := filepath.Join(t.TempDir(), "x.kore")
	db := NewDataBlock()
	_ = db.AddColumn("c1", DataType(99), []int64{1})
	if err := WriteFile(path, db); err == nil || !strings.Contains(err.Error(), "c1") {
		t.Errorf("unknown dtype: expected error naming c1, got %v", err)
	}
	db = NewDataBlock()
	_ = db.AddColumn("c2", I64, []string{"x"})
	if err := WriteFile(path, db); err == nil || !strings.Contains(err.Error(), "c2") {
		t.Errorf("mismatched data: expected error naming c2, got %v", err)
	}
	if _, statErr := os.Stat(path); statErr == nil {
		t.Error("no file may be created")
	}
}
