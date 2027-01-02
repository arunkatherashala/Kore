//! Evidence records through the C ABI (docs/DIRECTION.md P1): the loaders record each table's source
//! (kore_sql::evidence::TableSource), and `kore_evidence_replay` re-runs a stored record against exactly its
//! recorded inputs (same files, same Iceberg snapshot; file lists and table content hashes are checked) and
//! returns the new result hash.
use super::*;
use kore_sql::evidence::{self, EvidenceRecord, FileEvidence, TableSource};

fn files_of(r: &kore_coord::scan::PrefixScanReport) -> Vec<FileEvidence> {
    r.files
        .iter()
        .map(|f| FileEvidence {
            key: f.key.clone(),
            size: f.size,
            row_groups: f.row_groups as u64,
            row_groups_read: f.row_groups_read as u64,
            rows_read: f.rows_read as u64,
            rows_out: f.rows_out as u64,
        })
        .collect()
}

fn one_file(path: &str, rows: usize) -> FileEvidence {
    FileEvidence {
        key: path.to_string(),
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        rows_read: rows as u64,
        rows_out: rows as u64,
        ..Default::default()
    }
}

/// Register `block` as `t` with a single-file source.
pub(crate) fn register_file(
    ctx: &mut KqlContext,
    t: &str,
    kind: &str,
    path: &str,
    block: DataBlock,
    options: Vec<(String, String)>,
) {
    let n = block.num_rows;
    ctx.register(t, block);
    let mut src = TableSource::new(kind, path);
    src.options = options;
    src.rows_read = n as u64;
    src.files.push(one_file(path, n));
    ctx.set_table_source(t, src);
}

pub(crate) struct PrefixArgs<'a> {
    pub url: &'a str,
    pub columns: Option<Vec<String>>,
    pub filter: Option<String>,
    pub threads: usize,
    pub prune: bool,
    pub tail_guess: u64,
    pub cache_dir: Option<&'a str>,
    pub flags: i32,
}

/// kore_session_load_parquet_prefix_ex without the C types: scan, register, record the source.
pub(crate) fn load_prefix(
    ctx: &mut KqlContext,
    t: &str,
    a: &PrefixArgs,
) -> Result<kore_coord::scan::PrefixScanReport, String> {
    let opts = kore_coord::scan::PrefixScan {
        columns: a.columns.clone(),
        filter: a.filter.clone(),
        threads: a.threads,
        prune: a.prune,
        tail_guess: a.tail_guess,
        // one sub-directory per bucket, so two buckets with the same key never share a copy
        cache_dir: a
            .cache_dir
            .filter(|d| !d.trim().is_empty())
            .map(|d| std::path::Path::new(d).join(cache_subdir(a.url))),
        hive_partitions: a.flags & 1 != 0,
        probe: a.flags & 2 == 0,
        ..Default::default()
    };
    let urls: Vec<&str> = a.url.lines().map(str::trim).filter(|x| !x.is_empty()).collect();
    let (store, prefixes) = prefix_stores(&urls)?;
    let (block, r) = kore_coord::scan::scan_parquet_prefixes(store, &prefixes, &opts).map_err(|e| format!("{e}"))?;
    ctx.register(t, block);
    let mut src = TableSource::new("parquet_prefix", a.url);
    src.options = vec![
        ("columns".into(), a.columns.as_ref().map(|c| c.join(",")).unwrap_or_default()),
        ("filter".into(), a.filter.clone().unwrap_or_default()),
        ("prune".into(), if a.prune { "1" } else { "0" }.into()),
        ("flags".into(), a.flags.to_string()),
    ];
    src.files = files_of(&r);
    src.rows_read = r.rows_read as u64;
    ctx.set_table_source(t, src);
    Ok(r)
}

pub(crate) struct IcebergArgs<'a> {
    pub location: &'a str,
    pub snapshot_id: i64,
    pub as_of_ms: i64,
    pub columns: Option<Vec<String>>,
    pub filter: Option<String>,
    pub threads: usize,
    pub prune: bool,
    pub flags: i32,
}

/// kore_session_load_iceberg without the C types: (metadata key, report).
pub(crate) fn load_iceberg(
    ctx: &mut KqlContext,
    t: &str,
    a: &IcebergArgs,
) -> Result<(String, kore_coord::iceberg::IcebergReport), String> {
    let (store, key, key_of, scope) = iceberg_store(a.location)?;
    let meta_key = if key.ends_with(".metadata.json") {
        key
    } else {
        kore_iceberg::table::latest_metadata_key(store.as_ref(), &key).map_err(|e| format!("{e}"))?
    };
    let def = kore_coord::iceberg::IcebergScan::default();
    let opts = kore_coord::iceberg::IcebergScan {
        snapshot: if a.snapshot_id != 0 {
            kore_iceberg::table::SnapshotSel::Id(a.snapshot_id)
        } else if a.as_of_ms > 0 {
            kore_iceberg::table::SnapshotSel::AsOfMs(a.as_of_ms)
        } else {
            kore_iceberg::table::SnapshotSel::Current
        },
        columns: a.columns.clone(),
        filter: a.filter.clone(),
        threads: a.threads,
        prune: a.prune,
        probe: a.flags & 2 == 0,
        tail_guess: def.tail_guess,
        cache_scope: Some(scope.clone()),
    };
    let (block, r) =
        kore_coord::iceberg::scan_iceberg(store, &meta_key, &*key_of, &opts).map_err(|e| format!("{e}"))?;
    ctx.register(t, block);
    let location = if scope.ends_with('/') { format!("{scope}{meta_key}") } else { format!("{scope}/{meta_key}") };
    let mut src = TableSource::new("iceberg", &location);
    src.snapshot_id = r.snapshot_id;
    src.options = vec![
        ("columns".into(), a.columns.as_ref().map(|c| c.join(",")).unwrap_or_default()),
        ("filter".into(), a.filter.clone().unwrap_or_default()),
        ("prune".into(), if a.prune { "1" } else { "0" }.into()),
        ("flags".into(), a.flags.to_string()),
    ];
    src.files = files_of(&r.scan);
    src.delete_files = r.delete_files.clone();
    src.deleted_positions = r.deleted_positions as u64;
    src.rows_read = r.scan.rows_read as u64;
    ctx.set_table_source(t, src);
    Ok((meta_key, r))
}

fn opt_cols(s: &TableSource) -> Option<Vec<String>> {
    s.option("columns")
        .map(|c| c.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>())
        .filter(|v| !v.is_empty())
}
fn opt_filter(s: &TableSource) -> Option<String> {
    s.option("filter").map(str::to_string).filter(|f| !f.trim().is_empty())
}
fn opt_flags(s: &TableSource) -> i32 {
    s.option("flags").and_then(|f| f.parse().ok()).unwrap_or(0)
}

/// Re-run `rec` in a fresh context loaded from the recorded sources only. Returns the new result hash.
pub fn replay_evidence(rec: &EvidenceRecord) -> Result<String, String> {
    // a changed v2 record is not replayed. With KORE_EVIDENCE_KEY set the record must carry a matching MAC, so an
    // unsigned or v1 record is refused; without a key a v1 record replays (the caller sees "record_version": 1).
    rec.verify(evidence::env_key().as_deref()).map_err(|e| format!("{e}"))?;
    let mut ctx = KqlContext::new();
    for part in rec.dialect.split(';') {
        match part {
            "dquote=string" => ctx.set_dquote_strings(true),
            "sf=on" => ctx.set_sf_dialect(true),
            _ => {}
        }
    }
    for inp in &rec.inputs {
        let (t, s) = (inp.table.as_str(), &inp.source);
        let loc = s.location.as_str();
        match s.kind.as_str() {
            "csv" => load_csv_into(&mut ctx, t, loc)?,
            "csv_rfc" => {
                let strict = s.option("strict") == Some("1");
                let (b, _) =
                    kore_io::CsvReader::new(loc).strict(strict).read_with_report().map_err(|e| format!("{e}"))?;
                ctx.register(t, b);
            }
            "parquet_file" => {
                let b = kore_parquet::ParquetReader::new(loc).read().map_err(|e| format!("{e}"))?;
                ctx.register(t, b);
            }
            "kore_file" => {
                let b = kore_io::KoreReader::read_file(std::path::Path::new(loc)).map_err(|e| format!("{e}"))?;
                ctx.register(t, b);
            }
            "kore_store_file" => ctx.load_from_kore(t, loc).map_err(|e| format!("{e}"))?,
            "parquet_prefix" => {
                let def = kore_coord::scan::PrefixScan::default();
                load_prefix(
                    &mut ctx,
                    t,
                    &PrefixArgs {
                        url: loc,
                        columns: opt_cols(s),
                        filter: opt_filter(s),
                        threads: def.threads,
                        prune: s.option("prune") != Some("0"),
                        tail_guess: def.tail_guess,
                        cache_dir: None,
                        flags: opt_flags(s),
                    },
                )?;
            }
            "iceberg" => {
                let snap = s.snapshot_id.ok_or_else(|| format!("input {t}: the record has no snapshot id"))?;
                load_iceberg(
                    &mut ctx,
                    t,
                    &IcebergArgs {
                        location: loc,
                        snapshot_id: snap,
                        as_of_ms: 0,
                        columns: opt_cols(s),
                        filter: opt_filter(s),
                        threads: kore_coord::iceberg::IcebergScan::default().threads,
                        prune: s.option("prune") != Some("0"),
                        flags: opt_flags(s),
                    },
                )?;
            }
            other => {
                return Err(format!(
                    "input {t} has no replayable source (kind '{other}'); load it from a file to replay"
                ))
            }
        }
        // exactly the recorded inputs: same files (key and size), same delete files, same content
        if let Some(now) = ctx.table_source(t) {
            if matches!(s.kind.as_str(), "parquet_prefix" | "iceberg") {
                let ks = |v: &[FileEvidence]| v.iter().map(|f| (f.key.clone(), f.size)).collect::<Vec<_>>();
                if ks(&now.files) != ks(&s.files) {
                    return Err(format!(
                        "input {t}: files differ from the record ({} recorded, {} now)",
                        s.files.len(),
                        now.files.len()
                    ));
                }
                if now.delete_files != s.delete_files {
                    return Err(format!("input {t}: delete files differ from the record"));
                }
            }
        }
        let b = ctx.get(t).ok_or_else(|| format!("input {t} did not load"))?;
        let h = evidence::content_hash_for(rec.version, b);
        if h != inp.content_hash {
            return Err(format!("input {t}: content hash {h} differs from the recorded {}", inp.content_hash));
        }
    }
    let want: Vec<&str> = rec.switches.split(',').map(str::trim).filter(|x| !x.is_empty()).collect();
    for w in &want {
        if !kore_sql::testing::FAST_PATH_SWITCHES.iter().any(|(n, _)| n == w) {
            return Err(format!("recorded switch {w} cannot be set by replay"));
        }
    }
    // only this replay runs with the recorded switches, not other sessions of the process (docs/VERIFY_RACE.md)
    let run = || ctx.query(&rec.sql).map_err(|e| format!("{e}"));
    let b = if want.is_empty() { run()? } else { kore_sql::testing::run_with_switches(&want, run)?? };
    Ok(evidence::result_hash_for(rec.version, &b, rec.ordered))
}

/// Write the session's last evidence record as a `.kore` table. 0 on success, -1 on error (kore_last_error()).
#[no_mangle]
pub unsafe extern "C" fn kore_session_save_evidence(sess: *const KoreSession, path: *const c_char) -> c_int {
    let Some(p) = ptr_to_str(path) else {
        set_error("null pointer in kore_session_save_evidence");
        return -1;
    };
    if sess.is_null() {
        set_error("null session");
        return -1;
    }
    match (*sess).ctx.save_last_evidence(p) {
        Ok(()) => 0,
        Err(e) => {
            set_error(format!("{e}"));
            -1
        }
    }
}

/// Replay the evidence record stored in the `.kore` file `path` (written by `SET evidence_dir` or
/// kore_session_save_evidence) in a fresh session. Returns a JSON object (free with kore_free_string):
/// `{"recorded": hash, "replayed": hash, "same": bool, "inputs": n, "record_version": 1|2, "signed": bool}`; NULL on error (kore_last_error()),
/// e.g. when an input's files or content differ from the record.
#[no_mangle]
pub unsafe extern "C" fn kore_evidence_replay(path: *const c_char) -> *mut c_char {
    let Some(p) = ptr_to_str(path) else {
        set_error("null pointer in kore_evidence_replay");
        return std::ptr::null_mut();
    };
    let rec = match evidence::load(std::path::Path::new(p)) {
        Ok(r) => r,
        Err(e) => {
            set_error(format!("{e}"));
            return std::ptr::null_mut();
        }
    };
    match replay_evidence(&rec) {
        Ok(h) => {
            let json = serde_json::json!({"recorded": rec.result_hash, "replayed": h, "same": h == rec.result_hash, "inputs": rec.inputs.len(), "record_version": rec.version,
                "signed": rec.signature.starts_with("hmac-sha256:")}).to_string();
            CString::new(json).map(|c| c.into_raw()).unwrap_or(std::ptr::null_mut())
        }
        Err(e) => {
            set_error(e);
            std::ptr::null_mut()
        }
    }
}

#[cfg(test)]
#[path = "evidence_tests.rs"]
mod evidence_tests;
