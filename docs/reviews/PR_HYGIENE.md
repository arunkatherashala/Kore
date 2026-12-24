# PR hygiene (review item 9, section 4.4)

Pre-registered before any change. Exit tests are fixed and are not edited afterwards.

## Scope
- `git rm --cached` only (files stay on disk), plus `.gitignore` and `git mv` of root scratch scripts.
- No edits to source files, tests or workflows. No history rewrite.
- A class is untracked only if no CI workflow, test, build script, doc link or SDK packaging file references it.
- A root script moves to `scripts/scratch/` only if nothing references it, it does not locate files relative to its own path, and no script that references it (or that it references) stays behind.

## Exit tests
1. Tracked size (sum of `du -k` over `git ls-files`) and file count recorded before and after; after is smaller.
2. `cargo build --offline --workspace` passes in the worktree.
3. `kore-python` tests collect (`python -I -m pytest --collect-only`, exit 0, or `unittest discover` loads without error if pytest is missing).
4. `git diff --stat origin/fileformat` shows: deletions only from the index (files still on disk), `.gitignore`, `docs/reviews/PR_HYGIENE.md`, and renames into `scripts/scratch/`.
5. `git diff --name-only origin/fileformat -- 'kore-*/src'` is empty; no file under `.github/` changed.
6. Every untracked class is still on disk after the change (nothing deleted from the working tree).
7. Secret / personal-data scan of tracked files reports paths only (no values).

## Classes considered
venv_build, root node_modules, .NET bin/obj, KoreTest.class, generated benchmark/test outputs at root, benchmark data (tpch_1m.*), delta test dir, release zips, root scratch scripts.
