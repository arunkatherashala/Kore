# SDK CI jobs and zero-loss typed columns (review item 3)

Pre-registered before any code change. The exit tests below are not edited after this commit;
results are appended in a separate section after CI has run.

Verification status: this build machine has no Node, Go, PHP or .NET toolchain. The new jobs and the
Node, Go, PHP and C# code are UNVERIFIED until GitHub Actions runs them. Ruby and Java are
the only SDKs already run for real.

## Scope

1. New workflow `.github/workflows/sdk-ci.yml` (push and pull_request): build kore-ffi (release,
   ubuntu) once, then run each SDK's own tests against that library: Node, Go, PHP, C#, Ruby, Java.
   No `continue-on-error`, no `|| true`.
2. Node, Go, PHP, C# bind the typed FFI exactly like Ruby (validity-aware add/get for i64, f64, bool,
   str; null rows kept). Anything not bound still fails loudly (ARRAY, STRUCT, STR_DICT, unknown).
   Node returns int64 values beyond 2^53 as BigInt so they round-trip exactly.
3. The earlier loud-failure tests X1 that expected STR and BOOL columns to be rejected are replaced
   by round-trip tests (the types are now stored); ARRAY, STRUCT, STR_DICT rejection stays.

## Exit tests

- E1  `sdk-ci.yml` exists and defines jobs `build-ffi`, `node`, `go`, `php`, `csharp`, `ruby`, `java`;
      `grep -E "continue-on-error|\|\| *true"` over it finds nothing.
- E2  Each of Node, Go, PHP, C# has exactly 4 new typed tests mirroring kore-ruby/test_loud_failure.rb R1-R4:
      T1 round trip of I64, F64, BOOL, STR with nulls (nulls kept as null/nil; Go and C# nulls only in BOOL and STR,
      numeric nulls on read raise); T2 int64 2^53+1, max, min exact; T3 ARRAY, STRUCT, STR_DICT raise naming
      column and type and create no file; T4 unknown dtype or mismatched data raises naming the column.
- E3  The jobs exist and run on the first branch push (each job reaches its test step or fails with a log).
- E4  Pass/fail per SDK after CI: recorded below in "Results (after CI)". Expected to find failures; a failure
      is a finding, not an edit of E1-E4.
- E5  Ruby and Java jobs: pass count equals what runs locally (Ruby 2 files, Java mvn test).

## Results (after CI)

(not run yet)
