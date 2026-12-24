# PR: honest descriptions, version drift, green-but-empty pipelines

Source: docs/reviews/REVIEW-2026-12-24.md sections 4.3, 4.4, 5.
Scope: text, metadata and workflow YAML only. No reader/writer/format/ABI
logic change. No manifest version bump.

## Exit tests (pre-registered, not to be changed after measuring)

1. `python scripts/check_versions.py` passes, including new checks that
   cover VERSION, READMEs and guides.
2. Every edited workflow YAML parses with `yaml.safe_load`; `actionlint`
   is run if available.
3. `git diff --stat origin/fileformat` touches no `.rs` file and no `.py`
   file other than `scripts/check_versions.py`.
4. `cargo build --offline` of the workspace still succeeds if cheap;
   kore-python tests are unchanged (not run).
5. A grep of the diff for the owner's employer abbreviation returns 0.

## Rules

- clippy and fmt become blocking in CI only if they pass locally today;
  otherwise they stay non-blocking and a TODO is recorded below.
- npm / Maven / Go native-library problems are not fixed here; guard or
  follow-up only.

## What changed

Item 2, honest descriptions (text and metadata only)
- Removed "all 11 ACID features" and "8-language FFI" claims from the Node, PHP,
  Ruby, C# and Maven manifests, SDK READMEs and source headers; they now say
  early-preview binding / target feature set.
- README headline "59x DuckDB / 84x Spark" replaced by a measured-and-caveated
  statement (no new numbers); the benchmark footnote says the Spark column is
  from different hardware and results are not independently reproduced.
- "8 language SDKs" now reads as 8 SDK directories, Python being the only
  full-format SDK. "Zero dependencies" limited to the Rust core.
- Go release text no longer says "pure Go" (it is cgo and needs the native
  library) and uses the module path from `kore-go/go.mod`.
- `maven/pom.xml` license aligned to MIT (the root `LICENSE` is MIT; clear).
- README notes S3 signing is an unsent stub and GPU is a CPU fallback.

Item 4, versions
- `VERSION`, user guide, SDK README pins (1.7.30, and 1.6.39 in kore-go) and
  one stale README comment now say 1.8.21.
- `scripts/check_versions.py` also checks `VERSION` and the pins in the READMEs
  and user guide. `auto-deploy.yml` now bumps `VERSION`, `README.md` and
  `docs/USER_GUIDE.md`, and every publish guard allow-list includes them
  (otherwise the new check would break the release job).
- CHANGELOG: note that entries 1.7.17 to 1.8.21 are not backfilled.
- Not changed, listed: in-code runtime constants equal to 2.0.0 in
  `kore-go/kore_fileformat.go` (Version), `kore-node/kore_fileformat.ts`
  (version), `kore-php/KoreFileFormat.php`, `kore-ruby/kore_fileformat.rb`
  (VERSION) and `csharp/Kore.FileFormat/KoreFileFormat.cs` (Version). Their own
  unit tests assert 2.0.0, so they are test-relevant; they report the format
  generation, not the package version. Owner decision.
- `kore-python/pyproject.toml` says 1.8.0 (a second Python manifest, not
  covered by the checker). Not bumped here by rule. Owner decision.

Item 3, pipelines
- RubyGems: correct gemspec path (`kore-ruby/kore_fileformat.gemspec`); gemspec
  files list fixed to what exists (`kore_fileformat.rb`, `README.md`,
  require path "."); job fails if no gem, if the gem lacks `kore_fileformat.rb`,
  if the gem version differs from the tag, or if the API key is unset. All
  `continue-on-error` removed. Gem build verified locally.
- NuGet: `|| true` and the false "Completed" summary removed; fails when no
  package is produced. No auth invented: with no key or login step the push
  fails loudly until the owner configures one.
- auto-deploy: dispatch failures are counted and fail the job (tag is already
  pushed; the summary lists workflows to run by hand).
- Deleted `publish-all-platforms.yml` (refs nonexistent `nodejs/`, `hadoop/`)
  and `publish-ruby.yml` (nonexistent `kore-fileformat-ruby/`, duplicate job).
- Benchmark CI: copies `libkore_ffi.so` to the `kore_ffi.dll` name the script
  loads (ctypes loads ELF regardless of extension) and sets pipefail. Not run
  here; the job still asserts nothing about results.
- Lint: `cargo fmt --check` reports about 3500 diffs, so fmt stays
  non-blocking. Clippy was not run locally (disk below the safe limit for a
  full workspace build), so it stays non-blocking too. `|| true` replaced by
  `continue-on-error` so a failure is visible. TODO(owner): run `cargo fmt
  --all` once, run clippy clean, then drop `continue-on-error`.

## Follow-ups not done (need owner decision or real work)
- npm, Maven, Go ship no native library. A guard that fails the publish would
  turn every release red, so it was not added. Fix is the bundling work (review 4.2).
- Go subdirectory module needs tags of the form `kore-go/vX.Y.Z`; the current
  `vX.Y.Z` tag does not resolve for `go get`. Module path case (`kore` in
  go.mod vs `Kore` repo) also needs a decision.
- Maven upload is unsigned; ruby/php/node wrappers locate the native library by
  repo-relative path.
- `actionlint` is not installed here; YAML was parsed with Ruby Psych because
  the Python used here has no `yaml` module.
