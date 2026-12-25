# KORE File Format Specification

**Status:** canonical specification, version 1 of this document (2026-12-24).
**Replaces:** `docs/KORE_FORMAT_SPEC_v3.md` and `docs/SPECIFICATION.md` (both titled "v3.0", both
superseded; kept for history only).
**Decision record:** `docs/reviews/REVIEW-2026-12-24.md` section 7 (owner decision D1: the canonical
`.kore` file is the `KORE2` envelope wrapping a kore-store version-3 payload, `# Layout: kore-3`).
**Reference implementations:** Rust `kore_store::canonical` (writer + reader, a module of `kore-store`), Java
`KoreCanonicalReader` (reader), Python
`kore-python/kore_fileformat.py` (`write_file`, `read_file`, `kore3_bytes`, `kore3_read_bytes`).
**Conformance fixtures:** `tests/fixtures/canonical/` (section 12).

The key words MUST, MUST NOT, SHOULD, MAY are used as in RFC 2119. All integers are little-endian
unless stated otherwise. "Refuse" means: report an error that names the reason and return no data;
never guess, never return partial or reinterpreted data, never crash.

---

## 1. Overview

| Kind | Bytes | Status |
|---|---|---|
| **Canonical `.kore`** | envelope (section 2) + header text with `# Layout: kore-3` (section 3) + kore-3 payload (sections 4-7) | **the** format; default of every writer |
| Raw kore-3 | the kore-3 payload alone (starts `KORE` + version 3) | allowed for machine pipelines; no human-readable header |
| `.hkore` | envelope + `K2RW` uncompressed payload, or `K2RZ` compressed payload (section 8.4) | interchange/teaching profile |
| Pre-canonical layouts | section 10 | read forever by the implementations that read them today; not written by default |

Why this shape: the envelope makes schema (and an opt-in preview) readable with zero native code (a
text editor, a 30-line parser, two HTTP range requests); the kore-3 payload has a column directory
for projection without scanning, CRCs that cover every byte, an exact-length rule, and no second
preview. The header is informational only: schema, nulls, booleans and strings live in the payload,
and a conformant full reader verifies that the header agrees with the payload (section 3.6).

---

## 2. Envelope (byte-exact)

```
offset          size   content
0               13     ASCII "KORE2 offset="
13              10     ASCII decimal digits, zero-padded: P, the absolute offset of the payload
23              1      0x0A
24              P-33   header text H (section 3)
P-9             9      marker 00 4B 4F 52 45 5F 56 33 00  ("\0KORE_V3\0")
P               ...    payload, to end of file
```

Rules:

- E1. `P = 24 + len(H) + 9`. `33 <= P <= file length` and `P <= 9_999_999_999`.
- E2. The 9 bytes ending at `P` MUST be the marker. The marker is located by the offset, never by
  searching (a header cannot contain it anyway: section 3.4 escapes every control character).
- E3. The payload extends from `P` to the end of the file; the payload format defines its own exact
  length (kore-3: section 4), so truncation and trailing bytes are detected there.
- E4. Every reader MUST check E1-E2 before looking at the header lines.

A file whose first 5 bytes are `KORE2` but which violates E1/E2 MUST be refused ("malformed
envelope" / "truncated or corrupt").

---

## 3. Header text (layout kore-3)

### 3.1 Lines

`H` is UTF-8, a sequence of lines, **every line terminated by a single 0x0A** (no CR). `H` MUST NOT
contain 0x00 or 0x0D. Every line MUST start with `#`.

### 3.2 What a kore-3 writer emits, in this order

```
# KORE Format v3.0
# Layout: kore-3
# Created: YYYY-MM-DDTHH:MM:SSZ          optional (UTC); default writers omit it (deterministic bytes)
# Rows: <rows>  Columns: <columns>       decimal, no separators, no leading zeros, two spaces
# Schema:
#   <escaped name> <DTYPE>               one per column, payload order; exactly one space
# HeaderEscape: 1
# Preview (first <k> rows):              only when k > 0 (opt-in)
#   [<escaped name>=<value> | ...]       k lines
```

`DTYPE` is one of `I64`, `F64`, `BOOL`, `STR` (section 5). Example (`tests/fixtures/canonical/preview_escape.kore`):

```
KORE2 offset=0000000627
# KORE Format v3.0
# Layout: kore-3
# Rows: 4  Columns: 5
# Schema:
#   plain I64
#   with\x20space F64
#   new\x0aline BOOL
#   \x23hash\x3deq\x7cbar\x5d STR
#   \x5blead\\back é😀 STR
# HeaderEscape: 1
# Preview (first 3 rows):
#   [plain=1 | with\x20space=0.1 | new\x0aline=true | \x23hash\x3deq\x7cbar\x5d=a b | \x5blead\\back é😀=]
#   [plain=-2 | with\x20space=NaN | new\x0aline=\N | \x23hash\x3deq\x7cbar\x5d=tab\x09here | \x5blead\\back é😀=x]
#   [plain=\N | with\x20space=-0.0 | new\x0aline=false | \x23hash\x3deq\x7cbar\x5d=\N | \x5blead\\back é😀=y]
```

For the same table and options the Rust and Python writers produce byte-identical envelopes
(exit test E9).

### 3.3 Layout line (dispatch key)

- A line starting with exactly `# Layout: ` (10 bytes) is a layout line; its value is the rest of the
  line, compared byte for byte (no trimming).
- More than one layout line: refuse.
- The value selects the payload format (section 8). The canonical value is `kore-3`.

### 3.4 Escaping (`# HeaderEscape: 1`)

A kore-3 header MUST contain the line `# HeaderEscape: 1`; names and preview values are escaped:

- `\` becomes `\\`.
- These characters become `\xHH` (code point < 0x100), `\uHHHH` (< 0x10000) or `\UHHHHHHHH`, with
  lowercase hex digits:
  - C0 controls U+0000-U+001F, DEL U+007F, C1 controls U+0080-U+009F;
  - Unicode White_Space: U+0009-U+000D, U+0020, U+0085, U+00A0, U+1680, U+2000-U+200A, U+2028,
    U+2029, U+202F, U+205F, U+3000 (exactly this list);
  - `#`, `=`, `|`, `[`, `]`.
- **Exception for preview values only:** U+0020 (space) stays literal.
- Every other character is written as itself (UTF-8).

Consequences: a name never contains whitespace (so `#   <name> <DTYPE>` splits on the single space),
no escaped text can forge a line, and `|`/`=`/`]` never appear unescaped inside a name or value.
Unescaping accepts `\\`, `\xHH`, `\uHHHH`, `\UHHHHHHHH` (either hex case) and MUST refuse any other
backslash sequence, a surrogate (U+D800-U+DFFF) or a value above U+10FFFF.

(Pre-canonical layouts also use `# HeaderEscape: 1` with a smaller escape set; the unescape rule is
the same, so a reader needs only one unescaper.)

### 3.5 Preview (opt-in, privacy default)

- Default: **no preview rows** (owner decision D2, option b). A writer emits preview lines only when
  asked, `k = min(requested, 100, rows)`; there is no "all rows" value.
- Value text: null `\N`; I64 decimal; BOOL `true`/`false`; STR escaped (3.4); F64 the shortest
  decimal that round-trips, laid out as: `NaN`, `inf`, `-inf`, `0.0`, `-0.0`; otherwise with decimal
  exponent `e` of the first significant digit, positional notation when `-4 <= e < 16` with at least
  one digit after the point (`1.0`, `0.0001`, `1234567890123456.0`), else `d[.ddd]e±XX` with at least
  two exponent digits (`1e+16`, `1.5e-07`, `5e-324`). (This is Python `repr`; Rust: section 11.)
- Preview lines are informational and MUST NOT be decoded as data by readers.

### 3.6 Header verification (full readers)

A reader that decodes the payload MUST, after the payload's own checks (section 4), refuse the file
when any of these does not hold ("header disagrees with the payload"):

- exactly one `# Rows:` line, its rows equal the payload `num_rows`, its columns equal `num_cols`;
- exactly one `# Schema:` line, followed by exactly `num_cols` schema lines whose unescaped names and
  DTYPEs equal the payload directory in order (payload dtype 5 shows as `STR`);
- a `# HeaderEscape: 1` line.

Other lines (title, `# Created:`, preview, unknown `# ...` lines) are ignored. So every file a full
reader accepts has a truthful header, and header-only tools (viewers, `kore_header`) can trust what
they show once any full reader has opened the file. Header-only tools MAY skip verification.

---

## 4. kore-3 payload (kore-store container version 3)

```
offset  size  field
0       4     magic "KORE"
4       2     version u16 = 3
6       4     num_cols u32
10      8     num_rows u64
18      ...   directory: num_cols entries, each
                name_len u16 | name (UTF-8, name_len bytes) | dtype u8 | transform u8 | stage u8
                | payload_len u64 | payload_crc32 u32
...     4     dir_crc32 u32  = CRC-32 of every byte from offset 0 up to (not including) this field
...     ...   column payloads, concatenated in directory order (offset of each = running sum)
EOF           the file (or the envelope payload) ends exactly after the last column payload
```

- CRC-32 is CRC-32/ISO-HDLC (the zlib/PNG CRC: reflected polynomial 0x04C11DB7, init and xorout
  0xFFFFFFFF).
- Readers MUST verify, in this order: magic, version (exactly 3 for kore-3), `num_cols <=
  (len - 18) / 17` (plausibility), each directory entry within bounds and with valid UTF-8 name and
  known dtype, `dir_crc32`, `num_rows <= 2^28` (268,435,456), every payload within bounds,
  **exact length** (no trailing bytes), then per decoded column its `payload_crc32` and its decoding.
  A column that is not decoded (projection) need not have its CRC checked.
- A kore-3 file holds at most 2^28 rows; writers MUST refuse larger tables (split them; a row-group
  profile may lift this later, section 9).
- Column names SHOULD be unique. A projection request for a name not in the directory is an error
  ("column not found").

---

## 5. Data types and nulls

| dtype byte | Name | Header DTYPE | Values |
|---|---|---|---|
| 1 | I64 | `I64` | signed 64-bit integers, full range (exact; never routed through a double) |
| 2 | F64 | `F64` | IEEE-754 binary64; every bit pattern preserved (NaN payloads, -0.0, infinities) |
| 3 | BOOL | `BOOL` | true/false |
| 4 | STR | `STR` | UTF-8 strings (validated on read) |
| 5 | STR_DICT | `STR` | legacy kore-store dictionary layout; **readers accept, canonical writers MUST NOT emit** (they write dtype 4 with the Dict transform) |
| 6, 7 | ARRAY, STRUCT | — | reserved; not valid in kore-3 (refuse) |
| 0, 8-255 | — | — | invalid (refuse) |

Every dtype is nullable. **Null is not a value**: NaN is a value, the empty string is a value, false
is a value. Null rows are recorded in the column's null section (section 6.1); the Dict transform
records them as code 0.

---

## 6. Transforms (stage-0 bytes of one column; `n` = num_rows)

### 6.1 Common pieces

- **Null section:** `has_nulls u8` (0 or 1; anything else: refuse); if 1, `ceil(n/8)` bytes, bit `i`
  (LSB first: byte `i/8`, bit `i%8`) = 1 means row `i` is NULL. Bits beyond `n` in the last byte MUST
  be 0 (refuse otherwise). Writers emit 0 when the column has no nulls. Only non-null values follow
  (except BOOL, below). `nn` = number of non-null rows.
- **varint:** unsigned LEB128, at most 10 bytes; in the 10th byte only the value 0 or 1 is allowed
  (overflow: refuse).
- **zigzag:** `zz(v) = (v << 1) ^ (v >> 63)` (arithmetic shift), inverse `(u >> 1) ^ -(u & 1)`.

### 6.2 Transform ids

| id | Name | Valid for | Bytes after the null section |
|---|---|---|---|
| 0 | Plain | I64 | `nn` × i64 LE |
|   |       | F64 | `nn` × u64 LE IEEE bits |
|   |       | BOOL | `ceil(n/8)` bytes, bit `i` = row `i` is true (null rows: 0); length MUST equal `ceil(n/8)` |
|   |       | STR | `nn` varint byte lengths, then the `nn` UTF-8 strings concatenated; total MUST match |
|   |       | STR_DICT (5) | legacy: no null section; `dict_len u16`, per entry `len u16` + bytes, then `n` codes u8 (255 = NULL, else index) |
| 1 | Delta | I64 | `nn` varints: zz(wrapping difference to the previous non-null value; the first against 0) |
| 2 | Varint | I64 | `nn` varints: zz(value) |
| 3 | Dict | STR | **no null section**: `count` varint, `count` varint lengths, the `count` strings concatenated (first-appearance order), `width u8` ∈ {1,2,4}, then `n` codes of `width` bytes LE: 0 = NULL, `c` = string `c-1`; count MUST be <= payload length, codes MUST be <= count |
| 4 | HexFixed | STR | `w u16` (hex characters per value, even; 0 only when `nn = 0`), then `nn × w/2` bytes; value = lowercase hex of its bytes |
| 5, 6 | TsText, Tokens | — | version-4 only; invalid in kore-3 (refuse) |
| 7 | Packed | I64 | packed blocks (6.3) of the `nn` values |
| 8 | PackedDelta | I64 | nothing when `nn = 0`; else the first value as i64 LE, then packed blocks of the `nn - 1` wrapping differences to the previous non-null value |
| 9 | PackedDict | STR | **no null section**: `count`, lengths and strings exactly as in Dict, no width byte, then packed blocks of the `n` codes: 0 = NULL, `c` = string `c - 1`; a code outside `0..=count` MUST be refused |

Ids 7-9 are valid in kore-3 only; container versions 4-6 refuse them.

Any other (dtype, transform) pair: refuse. Payload length MUST be exactly what the layout implies
(the decoders above refuse leftovers).

### 6.3 Packed blocks (transforms 7-9)

A sequence of `m` i64 values is cut into blocks of 4096 values; the last block holds the rest
(`m = 0`: no bytes). Each block is

```text
min:i64 LE | width:u8 (0..=64) | ceil(len * width / 8) bytes
```

Value `i` of the block is `min + u` (wrapping 64-bit addition), where `u` is the unsigned
`width`-bit number at bits `i*width .. (i+1)*width` of the bytes, bit 0 being the least significant bit
of the first byte. Writers use the smallest value as `min` and the smallest sufficient `width`
(0 when all values are equal). Readers MUST refuse a width above 64, a non-zero unused bit in the
last byte of a block, a truncated block and any byte after the last block.

---

## 7. Stages (compression of the transform bytes)

| id | Name | Column payload |
|---|---|---|
| 0 | None | the transform bytes themselves |
| 1 | LZ4 | `varint(raw_len)` + one LZ4 **block** (no frame, no size prefix); plausibility `raw_len <= 256 × body_len + 1024` |
| 2 | hz | `varint(raw_len)` + segmented hz (7.1) |
| 3 | Zstd | `varint(raw_len)` + Zstandard frame(s) (RFC 8878); writers emit one frame, level 3 |

For stages 1-3: `raw_len <= 2^31`, and the decoded length MUST equal `raw_len`. Unknown stage id:
refuse. Writers choose per column; the default writer picks the smallest candidate (ties: lower id).
A reader without a Zstandard decoder MUST refuse a Zstd column naming the missing decoder (never
skip the column). Simplest-reader note: `table_plain.kore` needs no stage at all.

### 7.1 hz (deterministic LZ77 + canonical Huffman; not RFC 1951)

Segmented framing (stage 2): the body is `F` frames, each `varint(len) | hz stream`; every frame
decodes to at most 8,388,608 bytes; `F = ceil(raw_len / 8,388,608)` (0 when `raw_len = 0`); the
concatenation is the transform bytes.

hz stream: `varint(original_len)`; if 0, nothing follows. Otherwise a bit stream, read LSB first (bit 0
of each byte first); an `n`-bit field is the next `n` bits with the first bit as least significant.
Reading past the end of the stream is an error. Blocks follow until one has `last = 1`:

1. `last`: 1 bit.
2. Code lengths for the 286 literal/length symbols, then for the 40 distance symbols, each list
   coded as 4-bit items: `v = 1..15` is one length; `v = 0` is followed by 4 bits `r`: `r + 1` zero
   lengths (MUST NOT run past the list).
3. Canonical Huffman codes from the lengths (RFC 1951, 3.2.2 algorithm; max length 15; an
   over-subscribed set is an error), read bit-reversed as in DEFLATE.
4. Symbols: 0-255 literal byte; 256 end of block; 257-285 length symbol `k = s - 257`, length
   `LBASE[k] + bits(LEXTRA[k])` with
   `LBASE = 3 4 5 6 7 8 9 10 11 13 15 17 19 23 27 31 35 43 51 59 67 83 99 115 131 163 195 227 258`,
   `LEXTRA = 0 0 0 0 0 0 0 0 1 1 1 1 2 2 2 2 3 3 3 3 4 4 4 4 5 5 5 5 0`;
   then a distance symbol `c` (0-39): `c < 4` gives `d = c`; else `nb = c / 2`,
   `d = 2^nb + (c & 1) × 2^(nb-1) + bits(nb - 1)`; distance `= d + 1`, which MUST NOT exceed the
   output so far; copy `length` bytes from `distance` back (overlap allowed).
5. The output MUST NOT exceed `original_len` and MUST equal it at the end; `original_len` MUST be
   `<= 1100 × stream_len + 64` and `<= 8,388,608` per frame.

Python decoder: `_hz_decompress` in `kore_fileformat.py`; Rust: `kore-store/src/hz.rs`.

---

## 8. Reading: dispatch and refusal rules

| First bytes | Layout value | Action |
|---|---|---|
| `KORE2` | `kore-3` | payload MUST be `KORE` + version 3 (else refuse "layout kore-3 but the payload is not a version-3 container"); sections 4-7; header verification 3.6 |
| `KORE2` | `kore-4`, `kore-5`, `kore-6` | reserved opt-in profiles (section 9): payload version MUST equal the number; readers that implement the version read it, others refuse naming the layout |
| `KORE2` | `native-1` | pre-canonical: payload is kore-store v2 or `KRGP` (section 10) |
| `KORE2` | `python-1` | pre-canonical, Python-only dialect: Python reads it; other readers refuse naming `python-1` |
| `KORE2` | *(no layout line)* | pre-canonical `legacy` dialect, Python-only: Python reads it; other readers refuse naming `legacy`. **Never** treat a layout-less envelope as kore-3 |
| `KORE2` | anything else | refuse, naming the layout ("unsupported .kore layout '<name>'") |
| `KORE2` | more than one layout line | refuse |
| `KORE` + u16 3 | — | raw kore-3 payload |
| `KORE` + u16 2 | — | pre-canonical raw v2 (readers that support it) |
| `KORE` + u16 4/5/6, `KRGP`, `KVLG`, `KENC` | — | pre-canonical / opt-in kore-store containers (section 10) |
| `KIDX` | — | a key index, not a data file: refuse |
| anything else | — | refuse ("not a KORE file") |

Mandatory refusals (each covered by a test in `kore-store/tests/canonical.rs` E5 and `kore-store/tests/canonical_refusals.rs` and
`kore-python/test_canonical_kore3.py`; refusal fixtures for every SDK belong to conformance suite v2):
unknown layout; missing or duplicate layout line in a reader without the legacy dialect; layout/payload
mismatch; malformed offset line; offset outside the file; marker missing; any truncation; any flipped
payload byte (CRC); any trailing byte; header that disagrees with the payload; unknown dtype,
transform or stage; files of the deprecated standalone crate (they start `KORE` 02 00 00 00, a u32
version, and are not `.kore`; a reader MUST NOT return data from them and SHOULD say what they
are); Python `write_kore` raw files and the variant magics (`KOREV`, `KOREN`, ... `KORMD`, `KORET`):
refuse.

Unknown or ambiguous input is always refused, never guessed: a reader that does not know the layout
name, the `# HeaderEscape:` version (only `1` exists) or a stage/transform id MUST fail with an error
that says so; header/payload disagreement is an error; a kore-3 file handed to a reader of the older
raw-container path (e.g. `kore_store::KoreReader::from_bytes`) is refused by name. Shared refusal
fixtures: `tests/fixtures/canonical/refusals/`. **Compatibility note:** Python `kore-fileformat`
<= 1.8.21 (already installed copies cannot be changed) refuses kore-3 files loudly
(`unsupported .kore layout 'kore-3'`); release notes say so (docs/reviews/PR_CANONICAL_KORE3.md).

**Optional zstd.** Stage 3 (Zstandard) is an optional capability of an implementation: Rust cargo
feature `zstd` of `kore-store` (default off), Python extra `kore-fileformat[zstd]`. An implementation
without it writes only the stages it has (so the bytes of the `auto` writer depend on the available
compressors) and MUST refuse a stage-3 column with a message that names the missing capability
("install the zstd extra" / "build with the zstd feature"); it must never skip or zero-fill it.

### 8.4 `.hkore` payload profiles (`K2RW`, `K2RN`, `K2RZ`)

A `.hkore` file is the envelope of section 2 (offset line, human-readable text header, marker
`00 4B 4F 52 45 5F 52 41 57 5F 56 32 00`, i.e. `"\0KORE_RAW_V2\0"`) followed by a payload that starts with a 4-byte magic:

| Magic | Payload | Status |
|---|---|---|
| `K2RW` | u32 rows, u16 cols, per column (u8 dtype, u16 name length, name), then raw column data | the original profile; no nulls, no BOOL |
| `K2RN` | same meta (dtype 6 = BOOL, 1 byte/row), then per column a validity bitmap (`ceil(rows/8)` bytes, bit 1 = present) followed by column data; STR/LIST null is a `0xFFFFFFFF` length/count, distinct from empty | written when the block has any null or any BOOL column |
| `K2RZ` | u8 codec, u64 LE `raw_len`, u32 LE `crc32(raw)`, then the compressed bytes of the complete `K2RW`/`K2RN` payload `raw` | compressed profile |

Codec ids: `1` = zlib (RFC 1950 stream; stdlib everywhere), `2` = Zstandard frame (optional capability,
same rule as the optional zstd above: never a default dependency; a reader without it MUST refuse
naming the missing capability). Any other id MUST be refused ("unknown .hkore payload codec id").

Rules: the text header of a compressed file is the same as for an uncompressed one plus one line
`# Payload: K2RZ <zlib|zstd>` (informational; before `# HeaderEscape:`), so schema, row count and the
opt-in preview remain readable in any editor. A reader MUST check, in this order: magic known,
`raw_len` plausible (the Python reader refuses above 2^36), codec known, decompressed length equals
`raw_len` (decompression is bounded by it), CRC-32 equals the stored value; any failure is a refusal. Writers
choose compression explicitly (Python: `write_hybrid(path, block, compress=None|'zlib'|'zstd')`; default
`None`). A block with no nulls and no BOOL column is written as byte-identical legacy `K2RW`; any null
or BOOL column switches the payload to `K2RN` (before this, null numerics crashed the writer, null
strings silently became the text `"None"`, and BOOL degraded to I64 1/0 — all three are now exact).
**Forward compatibility:** every released reader verifies the payload magic and therefore refuses a
`K2RZ` or `K2RN` file loudly instead of misreading it. Reader status: Python reads and writes all
three profiles; old `K2RW` files read unchanged. The Rust FFI writer
(`kore-py` `write_hkore`) writes `K2RW` only; there is no Rust or Java `.hkore` reader (nothing to
update); a Rust or Java reader added later MUST implement this section. Conformance:
`tests/fixtures/hkore/` (section 12).

---

## 9. Versioning

- The envelope (section 2) is frozen: offset line, marker, and the `# Layout:` dispatch never change.
- A layout name is permanent and its meaning never changes. `kore-N` means "payload is kore-store
  container version N". New payload features (new transforms, stages, dtypes, row groups, encryption
  inside the envelope) get a **new container version and layout name**; they are never added under
  an existing name. kore-3 readers refuse unknown transform/stage/dtype ids, so this is enforced.
  **One exception, made before the first release of kore-3:** transforms 7-9 (6.3) were added to
  kore-3 itself. Readers without them refuse such files loudly; the Rust, Python (pure decoder) and
  Java canonical readers decode them. After the first release the rule holds without exception.
- Reserved profile names: `kore-4` (adds TsText/Tokens transforms and shared dictionaries, needs
  dictionary sidecars), `kore-5` (kore-4 with a varint directory), `kore-6` (rule mode). They are
  opt-in, never written by default.
- Header text may gain new informational `# ` lines in later versions; readers ignore lines they do
  not know. The required lines of 3.2/3.6 never change meaning.
- The title line `# KORE Format v3.0` is informational; it is not a version check.
- Writers of this version write kore-3 by default; the older writers stay available explicitly
  (section 11) and their files stay readable forever (section 10).

---

## 10. Pre-canonical layouts (read forever, not written by default)

| Name | Bytes | Who reads it |
|---|---|---|
| raw v2 | `KORE` + u16 2 + kore-store v2 body (+ optional readable trailer) | Rust `kore-store` (`canonical` module), FFI, Python (native) |
| `KRGP` | row groups of v2 blocks with min/max footer | same |
| `KVLG` | version log: `KVLG count:u32 (ts:u64 len:u64 bytes)*` of complete files | same (latest version by default) |
| `KENC` | AES-256-GCM wrapper, PBKDF2-HMAC-SHA256 | same, with the password |
| raw v4/v5/v6 | kore-store opt-in containers | same (v4/v5 may need dictionary sidecars) |
| `native-1` | envelope + raw v2 / `KRGP` payload | Rust `kore_store::canonical`, Python |
| `python-1` | envelope + Python `write_kore` payload; nulls/bools in header lines | Python only |
| `legacy` (no layout line) | envelope + numeric v2 payload; dictionaries/nulls/bools in header lines | Python only |

Python version logs (`append_version`) still hold `native-1` entries so released readers keep reading
new logs (pending decision, section 13). The `kore-store` v2-v6 containers are specified by their
module documentation in `kore-store/src/` (`lib.rs`, `v3.rs`, `v4.rs`, `rowgroups.rs`,
`versioned.rs`, `rules/`); this document is normative for the envelope and kore-3.

---

## 11. Writer defaults and APIs

Defaults of every canonical writer: envelope + kore-3; no preview rows; no `# Created:` line unless
requested; per-column codec chosen automatically (smallest; deterministic).

**Rust** (`kore_store::canonical`): `write(&DataBlock, &CanonicalOptions) -> Vec<u8>` (default writer),
`write_file`, `write_raw` (raw kore-3), `read(&[u8])` (every readable layout, section 8),
`write_table(&DataBlock)` (fast choice, may use transforms 7-9), `write_table_compat(&DataBlock)` (fast
choice, transforms 0-4 only), `read_table(&[u8], Option<&[&str]>)` (all or the named columns),
`read_columns`, `read_encrypted`, `detect` (layout name), `parse_envelope`, `legacy::write_v2`
(previous default, explicit). `CanonicalOptions { preview_rows, created, codecs }`. F64 preview
formatting: `header::format_f64`.

`write` keeps the exhaustive choice (`WriteOptions::auto()`, transforms 0-4), so its bytes did not change
when 7-9 were added. The fast writers (`WriteOptions::packed()` / `fast()`) sample long integer columns and
never try hz; their files are deterministic too, but not always the smallest candidate, and the
byte-identity rule of 3.2 covers their header, not their payload.

**Python** (`kore_fileformat`): `write_file(path, block, preview_rows=0, row_group_rows=None,
layout=None, stage='auto')` writes kore-3 by default. With the native library it uses the Rust
`write_table` (transforms 7-9 allowed; `KORE_K3_WRITER=python` forces the encoder below; a preview or an
explicit `stage` also use it); without the library it is the pure-Python encoder (transforms 0-4;
compression stages use the optional `zstandard`/`lz4` modules, else stage None). `read_file` decodes every
transform in pure Python when the library is absent (`KORE_K3_READER=python` forces that);
`layout='native-1' | 'python-1' | 'legacy'` (or `$KORE_LAYOUT`) writes an older layout on purpose;
`row_group_rows`, `KORE_SHUFFLE=1`, `KORE_STR_LENGTHS=1` imply `native-1` (version-2-only features).
`read_file` reads kore-3 (native library when present, else pure Python incl. LZ4 and hz; Zstd needs
`zstandard` or the native library) and every older layout. `kore3_bytes`, `kore3_payload`,
`kore3_read_bytes`, `kore3_decode` work on bytes.

**C FFI v3 (design; binding lands after the FFI hardening branch).** All entry points wrap their body
in `catch_unwind`, return NULL / negative on error with the message in `kore_last_error()`, and free
returned buffers with `kore_free_bytes(ptr, len)`:

```c
/* Canonical file (envelope + kore-3) of a block built with kore_block_* calls.
   preview_rows: 0 = none (capped at 100). created_utc: NULL or "YYYY-MM-DDTHH:MM:SSZ". */
uint8_t*   kore_write_canonical(const KoreBlock* block, uint32_t preview_rows,
                                const char* created_utc, size_t* out_len);
/* Raw kore-3 payload, no envelope. */
uint8_t*   kore_write_raw_v3(const KoreBlock* block, size_t* out_len);
/* Read any supported file (section 8); refuses the rest. */
KoreBlock* kore_read_any(const uint8_t* data, size_t len);
KoreBlock* kore_read_any_columns(const uint8_t* data, size_t len,
                                 const char* const* columns, size_t ncolumns);
/* Layout name ("kore-3", "native-1", "raw-v2", "row-groups", ...) as a NUL-terminated string in buf.
   Returns the name length, or -1 (not a KORE file / malformed envelope; see kore_last_error). */
int32_t    kore_detect_layout(const uint8_t* data, size_t len, char* buf, size_t buf_len);
```

`kore_write_bytes` keeps writing raw v2 (explicit legacy). SDKs switch their default writer to
`kore_write_canonical` and their reader to `kore_read_any`, and add the conformance fixtures.

---

## 12. Conformance

- Digest: `conformance/README.md` (FNV-1a 64 per column over a canonical row encoding).
- `tests/fixtures/canonical/`: 10 kore-3 files (auto codecs; Plain only; each stage; every transform;
  edge values; empty table; escapes + preview; raw payload) with sha256 and digest in `expected.txt`.
  A conformant kore-3 reader decodes all of them to the pinned digests (Zstd fixtures need a Zstandard
  decoder) and a conformant writer reproduces the header bytes (3.2) for the same table.
- `tests/fixtures/canonical/packed/`: the same conformance table with transform 7, 8 and 9 (one file each,
  plus `raw_*` = the same payload without envelope; a reader that does not know the id MUST refuse
  the file) and `packed_table.kore`, the output of the fast writer (it picks ids 0-4 for this table).
- `tests/fixtures/hkore/`: `.hkore` in the `K2RW`, `K2RZ`-zlib and `K2RZ`-zstd profiles (same 200-row table),
  `expected.txt` with sha256 per file and a values digest, and `refusals/` (unknown codec, bad CRC,
  truncated body, unknown magic) that a reader MUST refuse. Regenerate with `scripts/gen_hkore_fixtures.py`.
- `conformance/*.kore` and `kore-store/tests/fixtures/old_files.digest`: pre-canonical files; their
  pinned digests never change.

## 13. Open decisions (owner)

1. Forward compatibility: released Python readers (<= 1.8.21) refuse kore-3 files loudly. Files
   written by the new default cannot be opened by already-installed older versions; release notes
   must say so. Version-log entries stay `native-1` until decided.
2. Bare `pip install` without `zstandard`/`lz4` and without the native library writes kore-3 with
   stage None (larger than the old zlib `python-1` payload). Option: depend on `zstandard`.
3. MIME type / file association: proposal in section 14, not registered with IANA (owner decides whether to register).
4. A row-group kore profile (lifts the 2^28-row limit and restores `where=` pruning in canonical files).

---

## 14. Media type, file association, viewer

Proposed (not IANA-registered): media type `application/vnd.kore` for both extensions; `.kore` is the
canonical file, `.hkore` the interchange profile (section 8.4). Both begin with the ASCII bytes
`KORE2 offset=` (magic for `file`-style sniffing; raw kore-3 payloads begin `KORE` + u16 3 and are not
sniffed as envelopes). Desktop association: register `.kore`/`.hkore` with the media type above in the OS; a browser cannot be
launched with a file argument, so the viewer is opened by drag-and-drop or its Open button (phone:
open the saved page, tap Open, pick the file). Linux shared-mime-info fragment:
`<mime-type type="application/vnd.kore"><glob pattern="*.kore"/><glob pattern="*.hkore"/><magic priority="50"><match type="string" value="KORE2 offset=" offset="0"/></magic></mime-type>`.

`docs/viewer.html` is a single static file (no server, no network, no dependencies) that opens any
envelope file locally. It parses ONLY the text header (`docs/kore-header.js`, a pure module, inlined in
the page and mirrored for tests): layout, row count, column count, schema, preview rows when present,
`# Payload:` line. Every file-derived string is HTML-escaped (rendered with `textContent`); preview
`\N` is shown as NULL. It does NOT decode the binary payload: that needs a WASM reader (Phase 3) and
the viewer says so instead of showing fabricated data. Raw kore-3 payloads (no header) and non-KORE files are
reported as such, never guessed. Tests: `kore-python/test_viewer_header.py` (Python golden
re-implementation compared with a pinned expectation per fixture) and `docs/kore-header.test.js`
(node, for CI; not run in the authoring environment).
