// persistence.rs — Atomic, crash-safe disk persistence.
// Saves to ~/.kore-self/<owner>/memories.kore using native KORE storage.
// Atomic write: write to .tmp → rename (never corrupts on crash)

use std::fs;
use std::path::PathBuf;
use serde::{Serialize, Deserialize};

use crate::Memory;
use crate::identity::IdentityModel;
use crate::consciousness::ConsciousnessState;
use crate::dream::DreamEngine;
use crate::shadow::ShadowObserver;
use crate::predictive::PredictiveEngine;
use crate::social::VoiceEngine;
use crate::mortality::MortalityEngine;
use crate::evolution::EvolutionEngine;
use crate::broadcast::BroadcastEngine;
use crate::assistant::AssistantEngine;
use crate::becoming::{NeedEngine, TemporalSelf, Story, BecomingEngine};

pub const SAVE_VERSION: u32 = 9;  // bumped: KORE-BECOMING layer added

#[derive(Serialize, Deserialize)]
struct SaveFile {
    version:       u32,
    saved_at:      String,
    owner:         String,
    memories:      Vec<Memory>,
    identity:      IdentityModel,
    consciousness: ConsciousnessState,
    #[serde(default)]
    dream:         DreamEngine,
    #[serde(default)]
    shadow:        ShadowObserver,
    #[serde(default)]
    predictive:    PredictiveEngine,
    #[serde(default)]
    social:        VoiceEngine,
    #[serde(default)]
    mortality:     MortalityEngine,
    #[serde(default)]
    evolution:     EvolutionEngine,
    #[serde(default)]
    broadcast:     BroadcastEngine,
    #[serde(default)]
    assistant:     AssistantEngine,
    next_id:       u64,
    // ── KORE-BECOMING layer (persisted since v9) ──────────────
    #[serde(default)]
    needs:         Option<NeedEngine>,
    #[serde(default)]
    temporal_self: Option<TemporalSelf>,
    #[serde(default)]
    story:         Option<Story>,
    #[serde(default)]
    becoming:      Option<BecomingEngine>,
}

/// Full path to the save file for this owner.
pub fn data_path(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("memories.kore")
}

fn legacy_data_path(owner: &str) -> PathBuf {
    crate::safety::owner_dir(owner).join("memories.kore.json")
}

/// Save full state atomically.
pub fn save(
    owner:         &str,
    memories:      &[Memory],
    identity:      &IdentityModel,
    consciousness: &ConsciousnessState,
    dream:         &DreamEngine,
    shadow:        &ShadowObserver,
    predictive:    &PredictiveEngine,
    social:        &VoiceEngine,
    mortality:     &MortalityEngine,
    evolution:     &EvolutionEngine,
    broadcast:     &BroadcastEngine,
    assistant:     &AssistantEngine,
    next_id:       u64,
) -> std::io::Result<()> {
    let path = data_path(owner);
    let parent = path.parent().expect("path has parent");
    fs::create_dir_all(parent)?;

    let sf = SaveFile {
        version:       SAVE_VERSION,
        saved_at:      crate::now(),
        owner:         owner.to_string(),
        memories:      memories.to_vec(),
        identity:      identity.clone(),
        consciousness: consciousness.clone(),
        dream:         dream.clone(),
        shadow:        shadow.clone(),
        predictive:    predictive.clone(),
        social:        social.clone(),
        mortality:     mortality.clone(),
        evolution:     evolution.clone(),
        broadcast:     broadcast.clone(),
        assistant:     assistant.clone(),
        next_id,
        needs:         None,
        temporal_self: None,
        story:         None,
        becoming:      None,
    };

    let json = serde_json::to_string_pretty(&sf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::aru_store::write_payload(&path, &json)
}

pub type Loaded = (Vec<Memory>, IdentityModel, ConsciousnessState, DreamEngine, ShadowObserver, PredictiveEngine, VoiceEngine, MortalityEngine, EvolutionEngine, BroadcastEngine, AssistantEngine, u64);

/// Parse a save payload: Err if it does not parse; a newer `version` that parses is returned with
/// `newer = true` (docs/MEMORY_SAFETY.md rule 3).
fn parse_save(payload: &str) -> Result<(SaveFile, bool), String> {
    let sf: SaveFile = serde_json::from_str(payload).map_err(|e| format!("save file does not parse: {e}"))?;
    let newer = sf.version > SAVE_VERSION;
    Ok((sf, newer))
}

fn read_save_kore(path: &std::path::Path) -> Result<Option<(SaveFile, bool)>, String> {
    let payload = crate::aru_store::read_payload(path).map_err(|e| format!("KORE read failed: {e}"))?
        .ok_or_else(|| "no payload column".to_string())?;
    parse_save(&payload).map(Some)
}

/// Load full state from disk (docs/MEMORY_SAFETY.md): `Ok(None)` when there is no save file;
/// `Err` when one exists but cannot be loaded — it has then been renamed to `.corrupt-*` and the
/// path is read-only, so nothing overwrites it.
pub fn load(owner: &str) -> Result<Option<Loaded>, String> {
    let path = data_path(owner);
    let mut got = crate::memory_safety::guarded_load(&path, read_save_kore)?;
    let mut src = path.clone();
    if got.is_none() {
        let legacy = legacy_data_path(owner);
        got = crate::memory_safety::guarded_load(&legacy, |p| {
            let t = fs::read_to_string(p).map_err(|e| format!("read failed: {e}"))?;
            parse_save(&t).map(Some)
        })?;
        src = legacy;
    }
    let Some((sf, newer)) = got else { return Ok(None) };
    if newer {
        let why = format!("save format version {} is newer than this build's {SAVE_VERSION}", sf.version);
        crate::memory_safety::set_read_only(&path, &why);
        crate::memory_safety::log_event(&src, "newer-version-read-only", &why, None);
    }
    Ok(Some((sf.memories, sf.identity, sf.consciousness, sf.dream, sf.shadow, sf.predictive, sf.social, sf.mortality, sf.evolution, sf.broadcast, sf.assistant, sf.next_id)))
}

/// Save the KORE-BECOMING layer separately (called from heartbeat + tool calls)
pub fn save_becoming(
    owner:        &str,
    needs:        &NeedEngine,
    temporal:     &TemporalSelf,
    story:        &Story,
    becoming:     &BecomingEngine,
) -> std::io::Result<()> {
    let path = data_path(owner).with_file_name("becoming.kore");
    let json = serde_json::to_string_pretty(&serde_json::json!({
        "needs":        needs,
        "temporal_self": temporal,
        "story":        story,
        "becoming":     becoming,
        "saved_at":     crate::now(),
    })).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::aru_store::write_payload(&path, &json)
}

/// Load KORE-BECOMING layer from disk (returns None if not saved yet)
pub fn load_becoming(owner: &str) -> Result<Option<(NeedEngine, TemporalSelf, Story, BecomingEngine)>, String> {
    let path = data_path(owner).with_file_name("becoming.kore");
    crate::memory_safety::guarded_load(&path, |p| {
        let payload = crate::aru_store::read_payload(p).map_err(|e| format!("KORE read failed: {e}"))?
            .ok_or_else(|| "no payload column".to_string())?;
        let v: serde_json::Value = serde_json::from_str(&payload).map_err(|e| format!("does not parse: {e}"))?;
        let f = |k: &str| format!("field {k} missing or invalid");
        let needs:    NeedEngine    = serde_json::from_value(v["needs"].clone()).map_err(|_| f("needs"))?;
        let temporal: TemporalSelf  = serde_json::from_value(v["temporal_self"].clone()).map_err(|_| f("temporal_self"))?;
        let story:    Story         = serde_json::from_value(v["story"].clone()).map_err(|_| f("story"))?;
        let becoming: BecomingEngine= serde_json::from_value(v["becoming"].clone()).map_err(|_| f("becoming"))?;
        Ok(Some((needs, temporal, story, becoming)))
    })
}

/// Disk usage stats.
pub fn disk_stats(owner: &str) -> serde_json::Value {
    let path = data_path(owner);
    let sz   = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    serde_json::json!({
        "path":       path.to_string_lossy(),
        "size_bytes": sz,
        "size_kb":    sz / 1024,
        "exists":     path.exists(),
    })
}
