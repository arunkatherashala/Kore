//! Keys of `controller.txt` for the live folder checker (pure: parsing only; the tool layer `live/` reads the file).
//!
//! ```text
//! live_watch                 = on       # may the live folder checker run (default off)
//! live_folder                = C:/data  # the one folder it may read (required; must equal the CLI folder)
//! live_poll_secs             = 60       # pause between polls (5..=3600)
//! live_max_polls             = 1440     # polls per run (1..=1000000)
//! live_max_files_per_run     = 1000     # files checked per run (1..=100000)
//! live_max_rows_per_run      = 10000000 # rows checked per run (1..=1000000000)
//! live_max_energy_per_run    = 1000000000 # energy units per run (1..=1000000000000)
//! live_max_file_mb           = 64       # larger files are refused (1..=1024)
//! live_max_rows_per_file     = 100000   # files with more rows are refused (1..=1000000)
//! live_max_findings_per_file = 1000     # finding events per file; the rest are counted (0..=100000)
//! live_max_rules             = 200      # accepted rules at the same time (1..=1000)
//! live_questions_per_day     = 10       # owner questions per day (0..=50)
//! live_min_free_disk_mb      = 4096     # stop below this free disk (1024..=1048576)
//! live_robust_evidence       = on       # Week 2 poisoning fix: an accepted rule is judged by rows (default off)
//! live_neg_unless            = on       # Week 2 rule form "d >= 0 unless c in V" (default off)
//! live_neg_with              = on       # Week 2 rule form "d >= 0 unless e < 0", e learned (default off)
//! live_recheck               = on       # Week 2 live-recheck: old files with today's rules (default off)
//! live_sum_if                = on       # Week 2 rule form sum-if: a sum with a learned condition (default off)
//! live_auto_resume           = on       # Week 3 run lock + resume after a crash or reboot (default off)
//! live_idea_search           = on       # S1 own ideas: rules built from pieces after its own breaks (default off)
//! live_family_feedback       = on       # L1: an answer on a finding counts for every family form its row breaks (default off)
//! live_parallel_check        = on       # S3: fold cache and parallel rule evaluation, the same results (default off)
//! live_batch_commit          = on       # LB: the saves of one checked file in one commit (default off)
//! ```
//!
//! Fail closed: a missing or invalid file, or `live_watch` absent or off, means no run. A value outside its range
//! makes the whole controller invalid (`Controller::parse` calls `validate_key`).

pub const KEY_WATCH: &str = "live_watch";
pub const KEY_FOLDER: &str = "live_folder";
pub const KEY_POLL: &str = "live_poll_secs";
pub const KEY_POLLS: &str = "live_max_polls";
pub const KEY_FILES: &str = "live_max_files_per_run";
pub const KEY_ROWS: &str = "live_max_rows_per_run";
pub const KEY_ENERGY: &str = "live_max_energy_per_run";
pub const KEY_FILE_MB: &str = "live_max_file_mb";
pub const KEY_FILE_ROWS: &str = "live_max_rows_per_file";
pub const KEY_FINDINGS: &str = "live_max_findings_per_file";
pub const KEY_RULES: &str = "live_max_rules";
pub const KEY_QUESTIONS: &str = "live_questions_per_day";
pub const KEY_DISK: &str = "live_min_free_disk_mb";
pub const KEY_ROBUST: &str = "live_robust_evidence";
pub const KEY_NEG_UNLESS: &str = "live_neg_unless";
pub const KEY_NEG_WITH: &str = "live_neg_with";
pub const KEY_RECHECK: &str = "live_recheck";
pub const KEY_SUM_IF: &str = "live_sum_if";
pub const KEY_AUTO_RESUME: &str = "live_auto_resume";
pub const KEY_IDEA: &str = "live_idea_search";
pub const KEY_IDEA_SETS: &str = "live_idea_sets";
pub const KEY_IDEA_BACKCHECK: &str = "live_idea_backcheck";
pub const KEY_DRIFT: &str = "live_drift";
pub const KEY_DRIFT_RATE: &str = "live_drift_rate";
pub const KEY_DRIFT_STRICT: &str = "live_drift_strict";
pub const KEY_LEARN_WRONG: &str = "live_learn_from_wrong";
pub const KEY_FINISH_PENDING: &str = "live_finish_pending";
pub const KEY_NOTE_GAP: &str = "live_note_gap";
pub const KEY_ALLOW_CORRECTION: &str = "live_allow_correction";
pub const KEY_FAMILY_FEEDBACK: &str = "live_family_feedback";
pub const KEY_PARALLEL_CHECK: &str = "live_parallel_check";
pub const KEY_BATCH_COMMIT: &str = "live_batch_commit";
pub const MAX_FOLDER_LEN: usize = 1024;

/// The on/off keys after `live_watch` (each default off).
pub const BOOL_KEYS: [&str; 19] = [KEY_ROBUST, KEY_NEG_UNLESS, KEY_NEG_WITH, KEY_RECHECK, KEY_SUM_IF, KEY_AUTO_RESUME, KEY_IDEA, KEY_IDEA_SETS, KEY_IDEA_BACKCHECK, KEY_DRIFT, KEY_DRIFT_RATE, KEY_DRIFT_STRICT, KEY_LEARN_WRONG, KEY_FINISH_PENDING, KEY_NOTE_GAP, KEY_ALLOW_CORRECTION, KEY_FAMILY_FEEDBACK, KEY_PARALLEL_CHECK, KEY_BATCH_COMMIT];

/// (key, min, max, default) of the numeric keys.
pub const RANGES: [(&str, u64, u64, u64); 11] = [
    (KEY_POLL, 5, 3600, 60),
    (KEY_POLLS, 1, 1_000_000, 1_000_000),
    (KEY_FILES, 1, 100_000, 1000),
    (KEY_ROWS, 1, 1_000_000_000, 10_000_000),
    (KEY_ENERGY, 1, 1_000_000_000_000, 1_000_000_000),
    (KEY_FILE_MB, 1, 1024, 64),
    (KEY_FILE_ROWS, 1, 1_000_000, 100_000),
    (KEY_FINDINGS, 0, 100_000, 1000),
    (KEY_RULES, 1, 1000, 200),
    (KEY_QUESTIONS, 0, 50, 10),
    (KEY_DISK, 1024, 1_048_576, 4096),
];

#[derive(Debug, Clone, PartialEq)]
pub struct LiveCfg {
    pub watch: bool,
    pub folder: Option<String>,
    pub poll_secs: u64,
    pub max_polls: u64,
    pub max_files: u64,
    pub max_rows: u64,
    pub max_energy: u64,
    pub max_file_mb: u64,
    pub max_rows_per_file: u64,
    pub max_findings_per_file: u64,
    pub max_rules: u64,
    pub questions_per_day: u64,
    pub min_free_disk_mb: u64,
    /// `live_robust_evidence` (Week 2 poisoning fix, docs/live_design.md).
    pub robust: bool,
    /// `live_neg_unless` (Week 2 form `neg-unless`, docs/live_design.md).
    pub neg_unless: bool,
    /// `live_neg_with` (Week 2 form `neg-with`, docs/live_design.md).
    pub neg_with: bool,
    /// `live_recheck` (Week 2 `live-recheck`, docs/live_design.md).
    pub recheck: bool,
    /// `live_sum_if` (Week 2 form `sum-if`, docs/live_design.md).
    pub sum_if: bool,
    /// `live_auto_resume` (Week 3 run lock and resume, docs/live_design.md).
    pub auto_resume: bool,
    /// `live_idea_search` (S1 own ideas, docs/live_design.md).
    pub idea: bool,
    /// `live_idea_sets` (S1b value-set conditions, used only with `live_idea_search`).
    pub idea_sets: bool,
    /// `live_idea_backcheck` (S1c back-check of new ideas, used only with `live_idea_search`).
    pub idea_backcheck: bool,
    /// `live_drift` (D2: retire a rule its last 3 files all broke).
    pub drift: bool,
    /// `live_drift_rate` (D3: the recent break rate against the rule's own past).
    pub drift_rate: bool,
    /// `live_drift_strict` (D4: no looser rule while a stricter one is in drift).
    pub drift_strict: bool,
    /// `live_learn_from_wrong` (S3: own ideas from the owner's "wrong" answers).
    pub learn_wrong: bool,
    /// `live_finish_pending` (P2: a file whose result is saved but whose back-check or decision is not, is finished first).
    pub finish_pending: bool,
    /// `live_note_gap` (C1f: a run notes the seconds since the newest event before it).
    pub note_gap: bool,
    /// `live_allow_correction` (FC: the owner may correct an earlier answer with `live-correct`).
    pub allow_correction: bool,
    /// `live_family_feedback` (L1: an owner answer on a finding also counts for the other forms of its family that
    /// break on the same row, in the accept/replace choice).
    pub family_fb: bool,
    /// `live_parallel_check` (S3: a fold cache keyed by the log MANIFEST bytes and a parallel rule evaluation and
    /// own-idea search, merged in the fixed sequential order: the same results, faster).
    pub parallel_check: bool,
    /// `live_batch_commit` (LB: the saves made while one file is checked are written as one commit).
    pub batch_commit: bool,
}

fn d(k: &str) -> u64 {
    RANGES.iter().find(|r| r.0 == k).map(|r| r.3).unwrap_or(0)
}

impl Default for LiveCfg {
    fn default() -> LiveCfg {
        LiveCfg {
            watch: false,
            folder: None,
            poll_secs: d(KEY_POLL),
            max_polls: d(KEY_POLLS),
            max_files: d(KEY_FILES),
            max_rows: d(KEY_ROWS),
            max_energy: d(KEY_ENERGY),
            max_file_mb: d(KEY_FILE_MB),
            max_rows_per_file: d(KEY_FILE_ROWS),
            max_findings_per_file: d(KEY_FINDINGS),
            max_rules: d(KEY_RULES),
            questions_per_day: d(KEY_QUESTIONS),
            min_free_disk_mb: d(KEY_DISK),
            robust: false,
            neg_unless: false,
            neg_with: false,
            recheck: false,
            sum_if: false,
            auto_resume: false,
            idea: false,
            idea_sets: false,
            idea_backcheck: false,
            drift: false,
            drift_rate: false,
            drift_strict: false,
            learn_wrong: false,
            finish_pending: false,
            note_gap: false,
            allow_correction: false,
            family_fb: false,
            parallel_check: false,
            batch_commit: false,
        }
    }
}

pub fn is_key(k: &str) -> bool {
    k == KEY_WATCH || k == KEY_FOLDER || BOOL_KEYS.contains(&k) || RANGES.iter().any(|r| r.0 == k)
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

fn num(k: &str, v: &str) -> Result<u64, String> {
    let (_, lo, hi, _) = RANGES.iter().find(|r| r.0 == k).copied().ok_or_else(|| format!("unknown key '{k}'"))?;
    let x: u64 = v.parse().map_err(|_| format!("'{k}' needs a non-negative integer"))?;
    if !(lo..=hi).contains(&x) {
        return Err(format!("'{k}' must be {lo}..={hi}"));
    }
    Ok(x)
}

fn folder(v: &str) -> Result<String, String> {
    if v.is_empty() || v.len() > MAX_FOLDER_LEN || v.contains('\0') {
        return Err(format!("'{KEY_FOLDER}' needs a path of 1..={MAX_FOLDER_LEN} bytes"));
    }
    Ok(v.to_string())
}

/// Check the value (called by `Controller::parse`; an error makes the whole file invalid).
pub fn validate_key(k: &str, v: &str) -> Result<(), String> {
    match k {
        _ if k == KEY_WATCH || BOOL_KEYS.contains(&k) => parse_bool(v).map(|_| ()).ok_or_else(|| format!("'{k}' needs on or off")),
        KEY_FOLDER => folder(v).map(|_| ()),
        _ => num(k, v).map(|_| ()),
    }
}

/// The live settings of a controller text. Err: the file is missing or invalid (fail closed).
/// A valid file without the keys gives `watch = false` and the defaults.
pub fn from_text(text: Option<&str>) -> Result<LiveCfg, String> {
    let text = text.ok_or_else(|| "controller.txt is missing".to_string())?;
    super::controller::Controller::parse(text).map_err(|e| format!("controller.txt is not valid: {e}"))?;
    let mut c = LiveCfg::default();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            KEY_WATCH => c.watch = parse_bool(v).unwrap_or(false),
            KEY_FOLDER => c.folder = Some(folder(v)?),
            KEY_POLL => c.poll_secs = num(k, v)?,
            KEY_POLLS => c.max_polls = num(k, v)?,
            KEY_FILES => c.max_files = num(k, v)?,
            KEY_ROWS => c.max_rows = num(k, v)?,
            KEY_ENERGY => c.max_energy = num(k, v)?,
            KEY_FILE_MB => c.max_file_mb = num(k, v)?,
            KEY_FILE_ROWS => c.max_rows_per_file = num(k, v)?,
            KEY_FINDINGS => c.max_findings_per_file = num(k, v)?,
            KEY_RULES => c.max_rules = num(k, v)?,
            KEY_QUESTIONS => c.questions_per_day = num(k, v)?,
            KEY_DISK => c.min_free_disk_mb = num(k, v)?,
            KEY_ROBUST => c.robust = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_NEG_UNLESS => c.neg_unless = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_NEG_WITH => c.neg_with = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_RECHECK => c.recheck = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_SUM_IF => c.sum_if = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_AUTO_RESUME => c.auto_resume = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_IDEA => c.idea = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_IDEA_SETS => c.idea_sets = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_IDEA_BACKCHECK => c.idea_backcheck = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_DRIFT => c.drift = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_DRIFT_RATE => c.drift_rate = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_DRIFT_STRICT => c.drift_strict = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_LEARN_WRONG => c.learn_wrong = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_FINISH_PENDING => c.finish_pending = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_NOTE_GAP => c.note_gap = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_ALLOW_CORRECTION => c.allow_correction = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_FAMILY_FEEDBACK => c.family_fb = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_PARALLEL_CHECK => c.parallel_check = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            KEY_BATCH_COMMIT => c.batch_commit = parse_bool(v).ok_or_else(|| format!("'{k}' needs on or off"))?,
            _ => {}
        }
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::being::controller::Controller;

    #[test]
    fn live_keys_default_off_and_out_of_range_values_make_the_controller_invalid() {
        assert!(from_text(None).is_err());
        let c = from_text(Some("max_steps_per_run = 40\n")).unwrap();
        assert!(!c.watch && c.folder.is_none());
        assert_eq!(c, LiveCfg::default());
        assert_eq!((c.poll_secs, c.questions_per_day, c.min_free_disk_mb), (60, 10, 4096));
        let c = from_text(Some("live_watch = on\nlive_folder = C:/x/y\nlive_poll_secs = 5\nlive_questions_per_day = 0\n")).unwrap();
        assert!(c.watch && c.folder.as_deref() == Some("C:/x/y") && c.poll_secs == 5 && c.questions_per_day == 0);
        for bad in ["live_watch = maybe", "live_poll_secs = 4", "live_poll_secs = 3601", "live_questions_per_day = 51", "live_min_free_disk_mb = 10", "live_max_rules = 0", "live_max_file_mb = 2000", "live_folder =", "live_max_rows_per_file = -1"] {
            assert!(Controller::parse(bad).is_err(), "{bad}");
            assert!(Controller::parse_or_closed(bad).is_closed());
            assert!(from_text(Some(bad)).is_err(), "{bad}");
        }
        assert!(Controller::parse("live_watch = on\nlive_watch = on\n").is_err());
        // Week 2 keys: default off, on/off only
        assert!(!LiveCfg::default().robust);
        assert!(from_text(Some("live_robust_evidence = on\n")).unwrap().robust);
        assert!(!from_text(Some("live_robust_evidence = off\n")).unwrap().robust);
        assert!(from_text(Some("live_robust_evidence = maybe\n")).is_err());
        assert!(!LiveCfg::default().neg_unless);
        assert!(from_text(Some("live_neg_unless = on\n")).unwrap().neg_unless);
        assert!(from_text(Some("live_neg_unless = 2\n")).is_err());
        assert!(!LiveCfg::default().neg_with);
        assert!(from_text(Some("live_neg_with = on\n")).unwrap().neg_with);
        assert!(from_text(Some("live_neg_with = x\n")).is_err());
        assert!(!LiveCfg::default().recheck);
        assert!(from_text(Some("live_recheck = on\n")).unwrap().recheck);
        assert!(from_text(Some("live_recheck = sometimes\n")).is_err());
        assert!(!LiveCfg::default().sum_if);
        assert!(from_text(Some("live_sum_if = on\n")).unwrap().sum_if);
        assert!(from_text(Some("live_sum_if = 3\n")).is_err());
        assert!(!LiveCfg::default().auto_resume);
        assert!(from_text(Some("live_auto_resume = on\n")).unwrap().auto_resume);
        assert!(from_text(Some("live_auto_resume = later\n")).is_err());
        assert!(!LiveCfg::default().idea);
        assert!(from_text(Some("live_idea_search = on\n")).unwrap().idea);
        assert!(from_text(Some("live_idea_search = maybe\n")).is_err());
        assert!(!LiveCfg::default().idea_sets);
        assert!(from_text(Some("live_idea_sets = on\n")).unwrap().idea_sets);
        assert!(from_text(Some("live_idea_sets = all\n")).is_err());
        assert!(!LiveCfg::default().idea_backcheck);
        assert!(from_text(Some("live_idea_backcheck = on\n")).unwrap().idea_backcheck);
        assert!(from_text(Some("live_idea_backcheck = 6\n")).is_err());
        assert!(!LiveCfg::default().drift);
        assert!(from_text(Some("live_drift = on\n")).unwrap().drift);
        assert!(from_text(Some("live_drift = 3\n")).is_err());
        assert!(!LiveCfg::default().drift_rate);
        assert!(from_text(Some("live_drift_rate = on\n")).unwrap().drift_rate);
        assert!(from_text(Some("live_drift_rate = 2\n")).is_err());
        assert!(!LiveCfg::default().drift_strict);
        assert!(from_text(Some("live_drift_strict = on\n")).unwrap().drift_strict);
        assert!(from_text(Some("live_drift_strict = maybe\n")).is_err());
        assert!(!LiveCfg::default().learn_wrong);
        assert!(from_text(Some("live_learn_from_wrong = on\n")).unwrap().learn_wrong);
        assert!(from_text(Some("live_learn_from_wrong = maybe\n")).is_err());
        assert!(!LiveCfg::default().finish_pending);
        assert!(from_text(Some("live_finish_pending = on\n")).unwrap().finish_pending);
        assert!(from_text(Some("live_finish_pending = maybe\n")).is_err());
        assert!(!LiveCfg::default().note_gap);
        assert!(!LiveCfg::default().allow_correction);
        assert!(from_text(Some("live_allow_correction = on
")).unwrap().allow_correction);
        assert!(from_text(Some("live_note_gap = on\n")).unwrap().note_gap);
        assert!(from_text(Some("live_note_gap = maybe\n")).is_err());
    }

    /// L1 `live_family_feedback`: default off; on/off only; an invalid value makes the controller invalid (fail closed).
    #[test]
    fn l1_family_feedback_key_rules_fail_closed() {
        assert!(!LiveCfg::default().family_fb);
        assert!(!from_text(Some("max_steps_per_run = 10\n")).unwrap().family_fb, "no key = off");
        assert!(from_text(Some("live_family_feedback = on\n")).unwrap().family_fb);
        assert!(!from_text(Some("live_family_feedback = off\n")).unwrap().family_fb);
        for bad in ["live_family_feedback = maybe", "live_family_feedback = 2", "live_family_feedback = on\nlive_family_feedback = on"] {
            assert!(from_text(Some(bad)).is_err(), "{bad}");
            assert!(Controller::parse(bad).is_err(), "{bad}");
            assert!(Controller::parse_or_closed(bad).is_closed());
        }
        assert!(from_text(None).is_err(), "missing file = no run");
        assert!(is_key(KEY_FAMILY_FEEDBACK) && validate_key(KEY_FAMILY_FEEDBACK, "on").is_ok() && validate_key(KEY_FAMILY_FEEDBACK, "x").is_err());
    }

    /// S3 `live_parallel_check`: default off; on/off only; an invalid value makes the controller invalid (fail closed).
    #[test]
    fn s3_parallel_check_key_rules_fail_closed() {
        assert!(!LiveCfg::default().parallel_check);
        assert!(!from_text(Some("max_steps_per_run = 10\n")).unwrap().parallel_check, "no key = off");
        assert!(from_text(Some("live_parallel_check = on\n")).unwrap().parallel_check);
        assert!(!from_text(Some("live_parallel_check = off\n")).unwrap().parallel_check);
        for bad in ["live_parallel_check = maybe", "live_parallel_check = 8", "live_parallel_check = on\nlive_parallel_check = on"] {
            assert!(from_text(Some(bad)).is_err(), "{bad}");
            assert!(Controller::parse(bad).is_err(), "{bad}");
            assert!(Controller::parse_or_closed(bad).is_closed());
        }
        assert!(is_key(KEY_PARALLEL_CHECK) && validate_key(KEY_PARALLEL_CHECK, "on").is_ok() && validate_key(KEY_PARALLEL_CHECK, "x").is_err());
    }

    /// LB `live_batch_commit`: default off; on/off only; an invalid value makes the controller invalid (fail closed).
    #[test]
    fn lb_batch_commit_key_rules_fail_closed() {
        assert!(!LiveCfg::default().batch_commit);
        assert!(!from_text(Some("max_steps_per_run = 10
")).unwrap().batch_commit, "no key = off");
        assert!(from_text(Some("live_batch_commit = on
")).unwrap().batch_commit);
        assert!(!from_text(Some("live_batch_commit = off
")).unwrap().batch_commit);
        for bad in ["live_batch_commit = maybe", "live_batch_commit = 2", "live_batch_commit = on
live_batch_commit = on"] {
            assert!(from_text(Some(bad)).is_err(), "{bad}");
            assert!(Controller::parse(bad).is_err(), "{bad}");
            assert!(Controller::parse_or_closed(bad).is_closed());
        }
        assert!(is_key(KEY_BATCH_COMMIT) && validate_key(KEY_BATCH_COMMIT, "on").is_ok() && validate_key(KEY_BATCH_COMMIT, "x").is_err());
    }
}
