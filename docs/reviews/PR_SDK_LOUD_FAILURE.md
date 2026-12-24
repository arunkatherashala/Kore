# Pre-registered exit tests: SDKs must fail loudly (review item 4.1)

Registered before any code change. These tests are not edited after this commit.

Rule: no SDK may silently drop or corrupt data. Scope: Node, Go, Ruby, PHP,
C# and Java SDKs. kore-ffi/ and workflows are untouched.

Verification status by toolchain available on the build machine:
Ruby and Java are run for real. Node, Go, PHP, C# are written in each SDK's own
test format but are UNVERIFIED (no toolchain here). No CI job runs any of them
today (the publish workflows do not run SDK tests); a job would have to be added.

## Ruby (verified; native library from cargo build of kore-ffi)

Ruby binds the typed FFI (validity-aware i64/f64/bool/str add and get, col_type).

- R1  Round trip of I64, F64, BOOL, STR columns (including nil values) returns equal data and types.
- R2  I64 values 2^53+1 and Int64 max/min round-trip exactly.
- R3  Writing an ARRAY, STRUCT or STR_DICT column raises an error whose message names the column and the type; no file is created.
- R4  Unknown dtype, or data not matching the declared dtype (e.g. a String in an I64 column), raises naming the column.
- R5  read_at_version, encrypt_aes256, decrypt_aes256, get_column_stats, get_bloom_filter still raise, and the message contains "not supported" and does not contain "pending".
- R6  The pre-existing Ruby tests still pass.

## Java (verified)

- J1  Encryption.deriveKey is deterministic for equal (password, salt, iterations), differs for a different password, and equals an independently computed PBKDF2-HMAC-SHA256 (single iteration, computed in the test with raw HMAC).
- J2  Encrypt then decrypt with a key derived from the same password round-trips; a key from a wrong password fails to decrypt.
- J3  KoreReader.readAtVersion throws UnsupportedOperationException instead of returning the latest version.
- J4  The pre-existing Java tests still pass.

## Node, Go, PHP, C# (UNVERIFIED, tests written, not run)

Each SDK, tests in its own format:
- X1  Writing a column of an unsupported type (string, bool, array, struct, dict) raises/returns an error naming the column and the type; nothing is dropped.
- X2  Writing an empty numeric column raises (it was silently skipped before).
- X3  Reading a file with a non-float64, non-int64 column raises naming column and type; i64 columns are read as integers (Node: raises if magnitude exceeds 2^53).
- X4  The Phase 3 methods still throw and the message says "not supported" (not "pending").
- C#  additionally: a column added with AddColumn<T>(List<T>) of long or double is written (the List versus array bug).
- Node additionally: no fallback writes JSON into a .kore file; an FFI failure propagates.
