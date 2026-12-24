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
