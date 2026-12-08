//! The state of the live checker, folded from its log events only (pure: no file access), and the rule
//! decisions (B2 shape: every third example held out, minimum support, precision floor; owner feedback).
//!
//! Example = one checked file in which a form applies to at least `MIN_ROWS` rows; positive when at most
//! `VIOL_PM` per mille of those rows violate it. See docs/live_design.md.

use super::forms::{Form, Guard};
use crate::versioned::{EventRow, RevisionRow};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const SOURCE: &str = "live";
pub const OWNER_SOURCE: &str = "live-owner";
pub const AUTHOR: &str = "rule:live-b2";
pub const MIN_ROWS: u64 = 20;
pub const VIOL_PM: u64 = 10;
/// Family winner: forms whose pooled violation share is at most this (per mille) come first (strict thresholds).
pub const SEL_PM: u64 = 1;
pub const K_TRAIN: u64 = 3;
pub const K_VAL: u64 = 1;
/// Precision floor 0.9 as a fraction (num / den).
pub const FLOOR: (u64, u64) = (9, 10);
pub const K_FEEDBACK: u64 = 3;
/// Dom: values with a pooled share of at least this many per mille are the normal set.
pub const DOM_SHARE_PM: u64 = 1;
pub const NEAR_FACTOR: u64 = 10;
pub const MAX_CAUSES: usize = 64;
pub const MAX_FORMS: usize = 5000;
pub const QUESTION_TTL_SECS: i64 = 48 * 3600;
/// `neg-unless` (Week 2): V covers at least this share of the pooled negative rows of d (per mille) ...
pub const NEGU_COVER_PM: u64 = 900;
/// ... V is rare: at most this share of all rows of c (per mille, pooled value counts) ...
pub const NEGU_RARE_PM: u64 = 100;
/// ... and has at most this many values.
pub const NEGU_MAX_VALUES: usize = 4;
/// `neg-with` (Week 2): e < 0 on at least this share of the pooled negative rows of d (per mille) ...
pub const NEGW_COVER_PM: u64 = 900;
/// ... and e < 0 on at most this share of all rows of e (per mille): a rare sign.
pub const NEGW_RARE_PM: u64 = 100;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub train_pos: u64,
    pub train_neg: u64,
    pub held_pos: u64,
    pub held_neg: u64,
    pub pooled_n: u64,
    pub pooled_v: u64,
    /// Example file events, most recent last (all kept; causes take the last MAX_CAUSES).
    pub examples: Vec<String>,
    /// Applicable rows of the examples per split (Week 2 robust evidence: judged by rows, not files).
    pub train_pos_rows: u64,
    pub train_neg_rows: u64,
    pub held_pos_rows: u64,
    pub held_neg_rows: u64,
    /// D2: per counted file (at least MIN_ROWS rows), in log order: true when the file broke the rule on at most
    /// VIOL_PM per mille of its rows.
    pub recent: Vec<bool>,
    /// D3: (rows, breaks) per counted file, in log order.
    pub hist: Vec<(u64, u64)>,
}

impl Stats {
    fn add(&mut self, ev: &str, n: u64, v: u64) {
        self.pooled_n += n;
        self.pooled_v += v;
        if n < MIN_ROWS {
            return;
        }
        let k = self.train_pos + self.train_neg + self.held_pos + self.held_neg;
        let pos = v * 1000 <= n * VIOL_PM;
        self.recent.push(pos);
        self.hist.push((n, v));
        match (k % 3 == 2, pos) {
            (true, true) => {
                self.held_pos += 1;
                self.held_pos_rows += n;
            }
            (true, false) => {
                self.held_neg += 1;
                self.held_neg_rows += n;
            }
            (false, true) => {
                self.train_pos += 1;
                self.train_pos_rows += n;
            }
            (false, false) => {
                self.train_neg += 1;
                self.train_neg_rows += n;
            }
        }
        self.examples.push(ev.to_string());
    }
    pub fn support(&self) -> u64 {
        self.train_pos + self.held_pos
    }
    /// Pooled violations per mille (rounded down).
    pub fn viol_pm(&self) -> u64 {
        if self.pooled_n == 0 { 1000 } else { self.pooled_v * 1000 / self.pooled_n }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fb {
    pub right: u64,
    pub wrong: u64,
    pub events: Vec<String>,
}

fn prec_ok(pos: u64, neg: u64) -> bool {
    pos * FLOOR.1 >= FLOOR.0 * (pos + neg)
}

/// Options of one decision step, written in the decide event header so the replay uses the same ones.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Opts {
    pub max_rules: u64,
    /// Week 2 poisoning fix (`live_robust_evidence`): an accepted rule is judged by the rows of its examples,
    /// not by the count of files, and it is not loosened while it still passes.
    pub robust: bool,
    /// Week 2 `live_neg_unless`: `neg-unless(d, c, V)` forms are candidates.
    pub neg_unless: bool,
    /// Week 2 `live_neg_with`: `neg-with(d, e)` forms are candidates.
    pub neg_with: bool,
    /// Week 2 `live_sum_if`: `sum-if(y, S, z, c, V)` forms are candidates.
    pub sum_if: bool,
    /// D2 `live_drift`: a rule whose last DRIFT_FILES counted files all broke it is not kept or accepted.
    pub drift: bool,
    /// D3 `live_drift_rate`: a rule whose last DRIFT_FILES files break it clearly more often than its past is not
    /// kept or accepted.
    pub drift_rate: bool,
    /// D4 `live_drift_strict`: a candidate is not kept or accepted while a stricter form of its family is in drift.
    pub drift_strict: bool,
    /// S3 `live_learn_from_wrong`: own reflection also takes an exception whose body is stricter than the accepted rule.
    pub wrong: bool,
    /// L1 `live_family_feedback`: an owner answer on a finding also counts for every other form of its family that
    /// breaks on the finding's row (read from the finding event's `row:` line).
    pub family_fb: bool,
}

/// D2: the window of `live_drift`.
pub const DRIFT_FILES: usize = 3;
/// D3: at least this many breaks in the window.
pub const DRIFT_MIN_BREAKS: u64 = 10;

/// D3 rate drift: (window breaks v, expected e as a fraction) with v >= DRIFT_MIN_BREAKS, v >= 1.5 e and
/// (v - e)^2 >= 9 e, the window being the last DRIFT_FILES counted files and the past every counted file before.
pub fn rate_drift(st: &Stats) -> Option<(u64, f64)> {
    if st.hist.len() <= DRIFT_FILES {
        return None;
    }
    let k = st.hist.len() - DRIFT_FILES;
    let (pn, pv) = st.hist[..k].iter().fold((0u128, 0u128), |a, x| (a.0 + x.0 as u128, a.1 + x.1 as u128));
    let (wn, wv) = st.hist[k..].iter().fold((0u128, 0u128), |a, x| (a.0 + x.0 as u128, a.1 + x.1 as u128));
    if pn == 0 || wv < DRIFT_MIN_BREAKS as u128 {
        return None;
    }
    // e = pv * wn / pn; all in integers scaled by pn
    let e = pv * wn;
    let v = wv * pn;
    let ratio = 2 * v >= 3 * e;
    let d = v.abs_diff(e);
    let sigma = d.checked_mul(d).map_or(true, |dd| dd >= 9 * e * pn);
    (ratio && sigma).then(|| (wv as u64, e as f64 / pn as f64))
}

impl Opts {
    fn drifted(&self, st: &Stats) -> bool {
        (self.drift && st.recent.len() >= DRIFT_FILES && st.recent[st.recent.len() - DRIFT_FILES..].iter().all(|p| !p))
            || (self.drift_rate && rate_drift(st).is_some())
    }
}

impl Opts {
    pub fn plain(max_rules: u64) -> Opts {
        Opts { max_rules, robust: false, neg_unless: false, neg_with: false, sum_if: false, drift: false, drift_rate: false, drift_strict: false, wrong: false, family_fb: false }
    }
    /// Header fields after `rules_cap=` (empty when every Week 2 option is off: old logs stay byte-identical).
    pub fn header(&self) -> String {
        format!(
            "{}{}{}{}{}{}{}{}{}",
            if self.robust { " robust=on" } else { "" },
            if self.neg_unless { " neg_unless=on" } else { "" },
            if self.neg_with { " neg_with=on" } else { "" },
            if self.sum_if { " sum_if=on" } else { "" },
            if self.drift { " drift=on" } else { "" },
            if self.drift_rate { " drift_rate=on" } else { "" },
            if self.drift_strict { " drift_strict=on" } else { "" },
            if self.wrong { " wrong=on" } else { "" },
            if self.family_fb { " family_fb=on" } else { "" }
        )
    }
    pub fn from_header(head: &str, default_cap: u64) -> Opts {
        let cap = field(head, "rules_cap").and_then(|v| v.parse().ok()).unwrap_or(default_cap);
        Opts {
            max_rules: cap,
            robust: field(head, "robust") == Some("on"),
            neg_unless: field(head, "neg_unless") == Some("on"),
            neg_with: field(head, "neg_with") == Some("on"),
            sum_if: field(head, "sum_if") == Some("on"),
            drift: field(head, "drift") == Some("on"),
            drift_rate: field(head, "drift_rate") == Some("on"),
            drift_strict: field(head, "drift_strict") == Some("on"),
            wrong: field(head, "wrong") == Some("on"),
            family_fb: field(head, "family_fb") == Some("on"),
        }
    }
}

/// True when `c` is `neg-unless(d, ..)` and `inc` is `neg(d)`: the exception explains rows the plain rule flags.
pub fn refines(c: &str, inc: &str) -> bool {
    matches!((Form::from_code(c), Form::from_code(inc)), (Some(Form::NegUnless(d, _, _) | Form::NegWith(d, _)), Some(Form::Neg(e))) if d == e)
        || matches!((Form::from_code(c), Form::from_code(inc)), (Some(Form::SumIf(y, ..)), Some(Form::Sum(x, _))) if y == x)
        // S1 own ideas: "the rule unless a condition" refines a plain rule of its family
        || matches!((Form::from_code(c), Form::from_code(inc)), (Some(Form::Idea(g, b)), Some(p)) if g.is_exception() && b.family() == p.family() && !matches!(p, Form::Idea(..)))
}

/// One file checked with `sumif=on`: per (sum code, z, c) the per-value (rows, violations of the sum, violations of
/// the sum without z).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SumFile {
    pub event: String,
    pub counts: BTreeMap<(String, String, String), BTreeMap<String, (u64, u64, u64)>>,
}

/// SUM_IF thresholds (docs/live_design.md): inside V the sum without z breaks on at most 1% of the rows and the
/// full sum on more than 50%; outside V the full sum breaks on at most 1%.
pub const SUMIF_IN_PCT: u64 = 1;
pub const SUMIF_OUT_PCT: u64 = 1;

/// One file checked with `negw=on`: its event, `neg|x` evidence (applicable, negative rows) of every number
/// column, and per (d, e) the rows with d < 0 and e < 0.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NegwFile {
    pub event: String,
    pub neg: BTreeMap<String, (u64, u64)>,
    pub both: BTreeMap<(String, String), u64>,
}

/// One file checked with `negu=on`: its event, `neg|d` evidence (applicable, negative rows) and the value counts
/// of each categorical column c on the negative rows of d.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NeguFile {
    pub event: String,
    pub neg: BTreeMap<String, (u64, u64)>,
    pub counts: BTreeMap<(String, String), BTreeMap<String, u64>>,
}

/// True when `c` is a stricter form than `inc` of the same family (a smaller threshold, a smaller normal set).
pub fn stricter(c: &str, inc: &str) -> bool {
    match (Form::from_code(c), Form::from_code(inc)) {
        (Some(a), Some(b)) if a.family() == b.family() => match (&a, &b) {
            (Form::Thr(_, x), Form::Thr(_, y)) | (Form::Dur(_, _, x), Form::Dur(_, _, y)) | (Form::Speed(_, _, _, x), Form::Speed(_, _, _, y)) => x < y,
            (Form::Dom(_, x), Form::Dom(_, y)) => x.len() < y.len() && x.iter().all(|v| y.contains(v)),
            _ => false,
        },
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileRec {
    pub event_id: String,
    pub sha: String,
    pub name: String,
    pub kind: String,
    pub day: String,
    pub status: String,
    pub rows: u64,
    pub findings: u64,
    pub logged: u64,
    pub energy: u64,
    pub cap: u64,
    pub questions: u64,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub id: String,
    pub event_id: String,
    pub sha: String,
    pub row: u64,
    pub family: String,
    pub code: String,
    pub rev: String,
    pub day: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: String,
    pub event_id: String,
    pub kind: String,
    pub random: bool,
    pub target: String,
    pub sha: String,
    pub row: u64,
    pub firing: Vec<String>,
    /// Finding questions (Week 2): every rule that fired on the row as (finding id, code); rule 1 = the target.
    pub rules: Vec<(String, String)>,
    pub day: String,
    pub asked_at: String,
    pub text: String,
    pub row_text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub event_id: String,
    pub verdict: String,
    pub note: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Accepted {
    pub code: String,
    pub rev: String,
    pub step: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Decision {
    pub family: String,
    /// accept | retire | replace
    pub action: String,
    pub old: String,
    pub new: String,
    pub why: String,
}

impl Decision {
    pub fn line(&self) -> String {
        // tab separated: codes contain '|'
        format!("D\t{}\t{}\t{}\t{}\t{}", self.action, self.family, self.old, self.new, self.why.replace(['\t', '\n'], " "))
    }
    pub fn parse(l: &str) -> Option<Decision> {
        let r = l.strip_prefix("D\t")?;
        let mut p = r.splitn(5, '\t');
        Some(Decision { action: p.next()?.into(), family: p.next()?.into(), old: p.next()?.into(), new: p.next()?.into(), why: p.next().unwrap_or("").into() })
    }
    pub fn key(&self) -> String {
        format!("live/{}", self.family)
    }
    /// The code the revision states (retire: the old code).
    pub fn code(&self) -> &str {
        if self.action == "retire" { &self.old } else { &self.new }
    }
    pub fn stance(&self, step: u64) -> String {
        let verb = if self.action == "retire" { "retired" } else { "accepted" };
        format!("{verb} step {step}: {}", self.code())
    }
}

#[derive(Debug, Clone, Default)]
pub struct State {
    pub files: BTreeMap<String, FileRec>,
    pub file_order: Vec<String>,
    pub forms: BTreeMap<String, Stats>,
    /// dom: column -> per file event (event id, value counts).
    pub dom: BTreeMap<String, Vec<(String, BTreeMap<String, u64>)>>,
    pub fb: BTreeMap<String, Fb>,
    pub accepted: BTreeMap<String, Accepted>,
    pub findings: BTreeMap<String, Finding>,
    pub questions: BTreeMap<String, Question>,
    pub answers: BTreeMap<String, Answer>,
    pub expired: BTreeSet<String>,
    pub steps: u64,
    /// Feedback events since the last decision step.
    pub fb_pending: u64,
    /// Rule decisions in log order: (step, decision, rev id).
    pub history: Vec<(u64, Decision, String)>,
    /// Random-row answers: (answered, said "should have been flagged").
    pub random_answered: u64,
    pub random_missed: u64,
    /// FC: the credit each standing answer event gave: event id -> ((rule key, right) list, random-row answer).
    pub credits: BTreeMap<String, (Vec<(String, bool)>, bool)>,
    /// FC: owner corrections applied.
    pub corrections: u64,
    pub event_ids: HashMap<String, usize>,
    /// Live events applied so far (the "basis" a file check or a decision was computed from).
    pub n_live: u64,
    /// Files checked with `negu=on` (Week 2), in log order.
    pub negu: Vec<NeguFile>,
    /// Files checked with `negw=on` (Week 2), in log order.
    pub negw: Vec<NegwFile>,
    /// `live-recheck` results (Week 2), in log order. They never change rules, findings or questions.
    pub rechecks: Vec<Recheck>,
    /// Files checked with `sumif=on` (Week 2), in log order.
    pub sumf: Vec<SumFile>,
    /// S1c back-checks applied: (idea code, file sha), each counted once.
    pub backchecked: BTreeSet<(String, String)>,
    /// S1c `live_backcheck` events applied.
    pub backchecks: u64,
    /// S3 `live_wrongidea` events applied: their keys (rule code, file sha, rows).
    pub wrong_done: BTreeSet<String>,
    /// L1: the `row:` text of each finding event (finding id -> row text), read by an answer on that finding.
    pub finding_rows: BTreeMap<String, String>,
    /// L1: the owner answers on findings with their row as a one-row table, in log order. Always folded (pure);
    /// used only by a decision with `family_fb` on.
    pub fam_answers: Vec<FamAnswer>,
}

/// L1: one owner answer on a finding of family `family`, with the finding's row.
#[derive(Debug, Clone, PartialEq)]
pub struct FamAnswer {
    /// The answer event that stands now (a correction replaces it).
    pub event_id: String,
    pub family: String,
    /// The feedback keys the answer event credited directly (they keep their own count only).
    pub direct: Vec<String>,
    pub right: bool,
    /// The finding's row; None when the `row:` text cannot be read back as a table (then nothing is counted).
    pub row: Option<super::table::Table>,
}

/// L1: the `row:` text of a finding (`name=value; ...`, NULL for an empty cell) as a one-row table.
pub fn row_table(text: &str) -> Option<super::table::Table> {
    let mut cells: Vec<(String, String)> = vec![];
    for part in text.split("; ") {
        match part.split_once('=') {
            Some((k, v)) if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ' ' || c == '-' || c == '.') => cells.push((k.to_string(), v.to_string())),
            // a value that held "; " itself
            _ => cells.last_mut()?.1.push_str(&format!("; {part}")),
        }
    }
    if cells.is_empty() {
        return None;
    }
    let q = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let head: Vec<String> = cells.iter().map(|c| q(&c.0)).collect();
    let vals: Vec<String> = cells.iter().map(|c| if c.1 == "NULL" { String::new() } else { q(&c.1) }).collect();
    let t = super::table::parse_csv(format!("{}\n{}\n", head.join(","), vals.join(",")).as_bytes(), 1).ok()?;
    (t.rows == 1).then_some(t)
}

/// One `live_recheck` event: the findings the rules of its time give on an old file that were not logged before
/// (`plus`: row, family, code) and the logged ones they no longer give (`cleared`: finding id, family).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Recheck {
    pub event_id: String,
    pub sha: String,
    pub day: String,
    pub new: u64,
    pub cleared: u64,
    pub plus: Vec<(u64, String, String)>,
    pub minus: Vec<(String, String)>,
}

pub fn tag<'a>(tags: &'a str, k: &str) -> Option<&'a str> {
    tags.split(',').find_map(|t| t.strip_prefix(k).and_then(|r| r.strip_prefix(':')))
}

fn has_tag(tags: &str, t: &str) -> bool {
    tags.split(',').any(|x| x == t)
}

/// `k=v` fields of a header line (values never contain spaces, except `name`, which is last before `|` fields
/// and is percent-free sanitised by the writer).
pub fn field<'a>(line: &'a str, k: &str) -> Option<&'a str> {
    line.split(' ').find_map(|w| w.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
}

impl State {
    pub fn fold(events: &[EventRow], revs: &[RevisionRow]) -> State {
        let ix = rev_index(revs);
        let mut s = State::default();
        for e in events {
            s.apply(e, &ix);
        }
        s
    }

    pub fn is_live(e: &EventRow) -> bool {
        (e.source == SOURCE || e.source == OWNER_SOURCE) && has_tag(&e.tags, "live")
    }

    pub fn apply(&mut self, e: &EventRow, revs: &HashMap<(String, String), String>) {
        if !State::is_live(e) {
            return;
        }
        self.n_live += 1;
        let n = self.event_ids.len();
        self.event_ids.entry(e.event_id.clone()).or_insert(n);
        let head = e.text.lines().next().unwrap_or("");
        let day = tag(&e.tags, "day").unwrap_or("").to_string();
        if e.source == SOURCE && has_tag(&e.tags, "live_file") {
            let sha = field(head, "sha").unwrap_or("").to_string();
            if sha.is_empty() || self.files.contains_key(&sha) {
                return;
            }
            let num = |k: &str| field(head, k).and_then(|v| v.parse().ok()).unwrap_or(0u64);
            let name = e.text.lines().find_map(|l| l.strip_prefix("N|")).unwrap_or("").to_string();
            let rec = FileRec {
                event_id: e.event_id.clone(), sha: sha.clone(), name, kind: field(head, "type").unwrap_or("").into(), day: day.clone(),
                status: field(head, "status").unwrap_or("").into(), rows: num("rows"), findings: num("findings"), logged: num("logged"),
                energy: num("energy"), cap: num("cap"), questions: num("q"), at: e.occurred_at.clone(),
            };
            let mut nf = (field(head, "negu") == Some("on")).then(|| NeguFile { event: e.event_id.clone(), ..Default::default() });
            let mut wf = (field(head, "negw") == Some("on")).then(|| NegwFile { event: e.event_id.clone(), ..Default::default() });
            let mut sf = (field(head, "sumif") == Some("on")).then(|| SumFile { event: e.event_id.clone(), ..Default::default() });
            for l in e.text.lines() {
                if let (Some(r), Some(sf)) = (l.strip_prefix("S|"), sf.as_mut()) {
                    let p: Vec<&str> = r.splitn(7, '|').collect();
                    if p.len() == 7 {
                        if let (Ok(n), Ok(vf), Ok(vm)) = (p[3].parse::<u64>(), p[4].parse::<u64>(), p[5].parse::<u64>()) {
                            sf.counts.entry((p[6].to_string(), p[0].to_string(), p[1].to_string())).or_default().insert(p[2].to_string(), (n, vf, vm));
                        }
                    }
                    continue;
                }
                if let (Some(r), Some(wf)) = (l.strip_prefix("W|"), wf.as_mut()) {
                    let mut p = r.rsplitn(2, '|');
                    let (Some(n), Some(de)) = (p.next(), p.next()) else { continue };
                    let (Ok(n), Some((d, x))) = (n.parse::<u64>(), de.split_once('|')) else { continue };
                    wf.both.insert((d.to_string(), x.to_string()), n);
                    continue;
                }
                if let (Some(r), Some(nf)) = (l.strip_prefix("U|"), nf.as_mut()) {
                    let mut p = r.rsplitn(3, '|');
                    let (Some(n), Some(v), Some(dc)) = (p.next(), p.next(), p.next()) else { continue };
                    let (Ok(n), Some((d, c))) = (n.parse::<u64>(), dc.split_once('|')) else { continue };
                    nf.counts.entry((d.to_string(), c.to_string())).or_default().insert(v.to_string(), n);
                    continue;
                }
                if let Some(r) = l.strip_prefix("E|") {
                    let mut p = r.rsplitn(3, '|');
                    let (Some(v), Some(n), Some(code)) = (p.next(), p.next(), p.next()) else { continue };
                    let (Ok(n), Ok(v)) = (n.parse::<u64>(), v.parse::<u64>()) else { continue };
                    if let (Some(nf), Some(d)) = (nf.as_mut(), code.strip_prefix("neg|")) {
                        nf.neg.insert(d.to_string(), (n, v));
                    }
                    if let (Some(wf), Some(d)) = (wf.as_mut(), code.strip_prefix("neg|")) {
                        wf.neg.insert(d.to_string(), (n, v));
                    }
                    if !self.forms.contains_key(code) && self.forms.len() >= MAX_FORMS {
                        continue;
                    }
                    self.forms.entry(code.to_string()).or_default().add(&e.event_id, n, v);
                } else if let Some(r) = l.strip_prefix("V|") {
                    let p: Vec<&str> = r.split('|').collect();
                    if p.len() == 3 {
                        if let Ok(c) = p[2].parse::<u64>() {
                            let list = self.dom.entry(p[0].to_string()).or_default();
                            if list.last().map(|x| x.0 != e.event_id).unwrap_or(true) {
                                list.push((e.event_id.clone(), BTreeMap::new()));
                            }
                            list.last_mut().unwrap().1.insert(p[1].to_string(), c);
                        }
                    }
                }
            }
            self.files.insert(sha.clone(), rec);
            self.file_order.push(sha);
            if let Some(nf) = nf {
                self.negu.push(nf);
            }
            if let Some(wf) = wf {
                self.negw.push(wf);
            }
            if let Some(sf) = sf {
                self.sumf.push(sf);
            }
        } else if e.source == SOURCE && has_tag(&e.tags, "live_wrongidea") {
            // S3: own ideas from the rows the owner answered "wrong"; their counts are evidence of that file
            let sha = field(head, "sha").unwrap_or("").to_string();
            if self.files.get(&sha).map_or(true, |f| f.status != "checked") {
                return;
            }
            let rows: Vec<u64> = field(head, "rows").unwrap_or("").split(';').filter_map(|x| x.parse().ok()).collect();
            self.wrong_done.insert(super::wrong_key(field(head, "rule").unwrap_or(""), &sha, &rows));
            for l in e.text.lines() {
                let Some(r) = l.strip_prefix("E|") else { continue };
                let mut p = r.rsplitn(3, '|');
                let (Some(v), Some(n), Some(code)) = (p.next(), p.next(), p.next()) else { continue };
                let (Ok(n), Ok(v)) = (n.parse::<u64>(), v.parse::<u64>()) else { continue };
                if !code.starts_with("idea|") || !self.backchecked.insert((code.to_string(), sha.clone())) {
                    continue;
                }
                if !self.forms.contains_key(code) && self.forms.len() >= MAX_FORMS {
                    continue;
                }
                self.forms.entry(code.to_string()).or_default().add(&e.event_id, n, v);
            }
        } else if e.source == SOURCE && has_tag(&e.tags, "live_backcheck") {
            // S1c: counts of new own ideas on a file already checked; evidence of that file, once per idea and file
            let sha = field(head, "sha").unwrap_or("").to_string();
            if self.files.get(&sha).map_or(true, |f| f.status != "checked") {
                return;
            }
            self.backchecks += 1;
            for l in e.text.lines() {
                let Some(r) = l.strip_prefix("E|") else { continue };
                let mut p = r.rsplitn(3, '|');
                let (Some(v), Some(n), Some(code)) = (p.next(), p.next(), p.next()) else { continue };
                let (Ok(n), Ok(v)) = (n.parse::<u64>(), v.parse::<u64>()) else { continue };
                if !code.starts_with("idea|") || !self.backchecked.insert((code.to_string(), sha.clone())) {
                    continue;
                }
                if !self.forms.contains_key(code) && self.forms.len() >= MAX_FORMS {
                    continue;
                }
                self.forms.entry(code.to_string()).or_default().add(&e.event_id, n, v);
            }
        } else if e.source == SOURCE && has_tag(&e.tags, "live_recheck") {
            let num = |k: &str| field(head, k).and_then(|v| v.parse().ok()).unwrap_or(0u64);
            let mut r = Recheck { event_id: e.event_id.clone(), sha: field(head, "sha").unwrap_or("").into(), day, new: num("new"), cleared: num("cleared"), ..Default::default() };
            for l in e.text.lines() {
                if let Some(x) = l.strip_prefix("+|") {
                    let p: Vec<&str> = x.splitn(3, '|').collect();
                    if p.len() == 3 {
                        let code = p[2].rsplit_once('|').map(|(c, _)| c).unwrap_or(p[2]);
                        r.plus.push((p[0].parse().unwrap_or(0), p[1].to_string(), code.to_string()));
                    }
                } else if let Some((id, fam)) = l.strip_prefix("-|").and_then(|x| x.split_once('|')) {
                    r.minus.push((id.to_string(), fam.to_string()));
                }
            }
            self.rechecks.push(r);
        } else if e.source == SOURCE && has_tag(&e.tags, "live_finding") {
            let g = |k: &str| field(head, k).unwrap_or("").to_string();
            let f = Finding { id: g("id"), event_id: e.event_id.clone(), sha: g("sha"), row: g("row").parse().unwrap_or(0), family: g("family"), code: g("code"), rev: g("rev"), day };
            if let Some(rt) = e.text.lines().find_map(|l| l.strip_prefix("row: ")) {
                self.finding_rows.insert(f.id.clone(), rt.to_string());
            }
            self.findings.insert(f.id.clone(), f);
        } else if e.source == SOURCE && has_tag(&e.tags, "live_question") {
            let g = |k: &str| field(head, k).unwrap_or("").to_string();
            let firing = e.text.lines().filter_map(|l| l.strip_prefix("X|")).map(str::to_string).collect();
            let rules = e.text.lines().filter_map(|l| l.strip_prefix("R|")).filter_map(|r| r.split_once('|')).map(|(f, c)| (f.to_string(), c.to_string())).collect();
            let text = e.text.lines().find_map(|l| l.strip_prefix("ask: ")).unwrap_or("").to_string();
            let row_text = e.text.lines().find_map(|l| l.strip_prefix("row: ")).unwrap_or("").to_string();
            let q = Question {
                id: g("id"), event_id: e.event_id.clone(), kind: g("kind"), random: g("random") == "yes", target: g("target"), sha: g("sha"),
                row: g("row").parse().unwrap_or(0), firing, rules, day, asked_at: e.occurred_at.clone(), text, row_text,
            };
            self.questions.insert(q.id.clone(), q);
        } else if e.source == SOURCE && has_tag(&e.tags, "live_expired") {
            if let Some(id) = field(head, "id") {
                if !self.answers.contains_key(id) {
                    self.expired.insert(id.to_string());
                }
            }
        } else if e.source == SOURCE && has_tag(&e.tags, "live_decide") {
            self.steps += 1;
            let step = self.steps;
            for d in e.text.lines().filter_map(Decision::parse) {
                let rev = revs.get(&(d.key(), d.stance(step))).cloned().unwrap_or_default();
                if d.action == "retire" {
                    self.accepted.remove(&d.family);
                } else {
                    self.accepted.insert(d.family.clone(), Accepted { code: d.new.clone(), rev: rev.clone(), step });
                }
                self.history.push((step, d, rev));
            }
            self.fb_pending = 0;
        } else if e.source == OWNER_SOURCE && has_tag(&e.tags, "live_correction") {
            // FC: the owner replaces the standing answer of `target`; the old credit is taken back, the opposite given
            let target = field(head, "target").unwrap_or("");
            let verdict = field(head, "verdict").unwrap_or("");
            let replaces = field(head, "replaces").unwrap_or("");
            let Some(old) = self.answers.get(target).cloned() else { return };
            if old.event_id != replaces || old.verdict == verdict || !(verdict == "right" || verdict == "wrong") {
                return;
            }
            let Some((credit, was_random)) = self.credits.remove(replaces) else { return };
            let flipped: Vec<(String, bool)> = credit.iter().map(|(k, r)| (k.clone(), !r)).collect();
            for (k, r) in &credit {
                let f = self.fb.entry(k.clone()).or_default();
                if *r { f.right = f.right.saturating_sub(1) } else { f.wrong = f.wrong.saturating_sub(1) }
            }
            for (k, r) in &flipped {
                let f = self.fb.entry(k.clone()).or_default();
                if *r { f.right += 1 } else { f.wrong += 1 }
                f.events.push(e.event_id.clone());
            }
            if was_random {
                // right = fine, wrong = should have been flagged
                if verdict == "wrong" { self.random_missed += 1 } else { self.random_missed = self.random_missed.saturating_sub(1) }
            }
            self.credits.insert(e.event_id.clone(), (flipped, was_random));
            for a in self.fam_answers.iter_mut().filter(|a| a.event_id == replaces) {
                a.event_id = e.event_id.clone();
                a.right = verdict == "right";
            }
            let note = e.text.lines().find_map(|l| l.strip_prefix("note: ")).unwrap_or("").to_string();
            let a = Answer { event_id: e.event_id.clone(), verdict: verdict.to_string(), note, at: e.occurred_at.clone() };
            for v in self.answers.values_mut() {
                if v.event_id == replaces {
                    *v = a.clone();
                }
            }
            self.corrections += 1;
            self.fb_pending += 1;
        } else if e.source == OWNER_SOURCE && has_tag(&e.tags, "live_feedback") {
            let target = field(head, "target").unwrap_or("").to_string();
            let verdict = field(head, "verdict").unwrap_or("").to_string();
            if self.answers.contains_key(&target) || !(verdict == "right" || verdict == "wrong") {
                return;
            }
            let note = e.text.lines().find_map(|l| l.strip_prefix("note: ")).unwrap_or("").to_string();
            let right = verdict == "right";
            let mut credit: Vec<(String, bool)> = vec![];
            let mut also: Vec<String> = vec![];
            let mut was_random = false;
            // Week 2: `scope=all` (the owner's --all-rules) gives the one answer to every rule listed on the question
            let all_rules = field(head, "scope") == Some("all");
            // L1: the findings this answer is on (their family and row)
            let mut on_findings: Vec<String> = vec![];
            if let Some(f) = self.findings.get(&target) {
                credit.push((fb_key(&f.code), right));
                on_findings.push(f.id.clone());
            } else if let Some(q) = self.questions.get(&target) {
                if self.expired.contains(&q.id) {
                    return;
                }
                if q.kind == "finding" && all_rules && !q.rules.is_empty() {
                    for (fid, code) in &q.rules {
                        if self.findings.contains_key(fid) && !self.answers.contains_key(fid) {
                            credit.push((fb_key(code), right));
                            also.push(fid.clone());
                            on_findings.push(fid.clone());
                        }
                    }
                    if credit.is_empty() {
                        return;
                    }
                } else if q.kind == "finding" {
                    if let Some(f) = self.findings.get(&q.target) {
                        if self.answers.contains_key(&f.id) {
                            return;
                        }
                        credit.push((fb_key(&f.code), right));
                        also.push(f.id.clone());
                        on_findings.push(f.id.clone());
                    }
                } else {
                    // a row that was not flagged: right = it is fine, wrong = it should have been flagged
                    for c in &q.firing {
                        credit.push((fb_key(c), !right));
                    }
                    if q.random {
                        was_random = true;
                        self.random_answered += 1;
                        if !right {
                            self.random_missed += 1;
                        }
                    }
                }
            } else {
                return;
            }
            for (k, r) in &credit {
                let f = self.fb.entry(k.clone()).or_default();
                if *r { f.right += 1 } else { f.wrong += 1 }
                f.events.push(e.event_id.clone());
            }
            let direct: Vec<String> = credit.iter().map(|c| c.0.clone()).collect();
            for fid in &on_findings {
                let Some(f) = self.findings.get(fid) else { continue };
                let row = self.finding_rows.get(fid).and_then(|t| row_table(t));
                self.fam_answers.push(FamAnswer { event_id: e.event_id.clone(), family: f.family.clone(), direct: direct.clone(), right, row });
            }
            self.credits.insert(e.event_id.clone(), (credit, was_random));
            let a = Answer { event_id: e.event_id.clone(), verdict, note, at: e.occurred_at.clone() };
            for fid in also {
                self.answers.insert(fid, a.clone());
            }
            // a finding answered directly also answers its finding question
            if let Some(qid) = self.questions.values().find(|q| q.kind == "finding" && q.target == target).map(|q| q.id.clone()) {
                self.answers.entry(qid).or_insert(a.clone());
            }
            self.answers.insert(target, a);
            self.fb_pending += 1;
        }
    }

    pub fn fb_of(&self, code: &str) -> (u64, u64) {
        self.fb.get(&fb_key(code)).map(|f| (f.right, f.wrong)).unwrap_or((0, 0))
    }

    /// L1: the answers on findings of other forms of the family of `code` whose row `code` also breaks:
    /// (right, wrong). A form that does not break on the row (or cannot be read on it) gets nothing.
    pub fn fam_fb(&self, code: &str) -> (u64, u64) {
        if self.fam_answers.is_empty() {
            return (0, 0);
        }
        let Some(f) = Form::from_code(code) else { return (0, 0) };
        let (fam, key) = (f.family(), f.fb_key());
        let (mut r, mut w) = (0, 0);
        for a in &self.fam_answers {
            if a.family != fam || a.direct.contains(&key) {
                continue;
            }
            let Some(t) = a.row.as_ref() else { continue };
            if super::forms::bind(&f, t).map_or(false, |b| b.eval(t, 0).1) {
                if a.right { r += 1 } else { w += 1 }
            }
        }
        (r, w)
    }

    /// The feedback of `code`, with the L1 family answers when `family` is on.
    pub fn fb_of_with(&self, code: &str, family: bool) -> (u64, u64) {
        let (r, w) = self.fb_of(code);
        if !family {
            return (r, w);
        }
        let (a, b) = self.fam_fb(code);
        (r + a, w + b)
    }

    /// The normal value set of a dom column from the pooled counts (None: no counts or too many values).
    pub fn dom_set(&self, col: &str) -> Option<Vec<String>> {
        let list = self.dom.get(col)?;
        let mut pooled: BTreeMap<&str, u64> = BTreeMap::new();
        for (_, m) in list {
            for (v, c) in m {
                *pooled.entry(v).or_insert(0) += c;
            }
        }
        let n: u64 = pooled.values().sum();
        let v: Vec<String> = pooled.iter().filter(|(_, &c)| c * 1000 >= n * DOM_SHARE_PM).map(|(v, _)| v.to_string()).collect();
        (!v.is_empty() && v.len() <= super::forms::MAX_CATEGORIES).then_some(v)
    }

    /// Statistics of a code (dom codes are evaluated from the stored value counts).
    pub fn stats(&self, code: &str) -> Stats {
        if let Some(Form::SumIf(y, s, z, c, set)) = Form::from_code(code) {
            // from the counts of the files checked with sumif=on (older files carry none: no example)
            let key = (Form::Sum(y, s).code(), z.join(";"), c);
            let mut st = Stats::default();
            for f in &self.sumf {
                let Some(m) = f.counts.get(&key) else { continue };
                let n: u64 = m.values().map(|x| x.0).sum();
                let v: u64 = m.iter().map(|(val, x)| if set.binary_search(val).is_ok() { x.2 } else { x.1 }).sum();
                st.add(&f.event, n, v);
            }
            return st;
        }
        if let Some(Form::NegWith(d, e)) = Form::from_code(code) {
            // from the counts of the files checked with negw=on (older files carry none: no example)
            let mut s = Stats::default();
            for f in &self.negw {
                let (Some(&(n, vneg)), true) = (f.neg.get(&d), f.neg.contains_key(&e)) else { continue };
                let both = f.both.get(&(d.clone(), e.clone())).copied().unwrap_or(0);
                s.add(&f.event, n, vneg.saturating_sub(both));
            }
            return s;
        }
        if let Some(Form::NegUnless(d, c, set)) = Form::from_code(code) {
            // from the counts of the files checked with negu=on (older files carry no counts: no example)
            let mut s = Stats::default();
            for f in &self.negu {
                let Some(&(n, vneg)) = f.neg.get(&d) else { continue };
                let exc: u64 = f.counts.get(&(d.clone(), c.clone())).map_or(0, |m| m.iter().filter(|(k, _)| set.binary_search(k).is_ok()).map(|(_, x)| *x).sum());
                s.add(&f.event, n, vneg.saturating_sub(exc));
            }
            return s;
        }
        if let Some(Form::Dom(c, set)) = Form::from_code(code) {
            let mut s = Stats::default();
            for (ev, m) in self.dom.get(&c).map(|l| l.as_slice()).unwrap_or(&[]) {
                let n: u64 = m.values().sum();
                let v: u64 = m.iter().filter(|(k, _)| set.binary_search(k).is_err()).map(|(_, c)| *c).sum();
                s.add(ev, n, v);
            }
            return s;
        }
        self.forms.get(code).cloned().unwrap_or_default()
    }

    /// `neg-unless` proposals from the pooled counts: per number column d with at least MIN_ROWS negative rows,
    /// the categorical column c whose smallest value set V covering >= NEGU_COVER_PM of them is rarest overall
    /// (at most NEGU_RARE_PM of the rows of c, at most NEGU_MAX_VALUES values, NULL never in V; ties: column name).
    pub fn negu_candidates(&self) -> Vec<String> {
        let mut by_d: BTreeMap<String, BTreeMap<String, BTreeMap<String, u64>>> = BTreeMap::new();
        for f in &self.negu {
            for ((d, c), m) in &f.counts {
                let e = by_d.entry(d.clone()).or_default().entry(c.clone()).or_default();
                for (v, n) in m {
                    *e.entry(v.clone()).or_insert(0) += n;
                }
            }
        }
        let mut out = vec![];
        for (d, cols) in by_d {
            let mut best: Option<(u64, String, Vec<String>)> = None;
            for (c, m) in cols {
                let total: u64 = m.values().sum();
                if total < MIN_ROWS {
                    continue;
                }
                let mut vs: Vec<(&String, &u64)> = m.iter().collect();
                vs.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
                let (mut set, mut cov) = (vec![], 0u64);
                for (v, n) in vs {
                    if cov * 1000 >= total * NEGU_COVER_PM || v.is_empty() {
                        break;
                    }
                    set.push(v.clone());
                    cov += n;
                }
                if set.is_empty() || set.len() > NEGU_MAX_VALUES || cov * 1000 < total * NEGU_COVER_PM {
                    continue;
                }
                // rarity of V among all rows of c (value counts of every file seen)
                let (mut all, mut inv) = (0u64, 0u64);
                for (_, vc) in self.dom.get(&c).map(|l| l.as_slice()).unwrap_or(&[]) {
                    for (v, n) in vc {
                        all += n;
                        if set.contains(v) {
                            inv += n;
                        }
                    }
                }
                if all == 0 || inv * 1000 > all * NEGU_RARE_PM {
                    continue;
                }
                let share = inv * 1000 / all;
                set.sort();
                if best.as_ref().map_or(true, |b| (share, &c) < (b.0, &b.1)) {
                    best = Some((share, c, set));
                }
            }
            if let Some((_, c, set)) = best {
                out.push(Form::NegUnless(d, c, set).code());
            }
        }
        out
    }

    /// `neg-with` proposals from the pooled counts: per number column d with at least MIN_ROWS negative rows, the
    /// other number column e that is negative on the largest share of them (>= NEGW_COVER_PM) and is rarely
    /// negative itself (<= NEGW_RARE_PM of its rows); ties: the rarer e, then the column name. e is never named by
    /// hand: it comes only from the counts.
    pub fn negw_candidates(&self) -> Vec<String> {
        let mut neg: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
        let mut both: BTreeMap<(&str, &str), u64> = BTreeMap::new();
        for f in &self.negw {
            for (c, (n, v)) in &f.neg {
                let x = neg.entry(c.as_str()).or_insert((0, 0));
                x.0 += n;
                x.1 += v;
            }
            for ((d, e), k) in &f.both {
                *both.entry((d.as_str(), e.as_str())).or_insert(0) += k;
            }
        }
        let mut out = vec![];
        for (&d, &(_, nd)) in &neg {
            if nd < MIN_ROWS {
                continue;
            }
            // (share desc, rarity asc, name)
            let mut best: Option<(u64, u64, &str)> = None;
            for (&e, &(ne, ve)) in &neg {
                if e == d || ne == 0 {
                    continue;
                }
                let k = both.get(&(d, e)).copied().unwrap_or(0);
                let share = k * 1000 / nd;
                let rare = ve * 1000 / ne;
                if k * 1000 < nd * NEGW_COVER_PM || ve * 1000 > ne * NEGW_RARE_PM {
                    continue;
                }
                let better = best.map_or(true, |b| (std::cmp::Reverse(share), rare, e) < (std::cmp::Reverse(b.0), b.1, b.2));
                if better {
                    best = Some((share, rare, e));
                }
            }
            if let Some((_, _, e)) = best {
                out.push(Form::NegWith(d.to_string(), e.to_string()).code());
            }
        }
        out
    }

    /// `sum-if` proposals from the pooled counts (docs/live_design.md): per (sum, z, c), V = the values of c where the
    /// sum without z holds (<= 1% broken) and the full sum does not (> 50% broken); >= MIN_ROWS rows in V; the full
    /// sum holds outside V (<= 1%); V is not every value. Best per y: fewest pooled violations, fewest values, code.
    pub fn sumif_candidates(&self) -> Vec<String> {
        let mut best: BTreeMap<String, (u64, usize, usize, String)> = BTreeMap::new();
        for (y, viol, nz, nv, code) in self.sumif_survey().1 {
            let cand = (viol, nz, nv, code);
            if best.get(&y).map_or(true, |b| cand < *b) {
                best.insert(y, cand);
            }
        }
        best.into_values().map(|b| b.3).collect()
    }

    /// Every (sum, Z, c) combination counted, and the candidates meeting the proposal criteria as
    /// (y, pooled violations, columns in Z, values in V, code), in key order.
    pub fn sumif_survey(&self) -> (u64, Vec<(String, u64, usize, usize, String)>) {
        let mut pooled: BTreeMap<&(String, String, String), BTreeMap<&str, (u64, u64, u64)>> = BTreeMap::new();
        for f in &self.sumf {
            for (k, m) in &f.counts {
                let e = pooled.entry(k).or_default();
                for (v, x) in m {
                    let p = e.entry(v.as_str()).or_insert((0, 0, 0));
                    p.0 += x.0;
                    p.1 += x.1;
                    p.2 += x.2;
                }
            }
        }
        let combos = pooled.len() as u64;
        let mut out = vec![];
        for ((sum, z, c), m) in pooled {
            let Some(Form::Sum(y, s)) = Form::from_code(sum) else { continue };
            let set: Vec<String> = m.iter().filter(|(_, x)| x.0 > 0 && x.2 * 100 <= x.0 * SUMIF_IN_PCT && x.1 * 2 > x.0).map(|(v, _)| v.to_string()).collect();
            if set.is_empty() || set.len() == m.len() {
                continue;
            }
            let (mut n_in, mut n_out, mut v_out, mut v_in) = (0u64, 0u64, 0u64, 0u64);
            for (v, x) in &m {
                if set.iter().any(|s| s == v) {
                    n_in += x.0;
                    v_in += x.2;
                } else {
                    n_out += x.0;
                    v_out += x.1;
                }
            }
            if n_in < MIN_ROWS || v_out * 100 > n_out * SUMIF_OUT_PCT {
                continue;
            }
            let zs: Vec<String> = z.split(';').map(str::to_string).collect();
            let code = Form::SumIf(y.clone(), s, zs.clone(), c.clone(), set.clone()).code();
            out.push((y, v_in + v_out, zs.len(), set.len(), code));
        }
        (combos, out)
    }

    /// Every code that can be decided now: the evidenced forms and one dom form per dom column.
    pub fn candidates(&self) -> Vec<String> {
        let mut v: Vec<String> = self.forms.keys().cloned().collect();
        for c in self.dom.keys() {
            if let Some(set) = self.dom_set(c) {
                v.push(Form::Dom(c.clone(), set).code());
            }
        }
        v
    }

    /// Ok(total positive support) when the code passes, else the reason.
    pub fn check(&self, code: &str) -> Result<u64, String> {
        self.check_fb(code, false)
    }

    /// `check` with the L1 family answers counted when `family` is on.
    pub fn check_fb(&self, code: &str, family: bool) -> Result<u64, String> {
        let s = self.stats(code);
        let (r, w) = self.fb_of_with(code, family);
        let fb_ok = r + w == 0 || prec_ok(r, w);
        let prof = s.train_pos >= K_TRAIN && s.held_pos >= K_VAL && prec_ok(s.train_pos, s.train_neg) && prec_ok(s.held_pos, s.held_neg);
        let fbpath = r >= K_FEEDBACK && prec_ok(r, w);
        if (prof && fb_ok) || fbpath {
            return Ok(s.support() + r);
        }
        Err(if !fb_ok {
            format!("owner feedback precision {r}/{} below 0.9", r + w)
        } else {
            format!("support train {}+/{}- held {}+/{}- (needs >= {K_TRAIN}+ and >= {K_VAL}+ at precision >= 0.9), feedback {r}+/{w}-", s.train_pos, s.train_neg, s.held_pos, s.held_neg)
        })
    }

    /// The robust check of an accepted rule (Week 2): the same support and feedback conditions, but the precision
    /// of each split is measured on the applicable rows of its examples, so one small file cannot outweigh many.
    pub fn check_robust(&self, code: &str) -> Result<u64, String> {
        self.check_robust_fb(code, false)
    }

    /// `check_robust` with the L1 family answers counted when `family` is on.
    pub fn check_robust_fb(&self, code: &str, family: bool) -> Result<u64, String> {
        let s = self.stats(code);
        let (r, w) = self.fb_of_with(code, family);
        let fb_ok = r + w == 0 || prec_ok(r, w);
        let prof = s.train_pos >= K_TRAIN && s.held_pos >= K_VAL && prec_ok(s.train_pos_rows, s.train_neg_rows) && prec_ok(s.held_pos_rows, s.held_neg_rows);
        let fbpath = r >= K_FEEDBACK && prec_ok(r, w);
        if (prof && fb_ok) || fbpath {
            return Ok(s.support() + r);
        }
        Err(if !fb_ok {
            format!("owner feedback precision {r}/{} below 0.9", r + w)
        } else {
            format!(
                "rows train {}+/{}- held {}+/{}- (needs >= {K_TRAIN}+ and >= {K_VAL}+ example files at row precision >= 0.9), feedback {r}+/{w}-",
                s.train_pos_rows, s.train_neg_rows, s.held_pos_rows, s.held_neg_rows
            )
        })
    }

    pub fn summary(&self, code: &str) -> String {
        self.summary_fb(code, false)
    }

    /// `summary` with the L1 family answers counted when `family` is on.
    pub fn summary_fb(&self, code: &str, family: bool) -> String {
        let s = self.stats(code);
        let (r, w) = self.fb_of_with(code, family);
        format!("train {}+/{}- held {}+/{}- feedback {r}+/{w}- pooled {}/{} rows", s.train_pos, s.train_neg, s.held_pos, s.held_neg, s.pooled_v, s.pooled_n)
    }

    /// The rule decisions for the current state (pure, deterministic).
    pub fn decide(&self, max_rules: u64) -> Vec<Decision> {
        self.decide_with(&Opts::plain(max_rules))
    }

    /// The robust or the plain check (robust only for a rule that is accepted now).
    fn check_for(&self, code: &str, o: &Opts) -> Result<u64, String> {
        if o.robust && self.accepted.values().any(|a| a.code == code) { self.check_robust_fb(code, o.family_fb) } else { self.check_fb(code, o.family_fb) }
    }

    pub fn decide_with(&self, o: &Opts) -> Vec<Decision> {
        let max_rules = o.max_rules;
        let mut cands = self.candidates();
        if o.neg_unless {
            cands.extend(self.negu_candidates());
        }
        if o.neg_with {
            cands.extend(self.negw_candidates());
        }
        if o.sum_if {
            cands.extend(self.sumif_candidates());
        }
        if o.robust {
            // an accepted dom rule keeps its own normal set as a candidate
            for a in self.accepted.values() {
                if !cands.contains(&a.code) {
                    cands.push(a.code.clone());
                }
            }
        }
        // family winner: pooled share <= SEL_PM first, then the most support, then grammar order (smaller k first)
        let mut best: BTreeMap<String, (bool, u64, (i64, String))> = BTreeMap::new();
        let ideas: Vec<String> = cands.iter().filter(|c| c.starts_with("idea|")).cloned().collect();
        // D2 drift: the last DRIFT_FILES counted files all broke it
        let drifted = |code: &str| (o.drift || o.drift_rate) && o.drifted(&self.stats(code));
        // D4: the codes in drift (candidates and accepted rules); a looser form of one of them is not kept or accepted
        let in_drift: Vec<String> = if o.drift_strict && (o.drift || o.drift_rate) {
            let mut all: BTreeSet<String> = cands.iter().cloned().collect();
            all.extend(self.accepted.values().map(|a| a.code.clone()));
            all.into_iter().filter(|c| drifted(c)).collect()
        } else {
            vec![]
        };
        let looser = |code: &str| in_drift.iter().any(|x| stricter(x, code));
        let drifted = |code: &str| drifted(code) || looser(code);
        for code in cands {
            if drifted(&code) {
                continue;
            }
            let Some(f) = Form::from_code(&code) else { continue };
            if let Ok(sup) = self.check_for(&code, o) {
                let st = self.stats(&code);
                let strict = st.pooled_v * 1000 <= st.pooled_n * SEL_PM;
                let ok = f.order_key();
                let e = best.entry(f.family()).or_insert((strict, sup, ok.clone()));
                // S1 own ideas: between two own ideas with the same strictness and support, the one that checks more
                // rows wins (a narrower condition leaves fewer rows unchecked)
                let wider = matches!(f, Form::Idea(..)) && e.2 .1.starts_with("idea|") && st.pooled_n != self.stats(&e.2 .1).pooled_n;
                if (strict, sup) > (e.0, e.1) || ((strict, sup) == (e.0, e.1) && if wider { st.pooled_n > self.stats(&e.2 .1).pooled_n } else { ok < e.2 }) {
                    *e = (strict, sup, ok);
                }
            }
        }
        if o.robust {
            // an accepted rule that still passes stays unless the family winner is a stricter form of it
            for (fam, a) in &self.accepted {
                if drifted(&a.code) {
                    continue;
                }
                if let (Ok(sup), Some(e)) = (self.check_robust_fb(&a.code, o.family_fb), best.get_mut(fam)) {
                    if e.2 .1 != a.code && !stricter(&e.2 .1, &a.code) && !refines(&e.2 .1, &a.code) {
                        let ok = Form::from_code(&a.code).map(|f| f.order_key()).unwrap_or((0, a.code.clone()));
                        *e = (e.0, sup, ok);
                    }
                }
            }
        }
        // S1 own reflection: an accepted plain rule whose own exception (the same rule unless a condition that the
        // search found on its breaking rows) passes and is strict is replaced by it; the widest such exception wins
        for (fam, a) in &self.accepted {
            let Some(e) = best.get_mut(fam) else { continue };
            // the plain rule under it (an accepted exception idea keeps competing with the other exceptions)
            let base = match Form::from_code(&a.code) {
                Some(Form::Idea(g, b)) if g.is_exception() => b.code(),
                _ => a.code.clone(),
            };
            let mut pick: Option<(u64, u64, String)> = None;
            // S1b: when a value-set exception of this body is among the candidates, the fewest pooled breaks per
            // checked row wins (then the wider one); without one the S1 order (the widest) is kept unchanged
            let fewest = ideas.iter().any(|code| matches!(Form::from_code(code), Some(Form::Idea(Guard::Out(..), b)) if b.code() == base));
            let mut pick_v = 0u64;
            for code in &ideas {
                let Some(Form::Idea(g, b)) = Form::from_code(code) else { continue };
                if !g.is_exception() || (b.code() != base && !(o.wrong && stricter(&b.code(), &base))) || drifted(code) {
                    continue;
                }
                let Ok(sup) = self.check_fb(code, o.family_fb) else { continue };
                let st = self.stats(code);
                if st.pooled_v * 1000 > st.pooled_n * SEL_PM {
                    continue;
                }
                let better = match &pick {
                    None => true,
                    Some(p) if fewest => {
                        // st.v / st.n < p.v / p.n, then the larger n, then the code
                        let a = st.pooled_v as u128 * p.0 as u128;
                        let b = pick_v as u128 * st.pooled_n as u128;
                        a < b || (a == b && (st.pooled_n, std::cmp::Reverse(code)) > (p.0, std::cmp::Reverse(&p.2)))
                    }
                    Some(p) => (st.pooled_n, std::cmp::Reverse(code)) > (p.0, std::cmp::Reverse(&p.2)),
                };
                if better {
                    pick = Some((st.pooled_n, sup, code.clone()));
                    pick_v = st.pooled_v;
                }
            }
            if let Some((_, sup, code)) = pick {
                let ok = Form::from_code(&code).map(|f| f.order_key()).unwrap_or((0, code.clone()));
                *e = (true, sup, ok);
            }
        }
        let mut ranked: Vec<(u64, String, String)> = best.into_iter().map(|(fam, (_, sup, (_, code)))| (sup, fam, code)).collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        ranked.truncate(max_rules as usize);
        let want: BTreeMap<String, String> = ranked.into_iter().map(|(_, fam, code)| (fam, code)).collect();
        let mut out = vec![];
        for (fam, a) in &self.accepted {
            match want.get(fam) {
                None => {
                    let why = match self.check_for(&a.code, o) {
                        _ if looser(&a.code) && !o.drifted(&self.stats(&a.code)) => {
                            format!("drift: a stricter form of the family is in drift ({}); a looser rule waits", in_drift.iter().filter(|x| stricter(x, &a.code)).cloned().collect::<Vec<_>>().join(", "))
                        }
                        _ if drifted(&a.code) => match rate_drift(&self.stats(&a.code)).filter(|_| o.drift_rate) {
                            Some((v, e)) => format!("drift: the last {DRIFT_FILES} files broke it {v} times, its past rate expects {e:.1}; {}", self.summary_fb(&a.code, o.family_fb)),
                            None => format!("drift: the last {DRIFT_FILES} files broke it on more than {} per mille of their rows; {}", VIOL_PM, self.summary_fb(&a.code, o.family_fb)),
                        },
                        Err(e) => e,
                        Ok(_) => format!("cap live_max_rules {max_rules} reached (less support than the kept rules)"),
                    };
                    out.push(Decision { family: fam.clone(), action: "retire".into(), old: a.code.clone(), new: String::new(), why });
                }
                Some(c) if *c != a.code => {
                    out.push(Decision { family: fam.clone(), action: "replace".into(), old: a.code.clone(), new: c.clone(), why: format!("more support or a stricter form: {}", self.summary_fb(c, o.family_fb)) });
                }
                _ => {}
            }
        }
        for (fam, c) in &want {
            if !self.accepted.contains_key(fam) {
                out.push(Decision { family: fam.clone(), action: "accept".into(), old: String::new(), new: c.clone(), why: self.summary_fb(c, o.family_fb) });
            }
        }
        out.sort();
        out
    }

    /// Causes of a decision: the last example file events and the feedback events of the code (each capped).
    pub fn causes(&self, d: &Decision) -> Vec<String> {
        let code = d.code();
        let s = self.stats(code);
        let mut v: Vec<String> = s.examples.iter().rev().take(MAX_CAUSES).cloned().collect();
        if let Some(f) = self.fb.get(&fb_key(code)) {
            v.extend(f.events.iter().rev().take(MAX_CAUSES).cloned());
        }
        if v.is_empty() {
            // a retirement for the rules cap has no new example: cite the file events of the old rule
            v.extend(self.file_order.iter().rev().take(1).filter_map(|s| self.files.get(s)).map(|f| f.event_id.clone()));
        }
        v.sort();
        v.dedup();
        v
    }

    pub fn questions_on(&self, day: &str) -> (u64, u64) {
        let r = self.questions.values().filter(|q| q.day == day && q.random).count() as u64;
        let o = self.questions.values().filter(|q| q.day == day && !q.random).count() as u64;
        (r, o)
    }
}

pub fn fb_key(code: &str) -> String {
    Form::from_code(code).map(|f| f.fb_key()).unwrap_or_else(|| code.to_string())
}

pub fn rev_index(revs: &[RevisionRow]) -> HashMap<(String, String), String> {
    revs.iter().filter(|r| r.author == AUTHOR).map(|r| ((r.key.clone(), r.stance.clone()), r.rev_id.clone())).collect()
}

/// Random-row reserve of a day budget q: (3q + 5) / 10 (3 of 10).
pub fn random_share(q: u64) -> u64 {
    (3 * q + 5) / 10
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id: &str, src: &str, tags: &str, text: &str) -> EventRow {
        EventRow { event_id: id.into(), occurred_at: "2026-11-12T00:00:00Z".into(), recorded_at: String::new(), source: src.into(), kind: "note".into(), text: text.into(), tags: tags.into(), redacted: false }
    }

    #[test]
    fn every_third_example_is_held_out_and_acceptance_needs_support_and_precision() {
        let mut s = State::default();
        let ix = HashMap::new();
        let code = "neg|x";
        for i in 0..4 {
            s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file,day:2026-11-12", &format!("live file sha=s{i} status=checked rows=100\nE|{code}|100|0\nE|thr|x|5|100|50")), &ix);
        }
        let st = s.stats(code);
        assert_eq!((st.train_pos, st.held_pos), (3, 1));
        assert!(s.check(code).is_ok());
        assert!(s.check("thr|x|5").is_err());
        let d = s.decide(64);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].action.as_str(), d[0].new.as_str()), ("accept", code));
        assert_eq!(random_share(10), 3);
        assert_eq!(random_share(0), 0);
        // three files are not enough (no held-out example yet... the 3rd is held out, but only 2 training)
        let mut s2 = State::default();
        for i in 0..3 {
            s2.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &format!("live file sha=s{i}\nE|{code}|100|0")), &ix);
        }
        assert!(s2.check(code).is_err());
        // a form applying to fewer than MIN_ROWS rows gives no example
        let mut s3 = State::default();
        for i in 0..6 {
            s3.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &format!("live file sha=s{i}\nE|{code}|5|0")), &ix);
        }
        assert!(s3.check(code).is_err());
    }

    /// D2 drift: a rule with a long good history is kept by `robust` against 3 breaking files; with `drift` it is
    /// retired (reason drift) and not accepted again until one of its last 3 files is good.
    #[test]
    fn drift_retires_a_rule_its_last_three_files_broke_and_takes_it_back_after_a_good_file() {
        let ix = HashMap::new();
        let code = "thr|w|500";
        let mut s = State::default();
        for i in 0..60 {
            s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &format!("live file sha=s{i} status=checked rows=3000
E|{code}|3000|0")), &ix);
        }
        let d = s.decide(64);
        s.apply(&ev("d1", SOURCE, "live,live_decide", &format!("live decide step=1
{}", d[0].line())), &ix);
        assert_eq!(s.accepted["thr:w"].code, code);
        for i in 0..3 {
            s.apply(&ev(&format!("b{i}"), SOURCE, "live,live_file", &format!("live file sha=b{i} status=checked rows=3000
E|{code}|3000|90")), &ix);
        }
        let robust = Opts { robust: true, ..Opts::plain(64) };
        assert!(s.decide_with(&robust).is_empty(), "robust alone keeps it (60 good files, 3 broken)");
        let drift = Opts { drift: true, ..robust.clone() };
        let d = s.decide_with(&drift);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].action, "retire");
        assert!(d[0].why.starts_with("drift: the last 3 files"), "{}", d[0].why);
        s.apply(&ev("d2", SOURCE, "live,live_decide", &format!("live decide step=2 rules_cap=64 robust=on drift=on
{}", d[0].line())), &ix);
        assert!(!s.accepted.contains_key("thr:w"));
        assert!(s.decide_with(&drift).is_empty(), "not accepted again while the last 3 files broke it");
        s.apply(&ev("g", SOURCE, "live,live_file", "live file sha=g status=checked rows=3000
E|thr|w|500|3000|0"), &ix);
        let d = s.decide_with(&drift);
        assert_eq!((d.len(), d[0].action.as_str()), (1, "accept"), "a good file: the window is no longer all broken");
        // the header round-trips
        assert_eq!(Opts::from_header(&format!("live decide step=3 rules_cap=64{} decisions=0", drift.header()), 1), drift);
    }

    /// D3 rate drift: a rare-break rule (1 break per 3000-row file) that breaks 6 times per file in the last 3 files
    /// is retired by `drift_rate` and not by the 1% `drift`; a window at the old rate is not drift.
    #[test]
    fn rate_drift_sees_a_rare_rule_break_more_often_than_its_past() {
        let ix = HashMap::new();
        let code = "thr|w|500";
        let mut s = State::default();
        for i in 0..40 {
            s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &format!("live file sha=s{i} status=checked rows=3000
E|{code}|3000|1")), &ix);
        }
        let d = s.decide(64);
        s.apply(&ev("d1", SOURCE, "live,live_decide", &format!("live decide step=1
{}", d[0].line())), &ix);
        assert_eq!(s.accepted["thr:w"].code, code);
        let same = s.clone();
        assert!(rate_drift(&same.stats(code)).is_none(), "the window at the past rate");
        for i in 0..3 {
            s.apply(&ev(&format!("b{i}"), SOURCE, "live,live_file", &format!("live file sha=b{i} status=checked rows=3000
E|{code}|3000|6")), &ix);
        }
        let (v, e) = rate_drift(&s.stats(code)).unwrap();
        assert_eq!(v, 18);
        assert!((e - 3.0).abs() < 1e-9, "{e}");
        let robust = Opts { robust: true, ..Opts::plain(64) };
        assert!(s.decide_with(&Opts { drift: true, ..robust.clone() }).is_empty(), "0.2% per file: the 1% drift does not see it");
        let d = s.decide_with(&Opts { drift_rate: true, ..robust.clone() });
        assert_eq!((d.len(), d[0].action.as_str()), (1, "retire"));
        assert!(d[0].why.starts_with("drift: the last 3 files broke it 18 times, its past rate expects 3.0"), "{}", d[0].why);
        let h = Opts { drift_rate: true, ..robust.clone() };
        assert_eq!(Opts::from_header(&format!("live decide step=2 rules_cap=64{} decisions=0", h.header()), 1), h);
        // fewer than 10 breaks in the window is never drift
        let mut f = State::default();
        for i in 0..40 {
            f.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &format!("live file sha=s{i} status=checked rows=3000
E|{code}|3000|0")), &ix);
        }
        for i in 0..3 {
            f.apply(&ev(&format!("b{i}"), SOURCE, "live,live_file", &format!("live file sha=b{i} status=checked rows=3000
E|{code}|3000|3")), &ix);
        }
        assert!(rate_drift(&f.stats(code)).is_none());
    }

    /// D4: with `drift_rate` alone a rule in drift is replaced by a looser threshold of its family; with
    /// `drift_strict` it is retired and the looser one waits.
    #[test]
    fn drift_strict_does_not_loosen_a_rule_in_drift() {
        let ix = HashMap::new();
        let (k5, k20) = ("thr|w|500", "thr|w|2000");
        let mut s = State::default();
        for i in 0..40 {
            s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &format!("live file sha=s{i} status=checked rows=3000
E|{k5}|3000|1
E|{k20}|3000|0")), &ix);
        }
        let d = s.decide(64);
        s.apply(&ev("d1", SOURCE, "live,live_decide", &format!("live decide step=1
{}", d[0].line())), &ix);
        assert_eq!(s.accepted["thr:w"].code, k5);
        for i in 0..3 {
            s.apply(&ev(&format!("b{i}"), SOURCE, "live,live_file", &format!("live file sha=b{i} status=checked rows=3000
E|{k5}|3000|6
E|{k20}|3000|0")), &ix);
        }
        let rate = Opts { robust: true, drift_rate: true, ..Opts::plain(64) };
        let d = s.decide_with(&rate);
        assert_eq!((d.len(), d[0].action.as_str(), d[0].new.as_str()), (1, "replace", k20), "rate drift alone loosens");
        let strict = Opts { drift_strict: true, ..rate };
        let d = s.decide_with(&strict);
        assert_eq!((d.len(), d[0].action.as_str()), (1, "retire"), "{d:?}");
        s.apply(&ev("d2", SOURCE, "live,live_decide", &format!("live decide step=2 rules_cap=64{}
{}", strict.header(), d[0].line())), &ix);
        assert!(s.decide_with(&strict).is_empty(), "the looser 20 waits while 5 is in drift");
        assert_eq!(Opts::from_header(&format!("live decide step=3 rules_cap=64{} decisions=0", strict.header()), 1), strict);
    }

    /// Week 2 poisoning fix (docs/live_design.md): one small file with outliers does not loosen an accepted rule
    /// under `robust`; plain mode loosens it (the day1 finding); a "wrong" owner answer still replaces it.
    #[test]
    fn robust_evidence_keeps_an_accepted_rule_against_one_small_file_but_not_against_the_owner() {
        let ix = HashMap::new();
        let (d4, d24) = ("dur|p|d|4", "dur|p|d|24");
        let mut s = State::default();
        for i in 0..9 {
            s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &format!("live file sha=s{i} status=checked rows=3000\nE|{d4}|3000|1\nE|{d24}|3000|0")), &ix);
        }
        let d = s.decide(64);
        assert_eq!((d.len(), d[0].new.as_str()), (1, d4));
        s.apply(&ev("d1", SOURCE, "live,live_decide", &format!("live decide step=1\n{}", d[0].line())), &ix);
        assert_eq!(s.accepted["dur:p:d"].code, d4);
        // the poisoning file: 44 rows, one breaks the 4 h rule (2.3% > 1%)
        s.apply(&ev("p", SOURCE, "live,live_file", &format!("live file sha=poison status=checked rows=44\nE|{d4}|44|1\nE|{d24}|44|0")), &ix);
        let plain = s.decide(64);
        assert_eq!(plain.len(), 1);
        assert_eq!((plain[0].action.as_str(), plain[0].new.as_str()), ("replace", d24), "plain mode loosens 4 h -> 24 h");
        let robust = Opts { robust: true, ..Opts::plain(64) };
        assert!(s.decide_with(&robust).is_empty(), "robust: the accepted 4 h rule stays");
        assert!(s.check_robust(d4).is_ok() && s.check(d4).is_err());
        // a stricter form may still replace it; a looser one may not
        assert!(stricter("dur|p|d|2", d4) && !stricter(d24, d4) && !stricter("thr|x|5", d4));
        assert!(stricter("dom|c|1;2", "dom|c|1;2;3") && !stricter("dom|c|1;4", "dom|c|1;2;3"));
        // one "wrong" owner answer on the rule: it is replaced even under robust
        s.fb.insert(d4.into(), Fb { right: 0, wrong: 1, events: vec!["fb".into()] });
        let after = s.decide_with(&robust);
        assert_eq!((after.len(), after[0].action.as_str(), after[0].new.as_str()), (1, "replace", d24));
        // header round trip; all options off leave the header unchanged
        assert_eq!(Opts::plain(5).header(), "");
        assert_eq!(Opts::from_header(&format!("live decide step=2 rules_cap=7{} decisions=0", robust.header()), 1), Opts { robust: true, ..Opts::plain(7) });
        let both = Opts { robust: true, neg_unless: true, ..Opts::plain(7) };
        assert_eq!(both.header(), " robust=on neg_unless=on");
        assert_eq!(Opts::from_header(&format!("live decide step=2 rules_cap=7{} decisions=0", both.header()), 1), both);
        assert_eq!(Opts::from_header("live decide step=2 rules_cap=7 decisions=0", 1), Opts::plain(7));
    }

    /// Week 2 `neg-unless`: refund rows (pay 4) are the only negative fees; V = {3, 4} is proposed only with the
    /// key, wins the family over `neg(fee)`, and replaces an accepted `neg(fee)` even under robust.
    #[test]
    fn neg_unless_is_proposed_from_pooled_counts_and_refines_the_plain_sign_rule() {
        let ix = HashMap::new();
        let mut s = State::default();
        for i in 0..6 {
            // 3000 rows: 2900 pay=1, 80 pay=2, 15 pay=4, 5 pay=3; 6 negative fees: 4 on pay 4, 2 on pay 3
            let text = format!(
                "live file sha=s{i} status=checked rows=3000 negu=on\nE|neg|fee|3000|6\nV|pay|1|2900\nV|pay|2|80\nV|pay|3|5\nV|pay|4|15\nV|vendor|1|600\nV|vendor|2|2400\nU|fee|pay|3|2\nU|fee|pay|4|4\nU|fee|vendor|2|6"
            );
            s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &text), &ix);
        }
        assert_eq!(s.negu.len(), 6);
        // vendor 2 covers every negative row but is 80% of all rows: not an exception
        assert_eq!(s.negu_candidates(), vec!["neg-unless|fee|pay|3;4".to_string()]);
        let nu = "neg-unless|fee|pay|3;4";
        let st = s.stats(nu);
        assert_eq!((st.pooled_n, st.pooled_v, st.support()), (18000, 0, 6));
        assert!(refines(nu, "neg|fee") && !refines("neg|fee", nu) && !refines(nu, "neg|tip"));
        // without the key the week 1 grammar decides; with it the refinement wins the family
        assert_eq!(s.decide(64).iter().find(|d| d.family == "neg:fee").map(|d| d.new.as_str()), Some("neg|fee"));
        let on = Opts { neg_unless: true, ..Opts::plain(64) };
        let d = s.decide_with(&on);
        assert_eq!(d.iter().find(|d| d.family == "neg:fee").map(|d| d.new.as_str()), Some(nu));
        // an accepted neg(fee) is replaced by it, also under robust
        s.apply(&ev("d1", SOURCE, "live,live_decide", "live decide step=1\nD\taccept\tneg:fee\t\tneg|fee\tw"), &ix);
        let both = Opts { robust: true, neg_unless: true, ..Opts::plain(64) };
        let d = s.decide_with(&both);
        assert_eq!(d.iter().find(|d| d.family == "neg:fee").map(|d| (d.action.as_str(), d.new.as_str())), Some(("replace", nu)));
        // fewer than MIN_ROWS pooled negative rows: no proposal
        let mut few = State::default();
        few.apply(&ev("f", SOURCE, "live,live_file", "live file sha=f status=checked rows=3000 negu=on\nE|neg|fee|3000|6\nV|pay|1|2985\nV|pay|4|15\nU|fee|pay|4|6"), &ix);
        assert!(few.negu_candidates().is_empty());
        // the form itself: d < 0 outside V flags, inside V does not, NULL c flags
        let t = crate::live::table::parse_csv(b"fee,pay\n-1.75,4\n-1.75,1\n2.00,1\n-1.00,\n", 10).unwrap();
        let f = Form::from_code(nu).unwrap();
        assert_eq!(f.family(), "neg:fee");
        let b = super::super::forms::bind(&f, &t).unwrap();
        assert_eq!((0..4).map(|r| b.eval(&t, r)).collect::<Vec<_>>(), vec![(true, false), (true, true), (true, false), (true, true)]);
    }

    /// Week 2 `sum-if`: vendor 1 counts the surcharge inside extra; the condition (vendor in {1}, without cong) is
    /// learned from the per-value counts; a column whose values do not separate the rows gives no candidate.
    #[test]
    fn sum_if_learns_the_condition_from_counts_and_refines_the_plain_sum() {
        let ix = HashMap::new();
        let sum = "sum|tot|cong;extra;fare";
        let mut s = State::default();
        for i in 0..6 {
            // vendor 1: 700 rows, the full sum breaks on 690, without cong on 2; vendor 2: 2300 rows, full sum breaks on 3
            // pay: both values mixed (no separation)
            let text = format!(
                "live file sha=s{i} status=checked rows=3000 sumif=on\nE|{sum}|3000|693\nS|cong|vendor|1|700|690|2|{sum}\nS|cong|vendor|2|2300|3|2290|{sum}\nS|cong|pay|1|2000|460|1530|{sum}\nS|cong|pay|2|1000|233|762|{sum}\nS|extra|vendor|1|700|690|700|{sum}\nS|extra|vendor|2|2300|3|2300|{sum}"
            );
            s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &text), &ix);
        }
        assert_eq!(s.sumf.len(), 6);
        let si = "sum-if|tot|cong;extra;fare|cong|vendor|1";
        assert_eq!(s.sumif_candidates(), vec![si.to_string()]);
        let st = s.stats(si);
        assert_eq!((st.pooled_n, st.pooled_v, st.support()), (18000, 30, 6));
        assert!(refines(si, sum) && !refines(si, "sum|other|a;b"));
        let on = Opts { sum_if: true, ..Opts::plain(64) };
        assert_eq!(s.decide_with(&on).iter().find(|d| d.family == "sum:tot").map(|d| d.new.as_str()), Some(si));
        assert!(s.decide(64).iter().all(|d| d.family != "sum:tot"), "without the key no sum rule passes");
        assert_eq!(on.header(), " sum_if=on");
        // the form on rows: vendor 1 without cong, vendor 2 with it
        let t = crate::live::table::parse_csv(b"tot,cong,extra,fare,vendor\n13.50,2.50,3.50,10.00,1\n16.00,2.50,3.50,10.00,1\n16.00,2.50,3.50,10.00,2\n13.50,2.50,3.50,10.00,2\n", 10).unwrap();
        let f = Form::from_code(si).unwrap();
        assert_eq!(f.family(), "sum:tot");
        let b = super::super::forms::bind(&f, &t).unwrap();
        assert_eq!((0..4).map(|r| b.eval(&t, r).1).collect::<Vec<_>>(), vec![false, true, false, true]);
        // a 2-column set Z: vendor 1 without cong and air
        let two = "sum-if|tot|air;cong;extra;fare|air;cong|vendor|1";
        let f2 = Form::from_code(two).unwrap();
        assert_eq!(f2.code(), two);
        assert!(Form::from_code("sum-if|tot|air;cong;extra;fare|air;cong;extra|vendor|1").is_none(), "at most 2 columns");
        assert!(Form::from_code("sum-if|tot|cong;extra;fare|air|vendor|1").is_none(), "Z inside S");
        let t2 = crate::live::table::parse_csv(b"tot,air,cong,extra,fare,vendor\n13.50,1.75,2.50,3.50,10.00,1\n17.75,1.75,2.50,3.50,10.00,1\n17.75,1.75,2.50,3.50,10.00,2\n", 10).unwrap();
        let b2 = super::super::forms::bind(&f2, &t2).unwrap();
        assert_eq!((0..3).map(|r| b2.eval(&t2, r).1).collect::<Vec<_>>(), vec![false, true, false]);
        // the survey counts every combination and lists the candidates
        let (combos, cands) = s.sumif_survey();
        assert_eq!((combos, cands.len()), (3, 1));
    }

    /// Week 2 `neg-with`: e is chosen from the counts only (fare is negative on every negative-fee row and rare
    /// overall; tip is negative on half of them; extra is negative on all of them but on 40% of all rows).
    #[test]
    fn neg_with_learns_the_companion_column_from_counts_and_refines_the_plain_sign_rule() {
        let ix = HashMap::new();
        let mut s = State::default();
        for i in 0..6 {
            let text = format!(
                "live file sha=s{i} status=checked rows=3000 negw=on\nE|neg|fee|3000|5\nE|neg|fare|3000|9\nE|neg|tip|3000|3\nE|neg|extra|3000|1200\nW|fee|fare|5\nW|fee|tip|2\nW|fee|extra|5\nW|fare|fee|5"
            );
            s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &text), &ix);
        }
        assert_eq!(s.negw.len(), 6);
        // fee: fare (100%, rare) wins; extra (100%) is not rare; fare: 30/54 rows with fee < 0 = 55%, no candidate
        assert_eq!(s.negw_candidates(), vec!["neg-with|fee|fare".to_string()]);
        let nw = "neg-with|fee|fare";
        let st = s.stats(nw);
        assert_eq!((st.pooled_n, st.pooled_v, st.support()), (18000, 0, 6));
        assert!(refines(nw, "neg|fee") && !refines(nw, "neg|fare"));
        assert_eq!(s.decide(64).iter().find(|d| d.family == "neg:fee").map(|d| d.new.as_str()), Some("neg|fee"));
        let on = Opts { neg_with: true, ..Opts::plain(64) };
        assert_eq!(s.decide_with(&on).iter().find(|d| d.family == "neg:fee").map(|d| d.new.as_str()), Some(nw));
        assert_eq!(on.header(), " neg_with=on");
        assert_eq!(Opts::from_header("live decide rules_cap=9 neg_with=on decisions=0", 1), Opts { neg_with: true, ..Opts::plain(9) });
        // the form: fee < 0 with fare < 0 is fine, alone it breaks, NULL fare breaks
        let t = crate::live::table::parse_csv(b"fee,fare\n-1.75,-20.00\n-1.75,20.00\n1.00,5.00\n-1.00,\n", 10).unwrap();
        let f = Form::from_code(nw).unwrap();
        assert_eq!((f.family(), f.text()), ("neg:fee".to_string(), "fee >= 0 unless fare < 0".to_string()));
        assert!(Form::from_code("neg-with|fee|fee").is_none());
        let b = super::super::forms::bind(&f, &t).unwrap();
        assert_eq!((0..4).map(|r| b.eval(&t, r)).collect::<Vec<_>>(), vec![(true, false), (true, true), (true, false), (true, true)]);
    }

    /// L1 (docs/live_design.md, pre-registered): the Day4 shape. The plain threshold is accepted, its exception idea
    /// replaces it, and the owner answers "wrong" on a row both break. Key off: the plain form wins back (the defect,
    /// unchanged). Key on: the answer also counts for the plain form, so no form that breaks on that row is chosen
    /// unless its feedback precision is >= 0.9 (L1a); an exception whose set holds the row's value gets no count and
    /// can still win (L1b).
    #[test]
    fn l1_an_owner_answer_counts_for_every_form_of_the_family_that_the_row_breaks() {
        let ix = HashMap::new();
        let (p, z) = ("thr|total|2000", "thr|total|5000");
        let x = "idea|out:loc:265|thr~total~2000";
        let y = "idea|out:loc:132;265|thr~total~2000";
        let row = "loc=132; total=30.00";
        let on = Opts { family_fb: true, ..Opts::plain(64) };
        let off = Opts::plain(64);
        // (state, the answer event id) after: 4 files, step 1, 4 files with the exception(s), step 2, finding, "wrong"
        let build = |with_y: bool| {
            let mut s = State::default();
            let mut n = 0;
            let step = |s: &mut State, o: &Opts, n: &mut usize| {
                let ds = s.decide_with(o);
                let text = format!("live decide step={} rules_cap=64{} decisions={}\n{}", s.steps + 1, o.header(), ds.len(), ds.iter().map(|d| d.line()).collect::<Vec<_>>().join("\n"));
                s.apply(&ev(&format!("d{n}"), SOURCE, "live,live_decide", &text), &ix);
                *n += 1;
                ds
            };
            for i in 0..4 {
                s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &format!("live file sha=s{i} status=checked rows=1000\nE|{p}|1000|5\nE|{z}|1000|2")), &ix);
            }
            let d1 = step(&mut s, &on, &mut n);
            assert_eq!(d1.iter().map(|d| (d.action.as_str(), d.new.as_str())).collect::<Vec<_>>(), vec![("accept", p)], "the plain threshold first");
            for i in 4..8 {
                let mut t = format!("live file sha=s{i} status=checked rows=1000\nE|{p}|1000|5\nE|{z}|1000|2\nE|{x}|990|0");
                if with_y {
                    t.push_str(&format!("\nE|{y}|980|0"));
                }
                s.apply(&ev(&format!("e{i}"), SOURCE, "live,live_file", &t), &ix);
            }
            let d2 = step(&mut s, &on, &mut n);
            assert_eq!(d2.iter().map(|d| (d.action.as_str(), d.old.as_str(), d.new.as_str())).collect::<Vec<_>>(), vec![("replace", p, x)], "its exception idea after it");
            s.apply(&ev("f1", SOURCE, "live,live_finding", &format!("live finding id=F1 sha=s7 row=5 family=thr:total code={x} rev=r\nrow: {row}")), &ix);
            s.apply(&ev("a1", OWNER_SOURCE, "live,live_feedback", "live feedback target=F1 verdict=wrong author=owner"), &ix);
            s
        };
        let t = row_table(row).unwrap();
        let breaks = |c: &str| super::super::forms::bind(&Form::from_code(c).unwrap(), &t).map_or(false, |b| b.eval(&t, 0).1);
        assert!(breaks(p) && breaks(x) && !breaks(y) && !breaks(z));
        // L1a: the chosen form of the family never breaks on the answered row unless its precision is >= 0.9
        let l1a = |s: &State, d: &[Decision]| {
            for c in d.iter().filter(|d| d.family == "thr:total" && d.action != "retire").map(|d| d.new.as_str()) {
                let (r, w) = s.fb_of_with(c, true);
                assert!(!breaks(c) || (r + w > 0 && prec_ok(r, w)), "{c} breaks on the answered row with feedback {r}+/{w}-");
            }
        };
        // scenario A (Day4): no other exception
        let s = build(false);
        assert_eq!(s.fam_answers.len(), 1);
        assert_eq!(s.fb_of(p), (0, 0), "per code, as before");
        assert_eq!((s.fb_of(x), s.fb_of_with(x, true)), ((0, 1), (0, 1)), "X keeps its own count only");
        assert_eq!((s.fb_of_with(p, true), s.fb_of_with(z, true), s.fb_of_with(y, true)), ((0, 1), (0, 0), (0, 0)));
        let fam = |d: &[Decision]| d.iter().find(|d| d.family == "thr:total").map(|d| (d.action.clone(), d.new.clone()));
        let d_off = s.decide_with(&off);
        assert_eq!(fam(&d_off), Some(("replace".to_string(), p.to_string())), "key off: the defect is unchanged (L1c)");
        assert_eq!(d_off, s.decide(64));
        let d_on = s.decide_with(&on);
        assert_eq!(fam(&d_on), Some(("replace".to_string(), z.to_string())), "key on: the looser threshold that holds on the row");
        l1a(&s, &d_on);
        assert!(d_on.iter().any(|d| d.why.contains("feedback 0+/0-")));
        // scenario B: the exception whose set holds the row's value gets no count and wins (L1b)
        let s = build(true);
        assert_eq!(s.fb_of_with(y, true), (0, 0));
        let d_on = s.decide_with(&on);
        assert_eq!(fam(&d_on), Some(("replace".to_string(), y.to_string())));
        l1a(&s, &d_on);
        // a correction to "right" turns the counted answer around for the other forms too
        let mut s = build(false);
        s.apply(&ev("c1", OWNER_SOURCE, "live,live_correction", "live correction target=F1 verdict=right replaces=a1 author=owner"), &ix);
        assert_eq!((s.fb_of(x), s.fb_of_with(p, true), s.fb_of(p)), ((1, 0), (1, 0), (0, 0)));
        // the key is in the decide header and read back by the replay
        assert_eq!(on.header(), " family_fb=on");
        assert_eq!(Opts::from_header("live decide step=3 rules_cap=9 family_fb=on decisions=0", 1), Opts { family_fb: true, ..Opts::plain(9) });
        assert_eq!(Opts::from_header("live decide step=3 rules_cap=9 decisions=0", 1), Opts::plain(9));
        // the row text reads back with its types; a broken text gives no table (nothing is counted)
        assert_eq!(row_table("a=1; s=x; y z; t=NULL").map(|t| (t.names.clone(), t.cat(1, 0), t.is_null(2, 0))), Some((vec!["a".into(), "s".into(), "t".into()], Some("x; y z".into()), true)));
        assert!(row_table("").is_none() && row_table("no equals sign").is_none());
    }
}
