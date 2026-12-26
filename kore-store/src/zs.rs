//! The one place that knows whether zstd is compiled in (cargo feature `zstd`, default off).
//!
//! Without the feature kore-store never writes a zstd block (every writer leaves zstd out of its
//! candidates) and a file that holds one is refused with [`MISSING`], never misread.

pub const AVAILABLE: bool = cfg!(feature = "zstd");

/// The error text of every refusal.
pub const MISSING: &str =
    "this file uses zstd compression, but this build of kore-store has no zstd support \
     (rebuild with the `zstd` cargo feature; Python: pip install kore-fileformat[zstd])";

/// Level-`lvl` zstd frame of `raw` (one frame, the content size recorded). Callers check
/// [`AVAILABLE`] first; without the feature this panics.
#[cfg(feature = "zstd")]
pub fn compress(raw: &[u8], lvl: i32) -> Vec<u8> { zstd::bulk::compress(raw, lvl).expect("zstd in-memory compress") }
#[cfg(not(feature = "zstd"))]
pub fn compress(_raw: &[u8], _lvl: i32) -> Vec<u8> { panic!("{MISSING}") }

/// `out.extend(compress(raw, lvl))` without the intermediate buffer.
#[cfg(feature = "zstd")]
pub fn compress_onto(out: &mut Vec<u8>, raw: &[u8], lvl: i32) {
    let at = out.len();
    out.reserve(zstd::zstd_safe::compress_bound(raw.len()));
    let mut to = std::io::Cursor::new(std::mem::take(out));
    to.set_position(at as u64);
    zstd::bulk::Compressor::new(lvl).and_then(|mut c| c.compress_to_buffer(raw, &mut to)).expect("zstd in-memory compress");
    *out = to.into_inner();
}
#[cfg(not(feature = "zstd"))]
pub fn compress_onto(_out: &mut Vec<u8>, _raw: &[u8], _lvl: i32) { panic!("{MISSING}") }

/// Decode one frame whose decoded size is `raw_len`.
#[cfg(feature = "zstd")]
pub fn decompress(body: &[u8], raw_len: usize) -> Result<Vec<u8>, String> {
    const LARGE: usize = 32 << 20; // below that, waiting for other threads can cost more than the faults
    // the frame says the same size and it is a plausible one: safe to touch that much memory
    let known = raw_len >= LARGE && raw_len / 256 <= body.len()
        && zstd::zstd_safe::get_frame_content_size(body).ok().flatten() == Some(raw_len as u64);
    if !known { return zstd::bulk::decompress(body, raw_len).map_err(|e| format!("ZSTD: {e}")); }
    // Page faults of a fresh large buffer cost about as much as copying it; take them on all threads first.
    use rayon::prelude::*;
    let mut out: Vec<u8> = Vec::with_capacity(raw_len);
    out.spare_capacity_mut()[..raw_len].par_chunks_mut(1 << 18).for_each(|c| for p in c.iter_mut().step_by(4096) { p.write(0); });
    zstd::bulk::Decompressor::new().and_then(|mut d| d.decompress_to_buffer(body, &mut out)).map_err(|e| format!("ZSTD: {e}"))?;
    Ok(out)
}
#[cfg(not(feature = "zstd"))]
pub fn decompress(_body: &[u8], _raw_len: usize) -> Result<Vec<u8>, String> { Err(MISSING.to_string()) }

/// Size score used to rank candidates: the zstd size plus a margin, or `raw.len() + margin` when
/// zstd is not compiled in (so a zstd stage can never win).
pub fn score_len(raw: &[u8], lvl: i32) -> usize {
    #[cfg(feature = "zstd")] { zstd::bulk::compress(raw, lvl).expect("zstd").len() }
    #[cfg(not(feature = "zstd"))] { let _ = lvl; raw.len() }
}

/// Refuse an explicit request for a zstd stage when zstd is not compiled in.
pub fn require() -> Result<(), kore_core::KoreError> {
    if AVAILABLE { Ok(()) } else {
        Err(kore_core::KoreError::InvalidArgument(
            "zstd compression was requested, but this build of kore-store has no zstd support (cargo feature `zstd`)".into()))
    }
}
