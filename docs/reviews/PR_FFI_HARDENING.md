# PR: kore-ffi hardening (review 2026-12-24, section 4.4)

Scope: kore-ffi/ only (source, include/kore.h, tests, docs). No ABI change.

## Changes
1. Every `extern "C"` export body runs inside `catch_unwind`; a panic is turned
   into the crate's existing error convention (null pointer / -1 / 0 / unit per
   return type, plus `kore_last_error()` text beginning "panic"). Panics never
   cross the C boundary.
2. `include/kore.h` regenerated from the real exports (script, since cbindgen
   is not available offline) plus a test that keeps it in sync.
3. Published ABI unchanged.

## Exit tests (pre-registered; not to be changed after measuring)
- E1 Guard coverage: a source-scan test finds N exports and N guarded bodies; N == 55, guarded == 55.
- E2 Forced panic: with a test-only panic injector, each of the 55 exports is
  called with null/zero arguments; all 55 return (no abort), return value equals
  the type default (null / -1 / 0 / void), and `kore_last_error()` is non-null and
  contains "panic" for every export that can report an error.
- E3 At least one real (non-injected) panic path through an export is exercised and yields an error code.
- E4 Header sync: set of function names in kore.h == set of `#[no_mangle]` exports (55/55, no extras, no missing); parameter and return types match the Rust signatures; exactly one include guard; nothing but whitespace after the final `#endif`.
- E5 Header compiles as C (gcc, clang or cl) with warnings-as-errors when a compiler exists on the machine; otherwise reported as "not run" (not a pass).
- E6 `cargo test -p kore-ffi`: 0 failures; test count >= baseline measured on origin/fileformat.
- E7 Python suite run with KORE_FFI_LIB pointing at the new DLL: same pass/fail counts as with the baseline DLL built from origin/fileformat (no new failures).
- E8 Fixture bytes: kore_write_bytes / kore_encrypt-free paths on fixed blocks produce byte-identical output from baseline and new DLLs (SHA-256 equal); baseline-written bytes read back identically by the new DLL.
- E9 Exported symbol set of the new DLL == baseline DLL (name-for-name), parsed from the PE export table.
