//! Owner-facing commands of the live checker: feedback, the day report, the explanation of one finding, and the
//! replay. Report, why and replay only read (the log, the KORE tables and, for the replay, the opted-in folder).
//! Every text is numbers and log content; no claim beyond them.

use super::learn::{self, field, tag, State, OWNER_SOURCE, SOURCE};
use super::run::{self, ev, journal, JOURNAL};
use crate::authorize;
use crate::being::live_ctl;
use crate::versioned::{now_iso, CauseRow, EventRow, RevisionRow};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

fn audit(owner: &str, cap: &str, what: &str) {
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _ = authorize::audit_controller_locked(owner, &format!("live_{cap}"), 0, 0, what);
}

/// `live-feedback <id> right|wrong [note]`: one owner outcome event (author owner).
pub fn feedback(owner: &str, id: &str, verdict: &str, note: &str) -> Result<String, String> {
    feedback_scoped(owner, id, verdict, false, note)
}

/// `all_rules` (the owner's `--all-rules`, Week 2): one answer to every rule listed on a finding question.
pub fn feedback_scoped(owner: &str, id: &str, verdict: &str, all_rules: bool, note: &str) -> Result<String, String> {
    let c = live_ctl::from_text(run::controller_text(owner).as_deref());
    match c {
        Err(e) => {
            audit(owner, "feedback_closed", &e);
            return Err(format!("feedback refused (fail closed): {e}"));
        }
        Ok(c) if !c.watch => {
            let why = format!("{} is not on in controller.txt (default off)", live_ctl::KEY_WATCH);
            audit(owner, "feedback_off", &why);
            return Err(format!("feedback refused: {why}"));
        }
        _ => {}
    }
    if authorize::kill_active(owner) {
        let why = "the KILL file exists: no feedback is written";
        audit(owner, "feedback_kill", why);
        return Err(why.into());
    }
    if verdict != "right" && verdict != "wrong" {
        return Err("the answer must be right or wrong".into());
    }
    let st = run::fold(owner)?;
    let id = id.trim();
    let known = st.findings.contains_key(id) || st.questions.contains_key(id);
    if !known {
        return Err(format!("{} is not a finding or question id of this log", crate::safety::trunc(id, 40)));
    }
    if st.answers.contains_key(id) {
        return Err(format!("{id} is already answered"));
    }
    if let Some(q) = st.questions.get(id) {
        let now = super::table::parse_ts(&now_iso().replace('Z', "")).unwrap_or(0);
        let at = super::table::parse_ts(&q.asked_at.replace('Z', "")).unwrap_or(now);
        if st.expired.contains(id) || now - at > learn::QUESTION_TTL_SECS {
            return Err(format!("{id} expired (unanswered after {} h); it stays unanswered", learn::QUESTION_TTL_SECS / 3600));
        }
        if q.kind == "finding" && st.answers.contains_key(&q.target) && !all_rules {
            return Err(format!("its finding {} is already answered", q.target));
        }
        if all_rules && (q.kind != "finding" || q.rules.is_empty()) {
            return Err(format!("{id} lists no rules: --all-rules works only on a finding question that lists the rules that fired"));
        }
        if all_rules && q.rules.iter().all(|(f, _)| st.answers.contains_key(f) || !st.findings.contains_key(f)) {
            return Err(format!("every rule listed on {id} is already answered"));
        }
    } else if all_rules {
        return Err("--all-rules works only with a question id".into());
    }
    let note = crate::safety::trunc(&run::redact(owner, note), 300).to_string();
    let scope = if all_rules { " scope=all" } else { "" };
    let text = format!("live feedback target={id} verdict={verdict}{scope} author=owner nonce={}\nnote: {note}", authorize::nonce());
    run::commit(owner, vec![ev(OWNER_SOURCE, "outcome", text, vec!["live".into(), "live_feedback".into(), "author:owner".into(), format!("verdict:{verdict}"), format!("day:{}", &now_iso()[..10])])], vec![])?;
    journal(owner, JOURNAL, vec![json!({ "ts": now_iso(), "day": &now_iso()[..10], "kind": "feedback", "target": id, "action": verdict, "text": note })]);
    Ok(format!("recorded: {id} {verdict} (author owner); rules are re-decided at the next step of the live run"))
}

/// FC `live-correct <id> right|wrong [note]`: the owner replaces the standing answer of a finding or question with a
/// new owner event (nothing is deleted). Needs `live_watch` and `live_allow_correction` (default off, fail closed).
pub fn correct(owner: &str, id: &str, verdict: &str, note: &str) -> Result<String, String> {
    let c = live_ctl::from_text(run::controller_text(owner).as_deref());
    match c {
        Err(e) => {
            audit(owner, "correct_closed", &e);
            return Err(format!("correction refused (fail closed): {e}"));
        }
        Ok(c) if !c.watch || !c.allow_correction => {
            let k = if !c.watch { live_ctl::KEY_WATCH } else { live_ctl::KEY_ALLOW_CORRECTION };
            let why = format!("{k} is not on in controller.txt (default off)");
            audit(owner, "correct_off", &why);
            return Err(format!("correction refused: {why}"));
        }
        _ => {}
    }
    if authorize::kill_active(owner) {
        let why = "the KILL file exists: no correction is written";
        audit(owner, "correct_kill", why);
        return Err(why.into());
    }
    if verdict != "right" && verdict != "wrong" {
        return Err("the answer must be right or wrong".into());
    }
    let st = run::fold(owner)?;
    let id = id.trim();
    let Some(old) = st.answers.get(id) else {
        return Err(format!("{} has no answer to correct (use live-feedback)", crate::safety::trunc(id, 40)));
    };
    if old.verdict == verdict {
        return Err(format!("{id} is already answered {verdict}: nothing to correct"));
    }
    if !st.credits.contains_key(&old.event_id) {
        return Err(format!("the answer of {id} gave no credit that can be corrected"));
    }
    let note = crate::safety::trunc(&run::redact(owner, note), 300).to_string();
    let text = format!("live correction target={id} verdict={verdict} replaces={} author=owner nonce={}
note: {note}", old.event_id, authorize::nonce());
    run::commit(owner, vec![ev(OWNER_SOURCE, "outcome", text, vec!["live".into(), "live_correction".into(), "author:owner".into(), format!("verdict:{verdict}"), format!("day:{}", &now_iso()[..10])])], vec![])?;
    journal(owner, JOURNAL, vec![json!({ "ts": now_iso(), "day": &now_iso()[..10], "kind": "correction", "target": id, "action": verdict, "text": note })]);
    Ok(format!("corrected: {id} {} -> {verdict} (author owner; the earlier answer stays in the log); rules are re-decided at the next step of the live run", old.verdict))
}

fn n(v: &Value, k: &str) -> u64 {
    v[k].as_u64().unwrap_or(0)
}
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

/// Estimated recall: (text, value if enough samples).
pub fn recall(st: &State) -> String {
    let flagged = st.findings.len() as u64;
    let (mut fr, mut fw) = (0u64, 0u64);
    for f in st.findings.values() {
        if let Some(a) = st.answers.get(&f.id) {
            if a.verdict == "right" { fr += 1 } else { fw += 1 }
        }
    }
    let unflagged: u64 = st.files.values().filter(|f| f.status == "checked").map(|f| f.rows).sum::<u64>().saturating_sub(flagged);
    let (ra, rm) = (st.random_answered, st.random_missed);
    let head = format!("finding answers {} ({fr} right, {fw} wrong); random unflagged-row answers {ra} ({rm} should have been flagged)", fr + fw);
    if ra < 10 || fr + fw < 5 {
        return format!("{head}; estimated recall: too few samples (needs >= 10 random-row and >= 5 finding answers)");
    }
    let tp = flagged as f64 * fr as f64 / (fr + fw) as f64;
    let fnn = unflagged as f64 * rm as f64 / ra as f64;
    let r = if tp + fnn > 0.0 { tp / (tp + fnn) } else { 0.0 };
    format!("{head}; estimated recall {r:.3} (TP {tp:.0} = {flagged} logged findings x precision, FN {fnn:.0} = {unflagged} unflagged rows x miss share)")
}

/// Columns seen in checked files: name -> type.
fn columns_seen(events: &[EventRow]) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for e in events.iter().filter(|e| e.source == SOURCE && e.tags.split(',').any(|t| t == "live_file")) {
        for l in e.text.lines() {
            if let Some(r) = l.strip_prefix("C|") {
                if let Some((c, t)) = r.rsplit_once('|') {
                    m.insert(c.to_string(), t.to_string());
                }
            }
        }
    }
    m
}

/// The lines of "not known yet": columns without an accepted rule, file types without a checked file.
pub fn unknowns(st: &State, events: &[EventRow]) -> Vec<String> {
    let mut out = vec![];
    for kind in ["csv", "parquet"] {
        let k = st.files.values().filter(|f| f.kind == kind && f.status == "checked").count();
        if k == 0 {
            out.push(format!("file type {kind}: not known yet (0 files checked)"));
        }
    }
    let used: BTreeSet<String> = st.accepted.values().filter_map(|a| super::forms::Form::from_code(&a.code)).flat_map(|f| f.columns().into_iter().map(str::to_string).collect::<Vec<_>>()).collect();
    for (c, t) in columns_seen(events) {
        if used.contains(&c) {
            continue;
        }
        // the best candidate on this column: most support
        let best = st.candidates().into_iter().filter(|code| super::forms::Form::from_code(code).map_or(false, |f| f.columns().contains(&c.as_str()))).max_by_key(|code| (st.stats(code).support(), std::cmp::Reverse(code.clone())));
        match best {
            Some(b) => out.push(format!("column {c} ({t}): not known yet (no rule with enough support; best candidate {b}: {})", st.summary(&b))),
            None => out.push(format!("column {c} ({t}): not known yet (no candidate rule)")),
        }
    }
    // rule families with candidates but no accepted rule (most supported first)
    let mut fams: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for code in st.candidates() {
        let Some(f) = super::forms::Form::from_code(&code) else { continue };
        let fam = f.family();
        if st.accepted.contains_key(&fam) {
            continue;
        }
        let sup = st.stats(&code).support() + st.fb_of(&code).0;
        let e = fams.entry(fam).or_insert((sup, code.clone()));
        if sup > e.0 || (sup == e.0 && code < e.1) {
            *e = (sup, code);
        }
    }
    let mut fl: Vec<(u64, String, String)> = fams.into_iter().map(|(f, (s, c))| (s, f, c)).collect();
    fl.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, fam, code) in fl {
        out.push(format!("rule family {fam}: not known yet (no form with enough support; best {code}: {})", st.summary(&code)));
    }
    out
}

/// `live-report [--day D]`: the journal of the day as text (numbers only).
pub fn report(owner: &str, day: Option<&str>) -> Result<String, String> {
    let day = day.map(str::to_string).unwrap_or_else(|| now_iso()[..10].to_string());
    let jr = crate::kore_rows::read(&run::live_dir(owner).join(JOURNAL))?;
    let hr = crate::kore_rows::read(&run::live_dir(owner).join(run::HEALTH))?;
    let (events, revs) = run::load(owner)?;
    let st = State::fold(&events, &revs);
    let rows: Vec<&Value> = jr.iter().filter(|r| s(r, "day") == day).collect();
    let mut o = format!("live report {day} (owner {owner})\n");
    let files: Vec<&&Value> = rows.iter().filter(|r| s(r, "kind") == "file").collect();
    let refused: Vec<&&Value> = rows.iter().filter(|r| s(r, "kind") == "refused").collect();
    let nrows: u64 = files.iter().map(|r| n(r, "rows")).sum();
    let nfind: u64 = files.iter().map(|r| n(r, "findings")).sum();
    let nlog: u64 = files.iter().map(|r| n(r, "logged")).sum();
    o.push_str(&format!("files checked {}; files refused {}; rows checked {nrows}; findings {nfind} ({nlog} logged as events)\n", files.len(), refused.len()));
    for r in &refused {
        o.push_str(&format!("  refused {}: {}\n", s(r, "file"), s(r, "text")));
    }
    // findings per rule with 3 example citations
    let mut per: BTreeMap<String, (String, String, u64, Vec<String>)> = BTreeMap::new();
    for r in rows.iter().filter(|r| s(r, "kind") == "findings") {
        let e = per.entry(s(r, "family").to_string()).or_insert((s(r, "form").to_string(), s(r, "rev").to_string(), 0, vec![]));
        e.2 += n(r, "findings");
        for k in ["ex1", "ex2", "ex3"] {
            if e.3.len() < 3 && !s(r, k).is_empty() {
                e.3.push(s(r, k).to_string());
            }
        }
    }
    o.push_str(&format!("findings per rule ({} rules fired):\n", per.len()));
    for (fam, (code, rev, k, ex)) in &per {
        let cites: Vec<String> = ex.iter().map(|id| st.findings.get(id).map(|f| format!("{id} (file {}, row {})", &f.sha[..12.min(f.sha.len())], f.row)).unwrap_or_else(|| id.clone())).collect();
        o.push_str(&format!("  {fam}: {k} rows; rule {code}; revision {}; examples {}\n", &rev[..12.min(rev.len())], cites.join(", ")));
    }
    let rules: Vec<&&Value> = rows.iter().filter(|r| s(r, "kind") == "rule").collect();
    let acc = rules.iter().filter(|r| s(r, "action") != "retire").count();
    let ret = rules.iter().filter(|r| s(r, "action") != "accept").count();
    o.push_str(&format!("rule decisions {} (accepted or replaced {acc}, retired or replaced {ret}); rules accepted now {}\n", rules.len(), st.accepted.len()));
    for r in &rules {
        o.push_str(&format!("  {} {} {}: train {}+/{}- held {}+/{}- feedback {}+/{}-; {} evidence events\n", s(r, "action"), s(r, "family"), s(r, "form"), n(r, "train_pos"), n(r, "train_neg"), n(r, "held_pos"), n(r, "held_neg"), n(r, "fb_right"), n(r, "fb_wrong"), n(r, "rows")));
    }
    let qs: Vec<&&Value> = rows.iter().filter(|r| s(r, "kind") == "question").collect();
    let rq = qs.iter().filter(|r| r["random"].as_bool() == Some(true)).count();
    o.push_str(&format!("questions asked {} ({rq} random unflagged rows, {} most uncertain):\n", qs.len(), qs.len() - rq));
    for r in &qs {
        let id = s(r, "qid");
        let status = match (st.answers.get(id), st.expired.contains(id)) {
            (Some(a), _) => format!("answered {}", a.verdict),
            (None, true) => "expired, unanswered".to_string(),
            _ => "open".to_string(),
        };
        o.push_str(&format!("  {id} [{status}] {}\n", s(r, "text")));
        if let Some(q) = st.questions.get(id) {
            o.push_str(&format!("    row values: {}\n", q.row_text));
            for (i, (fid, code)) in q.rules.iter().enumerate() {
                let t = super::forms::Form::from_code(code).map(|f| f.text()).unwrap_or_else(|| code.clone());
                let a = st.answers.get(fid).map(|a| format!("answered {}", a.verdict)).unwrap_or_else(|| "open".into());
                o.push_str(&format!("    rule {}: {t} ({fid}) [{a}]\n", i + 1));
            }
        }
    }
    if !st.rechecks.is_empty() {
        let (n, c): (u64, u64) = st.rechecks.iter().fold((0, 0), |a, r| (a.0 + r.new, a.1 + r.cleared));
        o.push_str(&format!("re-check (live-recheck, all days): {} file re-checks, {n} findings the rules give now that were not logged, {c} logged findings they no longer give\n", st.rechecks.len()));
        for r in st.rechecks.iter().rev().take(5) {
            let name = st.files.get(&r.sha).map(|f| f.name.as_str()).unwrap_or("?");
            let ex: Vec<String> = r.plus.iter().take(3).map(|(row, fam, _)| format!("row {row} {fam}")).collect();
            o.push_str(&format!("  {name} ({}): new {}, cleared {}{}\n", r.day, r.new, r.cleared, if ex.is_empty() { String::new() } else { format!("; e.g. {}", ex.join(", ")) }));
        }
    }
    if !st.sumf.is_empty() {
        let (combos, cands) = st.sumif_survey();
        o.push_str(&format!("sum-if survey (live_sum_if): {combos} (sum, Z, c) combinations counted, {} candidates\n", cands.len()));
        for (_, viol, _, _, code) in cands.iter().take(50) {
            o.push_str(&format!("  candidate {code}: pooled violations {viol}\n"));
        }
    }
    let unk = unknowns(&st, &events);
    o.push_str(&format!("not known yet ({}):\n", unk.len()));
    for u in unk.iter().take(500) {
        o.push_str(&format!("  {u}\n"));
    }
    if unk.len() > 500 {
        o.push_str(&format!("  ... {} more\n", unk.len() - 500));
    }
    let hd: Vec<&Value> = hr.iter().filter(|r| s(r, "day") == day).collect();
    let energy: u64 = hd.iter().filter(|r| r["final"].is_null()).map(|r| n(r, "energy")).sum();
    let free = hd.iter().rev().find_map(|r| r["free_disk_mb"].as_u64());
    let mistakes_day = st.findings.values().filter(|f| f.day == day && st.answers.get(&f.id).map_or(false, |a| a.verdict == "wrong")).count();
    let mistakes = st.findings.values().filter(|f| st.answers.get(&f.id).map_or(false, |a| a.verdict == "wrong")).count();
    let free_disk = crate::world_t_sched::free_disk_mb(&crate::safety::owner_dir(owner));
    o.push_str(&format!(
        "health: polls {}; energy used {energy}; free disk {} MB at the last poll, {} MB now; mistakes (findings marked wrong) {mistakes_day} today, {mistakes} in total\n",
        hd.iter().filter(|r| r["final"].is_null()).count(), free.map(|f| f.to_string()).unwrap_or("-".into()), free_disk.map(|f| f.to_string()).unwrap_or("-".into())
    ));
    // Week 3 (`live_auto_resume` on): starts, clean stops and resumes of the day (the restart count)
    if live_ctl::from_text(run::controller_text(owner).as_deref()).map_or(false, |c| c.auto_resume) {
        let runs = |p: &str| events.iter().filter(|e| e.source == SOURCE && e.tags.split(',').any(|t| t == "live_run") && e.text.starts_with(p) && e.recorded_at.starts_with(&day)).count();
        o.push_str(&format!("runs: {} started, {} stopped with a stop event, {} resumed after a run without a stop event (live_auto_resume)\n", runs("live run start"), runs("live run stop"), run::resumes_on(&events, &day)));
    }
    o.push_str(&format!("recall: {}\n", recall(&st)));
    Ok(o)
}

/// `live-why <finding_id>`: the rule, its revision, the evidence events and the feedback, from the log only.
pub fn why(owner: &str, id: &str) -> Result<String, String> {
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let log = crate::log_tools::open(owner).map_err(|v| v.to_string())?;
    let snap = log.open_latest();
    let events: Vec<EventRow> = snap.rows();
    let revs: Vec<RevisionRow> = snap.rows();
    let causes: Vec<CauseRow> = snap.rows();
    drop(_g);
    let st = State::fold(&events, &revs);
    let f = st.findings.get(id.trim()).ok_or_else(|| format!("{} is not a finding id of this log", crate::safety::trunc(id, 40)))?;
    let file = st.files.get(&f.sha);
    let form = super::forms::Form::from_code(&f.code);
    let mut o = format!("finding {}: file {} (sha256 {}), row {}\n", f.id, file.map(|x| x.name.as_str()).unwrap_or("?"), f.sha, f.row);
    if let Some(e) = events.iter().find(|e| e.event_id == f.event_id) {
        if let Some(r) = e.text.lines().find_map(|l| l.strip_prefix("row: ")) {
            o.push_str(&format!("row values: {r}\n"));
        }
    }
    o.push_str(&format!("rule: {} (form {}, family {}); violated by this row\n", form.map(|x| x.text()).unwrap_or_default(), f.code, f.family));
    match revs.iter().find(|r| r.rev_id == f.rev) {
        Some(r) => {
            o.push_str(&format!("rule revision {}: {}; author {}; recorded {}\n  rationale: {}\n", r.rev_id, r.stance, r.author, r.recorded_at, r.rationale));
            let cs: Vec<&CauseRow> = causes.iter().filter(|c| c.rev_id == r.rev_id).collect();
            o.push_str(&format!("evidence events cited by the revision ({}):\n", cs.len()));
            for c in cs {
                let Some(e) = events.iter().find(|e| e.event_id == c.event_id) else { continue };
                let head = e.text.lines().next().unwrap_or("");
                if e.tags.split(',').any(|t| t == "live_file") {
                    let line = e.text.lines().find_map(|l| l.strip_prefix(&format!("E|{}|", f.code))).map(|x| x.replace('|', " rows applicable, violations "));
                    let nm = e.text.lines().find_map(|l| l.strip_prefix("N|")).unwrap_or("");
                    o.push_str(&format!("  file {} ({nm}): {}\n", &field(head, "sha").unwrap_or("")[..12.min(field(head, "sha").unwrap_or("").len())], line.unwrap_or_else(|| "value counts (dom form)".into())));
                } else {
                    o.push_str(&format!("  owner answer {}: {} on {}\n", &e.event_id[..12], field(head, "verdict").unwrap_or(""), field(head, "target").unwrap_or("")));
                }
            }
            // later revisions of the same key
            let later: Vec<&RevisionRow> = revs.iter().filter(|x| x.key == r.key && x.recorded_at > r.recorded_at).collect();
            for l in later {
                o.push_str(&format!("later revision of {}: {} ({})\n", r.key, l.stance, &l.rev_id[..12]));
            }
        }
        None => o.push_str(&format!("rule revision {} not found in the log\n", f.rev)),
    }
    match st.answers.get(&f.id) {
        Some(a) => o.push_str(&format!("owner feedback: {} at {} (note: {})\n", a.verdict, a.at, a.note)),
        None => o.push_str("owner feedback: none\n"),
    }
    let (r, w) = st.fb_of(&f.code);
    o.push_str(&format!("feedback on this rule so far: {r} right, {w} wrong\n"));
    Ok(o)
}

/// `live-replay`: re-derive every rule decision and every finding from the log; files still in the folder with
/// the same SHA-256 are re-checked from their bytes, the others only against the log.
pub fn replay(owner: &str, folder: Option<&str>) -> Result<Value, String> {
    let (events, revs) = run::load(owner)?;
    let causes: Vec<CauseRow> = {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::log_tools::open(owner).map_err(|v| v.to_string())?.open_latest().rows()
    };
    let ix = learn::rev_index(&revs);
    let cfg = live_ctl::from_text(run::controller_text(owner).as_deref()).unwrap_or_default();
    let folder = folder.map(str::to_string).or(cfg.folder.clone());
    let mut avail: BTreeMap<String, (std::path::PathBuf, &'static str)> = BTreeMap::new();
    if let Some(f) = folder.as_deref().and_then(|f| run::canon_folder(f).ok()) {
        for (_, p, kind) in run::list_files(&f) {
            if let Ok(b) = std::fs::read(&p) {
                avail.insert(crate::being::world_m3::source::sha256_file(&b), (p, kind));
            }
        }
    }
    // logged texts per file
    let mut logged: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in events.iter().filter(|e| State::is_live(e) && e.source == SOURCE) {
        let head = e.text.lines().next().unwrap_or("");
        if e.tags.split(',').any(|t| t == "live_finding" || t == "live_question" || t == "live_file") {
            if let Some(sha) = field(head, "sha") {
                logged.entry(sha.to_string()).or_default().push(e.text.clone());
            }
        }
    }
    // S3: the logged `live_wrongidea` texts per file (their codes may be back-checked)
    let mut wrong_logged: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for e in events.iter().filter(|e| State::is_live(e) && e.source == SOURCE && e.tags.split(',').any(|t| t == "live_wrongidea")) {
        if let Some(sha) = field(e.text.lines().next().unwrap_or(""), "sha") {
            wrong_logged.entry(sha.to_string()).or_default().push(e.text.clone());
        }
    }
    let mut st = State::default();
    let (mut decisions, mut dec_bad, mut files_bytes, mut files_log, mut findings_checked, mut find_bad, mut questions_checked, mut file_bad) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut notes: Vec<String> = vec![];
    let (mut rechecks, mut rechecks_log_only) = (0u64, 0u64);
    let (mut backchecks, mut backchecks_log_only) = (0u64, 0u64);
    let (mut wrongideas, mut wrongideas_log_only) = (0u64, 0u64);
    for e in &events {
        if !State::is_live(e) {
            continue;
        }
        let head = e.text.lines().next().unwrap_or("");
        // the state a check or decision was computed from (`basis=`: a feedback event may have landed after it)
        let basis: Option<u64> = field(head, "basis").and_then(|v| v.parse().ok());
        let prefix;
        let base: &State = match basis {
            Some(b) if b != st.n_live => {
                prefix = state_at(&events, &ix, b);
                &prefix
            }
            _ => &st,
        };
        if e.source == SOURCE && e.tags.split(',').any(|t| t == "live_decide") {
            let want = base.decide_with(&learn::Opts::from_header(head, cfg.max_rules));
            let got: Vec<learn::Decision> = e.text.lines().filter_map(learn::Decision::parse).collect();
            let step = st.steps + 1;
            decisions += got.len().max(want.len()) as u64;
            if want != got {
                dec_bad += 1;
                notes.push(format!("decision step {step}: logged {} decisions, re-derived {}", got.len(), want.len()));
            } else {
                for d in &got {
                    let rev = ix.get(&(d.key(), d.stance(step)));
                    let ok = rev.map_or(false, |r| {
                        let mut c: Vec<String> = causes.iter().filter(|c| &c.rev_id == r).map(|c| c.event_id.clone()).collect();
                        c.sort();
                        c == base.causes(d)
                    });
                    if !ok {
                        dec_bad += 1;
                        notes.push(format!("decision step {step} {}: revision or its causes differ", d.family));
                    }
                }
            }
        } else if e.source == SOURCE && e.tags.split(',').any(|t| t == "live_wrongidea") {
            // S3: re-derived from the file bytes and the "wrong" answers of the state at that point
            let sha = field(head, "sha").unwrap_or("").to_string();
            let rule = field(head, "rule").unwrap_or("").to_string();
            let rows: Vec<u64> = field(head, "rows").unwrap_or("").split(';').filter_map(|x| x.parse().ok()).collect();
            wrongideas += 1;
            if super::wrong_rows(base, &sha).get(&rule) != Some(&rows) {
                file_bad += 1;
                notes.push(format!("wrong-answer search on file {}: the rows are not the rows answered wrong", &sha[..12.min(sha.len())]));
            }
            match (avail.get(&sha), base.files.get(&sha)) {
                (Some((p, kind)), Some(fr)) => {
                    let parsed = std::fs::read(p).map_err(|e| e.to_string()).and_then(|b| run::parse_again(p, kind, &b, fr.rows.max(1) as usize));
                    match parsed {
                        Ok(t) => {
                            if super::wrongidea_text(&sha, &rule, &rows, &t, field(head, "sets") == Some("on")) != e.text {
                                file_bad += 1;
                                notes.push(format!("wrong-answer search on file {}: the event text differs", &sha[..12.min(sha.len())]));
                            }
                        }
                        Err(er) => {
                            file_bad += 1;
                            notes.push(format!("wrong-answer search on file {}: could not be parsed again: {er}", &sha[..12.min(sha.len())]));
                        }
                    }
                }
                _ => wrongideas_log_only += 1,
            }
        } else if e.source == SOURCE && e.tags.split(',').any(|t| t == "live_backcheck") {
            // S1c: a back-check event, re-derived from the file bytes (when still in the folder) and its codes; the
            // codes must be the new ideas of the file it names (`of`)
            let sha = field(head, "sha").unwrap_or("").to_string();
            let of = field(head, "of").unwrap_or("").to_string();
            backchecks += 1;
            let codes: Vec<String> = e.text.lines().filter_map(|l| l.strip_prefix("E|")).filter_map(|r| r.rsplitn(3, '|').nth(2).map(str::to_string)).collect();
            let born: BTreeSet<String> = logged.get(&of).into_iter().flatten().filter(|t| t.starts_with("live file")).chain(wrong_logged.get(&of).into_iter().flatten()).flat_map(|t| t.lines().filter_map(|l| l.strip_prefix("E|")).filter_map(|r| r.rsplitn(3, '|').nth(2).map(str::to_string)).collect::<Vec<_>>()).collect();
            if codes.iter().any(|c| !born.contains(c)) {
                file_bad += 1;
                notes.push(format!("back-check of file {}: a code is not an evidence line of file {}", &sha[..12.min(sha.len())], &of[..12.min(of.len())]));
            }
            match (avail.get(&sha), base.files.get(&sha)) {
                (Some((p, kind)), Some(fr)) => {
                    let parsed = std::fs::read(p).map_err(|e| e.to_string()).and_then(|b| run::parse_again(p, kind, &b, fr.rows.max(1) as usize));
                    match parsed {
                        Ok(t) => {
                            if super::backcheck_text(&sha, &of, &t, &codes) != e.text {
                                file_bad += 1;
                                notes.push(format!("back-check of file {}: the event text differs", &sha[..12.min(sha.len())]));
                            }
                        }
                        Err(er) => {
                            file_bad += 1;
                            notes.push(format!("back-check of file {}: could not be parsed again: {er}", &sha[..12.min(sha.len())]));
                        }
                    }
                }
                _ => backchecks_log_only += 1,
            }
        } else if e.source == SOURCE && e.tags.split(',').any(|t| t == "live_recheck") {
            // a re-check event: re-derived from the state at its basis and the file bytes (when still in the folder)
            let sha = field(head, "sha").unwrap_or("").to_string();
            rechecks += 1;
            match (avail.get(&sha), base.files.get(&sha)) {
                (Some((p, kind)), Some(fr)) => {
                    let cap: u64 = field(head, "cap").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let basis_now: u64 = field(head, "basis").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let parsed = std::fs::read(p).map_err(|e| e.to_string()).and_then(|b| run::parse_again(p, kind, &b, fr.rows.max(1) as usize));
                    match parsed {
                        Ok(t) => {
                            let c = super::check_table_with(base, &t, &sha, "", cap, 0, false, false, false);
                            if run::recheck_text(base, &sha, &c, cap, basis_now) != e.text {
                                file_bad += 1;
                                notes.push(format!("re-check of file {}: the event text differs", &sha[..12.min(sha.len())]));
                            }
                        }
                        Err(er) => {
                            file_bad += 1;
                            notes.push(format!("re-check of file {}: could not be parsed again: {er}", &sha[..12.min(sha.len())]));
                        }
                    }
                }
                _ => rechecks_log_only += 1,
            }
        } else if e.source == SOURCE && e.tags.split(',').any(|t| t == "live_file") && field(head, "status") == Some("checked") {
            let sha = field(head, "sha").unwrap_or("").to_string();
            let day = tag(&e.tags, "day").unwrap_or("").to_string();
            let mine = logged.get(&sha).cloned().unwrap_or_default();
            let nf = mine.iter().filter(|t| t.starts_with("live finding")).count() as u64;
            let nq = mine.iter().filter(|t| t.starts_with("live question")).count() as u64;
            findings_checked += nf;
            questions_checked += nq;
            match avail.get(&sha) {
                Some((p, kind)) => {
                    files_bytes += 1;
                    let cap: u64 = field(head, "cap").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let q: u64 = field(head, "q").and_then(|v| v.parse().ok()).unwrap_or(0);
                    let rows_cap = field(head, "rows").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0).max(1);
                    let t = match *kind {
                        "csv" => std::fs::read(p).map_err(|e| e.to_string()).and_then(|b| super::table::parse_csv(&b, rows_cap)),
                        _ => super::table::parse_parquet(p, rows_cap),
                    };
                    match t {
                        Ok(t) => {
                            let c = super::check_table_sets(base, &t, &sha, &day, cap, q, field(head, "negu") == Some("on"), field(head, "negw") == Some("on"), field(head, "sumif") == Some("on"), field(head, "idea") == Some("on"), field(head, "sets") == Some("on"));
                            let name = e.text.lines().find_map(|l| l.strip_prefix("N|")).unwrap_or("").to_string();
                            let mut want: Vec<String> = vec![run::file_text(&sha, field(head, "type").unwrap_or(""), &name, &t, &c, cap, q, basis)];
                            for (row, fam, code, rev) in &c.findings {
                                want.push(run::finding_text(&sha, *row, fam, code, rev, &run::redact(owner, &t.row_text(*row as usize))));
                            }
                            let mut got = mine.clone();
                            let qn = c.questions.len() as u64;
                            got.retain(|x| !x.starts_with("live question"));
                            want.sort();
                            got.sort();
                            if want != got {
                                let bad = want.iter().filter(|w| !got.contains(w)).count() + got.iter().filter(|g| !want.contains(g)).count();
                                find_bad += bad as u64;
                                notes.push(format!("file {}: {bad} event texts differ", &sha[..12]));
                            }
                            // questions: same ids and draws
                            let ids: BTreeSet<String> = c.questions.iter().map(|q| q.id.clone()).collect();
                            let lids: BTreeSet<String> = mine.iter().filter(|x| x.starts_with("live question")).filter_map(|x| field(x.lines().next().unwrap_or(""), "id").map(str::to_string)).collect();
                            if ids != lids || qn != nq {
                                file_bad += 1;
                                notes.push(format!("file {}: questions differ", &sha[..12]));
                            }
                        }
                        Err(er) => {
                            file_bad += 1;
                            notes.push(format!("file {}: could not be parsed again: {er}", &sha[..12]));
                        }
                    }
                }
                None => {
                    files_log += 1;
                    for t in mine.iter().filter(|t| t.starts_with("live finding")) {
                        let h = t.lines().next().unwrap_or("");
                        let ok = st.accepted.get(field(h, "family").unwrap_or("")).map_or(false, |a| Some(a.code.as_str()) == field(h, "code") && Some(a.rev.as_str()) == field(h, "rev"));
                        if !ok {
                            find_bad += 1;
                        }
                    }
                }
            }
        }
        st.apply(e, &ix);
    }
    Ok(json!({
        "decision_steps": st.steps, "decisions": decisions, "decision_mismatches": dec_bad,
        "files_rechecked_from_bytes": files_bytes, "files_checked_against_log_only": files_log,
        "findings": findings_checked, "finding_mismatches": find_bad, "questions": questions_checked, "file_mismatches": file_bad,
        "mismatches": dec_bad + find_bad + file_bad, "notes": notes, "rechecks": rechecks, "rechecks_log_only": rechecks_log_only,
        "backchecks": backchecks, "backchecks_log_only": backchecks_log_only,
        "wrongideas": wrongideas, "wrongideas_log_only": wrongideas_log_only,
    }))
}

/// The state after the first `b` live events.
fn state_at(events: &[EventRow], ix: &std::collections::HashMap<(String, String), String>, b: u64) -> State {
    let mut s = State::default();
    for e in events {
        if s.n_live >= b {
            break;
        }
        s.apply(e, ix);
    }
    s
}
