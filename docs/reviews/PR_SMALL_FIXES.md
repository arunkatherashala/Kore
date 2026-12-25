# PR small fixes: from_arrow types, version check coverage

Pre-registered before any change. Exit tests are fixed and are not edited afterwards.

## Scope
1. `kore-python/kore_fileformat.py` `from_arrow`: no Arrow type may be converted silently into a different type.
   The file header has file-level key/value metadata only (no per-column metadata), so no lossless tag is invented:
   types without a native KORE dtype RAISE `TypeError` naming the column and the Arrow type.
   Accepted (value-exact, documented): integers (int8..int64, uint8..uint32, uint64 only when every value fits int64),
   floats (float16/32/64 widen to F64 exactly), bool, string/large_string/string_view, dictionary of those strings (decoded).
   Rejected with a clear error: date32/date64, timestamp, time32/time64, duration, decimal, binary/large_binary/fixed_size_binary,
   list/struct/map/union, null type, dictionary of non-string, uint64 with a value above int64 max, anything else.
2. `scripts/check_versions.py`: covers every place a version appears; fails on drift; passes on the current tree;
   known-different constants are either asserted equal to the manifest or pinned in an allow-list with a comment.

## Exit tests
1. `from_arrow` raises `TypeError` containing the column name and the Arrow type for each of: date32, date64, timestamp (with and
   without tz), time32, time64, duration, decimal128, binary, large_binary, fixed_size_binary, list, struct, null, dictionary<int,int64>.
2. Raise happens before any file is written (target path does not exist afterwards).
3. Exact round trip (`to_arrow` of the written file equals the values, nulls kept) for int64, int32, uint32, float64, float32,
   bool, string, large_string, dictionary<string>; uint64 within range round-trips, uint64 above int64 max raises.
4. Existing kore-python pytest files touching from_arrow still pass (test_r3_speed.py, test_kore_fileformat.py).
5. `python -I scripts/check_versions.py` exits 0 on the tree.
6. Self-test `scripts/test_check_versions.py`: on a temp copy, mutating each of these makes the check exit 1: root pyproject,
   kore-python/pyproject, setup.py (hard-coded version added), kore-store/kore-ffi/kore-py Cargo pins, standalone Cargo, package.json,
   composer.json, csproj, C# constant, gemspec, Ruby constant, Go constant, go.mod comment, pom.xml, VERSION, a README pin,
   USER_GUIDE pin, `__version__`, the `created_by` string, CHANGELOG top entry ahead of manifest. The unmutated copy exits 0.
7. `git diff --name-only origin/fileformat` touches only kore-python/kore_fileformat.py, kore-python/README.md, a new from_arrow test file,
   scripts/check_versions.py, scripts/test_check_versions.py, CHANGELOG.md, this doc; no `kore-store/` or `kore-core/` change.
