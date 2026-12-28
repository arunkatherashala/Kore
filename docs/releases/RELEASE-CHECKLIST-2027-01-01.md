# KORE FileFormat — release checklist, 1 January 2027

Status: **prepared, NOT released.** Nothing in this list has been published.
Sai asked for the fix to be scheduled for a 1 January release; the steps below
are to be run on that day, with Sai's go-ahead, following `docs/RELEASING.md`.

## What this release fixes

- Silent column drop: damaging a byte in the `# Layout: kore-3` header made
  `read_file`, `to_pandas`, `to_arrow` and `kore inspect` return only the
  numeric columns, with no error. A kore-3 payload now requires exactly one
  known `# Layout:` line; a missing/damaged/unknown/duplicate layout, a layout
  that disagrees with the payload, or a header schema that disagrees with the
  payload is a loud `ValueError` in every reader, including `kore_header`,
  `kore inspect` and MCP `kore_inspect`. Pre-Layout legacy envelopes
  (version-2 payload, no Layout line) and `.hkore` files stay readable.
- Pandas nulls: `to_pandas` preserves `None` (nullable `Int64` / `Float64` /
  `boolean` dtypes for columns containing nulls; plain dtypes otherwise)
  instead of failing on `int(None)` / `float(None)`. `from_pandas` stores
  missing values (`None` / `NaN` / `NaT` / `pd.NA` in string/object columns,
  `pd.NA` in nullable columns) as `None`, never as the literal string `'nan'`.
  A float `NaN` in a plain float64 column still stores as NaN.

Regression tests: `kore-python/test_layout_and_pandas_nulls.py` (14 tests).

## Before 1 January

- [ ] CI green on the exact `fileformat` commit to be promoted
      (`gh run list --workflow ci.yml --commit <sha>`), including the native
      library jobs that cannot run in a bare checkout.
- [ ] `kore-python` test suite passes with the native library present
      (in a bare checkout without kore-ffi, 31 native-dependent tests fail
      both before and after this fix; that is the environment, not a regression).
- [ ] Reviewer re-test: damaged `# Layout:` byte now errors in `read_file`,
      `to_pandas`, `to_arrow`, `kore inspect`; pandas null round-trip clean.
- [ ] Confirm no other unreleased `fileformat` commits should be held back
      from `stable` (promotion releases everything up to the chosen commit).

## On 1 January 2027 (Sai's go-ahead required)

1. [ ] Check the repository variable `RELEASE_HOLD` is not `true`.
2. [ ] Promote: fast-forward `stable` to the green `fileformat` commit
       (commands in `docs/RELEASING.md`; never `--force`).
3. [ ] Dry run first: Actions → "Publish to PyPI" → Run workflow →
       `dry_run=true`; inspect the `pypi-dist` artifact.
4. [ ] Start the release workflow by hand (1 Jan 2027 is not the Sunday
       03:00 UTC cron slot). Default patch bump: 1.9.0 → 1.9.1.
       Choose a minor bump in the manual run only if Sai wants one.
5. [ ] Watch: version bump commit on `stable`, tag `v1.9.1`, publish jobs
       (PyPI, GitHub Release, npm, crates, RubyGems, Maven, NuGet) and the
       merge-back of `stable` into `fileformat`.
6. [ ] Verify after publish: `pip install -U kore-fileformat` in a clean
       venv shows the new version; damaged-layout file errors loudly;
       `to_pandas`/`from_pandas` null round-trip works; PyPI page updated.
7. [ ] Update `CHANGELOG.md`: move the Unreleased fixed entries under the
       released version with the date. (The Unreleased section still says
       "Next release: 1.9.0" although 1.9.0 is already on PyPI — clean that up
       in the same edit.)
8. [ ] Tell the reviewer the fix is released, with the version number.

## Rollback / hold

- Before promotion: do nothing; `fileformat` alone never publishes.
- After promotion but before the workflow runs: set `RELEASE_HOLD=true`.
- After publish: PyPI versions cannot be replaced; fix forward with a new
  patch release. Yank only if the release is actively harmful.
