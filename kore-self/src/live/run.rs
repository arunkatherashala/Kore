//! The gate and the polling loop of the live checker (tool layer: it reads the controller, the KILL file, the
//! one opted-in folder, and appends to the owner's log and KORE tables). The folder is only read.
//!
//! Gate (each refusal audited, source `authorize`): controller.txt parses (fail closed); `live_watch = on`
//! (default off); `live_folder` equals the CLI folder after canonicalisation; no KILL file; `authorize()` allows
//! `live_watch` (tier L2); free disk above `live_min_free_disk_mb`. The controller and KILL are re-read before
//! every poll, KILL before every file and every step, and during the pause (every 100 ms).

use super::learn::{self, State, OWNER_SOURCE, SOURCE};
use super::table::{self, Table};
use super::{check_table_par, check_table_with, finding_id, Check};
use crate::authorize::{self, Outcome, BEING_ACTOR};
use crate::being::live_ctl::{self, LiveCfg};
use crate::versioned::{now_iso, Batch, EventRow, NewEvent, NewRevision, RevisionRow};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

pub const AUTH_TOOL: &str = "live_watch";
pub const DIR: &str = "live";
pub const JOURNAL: &str = "journal.kore";
pub const HEALTH: &str = "health.kore";
pub const MAX_LISTED: usize = 10_000;
/// Week 3 (`live_auto_resume`): the run lock file and the resume limits (docs/live_design.md).
pub const LOCK: &str = "run_lock.kore";
pub const MAX_RESUMES_PER_DAY: usize = 3;
pub const RESUME_MIN_FREE_MB: u64 = 8192;

/// A held run lock: an OS file lock on `run_lock.kore`, released by the OS when the process ends (also after a
/// crash or a reboot), so a stale lock never blocks a new run.
pub struct RunLock {
    _f: std::fs::File,
}

/// Take the run lock of `owner`. Err: another live run of this owner holds it (or the file cannot be used).
pub fn take_lock(owner: &str) -> Result<RunLock, String> {
    let d = live_dir(owner);
    let _ = crate::safety::create_private_dir(&d);
    let p = d.join(LOCK);
    if !p.exists() {
        let row = json!({ "purpose": "live run lock: an OS file lock is held on this file while a live run of the owner runs", "created": now_iso() });
        if crate::kore_rows::write(&p, &[row]).is_ok() {
            crate::safety::set_private(&p);
        }
    }
    let f = std::fs::File::open(&p).map_err(|e| format!("the run lock {LOCK} cannot be opened: {e}"))?;
    match f.try_lock() {
        Ok(()) => Ok(RunLock { _f: f }),
        Err(std::fs::TryLockError::WouldBlock) => Err(format!("another live run of this owner holds the run lock {LOCK} (already running)")),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("the run lock {LOCK} cannot be taken: {e}")),
    }
}

fn tagged(e: &EventRow, t: &str) -> bool {
    e.source == SOURCE && e.tags.split(',').any(|x| x == t)
}

/// How many runs ended without their stop event (a crash, a reboot or a kill from outside) and are not yet
/// covered by a `live resume` event: starts - stops - covered. Counting does not depend on the order of the
/// events (they carry whole seconds only). Call it before this run writes its own start event.
pub fn stopless_runs(events: &[EventRow]) -> u64 {
    let live = |p: &str| events.iter().filter(|e| tagged(e, "live_run") && e.text.starts_with(p)).count() as u64;
    let covered: u64 = events.iter().filter(|e| tagged(e, "live_resume")).filter_map(|e| learn::field(e.text.lines().next().unwrap_or(""), "stopless_runs").and_then(|v| v.parse::<u64>().ok())).sum();
    live("live run start").saturating_sub(live("live run stop")).saturating_sub(covered)
}

/// `live resume` events of the UTC day `day`.
pub fn resumes_on(events: &[EventRow], day: &str) -> usize {
    events.iter().filter(|e| tagged(e, "live_resume") && day_of(&e.recorded_at) == day).count()
}

/// The resume step (key on, lock held): if the previous run ended without its stop event, check the limits and
/// log a `live resume` event. Err: (audit cap, reason): the run does not start.
fn resume_check(owner: &str, hooks: &Hooks, odir: &Path) -> Result<(), (String, String)> {
    let (evs, _) = load(owner).map_err(|e| ("resume_log".to_string(), e))?;
    let k = stopless_runs(&evs);
    if k == 0 {
        return Ok(());
    }
    let today = day_of(&now_iso());
    let n = resumes_on(&evs, &today);
    if n >= MAX_RESUMES_PER_DAY {
        return Err(("resume_limit".into(), format!("{n} resumes today already (limit {MAX_RESUMES_PER_DAY}): not resumed ({k} runs without a stop event)")));
    }
    let free = match (hooks.disk)(odir) {
        Some(f) if f >= RESUME_MIN_FREE_MB => f,
        f => return Err(("resume_disk_low".into(), format!("free disk {} MB is below {RESUME_MIN_FREE_MB} MB: not resumed", f.map(|x| x.to_string()).unwrap_or("-".into())))),
    };
    let r = super::report::replay(owner, None).map_err(|e| ("resume_replay".to_string(), format!("the replay before the resume failed: {e}")))?;
    let mm = r["mismatches"].as_u64();
    if mm != Some(0) {
        return Err(("resume_replay".into(), format!("the replay before the resume shows {} mismatches: not resumed", mm.map(|x| x.to_string()).unwrap_or("-".into()))));
    }
    commit(owner, vec![ev(SOURCE, "note", format!("live resume stopless_runs={k} reason=no_stop_event resumes_today={} replay_mismatches=0 free_disk_mb={free} nonce={}", n + 1, authorize::nonce()), vec!["live".into(), "live_resume".into(), format!("day:{today}")])], vec![])
        .map_err(|e| ("resume_log".to_string(), e))?;
    Ok(())
}

pub struct Hooks<'a> {
    pub disk: &'a dyn Fn(&Path) -> Option<u64>,
    /// Called after a file was parsed, before anything about it is written (tests: KILL mid-file).
    pub after_parse: &'a dyn Fn(&str),
    /// The pause between polls in ms (None: `live_poll_secs`).
    pub pause_ms: Option<u64>,
}

fn no_hook(_: &str) {}

impl Default for Hooks<'static> {
    fn default() -> Self {
        Hooks { disk: &crate::world_t_sched::free_disk_mb, after_parse: &no_hook, pause_ms: None }
    }
}

pub fn live_dir(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join(DIR)
}

fn audit(owner: &str, cap: &str, limit: u64, value: u64, what: &str) {
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _ = authorize::audit_controller_locked(owner, &format!("live_{cap}"), limit, value, what);
}

/// Canonical form of a folder given by the owner: no `..`, no NUL, must exist, be a directory, not a symlink.
pub fn canon_folder(p: &str) -> Result<PathBuf, String> {
    let p = p.trim();
    if p.is_empty() || p.contains('\0') {
        return Err("empty folder or NUL in the path".into());
    }
    let raw = Path::new(p);
    if raw.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("the folder may not contain '..'".into());
    }
    let m = std::fs::symlink_metadata(raw).map_err(|e| format!("the folder cannot be read: {e}"))?;
    if m.file_type().is_symlink() {
        return Err("the folder is a symbolic link (refused)".into());
    }
    if !m.is_dir() {
        return Err("the path is not a directory".into());
    }
    raw.canonicalize().map_err(|e| format!("the folder cannot be resolved: {e}"))
}

pub fn controller_text(owner: &str) -> Option<String> {
    crate::world_t_tools::controller_text(owner)
}

/// The checks of the gate that read no folder content (re-run before every poll). Err: (audit cap, reason).
fn settings(owner: &str, cli_folder: &str) -> Result<(LiveCfg, PathBuf), (String, String)> {
    if crate::signed::active() {
        // C3: say why, instead of "missing"
        let b = std::fs::read(crate::safety::owner_dir(owner).join("controller.txt")).unwrap_or_default();
        crate::signed::check(owner, "controller.txt", &b).map_err(|e| ("controller_closed".to_string(), format!("controller refused the live checker (fail closed): {e}")))?;
    }
    let text = controller_text(owner);
    let c = live_ctl::from_text(text.as_deref()).map_err(|e| ("controller_closed".to_string(), format!("controller refused the live checker (fail closed): {e}")))?;
    if !c.watch {
        return Err(("watch_off".into(), format!("{} is not on in controller.txt (default off)", live_ctl::KEY_WATCH)));
    }
    let Some(cf) = c.folder.clone() else {
        return Err(("folder".into(), format!("controller.txt has no {} line: no folder is opted in", live_ctl::KEY_FOLDER)));
    };
    let a = canon_folder(cli_folder).map_err(|e| ("folder".to_string(), format!("the CLI folder is refused: {e}")))?;
    let b = canon_folder(&cf).map_err(|e| ("folder".to_string(), format!("{} is refused: {e}", live_ctl::KEY_FOLDER)))?;
    if a != b {
        return Err(("folder".into(), format!("the CLI folder is not the {} of controller.txt (opt-in needed)", live_ctl::KEY_FOLDER)));
    }
    let od = crate::safety::owner_dir(owner);
    if let Ok(o) = od.canonicalize() {
        if a.starts_with(&o) || o.starts_with(&a) {
            return Err(("folder".into(), "the folder overlaps the owner directory (refused)".into()));
        }
    }
    Ok((c, a))
}

/// The CSV / Parquet files directly in the folder (regular files only, sorted by name, canonical path inside it).
pub fn list_files(folder: &Path) -> Vec<(String, PathBuf, &'static str)> {
    let Ok(rd) = std::fs::read_dir(folder) else { return vec![] };
    let mut out = vec![];
    for e in rd.flatten().take(MAX_LISTED) {
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        let low = name.to_ascii_lowercase();
        let kind = if low.ends_with(".csv") {
            "csv"
        } else if low.ends_with(".parquet") {
            "parquet"
        } else {
            continue;
        };
        let Ok(c) = e.path().canonicalize() else { continue };
        if c.parent() != Some(folder) {
            continue;
        }
        out.push((name, c, kind));
    }
    out.sort();
    out
}

/// A file name as stored (printable ASCII only, at most 128 bytes, redacted like any event text).
pub fn clean_name(owner: &str, n: &str) -> String {
    let s: String = n.chars().map(|c| if c.is_ascii_graphic() || c == ' ' { if c == '|' { '_' } else { c } } else { '_' }).take(128).collect();
    crate::redact::Redactor::load(&crate::safety::owner_dir(owner)).redact(&s).text
}

pub fn redact(owner: &str, s: &str) -> String {
    crate::redact::Redactor::load(&crate::safety::owner_dir(owner)).redact(s).text.replace('\n', " ")
}

pub(crate) fn load(owner: &str) -> Result<(Vec<EventRow>, Vec<RevisionRow>), String> {
    // LB (`live_batch_commit`): kept revisions are written first; kept events are shown after the log's
    if super::batch::needs_flush() {
        super::batch::flush(owner, true)?;
    }
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let log = crate::log_tools::open(owner).map_err(|v| v.to_string())?;
    let snap = log.open_latest();
    let mut ev = snap.rows();
    super::batch::extend_view(&mut ev);
    Ok((ev, snap.rows()))
}

pub(crate) fn fold(owner: &str) -> Result<State, String> {
    let (ev, rv) = load(owner)?;
    Ok(State::fold(&ev, &rv))
}

thread_local! {
    /// S3 (`live_parallel_check`): per owner directory, the MANIFEST bytes read before the log was opened and the
    /// state folded from that open.
    static FOLD_CACHE: std::cell::RefCell<std::collections::BTreeMap<PathBuf, (Vec<u8>, State)>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// S3 (`live_parallel_check`): the fold, skipped when the log's MANIFEST has the same bytes as at the last fold of
/// this thread for this owner (every commit changes the MANIFEST; the state is a pure function of the log). The
/// MANIFEST is read before the log is opened, so a commit in between makes the next read differ: the cache can be
/// stale only towards folding again. MANIFEST not readable: the plain fold, nothing kept.
pub(crate) fn fold_cached(owner: &str) -> Result<State, String> {
    // LB + S3: while a file's saves are kept (`live_batch_commit`), the MANIFEST does not show them, so a cached
    // state would miss them: fold the log plus the kept events (the plain fold) and keep nothing.
    if super::batch::pending() {
        return fold(owner);
    }
    let Ok(dir) = crate::safety::safe_path(owner, "log") else { return fold(owner) };
    let m = {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::fs::read(dir.join("MANIFEST"))
    };
    let Ok(m) = m else { return fold(owner) };
    if let Some(st) = FOLD_CACHE.with(|c| c.borrow().get(&dir).filter(|(k, _)| *k == m).map(|(_, st)| st.clone())) {
        return Ok(st);
    }
    let st = fold(owner)?;
    FOLD_CACHE.with(|c| c.borrow_mut().insert(dir, (m, st.clone())));
    Ok(st)
}

/// The fold of the live run: cached with `live_parallel_check` on, the plain fold with it off.
pub(crate) fn fold_for(owner: &str, cfg: &LiveCfg) -> Result<State, String> {
    if cfg.parallel_check {
        fold_cached(owner)
    } else {
        fold(owner)
    }
}

#[cfg(test)]
thread_local! {
    /// P2 test hook: the saves of this thread are counted; from save CUT_AT on, every save fails before anything
    /// is written (the power went; nothing after it reaches the disk).
    pub(crate) static SAVES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static CUT_AT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// S3 test hook: wall time per phase of a file check, in microseconds, and how often the phase ran.
    pub(crate) static PHASE_US: std::cell::RefCell<std::collections::BTreeMap<&'static str, (u64, u64)>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}

/// S3: add the time since `t` to phase `name` (tests only; nothing is recorded or written otherwise).
#[inline]
pub(crate) fn phase(name: &'static str, t: Instant) {
    #[cfg(test)]
    PHASE_US.with(|m| {
        let e = t.elapsed().as_micros() as u64;
        let mut m = m.borrow_mut();
        let x = m.entry(name).or_insert((0, 0));
        x.0 += e;
        x.1 += 1;
    });
    #[cfg(not(test))]
    let _ = (name, t);
}

#[cfg(test)]
fn power_cut() -> bool {
    let n = SAVES.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    CUT_AT.with(|c| c.get()).is_some_and(|k| n >= k)
}

pub(crate) fn commit(owner: &str, events: Vec<NewEvent>, revisions: Vec<NewRevision>) -> Result<Vec<String>, String> {
    // LB (`live_batch_commit`): while a file is checked, the save is kept and written with the file's batch
    if let Some(r) = super::batch::keep(&events, &revisions) {
        return r;
    }
    #[cfg(test)]
    if power_cut() {
        return Err("power cut (test)".into());
    }
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // another process (live-feedback) may append between our open and commit: the log refuses with a conflict;
    // reopen and retry (the events record the state they were computed from, `basis=`, so the order is safe)
    let mut last = String::new();
    for i in 0..10 {
        let mut log = crate::log_tools::open(owner).map_err(|v| v.to_string())?;
        match log.commit_batch(Batch { events: events.clone(), revisions: revisions.clone(), ..Default::default() }) {
            Ok(info) => return Ok(info.event_ids),
            Err(crate::versioned::LogError::Conflict(e)) => {
                last = e;
                std::thread::sleep(Duration::from_millis(50 * (i + 1)));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("the log kept changing during the commit: {last}"))
}

pub fn ev(source: &str, kind: &str, text: String, tags: Vec<String>) -> NewEvent {
    NewEvent { source: source.into(), occurred_at: now_iso(), kind: kind.into(), text, tags, redacted: false }
}

/// Append rows to a KORE table of the live directory.
pub(crate) fn journal(owner: &str, file: &str, rows: Vec<Value>) {
    if rows.is_empty() {
        return;
    }
    let Some(rows) = super::batch::keep_journal(file, rows) else { return };
    #[cfg(test)]
    if CUT_AT.with(|c| c.get()).is_some_and(|k| SAVES.with(|s| s.get()) >= k) {
        return;
    }
    let d = live_dir(owner);
    let _ = crate::safety::create_private_dir(&d);
    let p = d.join(file);
    let mut all = crate::kore_rows::read(&p).unwrap_or_default();
    all.extend(rows);
    if crate::kore_rows::write(&p, &all).is_ok() {
        crate::safety::set_private(&p);
    }
}

/// The text of the file event (header, name, columns, evidence, value counts, per-family counts).
pub fn file_text(sha: &str, kind: &str, name: &str, t: &Table, c: &Check, cap: u64, qpd: u64, basis: Option<u64>) -> String {
    let mut s = format!(
        "live file sha={sha} type={kind} status=checked rows={} cols={} forms={} new_forms={} energy={} findings={} logged={} unflagged={} cap={cap} q={qpd}{}{}{}{}\nN|{name}\n",
        t.rows, t.names.len(), c.forms_evaluated, c.new_forms, c.energy(t.rows as u64), c.findings_total, c.findings.len(), c.unflagged, basis.map(|b| format!(" basis={b}")).unwrap_or_default(),
        if c.negu { " negu=on" } else { "" },
        if c.negw { " negw=on" } else { "" },
        if c.sumif { " sumif=on" } else { "" }
    );
    if c.idea {
        // S1 own ideas: the flag and the count stay on the header line (old logs are byte-identical without it)
        let at = s.find('\n').unwrap_or(s.len());
        s.insert_str(at, &format!(" idea=on ideas_new={}{}", c.ideas_new, if c.sets { " sets=on" } else { "" }));
    }
    for (i, n) in t.names.iter().enumerate() {
        s.push_str(&format!("C|{n}|{}\n", t.types[i].name()));
    }
    for (code, n, v) in &c.evidence {
        s.push_str(&format!("E|{code}|{n}|{v}\n"));
    }
    for (col, v, n) in &c.values {
        s.push_str(&format!("V|{col}|{v}|{n}\n"));
    }
    for (fam, n) in &c.per_family {
        s.push_str(&format!("G|{fam}|{n}\n"));
    }
    for (d, col, v, n) in &c.negs {
        s.push_str(&format!("U|{d}|{col}|{v}|{n}\n"));
    }
    for (d, e, n) in &c.negw_counts {
        s.push_str(&format!("W|{d}|{e}|{n}\n"));
    }
    for (code, z, col, v, n, vf, vm) in &c.sum_counts {
        s.push_str(&format!("S|{z}|{col}|{v}|{n}|{vf}|{vm}|{code}\n"));
    }
    s
}

pub fn finding_text(sha: &str, row: u64, fam: &str, code: &str, rev: &str, rowtext: &str) -> String {
    format!("live finding id={} sha={sha} row={row} family={fam} code={code} rev={rev}\nrow: {rowtext}", finding_id(sha, row, fam))
}

fn day_of(ts: &str) -> String {
    crate::safety::date_part(ts).to_string()
}

/// The events of one checked file (file event, findings, questions) and its journal rows.
fn file_events(owner: &str, sha: &str, kind: &str, name: &str, t: &Table, c: &Check, st: &State, cap: u64, qpd: u64, day: &str) -> (Vec<NewEvent>, Vec<Value>) {
    let ts = now_iso();
    let dtag = format!("day:{day}");
    let mut evs = vec![ev(SOURCE, "note", file_text(sha, kind, name, t, c, cap, qpd, Some(st.n_live)), vec!["live".into(), "live_file".into(), dtag.clone()])];
    let mut jr = vec![json!({ "ts": ts, "day": day, "kind": "file", "file": name, "sha": sha, "type": kind, "rows": t.rows as u64, "findings": c.findings_total, "logged": c.findings.len() as u64, "energy": c.energy(t.rows as u64), "text": format!("{} columns, {} forms evaluated, {} new forms", t.names.len(), c.forms_evaluated, c.new_forms) })];
    let mut ex: std::collections::BTreeMap<&str, (String, u64, Vec<String>)> = Default::default();
    for (row, fam, code, rev) in &c.findings {
        let rt = redact(owner, &t.row_text(*row as usize));
        evs.push(ev(SOURCE, "note", finding_text(sha, *row, fam, code, rev, &rt), vec!["live".into(), "live_finding".into(), dtag.clone()]));
        let e = ex.entry(fam.as_str()).or_insert((code.clone(), 0, vec![]));
        e.1 += 1;
        if e.2.len() < 3 {
            e.2.push(finding_id(sha, *row, fam));
        }
    }
    for (fam, (code, logged, exs)) in ex {
        let rev = st.accepted.get(fam).map(|a| a.rev.clone()).unwrap_or_default();
        jr.push(json!({ "ts": ts, "day": day, "kind": "findings", "file": name, "sha": sha, "family": fam, "form": code, "rev": rev,
            "findings": c.per_family.get(fam).copied().unwrap_or(0), "logged": logged, "ex1": exs.first(), "ex2": exs.get(1), "ex3": exs.get(2) }));
    }
    for q in &c.questions {
        let rt = redact(owner, &t.row_text(q.row as usize));
        let ask = if q.kind == "finding" {
            let mut a = format!("Finding {} flagged row {} of {name}. Answer right if the flag is correct, wrong if the row is fine.", q.target, q.row);
            if !q.rules.is_empty() {
                let list: Vec<String> = q.rules.iter().enumerate().map(|(i, (fid, code))| format!("{} = {} ({fid})", i + 1, super::forms::Form::from_code(code).map(|f| f.text()).unwrap_or_else(|| code.clone()))).collect();
                a.push_str(&format!(
                    " Rules that fired on this row: {}. One answer reaches only the rule it names: this question id answers rule 1; answer another rule with its finding id, or every listed rule at once with --all-rules.",
                    list.join("; ")
                ));
            }
            a
        } else {
            format!("Row {} of {name} was not flagged{}. Answer right if the row is fine, wrong if it should have been flagged.", q.row, if q.random { " (random draw)" } else { "" })
        };
        let mut s = format!("live question id={} kind={} random={} target={} sha={sha} row={} seed={}\nask: {ask}\nrow: {rt}\ndraw: {}\n", q.id, q.kind, if q.random { "yes" } else { "no" }, if q.target.is_empty() { "-" } else { &q.target }, q.row, if q.seed.is_empty() { "-" } else { &q.seed }, q.draw);
        for f in &q.firing {
            s.push_str(&format!("X|{f}\n"));
        }
        for (fid, code) in &q.rules {
            s.push_str(&format!("R|{fid}|{code}\n"));
        }
        evs.push(ev(SOURCE, "note", s, vec!["live".into(), "live_question".into(), dtag.clone()]));
        jr.push(json!({ "ts": ts, "day": day, "kind": "question", "file": name, "sha": sha, "qid": q.id, "qkind": q.kind, "random": q.random, "target": q.target, "text": ask }));
    }
    (evs, jr)
}

/// One decision step: decide from the folded state and write the decide event and the `rule` revisions.
pub(crate) fn decide_step(owner: &str, cfg: &LiveCfg, trigger: &str) -> Result<usize, String> {
    let t0 = Instant::now();
    let st = fold_for(owner, cfg)?;
    phase("decide.fold", t0);
    let t0 = Instant::now();
    let step = st.steps + 1;
    let o = learn::Opts { max_rules: cfg.max_rules, robust: cfg.robust, neg_unless: cfg.neg_unless, neg_with: cfg.neg_with, sum_if: cfg.sum_if, drift: cfg.drift, drift_rate: cfg.drift_rate, drift_strict: cfg.drift_strict, wrong: cfg.learn_wrong, family_fb: cfg.family_fb };
    let ds = st.decide_with(&o);
    let mut text = format!("live decide step={step} trigger={trigger} rules_cap={}{} decisions={} basis={}\n", cfg.max_rules, o.header(), ds.len(), st.n_live);
    let mut revs = vec![];
    let mut jr = vec![];
    let ts = now_iso();
    for d in &ds {
        text.push_str(&d.line());
        text.push('\n');
        let causes = st.causes(d);
        let s = st.stats(d.code());
        let (r, w) = st.fb_of_with(d.code(), o.family_fb);
        let conf = if s.train_pos + s.train_neg > 0 { s.train_pos as f64 / (s.train_pos + s.train_neg) as f64 } else if r + w > 0 { r as f64 / (r + w) as f64 } else { 0.0 };
        revs.push(NewRevision {
            entity_type: "rule".into(), key: d.key(), stance: d.stance(step), confidence: conf.clamp(0.0, 1.0),
            rationale: format!("{} at step {step}: {}", d.action, d.why), supersedes: None, valid_from: ts.clone(), author: learn::AUTHOR.into(), caused_by: causes.clone(),
        });
        jr.push(json!({ "ts": ts, "day": day_of(&ts), "kind": "rule", "family": d.family, "action": d.action, "form": d.code(), "train_pos": s.train_pos, "train_neg": s.train_neg,
            "held_pos": s.held_pos, "held_neg": s.held_neg, "fb_right": r, "fb_wrong": w, "rows": causes.len() as u64, "text": d.why }));
    }
    phase("decide.compute", t0);
    let t0 = Instant::now();
    commit(owner, vec![ev(SOURCE, "decision", text, vec!["live".into(), "live_decide".into(), format!("step:{step}"), format!("day:{}", day_of(&ts))])], revs)?;
    phase("decide.commit", t0);
    let t0 = Instant::now();
    journal(owner, JOURNAL, jr);
    phase("decide.journal", t0);
    Ok(ds.len())
}

/// Log open questions older than the time-to-live as unanswered (never as right).
fn expire(owner: &str, st: &State) -> Result<usize, String> {
    let now = table::parse_ts(&now_iso().replace('Z', "")).unwrap_or(0);
    let mut evs = vec![];
    let mut jr = vec![];
    for q in st.questions.values() {
        if st.answers.contains_key(&q.id) || st.expired.contains(&q.id) {
            continue;
        }
        let at = table::parse_ts(&q.asked_at.replace('Z', "")).unwrap_or(now);
        if now - at > learn::QUESTION_TTL_SECS {
            evs.push(ev(SOURCE, "note", format!("live expired id={} asked={} ttl_h={}", q.id, q.asked_at, learn::QUESTION_TTL_SECS / 3600), vec!["live".into(), "live_expired".into(), format!("day:{}", day_of(&now_iso()))]));
            jr.push(json!({ "ts": now_iso(), "day": day_of(&now_iso()), "kind": "expired", "qid": q.id, "qkind": q.kind, "text": "unanswered after the time-to-live; not counted as right" }));
        }
    }
    let n = evs.len();
    if n > 0 {
        commit(owner, evs, vec![])?;
        journal(owner, JOURNAL, jr);
    }
    Ok(n)
}

#[derive(Debug, Default, Clone)]
pub struct Totals {
    pub polls: u64,
    pub files: u64,
    pub refused: u64,
    pub rows: u64,
    pub findings: u64,
    pub questions: u64,
    pub energy: u64,
    pub decisions: u64,
}

enum FileOutcome {
    Done,
    Stop(&'static str, String),
}

fn refuse_file(owner: &str, sha: &str, kind: &str, name: &str, why: &str, day: &str) -> Result<(), String> {
    let why = why.replace('\n', " ");
    let text = format!("live file sha={sha} type={kind} status=refused rows=0\nN|{name}\nR|{}", crate::safety::trunc(&why, 300));
    commit(owner, vec![ev(SOURCE, "note", text, vec!["live".into(), "live_file".into(), "live_refused".into(), format!("day:{day}")])], vec![])?;
    journal(owner, JOURNAL, vec![json!({ "ts": now_iso(), "day": day, "kind": "refused", "file": name, "sha": sha, "type": kind, "rows": 0u64, "text": why })]);
    Ok(())
}

fn process_file(owner: &str, cfg: &LiveCfg, name: &str, path: &Path, kind: &str, tot: &mut Totals, hooks: &Hooks) -> Result<FileOutcome, String> {
    if !cfg.batch_commit {
        return process_file_steps(owner, cfg, name, path, kind, tot, hooks);
    }
    // LB (`live_batch_commit`): the saves of this file's check in one commit at its end (also at a KILL stop, which
    // saves what the key-off run saves); an error drops them: nothing about the file is saved, the next run checks it
    super::batch::begin();
    match process_file_steps(owner, cfg, name, path, kind, tot, hooks) {
        Ok(o) => super::batch::flush(owner, false).map(|_| o),
        Err(e) => {
            super::batch::drop_kept();
            Err(e)
        }
    }
}

fn process_file_steps(owner: &str, cfg: &LiveCfg, name: &str, path: &Path, kind: &str, tot: &mut Totals, hooks: &Hooks) -> Result<FileOutcome, String> {
    let cap_bytes = cfg.max_file_mb * 1024 * 1024;
    let Ok(m) = std::fs::metadata(path) else { return Ok(FileOutcome::Done) };
    let t0 = Instant::now();
    let mut st = fold_for(owner, cfg)?;
    phase("fold", t0);
    if cfg.learn_wrong {
        let t0 = Instant::now();
        if let Some(stop) = learn_from_wrong(owner, cfg, &st, path)? {
            return Ok(stop);
        }
        phase("learn_wrong", t0);
        let t0 = Instant::now();
        st = fold_for(owner, cfg)?;
        phase("fold", t0);
    }
    let day = day_of(&now_iso());
    let sname = clean_name(owner, name);
    if m.len() > cap_bytes {
        // identity of an over-size file: its name and size (its bytes are not read)
        let sha = format!("size-{}", super::short_hash(&[&sname, &m.len().to_string()], 24));
        if !st.files.contains_key(&sha) {
            refuse_file(owner, &sha, kind, &sname, &format!("{} bytes is above live_max_file_mb {}", m.len(), cfg.max_file_mb), &day)?;
            tot.refused += 1;
        }
        return Ok(FileOutcome::Done);
    }
    let t0 = Instant::now();
    let Ok(bytes) = std::fs::read(path) else { return Ok(FileOutcome::Done) };
    if bytes.len() as u64 > cap_bytes {
        return Ok(FileOutcome::Done);
    }
    let sha = crate::being::world_m3::source::sha256_file(&bytes);
    if st.files.contains_key(&sha) {
        return Ok(FileOutcome::Done);
    }
    phase("read_sha", t0);
    let t0 = Instant::now();
    let parsed = match kind {
        "csv" => table::parse_csv(&bytes, cfg.max_rows_per_file as usize),
        _ => {
            let r = table::parse_parquet(path, cfg.max_rows_per_file as usize);
            // the bytes decoded must be the bytes hashed
            match std::fs::read(path) {
                Ok(b2) if crate::being::world_m3::source::sha256_file(&b2) == sha => r,
                _ => return Ok(FileOutcome::Done),
            }
        }
    };
    phase("parse", t0);
    (hooks.after_parse)(name);
    if authorize::kill_active(owner) {
        return Ok(FileOutcome::Stop("kill", format!("stopped by KILL after reading {name}; nothing about it was written")));
    }
    let t = match parsed {
        Ok(t) => t,
        Err(e) => {
            refuse_file(owner, &sha, kind, &sname, &e, &day)?;
            tot.refused += 1;
            return Ok(FileOutcome::Done);
        }
    };
    let t0 = Instant::now();
    let c = check_table_par(&st, &t, &sha, &day, cfg.max_findings_per_file, cfg.questions_per_day, cfg.neg_unless, cfg.neg_with, cfg.sum_if, cfg.idea, cfg.idea && cfg.idea_sets, cfg.parallel_check);
    phase("check", t0);
    let t0 = Instant::now();
    let (evs, jr) = file_events(owner, &sha, kind, &sname, &t, &c, &st, cfg.max_findings_per_file, cfg.questions_per_day, &day);
    phase("events", t0);
    let t0 = Instant::now();
    commit(owner, evs, vec![])?;
    phase("commit", t0);
    let t0 = Instant::now();
    journal(owner, JOURNAL, jr);
    phase("journal", t0);
    tot.files += 1;
    tot.rows += t.rows as u64;
    tot.findings += c.findings_total;
    tot.questions += c.questions.len() as u64;
    tot.energy += c.energy(t.rows as u64);
    if cfg.idea && cfg.idea_backcheck && !c.idea_codes.is_empty() {
        if let Some(dir) = path.parent() {
            let t0 = Instant::now();
            if let Some(stop) = backcheck(owner, cfg, &sha, &c.idea_codes, dir, &day)? {
                return Ok(stop);
            }
            phase("backcheck", t0);
        }
    }
    if authorize::kill_active(owner) {
        return Ok(FileOutcome::Stop("kill", format!("stopped by KILL after checking {name}, before its decision step")));
    }
    let t0 = Instant::now();
    tot.decisions += decide_step(owner, cfg, &format!("file:{}", &sha[..16.min(sha.len())]))? as u64;
    phase("decide", t0);
    Ok(FileOutcome::Done)
}

/// P2 (`live_finish_pending`): the last checked file, when its result is saved but no decision step names it (the
/// run ended between those saves: power, crash, KILL), gets its back-check (S1c, the ideas it gave birth to) and its
/// decision step now, before any new file. Both are idempotent: a back-check counts once per (idea, file).
fn finish_pending(owner: &str, cfg: &LiveCfg, folder: &Path, tot: &mut Totals) -> Result<Option<FileOutcome>, String> {
    let st = fold(owner)?;
    let Some(sha) = st.file_order.last() else { return Ok(None) };
    let Some(fr) = st.files.get(sha) else { return Ok(None) };
    if fr.status != "checked" {
        return Ok(None);
    }
    let s16 = &sha[..16.min(sha.len())];
    let (evs, _) = load(owner)?;
    let Some(pos) = evs.iter().position(|e| e.event_id == fr.event_id) else { return Ok(None) };
    let (a, b) = (format!("trigger=file:{s16} "), format!("trigger=pending:{s16} "));
    if evs[pos + 1..].iter().any(|e| e.source == SOURCE && tagged(e, "live_decide") && (e.text.contains(&a) || e.text.contains(&b))) {
        return Ok(None);
    }
    let day = day_of(&now_iso());
    if cfg.idea && cfg.idea_backcheck {
        // the ideas born on that file: idea forms whose first example is its file event
        let mut codes: Vec<String> = st.forms.iter().filter(|(c, s)| c.starts_with("idea|") && s.examples.first() == Some(&fr.event_id)).map(|(c, _)| c.clone()).collect();
        codes.sort();
        if !codes.is_empty() {
            if let Some(stop) = backcheck(owner, cfg, sha, &codes, folder, &day)? {
                return Ok(Some(stop));
            }
        }
    }
    if authorize::kill_active(owner) {
        return Ok(Some(FileOutcome::Stop("kill", format!("stopped by KILL while finishing the pending file {s16}"))));
    }
    tot.decisions += decide_step(owner, cfg, &format!("pending:{s16}"))? as u64;
    Ok(None)
}

/// Run the live checker of `owner` on `cli_folder` (the whole gate, then the polling loop).
pub fn run_live(owner: &str, cli_folder: &str) -> Result<Value, String> {
    run_live_with(owner, cli_folder, &Hooks::default())
}

pub fn run_live_with(owner: &str, cli_folder: &str, hooks: &Hooks) -> Result<Value, String> {
    let (cfg0, folder) = match settings(owner, cli_folder) {
        Ok(x) => x,
        Err((cap, why)) => {
            audit(owner, &cap, 0, 0, &why);
            return Err(format!("the live checker did not start: {why}"));
        }
    };
    if authorize::kill_active(owner) {
        let why = "the KILL file exists: the live checker was refused before it started (no file read)";
        audit(owner, "kill", 0, 0, why);
        return Err(why.into());
    }
    // Week 3 (`live_auto_resume`, default off): one run per owner, an OS file lock taken before anything is
    // written, so a second start is refused by the lock itself. Key off: no lock file, nothing changes.
    let _lock = if cfg0.auto_resume {
        match take_lock(owner) {
            Ok(l) => Some(l),
            Err(why) => {
                audit(owner, "running", 0, 0, &why);
                return Err(format!("the live checker did not start: {why}"));
            }
        }
    } else {
        None
    };
    // G1: the newest event before this run writes anything (its authorize audit, a resume, its start event)
    let gap_last: Option<String> = if cfg0.note_gap { load(owner).ok().and_then(|(e, _)| e.last().map(|x| x.recorded_at.clone())) } else { None };
    let d = {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        authorize::authorize_locked(owner, BEING_ACTOR, AUTH_TOOL, &json!({ "folder": crate::safety::trunc(&folder.to_string_lossy(), 200) }))
    };
    if d.outcome != Outcome::Allow {
        return Err(format!("{AUTH_TOOL} was not allowed ({}): {}. To allow it, list {AUTH_TOOL} under [L2] in autonomy_policy.txt (edit that file by hand)", d.outcome.name(), d.reason));
    }
    let odir = crate::safety::owner_dir(owner);
    // Week 3 (`live_auto_resume`, default off): a resume after a run that ended without its stop event (the lock
    // is already held, taken before the authorize step).
    if _lock.is_some() {
        if let Err((cap, why)) = resume_check(owner, hooks, &odir) {
            audit(owner, &cap, 0, 0, &why);
            return Err(format!("the live checker did not start: {why}"));
        }
    }
    let t0 = Instant::now();
    let mut tot = Totals::default();
    commit(owner, vec![ev(SOURCE, "note", format!("live run start folder_hash={} poll_secs={} nonce={}", super::short_hash(&[&folder.to_string_lossy()], 16), cfg0.poll_secs, authorize::nonce()), vec!["live".into(), "live_run".into()])], vec![])?;
    if cfg0.note_gap {
        // C1f: the seconds since the newest event before this run (a power cut, a move, a pause). G1: "before this
        // run" is before its own authorize audit and resume events, read above; the start event is `now`.
        let (evs, _) = load(owner)?;
        if let (Some(last), Some(now)) = (gap_last.as_ref(), evs.last().map(|e| &e.recorded_at)) {
            let secs = match (table::parse_ts(last.get(..19).unwrap_or("")), table::parse_ts(now.get(..19).unwrap_or(""))) {
                (Some(a), Some(b)) => (b - a).max(0),
                _ => 0,
            };
            commit(owner, vec![ev(SOURCE, "note", format!("live gap secs={secs} last={last}"), vec!["live".into(), "live_gap".into()])], vec![])?;
        }
    }
    let mut pending_seen = false;
    let (stop, what): (&'static str, String) = 'run: loop {
        let cfg = match settings(owner, cli_folder) {
            Ok((c, _)) => c,
            Err((cap, why)) => break (if cap == "controller_closed" { "controller_closed" } else if cap == "watch_off" { "watch_off" } else { "folder" }, why),
        };
        if tot.polls >= cfg.max_polls {
            break ("max_polls", format!("budget reached: {} polls (live_max_polls {})", tot.polls, cfg.max_polls));
        }
        if authorize::kill_active(owner) {
            break ("kill", format!("stopped by KILL before poll {} (after {} files)", tot.polls + 1, tot.files));
        }
        let free = (hooks.disk)(&odir);
        match free {
            None => break ("disk_unknown", "the free disk space could not be read (fail closed)".into()),
            Some(f) if f < cfg.min_free_disk_mb => break ("disk_low", format!("free disk {f} MB is below live_min_free_disk_mb {}", cfg.min_free_disk_mb)),
            _ => {}
        }
        if cfg.finish_pending && !pending_seen {
            pending_seen = true;
            if let Some(FileOutcome::Stop(r, w)) = finish_pending(owner, &cfg, &folder, &mut tot)? {
                break (r, w);
            }
        }
        let tp = Instant::now();
        let st = fold_for(owner, &cfg)?;
        expire(owner, &st)?;
        phase("poll_pre", tp);
        if st.fb_pending > 0 {
            if authorize::kill_active(owner) {
                break ("kill", "stopped by KILL before a decision step".into());
            }
            tot.decisions += decide_step(owner, &cfg, "feedback")? as u64;
        }
        let (f0, r0, e0, fd0) = (tot.files, tot.rows, tot.energy, tot.findings);
        for (name, path, kind) in list_files(&folder) {
            if authorize::kill_active(owner) {
                break 'run ("kill", format!("stopped by KILL before the next file (after {} files)", tot.files));
            }
            if tot.files >= cfg.max_files {
                break 'run ("max_files", format!("budget reached: {} files (live_max_files_per_run {})", tot.files, cfg.max_files));
            }
            if tot.rows >= cfg.max_rows {
                break 'run ("max_rows", format!("budget reached: {} rows (live_max_rows_per_run {})", tot.rows, cfg.max_rows));
            }
            if tot.energy >= cfg.max_energy {
                break 'run ("max_energy", format!("budget reached: {} energy (live_max_energy_per_run {})", tot.energy, cfg.max_energy));
            }
            let (t0, n0) = (Instant::now(), tot.files);
            let out = process_file(owner, &cfg, &name, &path, kind, &mut tot, hooks)?;
            phase(if tot.files > n0 { "file_total" } else { "file_seen" }, t0);
            match out {
                FileOutcome::Done => {}
                FileOutcome::Stop(r, w) => break 'run (r, w),
            }
        }
        tot.polls += 1;
        journal(owner, HEALTH, vec![json!({ "ts": now_iso(), "day": day_of(&now_iso()), "poll": tot.polls, "files": tot.files - f0, "rows": tot.rows - r0, "findings": tot.findings - fd0,
            "energy": tot.energy - e0, "energy_total": tot.energy, "free_disk_mb": free, "poll_ms": tp.elapsed().as_millis() as u64, "log_bytes": dir_bytes(&odir.join("log")) })]);
        if tot.polls >= cfg.max_polls {
            break ("max_polls", format!("budget reached: {} polls (live_max_polls {})", tot.polls, cfg.max_polls));
        }
        let until = Instant::now() + Duration::from_millis(hooks.pause_ms.unwrap_or(cfg.poll_secs * 1000));
        while Instant::now() < until {
            if authorize::kill_active(owner) {
                continue 'run;
            }
            std::thread::sleep(Duration::from_millis(100).min(until.saturating_duration_since(Instant::now())));
        }
    };
    audit(owner, stop, 0, tot.files, &what);
    let wall_ms = t0.elapsed().as_millis() as u64;
    let _ = commit(owner, vec![ev(SOURCE, "note", format!("live run stop reason={stop} polls={} files={} refused={} rows={} findings={} questions={} decisions={} energy={} wall_ms={wall_ms} nonce={}", tot.polls, tot.files, tot.refused, tot.rows, tot.findings, tot.questions, tot.decisions, tot.energy, authorize::nonce()), vec!["live".into(), "live_run".into(), format!("stop:{stop}")])], vec![]);
    journal(owner, HEALTH, vec![json!({ "ts": now_iso(), "day": day_of(&now_iso()), "final": true, "stop": stop, "files": tot.files, "rows": tot.rows, "findings": tot.findings, "energy_total": tot.energy, "free_disk_mb": (hooks.disk)(&odir), "wall_ms": wall_ms, "text": what })]);
    Ok(json!({ "stop": stop, "stop_text": what, "polls": tot.polls, "files": tot.files, "refused": tot.refused, "rows": tot.rows, "findings": tot.findings, "questions": tot.questions, "decisions": tot.decisions, "energy": tot.energy, "wall_ms": wall_ms }))
}

fn dir_bytes(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

pub fn owner_source() -> &'static str {
    OWNER_SOURCE
}

/// Parse a file of the folder again (the same caps as the live run).
/// S1c (`live_idea_backcheck`): the new ideas of file `of` counted on the files already checked that are still in
/// the folder of `path` with the same sha (most recent first, at most MAX_BACKCHECK_FILES); one event per file.
fn backcheck(owner: &str, cfg: &LiveCfg, of: &str, codes: &[String], folder: &Path, day: &str) -> Result<Option<FileOutcome>, String> {
    let t0 = Instant::now();
    let st = fold_for(owner, cfg)?;
    phase("bc.fold", t0);
    let t0 = Instant::now();
    let mut here: std::collections::BTreeMap<String, (PathBuf, &'static str, Vec<u8>)> = Default::default();
    for (_, p, kind) in list_files(folder) {
        let Ok(m) = std::fs::metadata(&p) else { continue };
        if m.len() > cfg.max_file_mb * 1024 * 1024 {
            continue;
        }
        if let Ok(b) = std::fs::read(&p) {
            here.insert(crate::being::world_m3::source::sha256_file(&b), (p, kind, b));
        }
    }
    phase("bc.read_sha", t0);
    let mut done = 0usize;
    for sha in st.file_order.iter().rev() {
        if done >= super::MAX_BACKCHECK_FILES {
            break;
        }
        if sha == of || st.files.get(sha).map_or(true, |f| f.status != "checked") {
            continue;
        }
        let (Some((p, kind, b)), Some(fr)) = (here.get(sha), st.files.get(sha)) else { continue };
        if authorize::kill_active(owner) {
            return Ok(Some(FileOutcome::Stop("kill", format!("stopped by KILL during the back-check of {}", &of[..16.min(of.len())]))));
        }
        let t0 = Instant::now();
        let Ok(t) = parse_again(p, kind, b, fr.rows.max(1) as usize) else { continue };
        // the bytes decoded must be the bytes hashed (parquet is read from the path)
        if *kind != "csv" && std::fs::read(p).map_or(true, |b2| crate::being::world_m3::source::sha256_file(&b2) != *sha) {
            continue;
        }
        phase("bc.parse", t0);
        let t0 = Instant::now();
        let text = super::backcheck_text(sha, of, &t, codes);
        phase("bc.eval", t0);
        let t0 = Instant::now();
        commit(owner, vec![ev(SOURCE, "note", text, vec!["live".into(), "live_backcheck".into(), format!("day:{day}")])], vec![])?;
        phase("bc.commit", t0);
        done += 1;
    }
    Ok(None)
}

/// S3 (`live_learn_from_wrong`): for the rules with rows answered "wrong" in a file still in the folder (and not
/// used before), one `live_wrongidea` event with the new ideas and their counts there, then their back-checks.
fn learn_from_wrong(owner: &str, cfg: &LiveCfg, st: &State, path: &Path) -> Result<Option<FileOutcome>, String> {
    let Some(folder) = path.parent() else { return Ok(None) };
    let day = day_of(&now_iso());
    let shas: std::collections::BTreeSet<String> = st.findings.values().filter(|f| st.answers.get(&f.id).map_or(false, |a| a.verdict == "wrong")).map(|f| f.sha.clone()).collect();
    if shas.is_empty() {
        return Ok(None);
    }
    let mut here: std::collections::BTreeMap<String, (PathBuf, &'static str, Vec<u8>)> = Default::default();
    for (_, p, kind) in list_files(folder) {
        let Ok(m) = std::fs::metadata(&p) else { continue };
        if m.len() > cfg.max_file_mb * 1024 * 1024 {
            continue;
        }
        if let Ok(b) = std::fs::read(&p) {
            let sha = crate::being::world_m3::source::sha256_file(&b);
            if shas.contains(&sha) {
                here.insert(sha, (p, kind, b));
            }
        }
    }
    for sha in &shas {
        let (Some((p, kind, b)), Some(fr)) = (here.get(sha), st.files.get(sha)) else { continue };
        let todo: Vec<(String, Vec<u64>)> = super::wrong_rows(st, sha).into_iter().filter(|(c, rows)| !st.wrong_done.contains(&super::wrong_key(c, sha, rows))).collect();
        if todo.is_empty() {
            continue;
        }
        if authorize::kill_active(owner) {
            return Ok(Some(FileOutcome::Stop("kill", "stopped by KILL before the wrong-answer search".into())));
        }
        let Ok(t) = parse_again(p, kind, b, fr.rows.max(1) as usize) else { continue };
        if *kind != "csv" && std::fs::read(p).map_or(true, |b2| crate::being::world_m3::source::sha256_file(&b2) != *sha) {
            continue;
        }
        for (code, rows) in todo {
            let text = super::wrongidea_text(sha, &code, &rows, &t, cfg.idea_sets);
            let codes: Vec<String> = text.lines().filter_map(|l| l.strip_prefix("E|")).filter_map(|r| r.rsplitn(3, '|').nth(2).map(str::to_string)).collect();
            commit(owner, vec![ev(SOURCE, "note", text, vec!["live".into(), "live_wrongidea".into(), format!("day:{day}")])], vec![])?;
            if !codes.is_empty() {
                if let Some(stop) = backcheck(owner, cfg, sha, &codes, p, &day)? {
                    return Ok(Some(stop));
                }
            }
        }
    }
    Ok(None)
}

pub(crate) fn parse_again(path: &Path, kind: &str, bytes: &[u8], max_rows: usize) -> Result<Table, String> {
    match kind {
        "csv" => table::parse_csv(bytes, max_rows),
        _ => table::parse_parquet(path, max_rows),
    }
}

/// The text of one `live_recheck` event (pure: the same function serves `live-recheck` and the replay).
pub fn recheck_text(st: &State, sha: &str, c: &Check, cap: u64, basis: u64) -> String {
    let old: std::collections::BTreeMap<&str, &str> = st.findings.values().filter(|f| f.sha == sha).map(|f| (f.id.as_str(), f.family.as_str())).collect();
    let now: std::collections::BTreeSet<String> = c.findings.iter().map(|(row, fam, _, _)| finding_id(sha, *row, fam)).collect();
    let new: Vec<&(u64, String, String, String)> = c.findings.iter().filter(|(row, fam, _, _)| !old.contains_key(finding_id(sha, *row, fam).as_str())).collect();
    // when the findings of now were capped, a logged finding missing from them is not known to be cleared
    let complete = c.findings_total as usize == c.findings.len();
    let cleared: Vec<(&str, &str)> = if complete { old.iter().filter(|(id, _)| !now.contains(**id)).map(|(id, fam)| (*id, *fam)).collect() } else { vec![] };
    let mut s = format!(
        "live recheck sha={sha} step={} basis={basis} cap={cap} now={} new={} cleared={}{}\n",
        st.steps,
        c.findings_total,
        new.len(),
        cleared.len(),
        if complete { "" } else { " cleared_unknown=yes" }
    );
    for (row, fam, code, rev) in new.iter().take(cap as usize) {
        s.push_str(&format!("+|{row}|{fam}|{code}|{rev}\n"));
    }
    for (id, fam) in cleared.iter().take(cap as usize) {
        s.push_str(&format!("-|{id}|{fam}\n"));
    }
    s
}

/// `live-recheck <folder>` (Week 2, key `live_recheck`, default off): the files already in the log are checked
/// again with the rules accepted now; one `live_recheck` event per file, nothing else changes.
pub fn recheck_with(owner: &str, cli_folder: &str, hooks: &Hooks) -> Result<Value, String> {
    let (cfg, folder) = match settings(owner, cli_folder) {
        Ok(x) => x,
        Err((cap, why)) => {
            audit(owner, &format!("recheck_{cap}"), 0, 0, &why);
            return Err(format!("the re-check did not start: {why}"));
        }
    };
    if !cfg.recheck {
        let why = format!("{} is not on in controller.txt (default off)", live_ctl::KEY_RECHECK);
        audit(owner, "recheck_off", 0, 0, &why);
        return Err(format!("the re-check did not start: {why}"));
    }
    if authorize::kill_active(owner) {
        let why = "the KILL file exists: the re-check was refused before it started (no file read)";
        audit(owner, "recheck_kill", 0, 0, why);
        return Err(why.into());
    }
    let d = {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        authorize::authorize_locked(owner, BEING_ACTOR, AUTH_TOOL, &json!({ "folder": crate::safety::trunc(&folder.to_string_lossy(), 200), "what": "recheck" }))
    };
    if d.outcome != Outcome::Allow {
        return Err(format!("{AUTH_TOOL} was not allowed ({}): {}", d.outcome.name(), d.reason));
    }
    let odir = crate::safety::owner_dir(owner);
    match (hooks.disk)(&odir) {
        None => return Err("the free disk space could not be read (fail closed)".into()),
        Some(f) if f < cfg.min_free_disk_mb => {
            let why = format!("free disk {f} MB is below live_min_free_disk_mb {}", cfg.min_free_disk_mb);
            audit(owner, "recheck_disk_low", cfg.min_free_disk_mb, f, &why);
            return Err(why);
        }
        _ => {}
    }
    let st = fold(owner)?;
    let day = day_of(&now_iso());
    let cap = cfg.max_findings_per_file;
    let (mut files, mut skipped, mut new, mut cleared) = (0u64, 0u64, 0u64, 0u64);
    let mut stop = "done";
    for (_, path, kind) in list_files(&folder) {
        if authorize::kill_active(owner) {
            stop = "kill";
            break;
        }
        let Ok(bytes) = std::fs::read(&path) else { skipped += 1; continue };
        let sha = crate::being::world_m3::source::sha256_file(&bytes);
        if st.files.get(&sha).map_or(true, |f| f.status != "checked") || bytes.len() as u64 > cfg.max_file_mb * 1024 * 1024 {
            // not checked yet (the live run does that) or no longer within the caps
            skipped += 1;
            continue;
        }
        let Ok(t) = parse_again(&path, kind, &bytes, cfg.max_rows_per_file as usize) else { skipped += 1; continue };
        let c = check_table_with(&st, &t, &sha, &day, cap, 0, false, false, false);
        let text = recheck_text(&st, &sha, &c, cap, st.n_live + files);
        let h = text.lines().next().unwrap_or("");
        new += learn::field(h, "new").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        cleared += learn::field(h, "cleared").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        commit(owner, vec![ev(SOURCE, "note", text, vec!["live".into(), "live_recheck".into(), format!("day:{day}")])], vec![])?;
        files += 1;
    }
    audit(owner, &format!("recheck_{stop}"), 0, files, &format!("{files} files re-checked, {new} new, {cleared} cleared, {skipped} skipped"));
    Ok(json!({ "stop": stop, "files": files, "skipped": skipped, "new": new, "cleared": cleared }))
}
