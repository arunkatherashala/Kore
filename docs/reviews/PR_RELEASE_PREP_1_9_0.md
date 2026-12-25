# PR: release preparation for 1.9.0 (native wheels on PyPI, release notes)

Pre-registered before any change. The exit tests below are not edited afterwards; results are
appended in a separate section. Nothing in this branch publishes, tags or bumps a version.

## Scope

1. `publish-pypi.yml` ships what `build-wheels.yml` builds: Windows x64 and Linux x86_64 platform
   wheels with the bundled kore-ffi library, the sdist, and a `py3-none-any` fallback wheel. macOS
   wheels are added only when they were built and smoke-tested in the same run; a macOS job that
   fails, is cancelled or never gets a runner does not stop the publish (bounded wait).
   New dispatch input `dry_run`: build, smoke-test, verify and upload artifacts, never publish.
2. `docs/releases/RELEASE-NOTES-1.9.0.md`, used by `publish-release.yml` as the GitHub Release body
   when a notes file for the tag's version exists. CHANGELOG `[Unreleased]` names the coming 1.9.0.
3. The auto-deploy version bump must work for 1.9.0 on this tree.

## Exit tests

- E1  Every workflow file parses as YAML; every `run:` block of the changed workflows passes `bash -n`
      (after `${{ }}` is replaced by a placeholder). `actionlint` is run if present, else reported as not run.
- E2  Publish safety, asserted on the parsed YAML: exactly one step in publish-pypi.yml calls `twine upload`;
      its job needs the guard and the assemble job, and its `if` requires guard success, `!inputs.dry_run`
      and a `refs/tags/v` ref; the only trigger is `workflow_dispatch`; `build-wheels.yml` has no publish
      step; only macOS matrix entries may be non-fatal.
- E3  `scripts/check_dist.py` accepts {linux, windows, sdist, fallback} with 0, 1 or 2 macOS wheels, and refuses:
      a platform wheel without the library, with the wrong library kind, a fallback wheel that contains a
      library, a missing linux wheel, a missing windows wheel, a missing sdist, a missing fallback, a duplicate
      platform, an unknown platform tag, a `linux_x86_64` (not manylinux) tag, a wrong version, a stray file.
- E4  The fallback wheel built locally from this tree is `py3-none-any`; installed into a clean venv it passes
      `scripts/wheel_smoke_test.py --pure`; the same wheel fails the test without `--pure`.
- E5  The macOS wait loop, extracted from the workflow and run with a stubbed `gh`: ends early when both jobs
      are completed, ends at the limit when a job stays queued, exit status 0 in both cases.
- E6  The bump step, extracted from auto-deploy.yml and run on a temp copy with OLD = current, NEW = 1.9.0:
      `check_versions.py --expect 1.9.0` exits 0; every file it changes is in the ALLOWED list of all
      publish guards. The unmodified tree passes `check_versions.py`; `scripts/test_check_versions.py` passes
      on the tree and on the bumped copy.
- E7  Release body: for tag v1.9.0 the notes file is selected; for a version without a notes file the generated
      body is used.
- E8  Notes: every KB and ms figure in the notes occurs in the cited benchmark files; no "N x faster/smaller"
      multiplier; the macOS fallback statement is present.
- E9  `git diff --stat origin/fileformat` touches no file in kore-store/ or kore-core/ and no reader, writer or
      SDK source; `git tag` and the remote are unchanged.

## Cannot be verified on this machine (known in advance)

GitHub Actions behaviour itself (reusable workflow calls, artifact hand-over, runner labels), the Linux and
macOS wheel builds, and the PyPI upload. The dry run on GitHub is the check for all but the upload.

## Results (appended after measuring; the tests above are unchanged)

- E1 pass: 12 workflow files parse (ruamel.yaml), 86 `run:` blocks pass `bash -n`. `actionlint`: not run (not installed).
- E2 pass. E3 pass: `scripts/test_check_dist.py`, 17 tests (3 accept, 14 refuse).
- E4 pass on Windows: the local fallback wheel passes `--pure` and fails without it. The sdist also passes `--pure`
  (built with the already installed setuptools, no network).
- E5 pass: both jobs completed = 1 poll; one job queued = stops at the limit; exit status 0; warning printed.
- E6 pass: 22 files changed, all in the 8 guard lists. Before this branch the bump did not touch
  `kore-python/pyproject.toml` and `kore-ffi/README.md`, which `check_versions.py` checks, so every release would have
  stopped at that step. Both are now in the bump and in the guard lists.
- E7 pass. E8 pass: 31 figures, all found in the benchmark files; no multiplier. E9 pass.

Seen in the two earlier `build-wheels.yml` runs on GitHub: the Linux, Windows and sdist jobs succeeded, `macos-14` was
cancelled and `macos-13` stayed queued. The macOS entries now use `macos-15` and `macos-15-intel`; whether these get a
runner is not known.

Not verified: the changed workflows on GitHub (reusable calls, artifact hand-over, macOS), and the PyPI upload with
several wheels. The fallback smoke test on Linux runs for the first time in the dry run.
