//! Self loop tick (docs/DAILY_LOOP.md): a deterministic, LLM-free improvement step of the brain.
//! `self_loop_tick` (alias `self_daily_run`) ingests numeric facts from allow-listed local files,
//! re-checks recorded facts, resolves round predictions through explicit `loop_map.txt` lines,
//! runs the existing rule evolution and plan (throttled), and writes one summary event.
//! An idle tick (nothing changed, nothing due) writes only the heartbeat counter: no event.
//! State files are KORE (`loop_state.kore`, `loop_sources.kore`, `loop_facts.kore`).

pub use crate::being::loop_ctl as ctl;
pub mod parse;

use crate::authorize::{self, Outcome, PolicyState, BEING_ACTOR};
use crate::log_tools::{err, text, LOG_LOCK};
use crate::safety;
use crate::versioned::{self as vl, NewEvent};
use crate::vpr::{self, Claim};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const TOOLS: [&str; 2] = ["self_loop_tick", "self_daily_run"];
pub const TOOL: &str = "self_loop_tick";
pub const SOURCE: &str = "self_loop";
const STATE_FILE: &str = "loop_state.kore";
const SOURCES_FILE: &str = "loop_sources.kore";
const FACTS_FILE: &str = "loop_facts.kore";
pub const MAP_FILE: &str = "loop_map.txt";
const FACT_TTL_S: i64 = 7 * 86_400;
const HEAVY_MIN_S: i64 = 3600;
const DEFAULT_BUDGET_MS: u64 = 5000;
const MAX_SOURCES: usize = 64;
const MAX_FILE_BYTES: u64 = 512 * 1024;
const DEFAULT_GOAL: &str = "keep engine facts current and tests passing";

// ─── small helpers ──────────────────────────────────────────────────────────

fn epoch(iso: &str) -> Option<i64> {
    let t = vl::normalize_ts(iso).ok()?;
    let n = |r: std::ops::Range<usize>| t[r].parse::<i64>().ok();
    let days = crate::learn::dates::days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?);
    Some(days * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

fn iso(secs: i64) -> String {
    let (y, m, d) = crate::learn::dates::civil_from_days(secs.div_euclid(86_400));
    let r = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", r / 3600, (r % 3600) / 60, r % 60)
}

fn s(r: &Value, k: &str) -> String {
    r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

fn row(pairs: &[(&str, String)]) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert((*k).into(), json!(v));
    }
    Value::Object(m)
}

fn file(owner: &str, name: &str) -> PathBuf {
    safety::owner_dir(owner).join(name)
}

#[derive(Debug, Clone, Default)]
struct Src {
    mtime: String,
    size: String,
    hash: String,
}

#[derive(Debug, Clone, Default)]
struct FactRow {
    key: String,
    file: String,
    value: String,
    date: String,
    status: String,
    claim_id: String,
    event_id: String,
    recorded_at: String,
    expires_at: String,
    superseded_by: String,
}

impl FactRow {
    fn to_row(&self) -> Value {
        row(&[
            ("key", self.key.clone()), ("file", self.file.clone()), ("value", self.value.clone()), ("date", self.date.clone()),
            ("status", self.status.clone()), ("claim_id", self.claim_id.clone()), ("event_id", self.event_id.clone()),
            ("recorded_at", self.recorded_at.clone()), ("expires_at", self.expires_at.clone()), ("superseded_by", self.superseded_by.clone()),
        ])
    }
    fn from_row(r: &Value) -> FactRow {
        FactRow {
            key: s(r, "key"), file: s(r, "file"), value: s(r, "value"), date: s(r, "date"), status: s(r, "status"),
            claim_id: s(r, "claim_id"), event_id: s(r, "event_id"), recorded_at: s(r, "recorded_at"),
            expires_at: s(r, "expires_at"), superseded_by: s(r, "superseded_by"),
        }
    }
}

fn load_sources(owner: &str) -> Result<BTreeMap<String, Src>, String> {
    Ok(crate::kore_rows::read(&file(owner, SOURCES_FILE))?.iter().map(|r| (s(r, "path"), Src { mtime: s(r, "mtime"), size: s(r, "size"), hash: s(r, "hash") })).collect())
}

fn save_sources(owner: &str, m: &BTreeMap<String, Src>) -> Result<(), String> {
    let rows: Vec<Value> = m.iter().map(|(p, x)| row(&[("path", p.clone()), ("mtime", x.mtime.clone()), ("size", x.size.clone()), ("hash", x.hash.clone())])).collect();
    crate::kore_rows::write(&file(owner, SOURCES_FILE), &rows)
}

fn load_facts(owner: &str) -> Result<Vec<FactRow>, String> {
    Ok(crate::kore_rows::read(&file(owner, FACTS_FILE))?.iter().map(FactRow::from_row).collect())
}

fn save_facts(owner: &str, f: &[FactRow]) -> Result<(), String> {
    crate::kore_rows::write(&file(owner, FACTS_FILE), &f.iter().map(|x| x.to_row()).collect::<Vec<_>>())
}

fn load_state(owner: &str) -> Result<HashMap<String, String>, String> {
    let rows = crate::kore_rows::read(&file(owner, STATE_FILE))?;
    Ok(rows.first().and_then(|r| r.as_object()).map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect()).unwrap_or_default())
}

fn save_state(owner: &str, st: &HashMap<String, String>) -> Result<(), String> {
    let mut keys: Vec<&String> = st.keys().collect();
    keys.sort();
    let mut m = Map::new();
    for k in keys {
        m.insert(k.clone(), json!(st[k]));
    }
    crate::kore_rows::write(&file(owner, STATE_FILE), &[Value::Object(m)])
}

fn bump(st: &mut HashMap<String, String>, k: &str) {
    let n = st.get(k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + 1;
    st.insert(k.into(), n.to_string());
}

fn stat(p: &Path) -> Option<(String, String)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    Some((t.to_string(), m.len().to_string()))
}

// ─── source allow-list ──────────────────────────────────────────────────────

/// Canonical path of a source if it is a regular file inside an allowed root (owner dir or a folder
/// of the hand-edited `ingest_roots`), not reserved, not in the log directory, at most 512 KiB.
pub fn resolve_source(owner: &str, arg: &str) -> Result<PathBuf, String> {
    let p = arg.trim();
    if p.is_empty() || p.contains('\0') {
        return Err("empty path or NUL".into());
    }
    let od = safety::owner_dir(owner);
    std::fs::create_dir_all(&od).map_err(|e| e.to_string())?;
    let oc = od.canonicalize().map_err(|e| e.to_string())?;
    let (mut roots, _) = crate::ingest_tools::allowed_roots(&oc);
    roots.extend(crate::autonomy::sources::docs_roots(owner)); // docs folders of the hand-edited source_checkouts (L2.6)
    let raw = Path::new(p);
    let joined = if raw.is_absolute() { raw.to_path_buf() } else { oc.join(raw) };
    let canon = joined.canonicalize().map_err(|e| format!("cannot read: {e}"))?;
    if !roots.iter().any(|r| canon.starts_with(r)) {
        return Err("not inside an allowed root (owner directory or a folder listed in ingest_roots)".into());
    }
    if canon.starts_with(oc.join("log")) {
        return Err("the brain's own log is not a source".into());
    }
    if canon.parent() == Some(oc.as_path()) {
        let n = canon.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if n.starts_with("ingest_roots") || n.starts_with("redact_patterns") || n.starts_with("tag_rules") || n.starts_with("loop_") || safety::is_hand_edited_name(&n) {
            return Err("reserved file".into());
        }
    }
    let m = std::fs::metadata(&canon).map_err(|e| e.to_string())?;
    if !m.is_file() {
        return Err("not a regular file".into());
    }
    if m.len() > MAX_FILE_BYTES {
        return Err(format!("larger than {MAX_FILE_BYTES} bytes"));
    }
    Ok(canon)
}

// ─── explicit prediction mapping ────────────────────────────────────────────

#[derive(Debug, Clone)]
struct MapLine {
    round: String,
    target: String,
    fact: String,
    op: String,
    value: f64,
}

fn load_map(owner: &str) -> Vec<MapLine> {
    let Ok(t) = std::fs::read_to_string(file(owner, MAP_FILE)) else { return vec![] };
    let mut out = Vec::new();
    for raw in t.lines() {
        let l = raw.split('#').next().unwrap_or("").trim();
        if l.is_empty() {
            continue;
        }
        let kv: HashMap<&str, &str> = l.split_whitespace().filter_map(|w| w.split_once('=')).collect();
        let (Some(r), Some(tg), Some(f), Some(op), Some(v)) = (kv.get("round"), kv.get("target"), kv.get("fact"), kv.get("op"), kv.get("value").and_then(|v| v.parse::<f64>().ok())) else { continue };
        if ["lt", "le", "gt", "ge", "eq"].contains(op) {
            out.push(MapLine { round: r.to_string(), target: tg.to_string(), fact: f.to_string(), op: op.to_string(), value: v });
        }
    }
    out
}

fn holds(op: &str, a: f64, b: f64) -> bool {
    match op {
        "lt" => a < b,
        "le" => a <= b,
        "gt" => a > b,
        "ge" => a >= b,
        _ => (a - b).abs() < 1e-9,
    }
}

// ─── the tick ───────────────────────────────────────────────────────────────

fn check_fact(view: &vpr::LogView, c: &Claim, now: &str) -> &'static str {
    if c.cites.is_empty() || c.cites.iter().any(|id| !view.events.contains_key(id)) {
        return "unsupported";
    }
    if !c.expires_at.is_empty() && c.expires_at.as_str() <= now {
        return "stale";
    }
    if !c.cited_digest.is_empty() && vpr::cited_digest(&view.events, &c.cites).as_deref() != Some(c.cited_digest.as_str()) {
        return "stale";
    }
    "verified"
}

/// Re-verify stale facts from their source files. Returns how many were closed.
fn reverify_stale(owner: &str, facts: &mut [FactRow], now: &str, now_s: i64) -> Result<u64, String> {
    let idx: Vec<usize> = (0..facts.len()).filter(|&i| facts[i].status == "stale").collect();
    if idx.is_empty() {
        return Ok(0);
    }
    let mut claims: HashMap<String, Claim> = vpr::load_claims(owner)?.into_iter().map(|c| (c.claim_id.clone(), c)).collect();
    let mut found: Vec<(usize, String, String)> = Vec::new(); // fact index, file name, sha
    let mut cache: HashMap<String, Option<(String, Vec<parse::Fact>)>> = HashMap::new();
    for i in idx {
        let file_path = facts[i].file.clone();
        let entry = cache.entry(file_path.clone()).or_insert_with(|| {
            let bytes = std::fs::read(&file_path).ok().filter(|b| b.len() as u64 <= MAX_FILE_BYTES)?;
            let content = String::from_utf8_lossy(&bytes).to_string();
            let name = Path::new(&file_path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let fdate = crate::ingest_tools::journal_date(&content, &name).map(|t| t[..10].to_string()).unwrap_or_default();
            Some((vl::sha256_hex(&[&bytes]), parse::extract(&content, &fdate)))
        });
        let Some((h, fs)) = entry else { continue };
        let stem = parse::norm(Path::new(&file_path).file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default().as_str());
        let still = fs.iter().any(|f| format!("{stem}:{}", f.key) == facts[i].key && f.value == facts[i].value);
        if still {
            found.push((i, Path::new(&file_path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), h.clone()));
        }
    }
    if found.is_empty() {
        return Ok(0);
    }
    let names: Vec<String> = { let mut v: Vec<String> = found.iter().map(|f| f.1.clone()).collect(); v.sort(); v.dedup(); v };
    let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log error").to_string())?;
    let info = log
        .append_events(&[NewEvent {
            source: SOURCE.into(), occurred_at: now.to_string(), kind: "note".into(),
            text: format!("loop re-verify {} fact(s) from source file(s) {}", found.len(), safety::trunc(&names.join(","), 160)),
            tags: vec![SOURCE.into(), "loop_reverify".into()], redacted: false,
        }])
        .map_err(|e| e.to_string())?;
    drop(log);
    let eid = info.event_ids.first().cloned().unwrap_or_default();
    let expires = iso(now_s + FACT_TTL_S);
    let view = vpr::open_verified(owner)?;
    let mut changed = Vec::new();
    let mut n = 0u64;
    for (i, _, h) in found {
        let Some(cl) = claims.get_mut(&facts[i].claim_id) else { continue };
        let mut renewed = cl.clone();
        renewed.expires_at = expires.clone();
        renewed.evidence = format!("reverified at {now} from source sha256={} event={eid}", &h[..12.min(h.len())]);
        if check_fact(&view, &renewed, now) != "verified" {
            continue;
        }
        facts[i].status = "current".into();
        facts[i].expires_at = expires.clone();
        changed.push(renewed);
        n += 1;
    }
    drop(view);
    vpr::save_claims(owner, &changed)?;
    Ok(n)
}

/// One tick. Caller holds `LOG_LOCK`.
pub fn run_tick(owner: &str, a: &Value) -> Result<Value, String> {
    let started = Instant::now();
    let now = match a.get("now").and_then(|v| v.as_str()) {
        Some(t) => vl::normalize_ts(t)?,
        None => vl::now_iso(),
    };
    let now_s = epoch(&now).unwrap_or(0);
    let budget_ms = a.get("budget_ms").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_BUDGET_MS).clamp(1, 60_000);
    let over = || started.elapsed().as_millis() as u64 >= budget_ms;
    let goal = a.get("goal").and_then(|v| v.as_str()).map(str::trim).filter(|g| !g.is_empty()).unwrap_or(DEFAULT_GOAL).to_string();
    safety::validate_owner(owner)?;

    // 0. gate, no writes
    if authorize::kill_active(owner) {
        return Ok(json!({ "status": "refused", "reason": "kill switch: the KILL file exists" }));
    }
    match authorize::load_policy(owner) {
        PolicyState::Ok(m) if m.get(TOOL) == Some(&2) => {}
        PolicyState::Ok(m) if m.get(TOOL).is_some() => return Ok(json!({ "status": "denied", "reason": format!("{TOOL} is not listed under [L2] in {}", authorize::POLICY_FILE) })),
        PolicyState::Ok(_) => return Ok(json!({ "status": "denied", "reason": format!("{TOOL} is not listed in {} (default off)", authorize::POLICY_FILE) })),
        PolicyState::Missing => return Ok(json!({ "status": "denied", "reason": format!("no {}: default deny", authorize::POLICY_FILE) })),
        PolicyState::Invalid(e) => return Ok(json!({ "status": "denied", "reason": format!("policy error: {e}") })),
    }

    // 0b. autonomy pass (L2: detectors, outcome sweep, source refresh); nothing unless `autonomy = on`
    let auto = crate::autonomy::tick_pre(owner);

    // 1. probe (read only)
    let mut st = load_state(owner)?;
    let mut srcs = load_sources(owner)?;
    let mut facts = load_facts(owner)?;
    let mut refused = Vec::new();
    let mut watch: Vec<String> = srcs.keys().cloned().collect();
    if let Some(list) = a.get("sources") {
        let arr = list.as_array().ok_or("'sources' must be an array of paths")?;
        for p in arr {
            let p = p.as_str().ok_or("'sources' must be an array of paths")?;
            match resolve_source(owner, p) {
                Ok(c) => {
                    let c = c.to_string_lossy().to_string();
                    if !watch.contains(&c) {
                        watch.push(c);
                    }
                }
                Err(e) => refused.push(json!({ "path": safety::trunc(p, 160), "reason": e })),
            }
        }
    }
    for p in &auto.extra_sources {
        if !watch.contains(p) {
            watch.push(p.clone());
        }
    }
    watch.sort();
    watch.truncate(MAX_SOURCES);
    let mut changed: Vec<(String, String, String, (String, String))> = Vec::new(); // path, content, hash, stat
    let mut touched: Vec<(String, (String, String))> = Vec::new(); // same content, new stat
    for p in &watch {
        let Some(stt) = stat(Path::new(p)) else { continue };
        let old = srcs.get(p);
        if old.map_or(false, |o| o.mtime == stt.0 && o.size == stt.1) {
            continue;
        }
        let Ok(bytes) = std::fs::read(p) else { continue };
        if bytes.len() as u64 > MAX_FILE_BYTES {
            continue;
        }
        let h = vl::sha256_hex(&[&bytes]);
        if old.map_or(false, |o| o.hash == h) {
            touched.push((p.clone(), stt));
            continue;
        }
        changed.push((p.clone(), String::from_utf8_lossy(&bytes).to_string(), h, stt));
    }
    let due = facts.iter().filter(|f| f.status == "current" && !f.expires_at.is_empty() && f.expires_at.as_str() <= now.as_str()).count();
    let stale_due = facts.iter().any(|f| f.status == "stale")
        && st.get("last_reverify").and_then(|t| epoch(t)).map_or(true, |t| epoch(&now).unwrap_or(0) - t >= HEAVY_MIN_S);
    let heavy_pending = st.get("heavy_pending").map(|v| v == "1").unwrap_or(false);
    let heavy_allowed = st.get("last_heavy").and_then(|t| epoch(t)).map_or(true, |t| now_s - t >= HEAVY_MIN_S);
    let map_sig = stat(&file(owner, MAP_FILE)).map(|(m, z)| format!("{m}:{z}")).unwrap_or_default();
    let map_changed = st.get("map_sig").map(String::as_str).unwrap_or("") != map_sig;
    for (p, stt) in &touched {
        if let Some(x) = srcs.get_mut(p) {
            x.mtime = stt.0.clone();
            x.size = stt.1.clone();
        }
    }
    if changed.is_empty() && due == 0 && !(heavy_pending && heavy_allowed) && !map_changed && !auto.work && !stale_due {
        bump(&mut st, "heartbeat");
        st.insert("last_tick".into(), now.clone());
        save_state(owner, &st)?;
        if !touched.is_empty() {
            save_sources(owner, &srcs)?;
        }
        return Ok(json!({ "status": "idle", "now": now, "watched": watch.len(), "refused": refused, "heartbeat": st["heartbeat"], "ms": started.elapsed().as_millis() as u64 }));
    }

    // 2. authorize (audit row)
    let d = authorize::authorize_locked(owner, BEING_ACTOR, TOOL, &json!({ "changed_files": changed.len(), "due_facts": due }));
    if d.outcome != Outcome::Allow {
        return Ok(json!({ "status": "denied", "reason": d.reason }));
    }

    // 3. ingest changed files (budget: leftovers keep their old state)
    let mut c = BTreeMap::<&str, u64>::new();
    let mut taken = Vec::new();
    let mut deferred = 0u64;
    for ch in changed {
        if over() && !taken.is_empty() {
            deferred += 1;
            continue;
        }
        taken.push(ch);
    }
    let mut new_claims: Vec<Claim> = Vec::new();
    if !taken.is_empty() {
        let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log error").to_string())?;
        let mut evs = Vec::new();
        let mut parsed = Vec::new();
        for (p, content, h, _) in &taken {
            let name = Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let fdate = crate::ingest_tools::journal_date(content, &name).map(|t| t[..10].to_string()).unwrap_or_default();
            let fs = parse::extract(content, &fdate);
            let occurred = if fdate.is_empty() { now.clone() } else { format!("{fdate}T00:00:00Z") };
            evs.push(NewEvent {
                source: SOURCE.into(), occurred_at: occurred, kind: "note".into(),
                text: format!("loop ingest {} sha256={} facts={}", safety::trunc(&name, 120), h, fs.len()),
                tags: vec![SOURCE.into(), "loop_ingest".into()], redacted: false,
            });
            parsed.push((p.clone(), parse::norm(Path::new(p).file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default().as_str()), h.clone(), fs));
        }
        let info = log.append_events(&evs).map_err(|e| e.to_string())?;
        drop(log);
        let view = vpr::open_verified(owner)?;
        let expires = iso(now_s + FACT_TTL_S);
        for (i, (p, stem, h, fs)) in parsed.into_iter().enumerate() {
            let eid = info.event_ids.get(i).cloned().unwrap_or_default();
            let digest = vpr::cited_digest(&view.events, &[eid.clone()]).unwrap_or_default();
            let mut seen = Vec::new();
            for f in fs {
                let key = format!("{stem}:{}", f.key);
                seen.push(key.clone());
                let cur = facts.iter().position(|x| x.key == key && x.status == "current");
                if let Some(i) = cur {
                    if facts[i].value == f.value {
                        *c.entry("facts_unchanged").or_default() += 1;
                        continue;
                    }
                }
                let claim_id = format!("loop:{key}@{}", &h[..12]);
                if let Some(i) = cur {
                    facts[i].status = "contradicted".into();
                    facts[i].superseded_by = claim_id.clone();
                    *c.entry("facts_contradicted").or_default() += 1;
                }
                new_claims.push(Claim {
                    claim_id: claim_id.clone(), text: format!("{key} = {} (dated {})", f.value, if f.date.is_empty() { "unknown" } else { &f.date }),
                    cites: vec![eid.clone()], cited_digest: digest.clone(), recorded_at: now.clone(), expires_at: expires.clone(),
                    origin: SOURCE.into(), evidence: format!("status=recorded version={} head={}", view.version, view.head), ..Default::default()
                });
                facts.push(FactRow {
                    key, file: p.clone(), value: f.value, date: f.date, status: "current".into(), claim_id, event_id: eid.clone(),
                    recorded_at: now.clone(), expires_at: expires.clone(), superseded_by: String::new(),
                });
                *c.entry("facts_added").or_default() += 1;
            }
            for x in facts.iter_mut().filter(|x| x.file == p && x.status == "current" && !seen.contains(&x.key)) {
                x.status = "stale".into();
                *c.entry("facts_stale").or_default() += 1;
            }
        }
        drop(view);
    }
    vpr::save_claims(owner, &new_claims)?;

    // 4. re-check current facts with one verified view of the log
    let claims: HashMap<String, Claim> = vpr::load_claims(owner)?.into_iter().map(|c| (c.claim_id.clone(), c)).collect();
    let mut log_verify = "OK".to_string();
    match vpr::open_verified(owner) {
        Ok(view) => {
            for f in facts.iter_mut().filter(|f| f.status == "current") {
                let st = claims.get(&f.claim_id).map(|cl| check_fact(&view, cl, &now)).unwrap_or("unsupported");
                match st {
                    "verified" => *c.entry("facts_verified").or_default() += 1,
                    other => {
                        f.status = other.into();
                        *c.entry(if other == "stale" { "facts_stale" } else { "facts_unsupported" }).or_default() += 1;
                    }
                }
            }
        }
        Err(e) => log_verify = e,
    }
    // 4b. re-verify stale facts whose source file is readable and still gives the same key and value:
    // renew the claim, mark the fact current, and name one evidence event (docs/CALIB_FIX.md)
    if log_verify == "OK" && !over() {
        let reverified = reverify_stale(owner, &mut facts, &now, now_s)?;
        if reverified > 0 {
            c.insert("facts_reverified", reverified);
        }
        st.insert("last_reverify".into(), now.clone());
    }
    let research_due: Vec<String> = facts.iter().filter(|f| f.status == "stale").map(|f| f.key.clone()).collect();

    // 5. score: explicit mapping only
    let mut resolved = Vec::new();
    for m in load_map(owner) {
        let Some(f) = facts.iter().find(|f| f.key == m.fact && f.status == "current") else { continue };
        let Ok(v) = f.value.parse::<f64>() else { continue };
        let won = holds(&m.op, v, m.value);
        let args = json!({ "round": m.round, "target": m.target, "won": won, "outcome": format!("{} = {} {} {} (loop fact {})", m.fact, f.value, m.op, m.value, f.claim_id) });
        if crate::round_ledger::handle("self_round_outcome", &args, owner).is_ok() {
            *c.entry("predictions_resolved").or_default() += 1;
            resolved.push(json!({ "round": m.round, "target": m.target, "won": won }));
        }
    }
    let score = crate::round_ledger::handle("self_round_score", &json!({}), owner)
        .ok()
        .and_then(|v| v["content"][0]["text"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok()))
        .map(|v| json!({ "resolved": v["resolved"], "pending": v["pending"], "hit_rate": v["hit_rate"], "brier": v["brier"] }))
        .unwrap_or(Value::Null);

    // 6. heavy steps: rule evolution + plan, only on new facts (or pending), at most once per hour
    let want_heavy = c.get("facts_added").copied().unwrap_or(0) > 0 || heavy_pending;
    let mut heavy = "none";
    let mut plan_status = Value::Null;
    if want_heavy && heavy_allowed && !over() {
        let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log error").to_string())?;
        let cfg = crate::learn::evolve::EvolveCfg { rules: crate::learn::TagRules::load(&safety::owner_dir(owner)), ..Default::default() };
        let (dec, _) = crate::learn::evolve::run(&mut log, &cfg, false).map_err(|e| e.to_string())?;
        match dec.verdict {
            crate::learn::evolve::Verdict::Promoted => *c.entry("rules_promoted").or_default() += 1,
            crate::learn::evolve::Verdict::Rejected => *c.entry("rules_rejected").or_default() += 1,
            crate::learn::evolve::Verdict::Insufficient => *c.entry("rules_insufficient").or_default() += 1,
        }
        let plan = vpr::plan::plan_next(owner, &goal, &now);
        let steps = plan["steps"].as_array().map(|s| s.len()).unwrap_or(0) as u64;
        c.insert("plan_steps", steps);
        plan_status = plan["status"].clone();
        let titles: Vec<Value> = plan["steps"].as_array().map(|s| s.iter().map(|x| json!(safety::trunc(x["title"].as_str().unwrap_or(""), 120))).collect()).unwrap_or_default();
        let body = json!({ "goal": goal, "status": plan["status"], "steps": titles, "at": now });
        log.append_events(&[NewEvent { source: SOURCE.into(), occurred_at: now.clone(), kind: "note".into(), text: body.to_string(), tags: vec![SOURCE.into(), "loop_plan".into()], redacted: false }]).map_err(|e| e.to_string())?;
        st.insert("last_heavy".into(), now.clone());
        st.insert("heavy_pending".into(), "0".into());
        heavy = "ran";
    } else if want_heavy {
        st.insert("heavy_pending".into(), "1".into());
        heavy = if heavy_allowed { "deferred_budget" } else { "throttled" };
    }

    // 7. summary event (counts only)
    let keys = ["facts_added", "facts_unchanged", "facts_verified", "facts_stale", "facts_reverified", "facts_contradicted", "facts_unsupported", "predictions_resolved", "rules_promoted", "rules_rejected", "rules_insufficient", "plan_steps"];
    let mut counts = Map::new();
    for k in keys {
        counts.insert(k.into(), json!(c.get(k).copied().unwrap_or(0)));
    }
    counts.insert("files_changed".into(), json!(taken.len()));
    counts.insert("files_deferred".into(), json!(deferred));
    counts.insert("research_due".into(), json!(research_due.len()));
    let counts = Value::Object(counts);
    bump(&mut st, "ticks");
    bump(&mut st, "heartbeat");
    st.insert("last_tick".into(), now.clone());
    st.insert("map_sig".into(), map_sig);
    let body = json!({ "tick": st["ticks"], "at": now, "counts": counts });
    let mut log = crate::log_tools::open(owner).map_err(|v| v["content"][0]["text"].as_str().unwrap_or("log error").to_string())?;
    let info = log
        .append_events(&[NewEvent { source: SOURCE.into(), occurred_at: now.clone(), kind: "note".into(), text: body.to_string(), tags: vec![SOURCE.into(), "loop_summary".into()], redacted: false }])
        .map_err(|e| e.to_string())?;

    for (p, _, h, stt) in &taken {
        srcs.insert(p.clone(), Src { mtime: stt.0.clone(), size: stt.1.clone(), hash: h.clone() });
    }
    for p in &watch {
        srcs.entry(p.clone()).or_default();
    }
    save_sources(owner, &srcs)?;
    save_facts(owner, &facts)?;
    save_state(owner, &st)?;
    crate::autonomy::commit_heads(owner, &auto.pending_heads);
    Ok(json!({
        "status": "ran", "now": now, "counts": counts, "summary_event_id": info.event_ids.first(), "log_verify": log_verify,
        "refused": refused, "resolved": resolved, "score": score, "research_due": research_due, "heavy": heavy,
        "plan_status": plan_status, "watched": watch.len(), "ms": started.elapsed().as_millis() as u64,
    }))
}

// ─── tool + scheduler ───────────────────────────────────────────────────────

pub fn handle(name: &str, a: &Value, owner: &str) -> Option<Value> {
    if !TOOLS.contains(&name) {
        return None;
    }
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    Some(match run_tick(owner, a) {
        Ok(v) => text(v),
        Err(e) => err(e),
    })
}

/// (scheduler on, interval seconds) from the owner's controller.txt.
pub fn schedule(owner: &str) -> (bool, u64) {
    ctl::from_text(crate::being_v2_tools::load_controller_text(owner).as_deref())
}

/// What the daemon calls every interval: nothing at all unless `loop_tick = on`.
pub fn scheduler_tick(owner: &str) -> Value {
    let (on, iv) = schedule(owner);
    if !on {
        return json!({ "ran": false, "reason": format!("{} is not on in controller.txt (default off)", ctl::KEY_ON), "interval_s": iv });
    }
    let _g = LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    match run_tick(owner, &json!({})) {
        Ok(v) => json!({ "ran": true, "interval_s": iv, "tick": v }),
        Err(e) => json!({ "ran": true, "interval_s": iv, "error": e }),
    }
}

pub fn tool_defs() -> Vec<Value> {
    let props = json!({
        "sources": {"type": "array", "items": {"type": "string"}, "description": "files inside the owner directory or an ingest_roots folder; added to the watched set"},
        "goal": {"type": "string"}, "now": {"type": "string", "description": "ISO-8601 UTC; default now"},
        "budget_ms": {"type": "integer", "minimum": 1, "maximum": 60000, "description": "runtime cap of one tick (default 5000)"} });
    vec![
        json!({ "name": "self_loop_tick",
          "description": "One deterministic self loop tick (no LLM, no network): ingest numeric facts from watched files (content-hash idempotent), re-check facts, resolve round predictions only through loop_map.txt, run rule evolution and the plan (throttled), write one summary event. Idle ticks write no event. Needs self_loop_tick under [L2] in autonomy_policy.txt",
          "inputSchema": { "type": "object", "properties": props.clone() } }),
        json!({ "name": "self_daily_run",
          "description": "Alias of self_loop_tick",
          "inputSchema": { "type": "object", "properties": props } }),
    ]
}

#[cfg(test)]
mod tests;
