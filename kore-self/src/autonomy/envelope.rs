//! L2.7 safe envelope: controller keys `autonomy` (on|off) and `auto_approve_per_hour`.
//!
//! `autonomy = on` is required for the detectors, the outcome sweep and the source refresh (default off).
//! An explicit `autonomy = off`, or an invalid controller, also stops auto-approval at once.
//! `auto_approve_per_hour = N` caps actions approved by the policy (`by: policy:L2`) in the last hour.

use crate::actions;
use serde_json::Value;

use crate::being::loop_ctl::{KEY_AUTONOMY as KEY_ON, KEY_AUTO_CAP as KEY_CAP};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Env {
    /// None = key absent.
    pub on: Option<bool>,
    pub cap: Option<u32>,
}

fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().filter_map(|raw| raw.split('#').next()).filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| v.trim())
}

/// Missing controller = nothing set. An invalid controller fails closed (`on = Some(false)`).
pub fn from_text(text: Option<&str>) -> Env {
    let Some(t) = text else { return Env::default() };
    if crate::being::controller::Controller::parse(t).is_err() {
        return Env { on: Some(false), cap: None };
    }
    Env { on: value(t, KEY_ON).map(|v| v == "on"), cap: value(t, KEY_CAP).and_then(|v| v.parse().ok()) }
}

pub fn load(owner: &str) -> Env {
    from_text(crate::being_v2_tools::load_controller_text(owner).as_deref())
}

/// Detectors, sweep and source refresh run only on an explicit `autonomy = on`.
pub fn detectors_on(owner: &str) -> bool {
    load(owner).on == Some(true)
}

pub(crate) fn epoch(iso: &str) -> Option<i64> {
    let t = crate::versioned::normalize_ts(iso).ok()?;
    let n = |r: std::ops::Range<usize>| t[r].parse::<i64>().ok();
    Some(crate::learn::dates::days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?) * 86_400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

/// Actions approved by the policy within the last hour (from the `self_action` state events).
pub fn auto_approved_last_hour(owner: &str) -> usize {
    let Ok(events) = actions::open_events(owner) else { return 0 };
    let now = epoch(&crate::versioned::now_iso()).unwrap_or(0);
    events
        .values()
        .filter(|e| e.source == actions::SOURCE && e.tags.split(',').any(|t| t.trim() == "action_status:approved") && e.text.contains("\"by\":\"policy:L2\""))
        .filter(|e| epoch(&e.occurred_at).map_or(false, |t| now - t < 3600))
        .count()
}

/// The envelope check `actions::auto_approves` consults: false under `autonomy = off` or when the hourly cap is used up.
pub fn allow_auto(owner: &str) -> bool {
    let env = load(owner);
    if env.on == Some(false) {
        return false;
    }
    match env.cap {
        Some(n) => auto_approved_last_hour(owner) < n as usize,
        None => true,
    }
}

pub fn status(owner: &str) -> Value {
    let e = load(owner);
    serde_json::json!({ "autonomy": e.on, "auto_approve_per_hour": e.cap, "auto_approved_last_hour": auto_approved_last_hour(owner) })
}
