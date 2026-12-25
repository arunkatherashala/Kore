//! Controller keys of the self loop tick (docs/DAILY_LOOP.md), validated by `Controller::parse`:
//!
//! ```text
//! loop_tick       = on   # may the daemon scheduler call self_loop_tick (default off)
//! loop_interval_s = 60   # seconds between ticks (10..=86400, default 60)
//! ```
//!
//! Fail closed: missing or invalid controller, or `loop_tick` absent / off = the scheduler does not run.

pub const KEY_ON: &str = "loop_tick";
pub const KEY_INTERVAL: &str = "loop_interval_s";
pub const MIN_INTERVAL: u64 = 10;
pub const MAX_INTERVAL: u64 = 86_400;
pub const DEFAULT_INTERVAL: u64 = 60;

/// L2 safe envelope keys (docs/L2_STREAM_A.md), read by `autonomy::envelope`: `autonomy = on|off`, `auto_approve_per_hour = N`.
pub const KEY_AUTONOMY: &str = "autonomy";
pub const KEY_AUTO_CAP: &str = "auto_approve_per_hour";
pub const MAX_AUTO_CAP: u32 = 1000;

/// docs/HARDENING.md: `encrypt_at_rest = on|off` (default off) and `mcp_action_per_hour = N` (default 20) for the MCP approval gate.
pub const KEY_ENC: &str = "encrypt_at_rest";
pub const KEY_MCP_CAP: &str = "mcp_action_per_hour";
pub const DEFAULT_MCP_CAP: u32 = 20;

pub fn is_key(k: &str) -> bool {
    k == KEY_ON || k == KEY_INTERVAL || k == KEY_AUTONOMY || k == KEY_AUTO_CAP || k == KEY_ENC || k == KEY_MCP_CAP
}

pub fn validate_key(k: &str, v: &str) -> Result<(), String> {
    if k == KEY_ENC {
        return if v == "on" || v == "off" { Ok(()) } else { Err(format!("'{k}' needs on or off")) };
    }
    if k == KEY_MCP_CAP {
        return match v.parse::<u32>() {
            Ok(n) if (1..=MAX_AUTO_CAP).contains(&n) => Ok(()),
            _ => Err(format!("'{k}' needs an integer 1..={MAX_AUTO_CAP}")),
        };
    }
    if k == KEY_AUTONOMY {
        return if v == "on" || v == "off" { Ok(()) } else { Err(format!("'{k}' needs on or off")) };
    }
    if k == KEY_AUTO_CAP {
        return match v.parse::<u32>() {
            Ok(n) if (1..=MAX_AUTO_CAP).contains(&n) => Ok(()),
            _ => Err(format!("'{k}' needs an integer 1..={MAX_AUTO_CAP}")),
        };
    }
    if k == KEY_ON {
        return match v {
            "on" | "off" => Ok(()),
            _ => Err(format!("'{k}' needs on or off")),
        };
    }
    match v.parse::<u64>() {
        Ok(n) if (MIN_INTERVAL..=MAX_INTERVAL).contains(&n) => Ok(()),
        _ => Err(format!("'{k}' needs an integer {MIN_INTERVAL}..={MAX_INTERVAL}")),
    }
}

fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().filter_map(|raw| raw.split('#').next()).filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim())
}

/// (scheduler on, interval seconds). Invalid controller = off.
pub fn from_text(text: Option<&str>) -> (bool, u64) {
    let Some(t) = text else { return (false, DEFAULT_INTERVAL) };
    if super::controller::Controller::parse(t).is_err() {
        return (false, DEFAULT_INTERVAL);
    }
    let on = value(t, KEY_ON) == Some("on");
    let iv = value(t, KEY_INTERVAL).and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_INTERVAL);
    (on, iv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_fail_closed() {
        assert_eq!(from_text(None), (false, 60));
        assert_eq!(from_text(Some("loop_tick = on\n")), (true, 60));
        assert_eq!(from_text(Some("loop_tick = on\nloop_interval_s = 15\n")), (true, 15));
        assert_eq!(from_text(Some("loop_tick = on\nloop_interval_s = 5\n")), (false, 60), "below minimum = invalid = off");
        assert_eq!(from_text(Some("loop_tick = yes\n")), (false, 60));
        assert_eq!(from_text(Some("loop_tick = off\n")), (false, 60));
    }
}
