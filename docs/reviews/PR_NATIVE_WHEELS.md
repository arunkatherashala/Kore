# Pre-registered exit tests: native library in the Python wheels (review Phase 4)

Registered before any code change. These tests are not edited after this commit.

Problem: `pip install kore-fileformat` ships no native library, so pip users run the
pure-Python fallback (read 478-787 ms against 78 ms for Parquet) and cannot read
canonical files at all. Goal: platform wheels that carry the kore-ffi shared library
(Windows x64, Linux x86_64 manylinux, macOS arm64 and x64); the pure-Python sdist stays
as the fallback path. No publishing, no version bump, no release in this change.

## Local, Windows x64 (verified on the build machine)

- W1  A wheel built from the repo root with the staged kore_ffi.dll is a platform wheel
      (tag ends `win_amd64`, not `none-any`) and contains `_kore_native/kore_ffi.dll`.
- W2  Installed into a fresh venv, with KORE_FFI_LIB unset and no repo checkout on the
      path, `KoreFFI.is_available()` is True and the loaded library path is inside the
      installed package directory.
- W3  The kore-python test suite, run against the installed wheel (not the source tree),
      passes with no new failures against the baseline run from the source tree.
- W4  Building with KORE_REQUIRE_NATIVE=1 and no staged library fails with a clear error
      (no silent pure wheel).
- W5  Building without a staged library and without KORE_REQUIRE_NATIVE yields a pure
      `py3-none-any` wheel (the fallback path still works).
- W6  Library discovery order: package dir first, then KORE_FFI_LIB, then the existing
      paths (unit test, monkeypatched).

## CI workflow, written but NOT run locally (Linux and macOS UNVERIFIED)

- C1  `.github/workflows/build-wheels.yml` is new, has no publish step, no
      continue-on-error and no `|| true`; matrix: windows x64, linux x86_64 (manylinux),
      macos arm64, macos x64.
- C2  Each matrix job installs the built wheel into a clean venv and runs
      `scripts/wheel_smoke_test.py`: native available, library inside the package, write
      and read round trip, kore-3 canonical read. It fails if the library is missing.
- C3  `publish-pypi.yml` is not changed unless a refusal step is safe; otherwise the gap
      is documented.
