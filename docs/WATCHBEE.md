# watchbee — the brain's own supervisor (pre-registration)

Status: pre-registered before any code. The exit tests below are frozen; code is judged against them.

## What it does

`kore-self --watchbee [--port 7981] [--owner <name>]` (alias: `--supervise`)

- Starts the brain daemon as a child process: the same binary in daemon mode
  (`kore-self <owner> live <port>`), or the binary named in `<home>/<owner>/brain.lock`
  (`binary = <path>` and `sha256 = <hex>`). A binary whose SHA-256 differs from the lock is
  never started; the refusal is logged and re-checked every 60 s.
- Single instance: an exclusive OS file lock on `<home>/watchbee.lock`, the holder's PID in
  `<home>/watchbee.pid`. A second watchbee refuses and exits. A PID file naming a dead process
  (stale lock) is taken over and logged.
- If the port is already served by another process, no second daemon is started: the wait is
  logged and the port is re-checked every 60 s.
- Restart on exit, crash or failed health check with backoff 5 s, 10 s, 30 s, 60 s (capped at
  60 s); the backoff resets after 10 min of healthy running. Health = the daemon answers a
  JSON-RPC `ping` line on 127.0.0.1:<port>.
- Kill switch: `watchbee = off` (or `supervisor = off`) in `<home>/<owner>/controller.txt`
  stops the child and exits watchbee. The controller is re-read every tick (1 s).
- Logs: typed rows in `<home>/watchbee_log.kore` (ts, event, detail, pid, code, delay_ms) for
  start, exit, restart, backoff, health_fail, hash_refusal, lock_held, stale_takeover,
  port_wait, stop. A short human line per event in `<home>/watchbee.log`. No JSON/JSONL files.
- Network: binds and connects 127.0.0.1 only; nothing else.
- Never creates scheduled tasks, services or registry entries. Start at login is a manual
  Startup-folder shortcut (`scripts/watchbee_startup.md`).

## Exit tests (temp home via KORE_SELF_HOME, ephemeral ports, fake child)

A test-only fake child (honoured only when `KORE_WATCHBEE_TEST=1`) serves pings and obeys a
command file (`ok`, `crash`, `hang`). In test mode one time unit is a few milliseconds instead
of 1 s; schedules are the same in units.

- (i) Child crash -> restarted; the backoff rows follow 5, 10, 30, 60, 60 units.
- (ii) A second watchbee on the same home refuses (lock held, row `lock_held`, non-zero exit);
  a PID file naming a dead process is taken over (row `stale_takeover`) and the child starts.
- (iii) Port already served by another listener -> no daemon started (no `start` row), rows
  `port_wait` logged.
- (iv) brain.lock hash mismatch -> no daemon started, row `hash_refusal` logged.
- (v) Controller `watchbee = off` -> child stopped (port no longer served), row `stop`,
  watchbee exits 0.
- (vi) Health ping failure (child alive but not answering) -> row `health_fail` and a restart.

All existing tests and goldens unchanged.

## Amendment 1 — self-detach and mutual watch (pre-registered before code)

The text above is frozen. This amendment adds behaviour; nothing above changes.

- Self-detach: `kore-self --watchbee` by default re-launches itself as a detached process
  (Windows: `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB`; if the job
  forbids breakaway it retries without it and logs `breakaway_denied`; Unix: `setsid`), stdio to
  null, working dir = the binary's folder. The launcher exits 0 once the detached watchbee holds
  the lock (row `detach`) or found another one already holding it (row `already_running`).
  `--foreground` keeps the old in-terminal behaviour. In test mode (`KORE_WATCHBEE_TEST=1`)
  foreground is the default so the exit tests above run unchanged; `--detach` forces detaching.
- Daemon children are started without a console window; watchbee records the daemon in
  `<home>/watchbee_daemon.pid` (`<pid> <port>`).
- Mutual watch: a daemon started by watchbee checks every 60 s (60 units) that the PID in
  `<home>/watchbee.pid` is alive. If not, and `watchbee = off` is not set, it starts a detached
  watchbee (row `respawn_watchbee`).
- Adopt: a watchbee that finds its port served, `watchbee_daemon.pid` naming a live process on
  that port, and a ping answer, adopts that daemon (row `adopt`) instead of starting a second
  one. It watches it by PID and ping and restarts it only if it dies or fails health checks.
- Never two daemons, never two watchbees: the lock and port checks above stay.
- Log rows from different processes are serialised by an OS lock on `<home>/watchbee_log.lock`.
- Still no scheduled tasks, services or registry entries are created; optional Task Scheduler
  steps for the owner to do by hand are in `scripts/watchbee_startup.md`.

### Exit tests (temp home, ephemeral port, fake child)

- (vii) `--watchbee --detach` launcher exits 0; the detached watchbee keeps running and holds the
  lock (PID file names a live process other than the launcher, port answers ping, row
  `detach`); `watchbee = off` stops it and the port is released.
- (viii) Kill the watchbee process -> the daemon starts a new watchbee within 2 guard intervals
  (row `respawn_watchbee`), which adopts the existing daemon (row `adopt`, daemon PID unchanged).
- (ix) Kill the daemon (adopted) -> watchbee restarts it (new PID, port served again).
- (x) With `watchbee = off` set after the watchbee dies, nothing respawns (no
  `respawn_watchbee` row after 3 intervals).
- (xi) Two launches -> one watchbee (one `watchbee_start` row), one daemon (one `start` row).
