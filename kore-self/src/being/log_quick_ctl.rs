//! LQ controller key: `log_v4_quick = on` in `controller.txt` makes a format-4 log write its new
//! segments with kore-store `CompactOptions::quick()` (the same v4 container). Fail closed, as `fast_open`: missing
//! file, unparseable file, missing key or any value but `on` = off = the format-4 writer as before.

pub const KEY: &str = "log_v4_quick";

pub fn is_key(k: &str) -> bool {
    k == KEY
}

/// Check the value (called by `Controller::parse`; an error makes the whole file invalid).
pub fn validate_key(k: &str, v: &str) -> Result<(), String> {
    match v {
        "on" | "off" => Ok(()),
        _ => Err(format!("'{k}' needs on or off")),
    }
}

/// True only if the text parses as a whole and sets `log_v4_quick = on`.
pub fn on_from_text(text: Option<&str>) -> bool {
    let Some(text) = text else { return false };
    if super::controller::Controller::parse(text).is_err() {
        return false;
    }
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == KEY {
                return v.trim() == "on";
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_rules_fail_closed() {
        assert!(!on_from_text(None), "missing file = off");
        assert!(!on_from_text(Some("")), "no key = off");
        assert!(!on_from_text(Some("log_v4_quick = off\n")));
        assert!(!on_from_text(Some("log_v4_quick = yes\n")), "other value = invalid file = off");
        assert!(!on_from_text(Some("log_v4_quick = ON\n")));
        assert!(!on_from_text(Some("log_v4_quick = on\nbogus_key = 1\n")), "unparseable file = off");
        assert!(!on_from_text(Some("log_v4_quick = on\nlog_v4_quick = on\n")), "key twice = invalid = off");
        assert!(on_from_text(Some("log_v4_quick = on\n")));
        assert!(on_from_text(Some("# c\nmax_steps_per_run = 10\nlog_v4_quick = on # yes\n")));
        assert!(validate_key(KEY, "on").is_ok() && validate_key(KEY, "off").is_ok() && validate_key(KEY, "1").is_err());
    }
}
