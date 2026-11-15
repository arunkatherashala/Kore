//! T1 voice output (docs/senses_design.md): `kore-self <owner> live-say [--dry]` speaks the live checker's open
//! questions with the Windows built-in speech voice (System.Speech, no install, no network).
//!
//! Gates, all fail closed: controller.txt valid with `talk_voice = on`; no KILL file; `talk_voice` listed under [L2]
//! in autonomy_policy.txt. KILL is checked before every question and every 50 ms while speaking; it stops the voice
//! mid-sentence. No audio file is written: the speech goes to the default audio device only. Each spoken question
//! leaves one row in `<owner>/senses/said.kore` (question id, characters, text hash, outcome), never the audio.
//! The spoken text goes to the speech process through an environment variable, never through the command line.

use crate::authorize::{self, Outcome, BEING_ACTOR};
use crate::being::talk_ctl::{self, TalkCfg};
use crate::live::{learn, run, table};
use crate::versioned::{now_iso, sha256_hex};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const AUTH_TOOL: &str = "talk_voice";
pub const SAID: &str = "said.kore";
/// One question longer than this is stopped (a stuck speech process never blocks the being).
pub const MAX_SECS_PER_QUESTION: u64 = 120;

#[derive(Debug, Clone, PartialEq)]
pub enum Spoken {
    Done,
    Stopped,
    Failed(String),
}

impl Spoken {
    pub fn name(&self) -> &'static str {
        match self {
            Spoken::Done => "spoken",
            Spoken::Stopped => "stopped_by_kill",
            Spoken::Failed(_) => "failed",
        }
    }
}

/// A voice: speak `text`, calling `stop` often; return `Stopped` as soon as it is true.
pub trait Voice {
    fn speak(&self, text: &str, stop: &dyn Fn() -> bool) -> Spoken;
}

/// The Windows built-in speech voice in a child PowerShell process (killed on stop or timeout).
pub struct WindowsVoice;

const SCRIPT: &str = "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
$s.SetOutputToDefaultAudioDevice(); $s.Speak([string]$env:KORE_SAY_TEXT)";

impl Voice for WindowsVoice {
    fn speak(&self, text: &str, stop: &dyn Fn() -> bool) -> Spoken {
        if !cfg!(windows) {
            return Spoken::Failed("voice output needs the Windows built-in speech voice".into());
        }
        let child = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
            .env("KORE_SAY_TEXT", text)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return Spoken::Failed(format!("the speech process did not start: {e}")),
        };
        let t0 = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(st)) if st.success() => return Spoken::Done,
                Ok(Some(st)) => return Spoken::Failed(format!("the speech process ended with {st}")),
                Ok(None) => {}
                Err(e) => return Spoken::Failed(format!("the speech process cannot be watched: {e}")),
            }
            if stop() {
                let _ = child.kill();
                let _ = child.wait();
                return Spoken::Stopped;
            }
            if t0.elapsed() > Duration::from_secs(MAX_SECS_PER_QUESTION) {
                let _ = child.kill();
                let _ = child.wait();
                return Spoken::Failed(format!("stopped after {MAX_SECS_PER_QUESTION} s"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn audit(owner: &str, cap: &str, what: &str) {
    let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _ = authorize::audit_controller_locked(owner, &format!("talk_{cap}"), 0, 0, what);
}

pub fn senses_dir(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("senses")
}

/// All gates before anything is spoken. Ok: the talk settings.
pub fn gate(owner: &str) -> Result<TalkCfg, String> {
    let c = match talk_ctl::from_text(run::controller_text(owner).as_deref()) {
        Ok(c) => c,
        Err(e) => {
            audit(owner, "closed", &e);
            return Err(format!("voice refused (fail closed): {e}"));
        }
    };
    if !c.voice {
        let why = format!("{} is not on in controller.txt (default off)", talk_ctl::KEY_VOICE);
        audit(owner, "off", &why);
        return Err(format!("voice refused: {why}"));
    }
    if authorize::kill_active(owner) {
        let why = "the KILL file exists: nothing is spoken";
        audit(owner, "kill", why);
        return Err(why.into());
    }
    let d = {
        let _g = crate::log_tools::LOG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        authorize::authorize_locked(owner, BEING_ACTOR, AUTH_TOOL, &json!({ "what": "open live questions" }))
    };
    if d.outcome != Outcome::Allow {
        return Err(format!("{AUTH_TOOL} was not allowed ({}): {}. To allow it, list {AUTH_TOOL} under [L2] in autonomy_policy.txt (edit that file by hand)", d.outcome.name(), d.reason));
    }
    Ok(c)
}

/// Plain speakable text: control characters become spaces, cut to `max` characters on a char boundary.
pub fn speakable(s: &str, max: usize) -> String {
    let clean: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut out: String = clean.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(max).collect();
    if clean.chars().count() > max {
        out.push_str(" ... cut");
    }
    out
}

/// A rule as words for the voice: "Airport fee at least 0" (no symbols, no stored-unit notes).
pub fn rule_words(code: &str) -> String {
    let t = crate::live::forms::Form::from_code(code).map(|f| f.text()).unwrap_or_else(|| code.to_string());
    let t = t.replace(" (stored units)", "").replace(">=", "at least").replace("<=", "at most").replace(" - ", " minus ").replace(" / ", " per ");
    t.replace('_', " ").replace(['|', '{', '}', '(', ')'], " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// T1b (owner, 2026-11-14): the spoken form of one question. By default only the rule names; `values` adds the row
/// values (`live-say --values`).
pub fn spoken(i: usize, n: usize, q: &learn::Question, st: &learn::State, values: bool) -> String {
    let mut s = format!("Question {i} of {n}. ");
    if q.kind == "finding" {
        let mut rules: Vec<String> = q.rules.iter().map(|(_, c)| rule_words(c)).collect();
        if rules.is_empty() {
            if let Some(f) = st.findings.get(&q.target) {
                rules.push(rule_words(&f.code));
            }
        }
        s.push_str(&format!("Flagged row {}. ", q.row));
        let list: Vec<String> = rules.iter().enumerate().map(|(k, r)| format!("Rule {}: {r}", k + 1)).collect();
        s.push_str(&list.join(". "));
        s.push('.');
    } else {
        s.push_str(&format!("Row {} was not flagged{}. Is it fine?", q.row, if q.random { ", random draw" } else { "" }));
    }
    if values {
        s.push_str(&format!(" Row values: {}.", q.row_text.trim_end_matches('.')));
    }
    s
}

/// The open questions (not answered, not expired, younger than the question TTL), oldest first: (id, spoken text).
pub fn open_questions(owner: &str, max_chars: usize) -> Result<Vec<(String, String)>, String> {
    open_questions_with(owner, max_chars, false)
}

pub fn open_questions_with(owner: &str, max_chars: usize, values: bool) -> Result<Vec<(String, String)>, String> {
    let st = run::fold(owner)?;
    let now = table::parse_ts(&now_iso().replace('Z', "")).unwrap_or(0);
    let mut qs: Vec<&learn::Question> = st
        .questions
        .values()
        .filter(|q| !st.answers.contains_key(&q.id) && !st.expired.contains(&q.id))
        .filter(|q| q.kind != "finding" || !st.answers.contains_key(&q.target))
        .filter(|q| table::parse_ts(&q.asked_at.replace('Z', "")).map_or(true, |at| now - at <= learn::QUESTION_TTL_SECS))
        .collect();
    qs.sort_by(|a, b| (a.asked_at.as_str(), a.id.as_str()).cmp(&(b.asked_at.as_str(), b.id.as_str())));
    let n = qs.len();
    Ok(qs
        .iter()
        .enumerate()
        .map(|(i, q)| (q.id.clone(), speakable(&spoken(i + 1, n, q, &st, values), max_chars)))
        .collect())
}

fn record(owner: &str, rows: Vec<Value>) {
    if rows.is_empty() {
        return;
    }
    let d = senses_dir(owner);
    let _ = crate::safety::create_private_dir(&d);
    let p = d.join(SAID);
    let mut all = crate::kore_rows::read(&p).unwrap_or_default();
    all.extend(rows);
    if crate::kore_rows::write(&p, &all).is_ok() {
        crate::safety::set_private(&p);
    }
}

/// `live-say [--dry]`: speak each open question (dry: list them, speak nothing). The summary maps the spoken
/// number to the question id, so the owner answers with `live-feedback <id> right|wrong`.
pub fn say_questions(owner: &str, voice: &dyn Voice, dry: bool) -> Result<String, String> {
    say_questions_with(owner, voice, dry, false)
}

/// `values`: `live-say --values` also speaks the row values (default: the rule names only).
pub fn say_questions_with(owner: &str, voice: &dyn Voice, dry: bool, values: bool) -> Result<String, String> {
    let cfg = gate(owner)?;
    let qs = open_questions_with(owner, cfg.max_chars as usize, values)?;
    if qs.is_empty() {
        return Ok("no open questions: nothing spoken\n".into());
    }
    let day = now_iso()[..10].to_string();
    let stop = || authorize::kill_active(owner);
    let mut out = format!("{} open questions{}\n", qs.len(), if dry { " (dry run: nothing spoken)" } else { "" });
    let mut rows = vec![];
    let mut killed = false;
    for (i, (id, text)) in qs.iter().enumerate() {
        let res = if dry {
            None
        } else if killed || stop() {
            killed = true;
            Some(Spoken::Stopped)
        } else {
            let r = voice.speak(text, &stop);
            killed = r == Spoken::Stopped;
            Some(r)
        };
        let outcome = res.as_ref().map_or("dry", |r| r.name());
        let why = match &res {
            Some(Spoken::Failed(e)) => format!(" ({e})"),
            _ => String::new(),
        };
        out.push_str(&format!("  {} = {id} [{outcome}{why}] {text}\n", i + 1));
        rows.push(json!({
            "day": day, "at": now_iso(), "n": (i + 1) as u64, "qid": id, "chars": text.chars().count() as u64,
            "text_sha": &sha256_hex(&[text.as_bytes()])[..16], "outcome": outcome,
        }));
    }
    record(owner, rows);
    if killed {
        audit(owner, "kill", "the KILL file appeared: the voice stopped");
        out.push_str("stopped: the KILL file exists\n");
    }
    Ok(out)
}
