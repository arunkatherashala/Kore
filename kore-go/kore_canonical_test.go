package kore

// Exit tests S1-S5 (docs/reviews/PR_SDK_CANONICAL.md): canonical kore-3 read and write.
// UNVERIFIED until the SDK CI job has run them (no Go toolchain on the build machine).

import (
	"encoding/binary"
	"hash/fnv"
	"math"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"testing"
)

var (
	canonRoot = filepath.Join("..", "tests", "fixtures", "canonical")
	conf2Root = filepath.Join("..", "tests", "conformance-v2")
)

// digest is 'rows N;name type nulls hex;...' (FNV-1a 64 scheme of conformance/README.md).
func digest(db *DataBlock) string {
	out := []string{"rows " + strconv.FormatInt(db.NumRows, 10)}
	for _, c := range db.Columns {
		h := fnv.New64a()
		nulls := 0
		ty := "str"
		buf := make([]byte, 8)
		null := func() { nulls++; h.Write([]byte{0}) }
		put64 := func(u uint64) { h.Write([]byte{1}); binary.LittleEndian.PutUint64(buf, u); h.Write(buf) }
		putF := func(v float64) {
			if v != v {
				put64(0x7FF8000000000001)
			} else {
				put64(math.Float64bits(v))
			}
		}
		switch d := c.Data.(type) {
		case []int64:
			ty = "i64"
			for _, v := range d {
				put64(uint64(v))
			}
		case []*int64:
			ty = "i64"
			for _, v := range d {
				if v == nil {
					null()
				} else {
					put64(uint64(*v))
				}
			}
		case []float64:
			ty = "f64"
			for _, v := range d {
				putF(v)
			}
		case []*float64:
			ty = "f64"
			for _, v := range d {
				if v == nil {
					null()
				} else {
					putF(*v)
				}
			}
		case []*bool:
			ty = "bool"
			for _, v := range d {
				if v == nil {
					null()
				} else if *v {
					h.Write([]byte{1, 1})
				} else {
					h.Write([]byte{1, 0})
				}
			}
		case []*string:
			for _, v := range d {
				if v == nil {
					null()
				} else {
					h.Write([]byte{1})
					binary.LittleEndian.PutUint32(buf[:4], uint32(len(*v)))
					h.Write(buf[:4])
					h.Write([]byte(*v))
				}
			}
		default:
			return "unsupported column data " + c.Name
		}
		out = append(out, c.Name+" "+ty+" "+strconv.Itoa(nulls)+" "+hex16(h.Sum64()))
	}
	return strings.Join(out, ";")
}

func hex16(u uint64) string {
	s := strconv.FormatUint(u, 16)
	return strings.Repeat("0", 16-len(s)) + s
}

var escRe = regexp.MustCompile(`\\(\\|x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|U[0-9a-fA-F]{8})`)

func unescapeName(s string) string {
	return escRe.ReplaceAllStringFunc(s, func(m string) string {
		if m == `\\` {
			return `\`
		}
		n, _ := strconv.ParseUint(m[2:], 16, 32)
		return string(rune(n))
	})
}

// expectedDigests maps a file name to its digest text, from an expected.txt.
func expectedDigests(t *testing.T, path string) map[string]string {
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	res := map[string]string{}
	cur := ""
	for _, l := range strings.Split(strings.ReplaceAll(string(raw), "\r\n", "\n"), "\n") {
		switch {
		case l == "" || strings.HasPrefix(l, "#"):
		case strings.HasPrefix(l, "== "):
			cur = strings.Fields(l)[1]
			res[cur] = ""
		case strings.HasPrefix(l, "rows "):
			res[cur] = l
		default:
			f := strings.Fields(l)
			res[cur] += ";" + unescapeName(f[0]) + " " + f[1] + " " + f[2] + " " + f[3]
		}
	}
	return res
}

func readTSV(t *testing.T, path string) []map[string]string {
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var lines []string
	for _, l := range strings.Split(strings.ReplaceAll(string(raw), "\r\n", "\n"), "\n") {
		if l != "" {
			lines = append(lines, l)
		}
	}
	head := strings.Split(lines[0], "\t")
	var rows []map[string]string
	for _, l := range lines[1:] {
		f := strings.Split(l, "\t")
		m := map[string]string{}
		for i, h := range head {
			if i < len(f) {
				m[h] = f[i]
			}
		}
		rows = append(rows, m)
	}
	return rows
}

// attempt reads one file: ok with its digest, or an error (a loud refusal).
func attempt(path string) (bool, string) {
	db, err := ReadFile(path)
	if err != nil {
		return false, err.Error()
	}
	return true, digest(db)
}

func contains(list, item string) bool {
	for _, x := range strings.Split(list, ",") {
		if x == item {
			return true
		}
	}
	return false
}

// S1a / S4 (manifest rows)
func TestCanonicalManifestRows(t *testing.T) {
	digests := map[string]string{}
	for _, r := range readTSV(t, filepath.Join(conf2Root, "digests.tsv")) {
		digests[r["id"]] = r["digest"]
	}
	checked := 0
	for _, row := range readTSV(t, filepath.Join(conf2Root, "manifest.tsv")) {
		ideal := row["sdk"]
		if ideal == "na" {
			continue
		}
		ok, got := attempt(filepath.Join(conf2Root, row["fixture"]))
		if contains(row["known_fail"], "sdk") {
			if !ok && ideal == "refuse" {
				t.Errorf("%s: known_fail sdk now refuses (XPASS), remove the entry", row["fixture"])
			}
			continue
		}
		switch ideal {
		case "ok":
			if !ok {
				t.Errorf("%s: expected to decode, got: %s", row["fixture"], got)
			} else if got != digests[row["digest"]] {
				t.Errorf("%s: digest\n got %s\nwant %s", row["fixture"], got, digests[row["digest"]])
			}
		case "refuse":
			if ok {
				t.Errorf("%s: must refuse loudly", row["fixture"])
			}
		case "either":
			if ok && got != digests[row["digest"]] {
				t.Errorf("%s: decoded but not exactly", row["fixture"])
			}
		default:
			t.Errorf("bad sdk expectation %q", ideal)
		}
		checked++
	}
	if checked < 28 {
		t.Errorf("only %d manifest rows checked", checked)
	}
}

// S1b
func TestCanonicalFixtureDigests(t *testing.T) {
	n := 0
	for _, exp := range []string{filepath.Join(canonRoot, "expected.txt"), filepath.Join(canonRoot, "sdk", "expected.txt")} {
		for file, want := range expectedDigests(t, exp) {
			ok, got := attempt(filepath.Join(filepath.Dir(exp), file))
			if !ok {
				t.Errorf("%s: %s", file, got)
			} else if got != want {
				t.Errorf("%s: digest\n got %s\nwant %s", file, got, want)
			}
			n++
		}
	}
	if n < 11 {
		t.Errorf("only %d fixtures checked", n)
	}
}

// S4
func TestCanonicalRefusalFixturesError(t *testing.T) {
	files, _ := filepath.Glob(filepath.Join(canonRoot, "refusals", "*.kore"))
	if len(files) < 6 {
		t.Fatalf("expected at least 6 refusal fixtures, found %d", len(files))
	}
	for _, f := range files {
		if ok, got := attempt(f); ok {
			t.Errorf("%s must refuse (decoded: %.80s)", filepath.Base(f), got)
		}
	}
}

func i64p(v int64) *int64     { return &v }
func f64p(v float64) *float64 { return &v }

func stdBlock(t *testing.T) *DataBlock {
	db := NewDataBlock()
	negZero := math.Copysign(0, -1)
	must := func(err error) {
		if err != nil {
			t.Fatal(err)
		}
	}
	must(db.AddColumn("i", I64, []*int64{i64p(0), i64p(1), nil, i64p(-1), i64p(1<<53 + 1), i64p(math.MaxInt64), i64p(math.MinInt64)}))
	must(db.AddColumn("f", F64, []*float64{f64p(1.5), nil, f64p(negZero), f64p(3.141592653589793), f64p(1e300), f64p(-2.5e-300), nil}))
	must(db.AddColumn("b", BOOL, []*bool{boolp(true), boolp(false), nil, boolp(true), boolp(false), boolp(true), nil}))
	must(db.AddColumn("s", STR, []*string{strp(""), strp("a"), nil, strp("h\u00e9llo \u20ac"), strp("\u65e5\u672c\u8a9e"), strp("line\nbreak"), strp("x")}))
	return db
}

func assertStd(t *testing.T, got *DataBlock) {
	t.Helper()
	want := stdBlock(t)
	if got.NumRows != 7 || len(got.Columns) != len(want.Columns) {
		t.Fatalf("shape: %d rows, %d columns", got.NumRows, len(got.Columns))
	}
	for ci, w := range want.Columns {
		g := got.Columns[ci]
		if g.Name != w.Name || g.Type != w.Type {
			t.Fatalf("column %d: %s %s, want %s %s", ci, g.Name, g.Type, w.Name, w.Type)
		}
	}
	// The std table has a null in every column, so every column reads back as the pointer form;
	// the digest covers value bits (-0.0 keeps its sign), nulls and strings exactly.
	if a, b := digest(got), digest(want); a != b {
		t.Fatalf("round trip differs\n got %s\nwant %s", a, b)
	}
	f := got.GetColumn("f").Data.([]*float64)
	if f[2] == nil || math.Float64bits(*f[2]) != math.Float64bits(math.Copysign(0, -1)) {
		t.Errorf("-0.0 lost its sign")
	}
	i := got.GetColumn("i").Data.([]*int64)
	if *i[4] != 1<<53+1 || *i[5] != math.MaxInt64 || *i[6] != math.MinInt64 {
		t.Errorf("int64 values not exact")
	}
}

// S2 + S3 (SDK writes)
func TestCanonicalWriteIsCanonicalAndRoundTrips(t *testing.T) {
	path := filepath.Join(t.TempDir(), "x.kore")
	if err := WriteFile(path, stdBlock(t)); err != nil {
		t.Fatal(err)
	}
	raw, _ := os.ReadFile(path)
	head := string(raw[:min(len(raw), 400)])
	if !strings.HasPrefix(head, "KORE2 offset=") || !strings.Contains(head, "# Layout: kore-3\n") {
		t.Fatalf("not a canonical envelope: %.60q", head)
	}
	got, err := ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	assertStd(t, got)
	if out := os.Getenv("KORE_SDK_OUT_DIR"); out != "" {
		if err := os.WriteFile(filepath.Join(out, "go_written.kore"), raw, 0o644); err != nil {
			t.Fatal(err)
		}
	}
}

// S3 (Python writes)
func TestCanonicalReadsFileWrittenByPython(t *testing.T) {
	got, err := ReadFile(filepath.Join(canonRoot, "sdk", "py_written.kore"))
	if err != nil {
		t.Fatal(err)
	}
	assertStd(t, got)
}

// S4: damaged copies of an SDK-written file are refused
func TestCanonicalDamagedSdkFileRefused(t *testing.T) {
	path := filepath.Join(t.TempDir(), "x.kore")
	if err := WriteFile(path, stdBlock(t)); err != nil {
		t.Fatal(err)
	}
	raw, _ := os.ReadFile(path)
	if err := os.WriteFile(path, raw[:len(raw)-9], 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := ReadFile(path); err == nil {
		t.Error("truncated file must be refused")
	}
	bad := append([]byte(nil), raw...)
	bad[len(bad)-3] ^= 0xFF
	if err := os.WriteFile(path, bad, 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := ReadFile(path); err == nil {
		t.Error("corrupted file must be refused")
	}
}
