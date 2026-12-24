# Placeholder: canonical kore-3 fixtures

Review section 7 defines one canonical format (envelope plus kore-3 payload). Its accept fixtures
(default, nulls, row groups, encrypted, version log under the kore-3 layout) and their digests do not
exist yet: the canonical writer is being built by another owner.

When they land: add the files here, add one `accept` row per file to `../manifest.tsv` with digest id
`T` (same 3000-row table, see `../../conformance/README.md`), set `ok` for every reader that must read
them, and move the Java canonical rows from `refuse` to `ok`. Do not weaken any refusal row.
