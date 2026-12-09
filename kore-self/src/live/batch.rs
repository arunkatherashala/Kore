//! LB (`live_batch_commit`, default off; docs/live_design.md "LB"): the saves made while one file is checked are
//! kept in memory and written as one commit when the file's check ends.
//!
//! Read-your-writes: while saves are kept, `run::load` returns the log plus the kept events, each with the event id
//! the log will give it (sha256 of source, normalised occurred_at and text, the same function the log uses) and no
//! duplicate (an event the log already has, or kept twice, is shown once, as the log stores it once). A load while
//! kept revisions exist first writes the kept batch (a flush point), so a read never needs a revision row the log
//! has not made. The journal rows kept with the batch are written after its commit, in their order.
//! Nothing here runs with the key off.

use crate::versioned::{event_id, normalize_ts, now_iso, EventRow, NewEvent, NewRevision};
use serde_json::Value;
use std::cell::RefCell;

#[derive(Default)]
struct Kept {
    events: Vec<NewEvent>,
    rows: Vec<EventRow>,
    revisions: Vec<NewRevision>,
    journal: Vec<(String, Vec<Value>)>,
}

thread_local! {
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// LBc test hook: the next batched commit fails as a crash before it would (the kept saves are dropped).
    pub(crate) static CRASH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// LBa: the ids given to the reads (kept events) and the ids the log returned for the batched commits.
    pub(crate) static GIVEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    pub(crate) static STORED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// LB numbers: batched commits written.
    pub(crate) static COMMITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// LB numbers: flushes inside a check (a read while revisions were kept), with the kept event count.
    pub(crate) static POINTS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// Start keeping the saves of this thread.
pub(crate) fn begin() {
    KEPT.with(|k| *k.borrow_mut() = Some(Kept::default()));
}

/// Drop what is kept (an error ended the check: nothing about the file is saved).
pub(crate) fn drop_kept() {
    KEPT.with(|k| *k.borrow_mut() = None);
}

/// A save while keeping: Some(the event ids), else None (not keeping: the caller commits).
pub(crate) fn keep(events: &[NewEvent], revisions: &[NewRevision]) -> Option<Result<Vec<String>, String>> {
    KEPT.with(|k| {
        let mut b = k.borrow_mut();
        let kept = b.as_mut()?;
        let mut ids = Vec::with_capacity(events.len());
        for e in events {
            let at = match normalize_ts(&e.occurred_at) {
                Ok(t) => t,
                Err(x) => return Some(Err(x)),
            };
            let id = event_id(&e.source, &at, &e.text);
            kept.rows.push(EventRow { event_id: id.clone(), occurred_at: at, recorded_at: now_iso(), source: e.source.clone(), kind: e.kind.clone(), text: e.text.clone(), tags: e.tags.join(","), redacted: e.redacted });
            ids.push(id);
        }
        #[cfg(test)]
        GIVEN.with(|g| g.borrow_mut().extend(ids.iter().cloned()));
        kept.events.extend(events.iter().cloned());
        kept.revisions.extend(revisions.iter().cloned());
        Some(Ok(ids))
    })
}

/// A journal write while keeping: None (kept), else Some(rows) back to the caller.
pub(crate) fn keep_journal(file: &str, rows: Vec<Value>) -> Option<Vec<Value>> {
    KEPT.with(|k| match k.borrow_mut().as_mut() {
        Some(kept) => {
            kept.journal.push((file.to_string(), rows));
            None
        }
        None => Some(rows),
    })
}

/// True while saves are kept that the log does not have yet (kept events or revisions). The S3 fold cache
/// (`run::fold_cached`) is keyed by the log's MANIFEST, which a kept save does not change, so it is bypassed then.
pub(crate) fn pending() -> bool {
    KEPT.with(|k| k.borrow().as_ref().is_some_and(|x| !x.events.is_empty() || !x.revisions.is_empty()))
}

/// True when kept revisions exist (a read must write the batch first).
pub(crate) fn needs_flush() -> bool {
    KEPT.with(|k| k.borrow().as_ref().is_some_and(|x| !x.revisions.is_empty()))
}

/// The kept events not in `ev` yet, appended in their order (the log's view after the batched commit).
pub(crate) fn extend_view(ev: &mut Vec<EventRow>) {
    KEPT.with(|k| {
        let b = k.borrow();
        let Some(kept) = b.as_ref() else { return };
        if kept.rows.is_empty() {
            return;
        }
        let mut seen: std::collections::HashSet<String> = ev.iter().map(|e| e.event_id.clone()).collect();
        for r in &kept.rows {
            if seen.insert(r.event_id.clone()) {
                ev.push(r.clone());
            }
        }
    })
}

/// Write the kept saves as one commit (none if nothing is kept), then their journal rows. `again`: keep the later
/// saves of the same check too (a flush point inside the check).
pub(crate) fn flush(owner: &str, again: bool) -> Result<(), String> {
    let Some(k) = KEPT.with(|x| x.borrow_mut().take()) else { return Ok(()) };
    #[cfg(test)]
    if again {
        POINTS.with(|p| p.borrow_mut().push(k.events.len()));
    }
    let mut r = Ok(());
    if !k.events.is_empty() || !k.revisions.is_empty() {
        #[cfg(test)]
        if CRASH.with(|c| c.replace(false)) {
            return Err("crash before the batched commit (test)".into());
        }
        r = super::run::commit(owner, k.events, k.revisions).map(|_ids| {
            #[cfg(test)]
            {
                STORED.with(|s| s.borrow_mut().extend(_ids));
                COMMITS.with(|c| c.set(c.get() + 1));
            }
        });
    }
    if r.is_ok() {
        for (file, rows) in k.journal {
            super::run::journal(owner, &file, rows);
        }
    }
    if again && r.is_ok() {
        begin();
    }
    r
}
