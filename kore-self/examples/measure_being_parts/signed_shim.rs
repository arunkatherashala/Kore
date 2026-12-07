//! Stand-in for `src/signed.rs` inside the measurement examples (they include the real `thinker_cmd.rs`).
//! Fail closed: with KORE_SELF_SIGN_KEY set, the examples refuse the hand-edited files (no signature check here).

pub fn check(_owner: &str, name: &str, _bytes: &[u8]) -> Result<(), String> {
    if std::env::var("KORE_SELF_SIGN_KEY").map_or(false, |v| !v.trim().is_empty()) {
        return Err(format!("signature: {name} cannot be checked in this example (KORE_SELF_SIGN_KEY is set): refused"));
    }
    Ok(())
}
