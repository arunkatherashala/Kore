//! Voice multi-device orchestration (v1, mock devices only).
//!
//! A voice transcript is an *input channel*, never authorization. The shape:
//!
//! 1. The caller presents an [`Actor`]. Only an actor the calling channel has
//!    authenticated may act; the MCP actor (`mcp`, unauthenticated by design
//!    and L2-capped in `authorize`) and the being loop (`being`) are refused
//!    here even if a caller claims otherwise. This module never widens that.
//! 2. A deterministic parser accepts a small command set only:
//!    `status`, `play`, `pause`, `stop` on `all devices` or one named device.
//!    Anything else is refused with a reason (default deny).
//! 3. Sensitive verbs (`unlock`, `lock`, `open`, `disarm`, ...) are refused
//!    outright in v1, for every actor. There is no unlock-by-voice.
//! 4. The kill switch (`<owner dir>/KILL`, via `authorize::kill_active`)
//!    blocks every command, including read-only status.
//! 5. Every command and every per-device outcome is journaled through
//!    `authorize::append_event` (source `voice_devices`). If the journal
//!    write fails, the command is refused before any device is touched:
//!    no audit row, no action.
//!
//! Devices sit behind the [`Device`] trait and a [`Registry`]. v1 ships only
//! [`MockDevice`] (in-memory) so the proof is honest: no real device control
//! is claimed. A real backend implements `Device` and registers itself; it
//! inherits every refusal above because they run before dispatch.

use std::collections::BTreeMap;

/// Journal source for every voice-device command and outcome.
pub const SOURCE: &str = "voice_devices";

/// Verbs that are security-relevant. Refused outright in v1 for all actors.
const SENSITIVE_VERBS: [&str; 12] = [
    "unlock", "lock", "open", "close", "disarm", "arm", "disable", "enable",
    "restart", "shutdown", "delete", "pay",
];

/// Actor names that can never be authenticated on their channel, whatever a
/// caller claims: the MCP actor and the being loop itself.
const NEVER_AUTHENTICATED: [&str; 3] = [crate::authorize::MCP_ACTOR, crate::authorize::BEING_ACTOR, ""];

/// Who is asking. `authenticated` must be set by the calling channel only
/// after it has actually authenticated the human (e.g. the local chat);
/// a voice transcript by itself never sets it.
#[derive(Debug, Clone)]
pub struct Actor {
    pub name: String,
    pub authenticated: bool,
}

impl Actor {
    pub fn unauthenticated(name: impl Into<String>) -> Self {
        Actor { name: name.into(), authenticated: false }
    }
    fn may_act(&self) -> bool {
        self.authenticated && !NEVER_AUTHENTICATED.contains(&self.name.as_str())
    }
}

/// The small, fixed command set. No other verb exists in v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Status,
    Play,
    Pause,
    Stop,
}

impl Verb {
    pub fn name(self) -> &'static str {
        match self {
            Verb::Status => "status",
            Verb::Play => "play",
            Verb::Pause => "pause",
            Verb::Stop => "stop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    All,
    Named(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub verb: Verb,
    pub target: Target,
}

/// Parse a voice transcript deterministically. Accepted shapes (after
/// lower-casing and dropping punctuation / filler words `please`, `brain`):
///
/// - `status` / `report status` / `status all devices` / `status on <name>`
/// - `play|pause|stop all devices` / `play|pause|stop on <name>` /
///   `play|pause|stop <name>`
///
/// Returns `Err(reason)` for everything else, including sensitive verbs,
/// which are named as such so the refusal is explainable.
pub fn parse(transcript: &str) -> Result<Command, String> {
    let words: Vec<String> = transcript
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|w| !w.is_empty() && *w != "please" && *w != "brain")
        .map(|w| w.to_string())
        .collect();
    if words.is_empty() {
        return Err("empty transcript: no command".into());
    }
    if let Some(v) = words.iter().find(|w| SENSITIVE_VERBS.contains(&w.as_str())) {
        return Err(format!(
            "refused: '{v}' is a sensitive action; voice commands never perform it (v1 refuses it for every actor)"
        ));
    }
    let mut i = 0;
    if words[0] == "report" {
        i = 1;
    }
    let verb = match words.get(i).map(|s| s.as_str()) {
        Some("status") => Verb::Status,
        Some("play") => Verb::Play,
        Some("pause") => Verb::Pause,
        Some("stop") => Verb::Stop,
        Some(other) => {
            return Err(format!(
                "unknown command '{other}': only status, play, pause, stop exist (default deny)"
            ))
        }
        None => return Err("no command verb in transcript".into()),
    };
    let rest: Vec<&str> = words[i + 1..].iter().map(|s| s.as_str()).collect();
    let target = match rest.as_slice() {
        [] if verb == Verb::Status => Target::All,
        ["all"] | ["all", "devices"] | ["on", "all"] | ["on", "all", "devices"] | ["everywhere"] => Target::All,
        ["on", name] => Target::Named((*name).to_string()),
        [name] => Target::Named((*name).to_string()),
        [] => return Err(format!("'{}' needs a target: 'all devices' or a device name", verb.name())),
        _ => return Err(format!("could not parse target '{}' (default deny)", rest.join(" "))),
    };
    Ok(Command { verb, target })
}

/// One controllable device. Real backends implement this; v1 ships a mock.
pub trait Device {
    fn name(&self) -> &str;
    /// Perform `verb`; return a short human-readable state/outcome.
    fn perform(&mut self, verb: Verb) -> Result<String, String>;
}

/// In-memory device for tests and the v1 proof. Claims nothing about hardware.
#[derive(Debug, Clone)]
pub struct MockDevice {
    name: String,
    pub state: String,
    pub log: Vec<Verb>,
    pub fail_with: Option<String>,
}

impl MockDevice {
    pub fn new(name: impl Into<String>) -> Self {
        MockDevice { name: name.into(), state: "idle".into(), log: Vec::new(), fail_with: None }
    }
}

impl Device for MockDevice {
    fn name(&self) -> &str {
        &self.name
    }
    fn perform(&mut self, verb: Verb) -> Result<String, String> {
        if let Some(e) = &self.fail_with {
            return Err(e.clone());
        }
        self.log.push(verb);
        self.state = match verb {
            Verb::Status => self.state.clone(),
            Verb::Play => "playing".into(),
            Verb::Pause => "paused".into(),
            Verb::Stop => "stopped".into(),
        };
        Ok(self.state.clone())
    }
}

/// Registered devices, by name. Unknown names are refused, never guessed.
#[derive(Default)]
pub struct Registry {
    devices: BTreeMap<String, Box<dyn Device>>,
}

impl Registry {
    pub fn new() -> Self {
        Registry { devices: BTreeMap::new() }
    }
    pub fn register(&mut self, device: Box<dyn Device>) {
        self.devices.insert(device.name().to_string(), device);
    }
    pub fn names(&self) -> Vec<String> {
        self.devices.keys().cloned().collect()
    }
}

/// Where audit entries go. The Brain implementation appends to the versioned
/// journal; tests collect in memory.
pub trait Journal {
    fn record(&mut self, kind: &str, text: &str, tags: Vec<String>) -> Result<(), String>;
}

/// Journal backed by the Brain's versioned log (redacted, hash-chained).
pub struct BrainJournal {
    pub owner: String,
}

impl Journal for BrainJournal {
    fn record(&mut self, kind: &str, text: &str, tags: Vec<String>) -> Result<(), String> {
        crate::authorize::append_event(&self.owner, SOURCE, kind, text, tags).map(|_| ())
    }
}

/// In-memory journal for tests.
#[derive(Default)]
pub struct VecJournal {
    pub entries: Vec<(String, String, Vec<String>)>,
    pub fail: bool,
}

impl Journal for VecJournal {
    fn record(&mut self, kind: &str, text: &str, tags: Vec<String>) -> Result<(), String> {
        if self.fail {
            return Err("journal unavailable (test)".into());
        }
        self.entries.push((kind.to_string(), text.to_string(), tags));
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceOutcome {
    pub device: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub accepted: bool,
    pub reason: String,
    pub outcomes: Vec<DeviceOutcome>,
}

fn refused(reason: impl Into<String>) -> Report {
    Report { accepted: false, reason: reason.into(), outcomes: Vec::new() }
}

/// Run one voice transcript through every gate, then dispatch.
///
/// Order is the safety shape: kill switch → authentication → parse
/// (sensitive/unknown refused) → journal the command → dispatch per device →
/// journal each outcome. `kill` is passed in so tests need no filesystem;
/// production callers pass `authorize::kill_active(owner)`.
pub fn run(
    actor: &Actor,
    transcript: &str,
    registry: &mut Registry,
    journal: &mut dyn Journal,
    kill: bool,
) -> Report {
    let tags = |decision: &str| {
        vec![
            format!("decision:{decision}"),
            format!("actor:{}", crate::authorize::tag_safe(&actor.name)),
            "channel:voice".to_string(),
        ]
    };
    // Journal a refusal; if even that fails, still refuse (fail closed).
    let refuse = |journal: &mut dyn Journal, reason: String| -> Report {
        let _ = journal.record("decision", &format!("voice command refused: {reason}"), tags("deny"));
        refused(reason)
    };

    if kill {
        return refuse(journal, "kill switch: the KILL file exists, voice device commands are blocked".into());
    }
    if !actor.may_act() {
        return refuse(
            journal,
            format!(
                "unauthenticated actor '{}': voice is an input channel, never authorization; an authenticated actor is required",
                actor.name
            ),
        );
    }
    let cmd = match parse(transcript) {
        Ok(c) => c,
        Err(e) => return refuse(journal, e),
    };
    let targets: Vec<String> = match &cmd.target {
        Target::All => registry.names(),
        Target::Named(name) => {
            if registry.devices.contains_key(name) {
                vec![name.clone()]
            } else {
                return refuse(
                    journal,
                    format!("unknown device '{name}': registered devices are [{}] (default deny)", registry.names().join(", ")),
                );
            }
        }
    };
    if targets.is_empty() {
        return refuse(journal, "no devices registered".into());
    }
    // No audit row, no action.
    if let Err(e) = journal.record(
        "action",
        &format!("voice command '{}' on [{}] by authenticated actor '{}'", cmd.verb.name(), targets.join(", "), actor.name),
        tags("allow"),
    ) {
        return refused(format!("journal write failed ({e}): command refused before touching any device"));
    }
    let mut outcomes = Vec::new();
    for name in &targets {
        let device = registry.devices.get_mut(name).expect("target came from registry");
        let (ok, detail) = match device.perform(cmd.verb) {
            Ok(state) => (true, state),
            Err(e) => (false, e),
        };
        let _ = journal.record(
            "outcome",
            &format!("voice '{}' on device '{}': {}", cmd.verb.name(), name, if ok { format!("ok, now {detail}") } else { format!("failed: {detail}") }),
            vec![
                format!("device:{}", crate::authorize::tag_safe(name)),
                format!("verb:{}", cmd.verb.name()),
                format!("ok:{ok}"),
            ],
        );
        outcomes.push(DeviceOutcome { device: name.clone(), ok, detail });
    }
    let ok_count = outcomes.iter().filter(|o| o.ok).count();
    Report {
        accepted: true,
        reason: format!("'{}' dispatched to {} device(s), {} ok", cmd.verb.name(), outcomes.len(), ok_count),
        outcomes,
    }
}

/// Production entry: kill switch and journal come from the Brain itself.
pub fn run_for_owner(owner: &str, actor: &Actor, transcript: &str, registry: &mut Registry) -> Report {
    let kill = crate::authorize::kill_active(owner);
    let mut journal = BrainJournal { owner: owner.to_string() };
    run(actor, transcript, registry, &mut journal, kill)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Registry, VecJournal) {
        let mut r = Registry::new();
        r.register(Box::new(MockDevice::new("phone")));
        r.register(Box::new(MockDevice::new("speaker")));
        (r, VecJournal::default())
    }
    fn human() -> Actor {
        Actor { name: "human".into(), authenticated: true }
    }

    #[test]
    fn harmless_multi_device_command_succeeds_with_journal() {
        let (mut r, mut j) = setup();
        let rep = run(&human(), "play on all devices", &mut r, &mut j, false);
        assert!(rep.accepted, "{}", rep.reason);
        assert_eq!(rep.outcomes.len(), 2);
        assert!(rep.outcomes.iter().all(|o| o.ok && o.detail == "playing"));
        // 1 command entry + 1 outcome per device.
        assert_eq!(j.entries.len(), 3);
        assert_eq!(j.entries[0].0, "action");
        assert!(j.entries[1..].iter().all(|e| e.0 == "outcome"));
    }

    #[test]
    fn status_reports_every_device() {
        let (mut r, mut j) = setup();
        let rep = run(&human(), "report status", &mut r, &mut j, false);
        assert!(rep.accepted && rep.outcomes.len() == 2);
        assert!(rep.outcomes.iter().all(|o| o.detail == "idle"));
    }

    #[test]
    fn unauthenticated_attempt_refused_and_journaled() {
        let (mut r, mut j) = setup();
        for actor in [
            Actor::unauthenticated("human"),
            Actor::unauthenticated(crate::authorize::MCP_ACTOR),
            // Even a caller claiming authentication for the MCP actor is refused:
            Actor { name: crate::authorize::MCP_ACTOR.into(), authenticated: true },
            Actor { name: crate::authorize::BEING_ACTOR.into(), authenticated: true },
        ] {
            let rep = run(&actor, "play on all devices", &mut r, &mut j, false);
            assert!(!rep.accepted && rep.outcomes.is_empty(), "{actor:?}");
            assert!(rep.reason.contains("unauthenticated"), "{}", rep.reason);
        }
        assert_eq!(j.entries.len(), 4);
        assert!(j.entries.iter().all(|e| e.0 == "decision"));
    }

    #[test]
    fn unlock_refused_even_for_authenticated_actor() {
        let (mut r, mut j) = setup();
        for t in ["unlock all devices", "unlock phone", "please open the door"] {
            let rep = run(&human(), t, &mut r, &mut j, false);
            assert!(!rep.accepted && rep.outcomes.is_empty(), "{t}");
            assert!(rep.reason.contains("sensitive"), "{}", rep.reason);
        }
    }

    #[test]
    fn unknown_device_and_command_refused() {
        let (mut r, mut j) = setup();
        let rep = run(&human(), "play on television", &mut r, &mut j, false);
        assert!(!rep.accepted && rep.reason.contains("unknown device"), "{}", rep.reason);
        let rep = run(&human(), "dance on all devices", &mut r, &mut j, false);
        assert!(!rep.accepted && rep.reason.contains("unknown command"), "{}", rep.reason);
        let rep = run(&human(), "play", &mut r, &mut j, false);
        assert!(!rep.accepted && rep.reason.contains("needs a target"), "{}", rep.reason);
    }

    #[test]
    fn kill_switch_blocks_everything() {
        let (mut r, mut j) = setup();
        for t in ["play on all devices", "status"] {
            let rep = run(&human(), t, &mut r, &mut j, true);
            assert!(!rep.accepted && rep.reason.contains("kill switch"), "{}", rep.reason);
            assert!(rep.outcomes.is_empty());
        }
    }

    #[test]
    fn journal_failure_refuses_before_touching_devices() {
        let (mut r, mut j) = setup();
        j.fail = true;
        let rep = run(&human(), "play on all devices", &mut r, &mut j, false);
        assert!(!rep.accepted && rep.reason.contains("journal"), "{}", rep.reason);
        assert!(rep.outcomes.is_empty());
    }

    #[test]
    fn one_device_failure_is_reported_per_device() {
        let mut r = Registry::new();
        r.register(Box::new(MockDevice::new("phone")));
        let mut bad = MockDevice::new("speaker");
        bad.fail_with = Some("device offline".into());
        r.register(Box::new(bad));
        let mut j = VecJournal::default();
        let rep = run(&human(), "pause all devices", &mut r, &mut j, false);
        assert!(rep.accepted);
        assert_eq!(rep.outcomes.iter().filter(|o| o.ok).count(), 1);
        assert!(rep.outcomes.iter().any(|o| !o.ok && o.detail == "device offline"));
    }

    #[test]
    fn parser_is_deterministic_and_narrow() {
        assert_eq!(parse("Play on ALL devices!").unwrap().verb, Verb::Play);
        assert_eq!(parse("pause phone").unwrap().target, Target::Named("phone".into()));
        assert!(parse("").is_err());
        assert!(parse("play on all devices now please").is_err());
        assert!(parse("status phone speaker").is_err());
    }
}
