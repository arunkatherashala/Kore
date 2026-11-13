//! Keys of `controller.txt` for the voice output sense (T1 of docs/senses_design.md; pure: parsing only).
//!
//! ```text
//! talk_voice     = on    # may the being speak its open questions aloud (default off)
//! talk_max_chars = 600   # characters spoken per question, the rest is cut (50..=2000)
//! ```
//!
//! Fail closed: a missing or invalid file, or `talk_voice` absent or off, means nothing is spoken.

pub const KEY_VOICE: &str = "talk_voice";
pub const KEY_MAX_CHARS: &str = "talk_max_chars";
pub const MAX_CHARS_RANGE: (u64, u64, u64) = (50, 2000, 600);

#[derive(Debug, Clone, PartialEq)]
pub struct TalkCfg {
    pub voice: bool,
    pub max_chars: u64,
}

impl Default for TalkCfg {
    fn default() -> TalkCfg {
        TalkCfg { voice: false, max_chars: MAX_CHARS_RANGE.2 }
    }
}

pub fn is_key(k: &str) -> bool {
    k == KEY_VOICE || k == KEY_MAX_CHARS
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

fn max_chars(v: &str) -> Result<u64, String> {
    let (lo, hi, _) = MAX_CHARS_RANGE;
    let x: u64 = v.parse().map_err(|_| format!("'{KEY_MAX_CHARS}' needs a non-negative integer"))?;
    if !(lo..=hi).contains(&x) {
        return Err(format!("'{KEY_MAX_CHARS}' must be {lo}..={hi}"));
    }
    Ok(x)
}

/// Check the value (called by `Controller::parse`; an error makes the whole file invalid).
pub fn validate_key(k: &str, v: &str) -> Result<(), String> {
    match k {
        KEY_VOICE => parse_bool(v).map(|_| ()).ok_or_else(|| format!("'{k}' needs on or off")),
        KEY_MAX_CHARS => max_chars(v).map(|_| ()),
        _ => Err(format!("unknown key '{k}'")),
    }
}

/// The talk settings of a controller text. Err: the file is missing or invalid (fail closed).
pub fn from_text(text: Option<&str>) -> Result<TalkCfg, String> {
    let text = text.ok_or_else(|| "controller.txt is missing".to_string())?;
    super::controller::Controller::parse(text).map_err(|e| format!("controller.txt is not valid: {e}"))?;
    let mut c = TalkCfg::default();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            KEY_VOICE => c.voice = parse_bool(v).unwrap_or(false),
            KEY_MAX_CHARS => c.max_chars = max_chars(v)?,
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
    fn talk_keys_default_off_and_bad_values_make_the_controller_invalid() {
        assert!(from_text(None).is_err());
        assert_eq!(from_text(Some("max_steps_per_run = 40\n")).unwrap(), TalkCfg::default());
        assert!(!TalkCfg::default().voice);
        let c = from_text(Some("talk_voice = on\ntalk_max_chars = 80\n")).unwrap();
        assert!(c.voice && c.max_chars == 80);
        for bad in ["talk_voice = maybe\n", "talk_max_chars = 49\n", "talk_max_chars = 2001\n", "talk_max_chars = x\n"] {
            assert!(Controller::parse(bad).is_err(), "{bad}");
            assert!(from_text(Some(bad)).is_err(), "{bad}");
        }
    }
}
