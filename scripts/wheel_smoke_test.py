"""Smoke test for an INSTALLED kore-fileformat platform wheel. Run it from outside the repo:

    python scripts/wheel_smoke_test.py <repo>/tests/fixtures/canonical

Fails (non-zero exit, loud message) when the bundled native library is missing or unusable.
With --pure it tests the pure-Python fallback wheel (or an installed sdist) instead: the package must
contain no native library and must write and read without one.
"""
import os
import sys
import tempfile
from pathlib import Path


def fail(msg):
    print(f"SMOKE TEST FAILED: {msg}", file=sys.stderr)
    sys.exit(1)


def main():
    args = sys.argv[1:]
    pure = "--pure" in args
    if pure:
        args.remove("--pure")
    if len(args) != 1:
        fail("usage: wheel_smoke_test.py [--pure] <canonical fixtures dir>")
    fixtures = Path(args[0])
    if os.environ.get("KORE_FFI_LIB"):
        fail("KORE_FFI_LIB must be unset: the test must use the bundled library")
    import kore_fileformat as kore

    pkg = Path(kore.__file__).resolve().parent
    if "site-packages" not in pkg.parts:
        fail(f"kore_fileformat imported from {pkg}, not from an installed wheel")

    # 1. native available and bundled
    bundled = [p for p in (pkg / "_kore_native").glob("*kore_ffi*")] if (pkg / "_kore_native").is_dir() else []
    if pure:
        if bundled:
            fail(f"the fallback package contains a native library: {bundled}")
        if kore.KoreFFI.is_available():
            fail("a native library was found outside the package; the fallback was not tested")
        print("native library: none (pure-Python fallback)")
    else:
        if not bundled:
            fail(f"no native library in {pkg / '_kore_native'}: this wheel does not bundle kore-ffi")
        if not kore.KoreFFI.is_available():
            fail("KoreFFI.is_available() is False although the library file is present")
        loaded = Path(kore.KoreFFI.get_library()._name).resolve()
        if pkg not in loaded.parents:
            fail(f"library loaded from {loaded}, not from the package dir {pkg}")
        print(f"native library: {loaded}")

    # 2. write/read round trip through the default layout
    cols = [
        kore.Column("id", kore.DataType.I64, [1, 2, 3, None]),
        kore.Column("x", kore.DataType.F64, [1.5, None, 3.25, 4.0]),
        kore.Column("name", kore.DataType.STR, ["a", "bb", None, "dddd"]),
    ]
    block = kore.DataBlock(cols, 4)
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "smoke.kore"
        kore.write_file(path, block)
        got = kore.read_file(path)
    if got.num_rows != 4:
        fail(f"round trip returned {got.num_rows} rows, expected 4")
    for want, have in zip(cols, got.columns):
        if want.name != have.name or list(want.data) != list(have.data):
            fail(f"round trip mismatch in column {want.name}: {have.data}")
    print("round trip: ok")

    # 3. canonical kore-3 read
    fx = fixtures / "table_plain.kore"
    if not fx.is_file():
        fail(f"canonical fixture not found: {fx}")
    blk = kore.read_file(fx)
    if blk.num_rows != 3000 or len(blk.columns) != 5:
        fail(f"kore-3 fixture: {blk.num_rows} rows, {len(blk.columns)} columns (expected 3000, 5)")
    nulls = sum(1 for v in blk.columns[0].data if v is None)
    if nulls != 300:
        fail(f"kore-3 fixture column 'i' has {nulls} nulls, expected 300")
    print("kore-3 canonical read: ok")
    print("SMOKE TEST PASSED")


if __name__ == "__main__":
    main()
