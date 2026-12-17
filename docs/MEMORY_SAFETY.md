# Memory safety (pre-registered 2026-12-17)

## The bug

`persistence::load` returned `None` with only a warning when `memories.kore` failed to load.
`load_or_new` then started with an empty store and `next_id 1`, and the next save overwrote the old
file with no backup. On 2026-12-16 this wiped the memory store of a running brain when a newer
build was run against its home.

## The rules after this change

1. **Load failure never leads to an overwrite.** If a guarded state file exists but cannot be read
   (short or corrupt KORE container, missing payload, JSON that does not parse, missing required
   fields), the file is renamed to `<name>.corrupt-<UTC timestamp>` (never deleted), a loud
   `MEMORY SAFETY` line goes to stderr and a row is appended to `<owner>/memory_safety_events.kore`,
   and the path is put in **read-only recovery mode**: every later write of that path fails with an
   error until an explicit recovery step. For `memories.kore`, any tool call that would change the
   memory rows is undone and returns `memory store is read-only (recovery mode)`.
2. **Rotating backups.** Every overwrite of a guarded file (all writes through `aru_store`) first
   keeps the old file as `<name>.bak.1` and shifts older copies up to `.bak.5` (newest first, the
   oldest is dropped). The backup copy and the new file are each written to a temp file, fsynced and
   renamed into place.
3. **Format versions.** `memories.kore` carries `version` (currently 9). A file with
   `version <= 9` is loaded (older fields default). A file with a newer `version` that still parses
   is loaded but put in read-only mode in place (not renamed), so an older binary never downgrades a
   newer file. A file that does not parse is handled as in (1). The previous-format payload fixture
   `tests/fixtures_dev/kore-self/brain/payload.kore` must still load through the guarded reader.
4. **Recovery tool `self_memory_rebuild {from: "log", dry_run?, force?, release_all?}`.** Rebuilds
   memory rows from the versioned log's ingest events (`source = self_ingest`; kind = first tag,
   importance = the `importance:<x>` tag else 0.7, timestamp = `recorded_at`; forgotten events are
   skipped). Idempotent by SHA-256 of the content: rows whose content already exists are not added;
   existing rows are kept. Reports `scanned / added / skipped_existing`. Allowed only when the store
   is empty, or `memories.kore` is in read-only recovery mode, or `force = true`. A non-dry run lifts
   read-only mode for `memories.kore` (the recovery step); `release_all = true` also lifts it for the
   other quarantined state files (they then start fresh; the `.corrupt-*` copies stay).
5. **Dev-binary guard.** On by default (`KORE_SELF_DEV_GUARD=1`; `0` turns it off). If
   `<home>/<owner>/brain.lock` exists with a `sha256 =` line, the SHA-256 of the running binary
   differs from it, and the process is not started by watchbee (`KORE_SELF_WATCHBEE_MANAGED=1`, set
   by watchbee for its child), the process refuses to start on that home (exit 3) unless
   `--allow-home-write` is given. Homes without `brain.lock` (all tests) are not affected.

## Guarded state files (loaded at startup, rewritten whole)

| File | Writer | Holds |
|---|---|---|
| `memories.kore` (and legacy `memories.kore.json` on read) | `persistence::save` | memory rows, identity, consciousness, dream, shadow, predictive, social, mortality, evolution, broadcast, assistant, next_id |
| `becoming.kore` | `persistence::save_becoming` | needs, temporal self, story, becoming |
| `life_state.kore` | `save_life_state` | life state |
| `learning_history.kore` | `save_learning_history` | learning history |
| `current_plan.kore` | `write_plan` | current plan |

Backups and the read-only check apply to every file written through `aru_store` (also
`research_claims.kore`).

## Exit tests (temp homes only)

- (i) A corrupt `memories.kore` is renamed to `.corrupt-*` with its original bytes, the store is
  read-only, `self_ingest` returns the read-only error and adds no row, and a save does not create a
  new `memories.kore`.
- (ii) 6 saves leave exactly 5 backups `.bak.1`..`.bak.5`; `.bak.1` loads as the 5th save.
- (iii) With N ingest events in the log and an empty store, `self_memory_rebuild` adds N rows; a
  second run (`force = true`) adds 0; `dry_run` adds nothing.
- (iv) With `brain.lock` pinning another build id, the binary started without watchbee exits 3 and
  writes nothing; with `--allow-home-write` it runs.
- (v) Corrupt `life_state.kore` and `becoming.kore` are each renamed and their writes refused; the
  previous-format fixture loads; a newer-version `memories.kore` loads read-only in place.
