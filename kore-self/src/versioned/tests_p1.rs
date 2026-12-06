//! P1 (docs/live_design.md): a power cut at every byte of every commit.
//! The idea comes from the owner's Ghost VM capsule: after a power loss the work goes on from the
//! last complete checkpoint. Here the checkpoint is the versioned log. All files live in temp dirs.

use super::*;
use std::collections::BTreeMap;

type Files = BTreeMap<PathBuf, Vec<u8>>;

const OWNER: &str = "tester";

fn ts(i: usize) -> String {
    format!("2026-03-01T10:{i:02}:00Z")
}

fn clock(i: usize) -> impl Fn() -> String + Send + 'static {
    let t = ts(i);
    move || t.clone()
}

fn ev(occurred: &str, text: &str) -> NewEvent {
    NewEvent { source: "p1".into(), occurred_at: occurred.into(), kind: "note".into(), text: text.into(), tags: vec!["p1".into()], redacted: false }
}

fn rev(key: &str, stance: &str, causes: Vec<String>) -> NewRevision {
    NewRevision {
        entity_type: "belief".into(), key: key.into(), stance: stance.into(), confidence: 0.7, rationale: format!("because {stance}"),
        supersedes: None, valid_from: "2025-06-01".into(), author: "rule:p1".into(), caused_by: causes,
    }
}

fn read_all(root: &Path) -> Files {
    fn walk(root: &Path, d: &Path, out: &mut Files) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(p.strip_prefix(root).unwrap().to_path_buf(), fs::read(&p).unwrap());
            }
        }
    }
    let mut out = Files::new();
    walk(root, root, &mut out);
    out
}

fn write_all(root: &Path, files: &Files) {
    for (rel, b) in files {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b).unwrap();
    }
}

fn open(root: &Path, i: usize, fmt: LogFormat) -> Result<VersionedLog, LogError> {
    let mut l = VersionedLog::open_or_create_with_format(root, OWNER, clock(i), fmt)?;
    if fmt == LogFormat::V4 {
        // small enough that commit 3 (200 events) builds and lists a dictionary object
        l.set_dict_policy(v4log::DictPolicy { train_events: 30, max_bytes: 4096, check_events: 0, check_min_text: 0, min_gain_pct: 5 });
    }
    Ok(l)
}

/// The batches of commits 1..=6. Revisions cite events of earlier commits.
fn batches(log: &mut VersionedLog, out: &mut Vec<Batch>, snaps: &mut Vec<Files>, contents: &mut Vec<String>, root: &Path) {
    let mut push = |log: &mut VersionedLog, b: Batch, out: &mut Vec<Batch>| -> CommitInfo {
        let i = out.len() + 1;
        log.set_clock(clock(i));
        let info = log.commit_batch(b.clone()).unwrap();
        out.push(b);
        snaps.push(read_all(root));
        contents.push(log.open_latest().content_hash());
        info
    };
    let a = push(log, Batch { events: vec![ev("2025-01-01", "alpha"), ev("2025-01-02", "beta")], ..Default::default() }, out);
    push(log, Batch { revisions: vec![rev("k", "x", vec![a.event_ids[0].clone()])], ..Default::default() }, out);
    let many: Vec<NewEvent> = (0..200).map(|n| ev("2025-02-01", &format!("reading {n} temp {} unit c", n % 37))).collect();
    let m = push(log, Batch { events: many, ..Default::default() }, out);
    push(log, Batch { revisions: vec![rev("k", "y", vec![m.event_ids[5].clone(), a.event_ids[1].clone()])], ..Default::default() }, out);
    push(log, Batch { events: vec![ev("2025-03-01", "gamma"), ev("2025-03-02", "delta"), ev("2025-03-03", "eps")], ..Default::default() }, out);
    let e = ev("2025-04-01", "zeta");
    push(log, Batch { events: vec![e], revisions: vec![rev("j", "z", vec![m.event_ids[9].clone()])], ..Default::default() }, out);
}

fn cut_points(n: usize) -> Vec<usize> {
    let mut v = vec![0, 1, n / 2, n.saturating_sub(1), n];
    v.sort();
    v.dedup();
    v.retain(|&x| x <= n);
    v
}

struct Counts {
    states: usize,
    opened: usize,
    verified: usize,
    identical: usize,
}

/// One crash state: `files` on disk, expected version `want` (None = genesis not complete).
fn check_state(fmt: LogFormat, i: usize, files: &Files, want: Option<u64>, snaps: &[Files], contents: &[String], batches: &[Batch], c: &mut Counts, what: &str) {
    c.states += 1;
    let dir = tempfile::tempdir().unwrap();
    write_all(dir.path(), files);
    let mut l = match open(dir.path(), i, fmt) {
        Ok(l) => l,
        Err(e) => panic!("{fmt:?} commit {i} {what}: open failed: {e:?}"),
    };
    // P1a
    let v = l.latest_version();
    let expect_v = want.unwrap_or(0);
    assert_eq!(v, expect_v, "{fmt:?} commit {i} {what}: version");
    assert_eq!(l.open_latest().content_hash(), contents[v as usize], "{fmt:?} commit {i} {what}: content");
    c.opened += 1;
    // P1b
    l.recover().unwrap();
    if let Err(e) = l.verify() {
        panic!("{fmt:?} commit {i} {what}: verify after recover: {e:?}");
    }
    c.verified += 1;
    // P1c
    if v < i as u64 {
        l.set_clock(clock(i));
        l.commit_batch(batches[i - 1].clone()).unwrap();
    }
    drop(l);
    let got = read_all(dir.path());
    if got != snaps[i] {
        let a: Vec<_> = got.keys().collect();
        let b: Vec<_> = snaps[i].keys().collect();
        let diff: Vec<_> = got.iter().filter(|(k, x)| snaps[i].get(*k) != Some(x)).map(|(k, _)| k.clone()).collect();
        panic!("{fmt:?} commit {i} {what}: not byte-identical after redo; files {a:?} vs {b:?}; differ {diff:?}");
    }
    c.identical += 1;
}

fn sweep(fmt: LogFormat, every_byte: bool) -> Counts {
    // the reference run, without a cut
    let rdir = tempfile::tempdir().unwrap();
    let mut snaps = vec![];
    let mut contents = vec![];
    let mut bs = vec![];
    let mut log = open(rdir.path(), 0, fmt).unwrap();
    snaps.push(read_all(rdir.path()));
    contents.push(log.open_latest().content_hash());
    batches(&mut log, &mut bs, &mut snaps, &mut contents, rdir.path());
    log.verify().unwrap();
    drop(log);

    let mut c = Counts { states: 0, opened: 0, verified: 0, identical: 0 };
    let empty = Files::new();
    for i in 0..snaps.len() {
        let before = if i == 0 { &empty } else { &snaps[i - 1] };
        let after = &snaps[i];
        let is_manifest = |p: &Path| p.file_name().and_then(|n| n.to_str()) == Some("MANIFEST");
        for (p, b) in after {
            if !is_manifest(p) {
                assert!(before.get(p).map_or(true, |x| x == b), "{fmt:?} commit {i}: an old file changed: {p:?}");
            }
        }
        let new: Vec<(&PathBuf, &Vec<u8>)> = after.iter().filter(|(p, _)| !before.contains_key(*p) && !is_manifest(p)).collect();
        let mpath = after.keys().find(|p| is_manifest(p)).expect("a MANIFEST").clone();
        let old_m = before.get(&mpath).cloned();
        let new_m = after[&mpath].clone();
        let prev = if i == 0 { None } else { Some(i as u64 - 1) };
        // 1. a new file as a temp file never renamed, the earlier ones renamed
        for k in 0..new.len() {
            let (p, b) = new[k];
            for cut in cut_points(b.len()) {
                let mut f = before.clone();
                for (q, x) in &new[..k] {
                    f.insert((*q).clone(), (*x).clone());
                }
                let mut tmp = p.clone().into_os_string();
                tmp.push(".tmp");
                f.insert(PathBuf::from(tmp), b[..cut].to_vec());
                check_state(fmt, i, &f, prev, &snaps, &contents, &bs, &mut c, &format!("tmp {p:?} cut {cut}"));
            }
        }
        // 2. all new files renamed, the MANIFEST record cut at every byte
        let mut base = before.clone();
        for (q, x) in &new {
            base.insert((*q).clone(), (*x).clone());
        }
        let journal = fmt != LogFormat::V1 && i > 0;
        if journal {
            let old = old_m.clone().unwrap();
            assert!(new_m.starts_with(&old), "{fmt:?} commit {i}: journal record is an append");
            let rec = &new_m[old.len()..];
            let cuts: Vec<usize> = if every_byte { (0..=rec.len()).collect() } else { cut_points(rec.len()) };
            for cut in cuts {
                let mut f = base.clone();
                let mut m = old.clone();
                m.extend_from_slice(&rec[..cut]);
                f.insert(mpath.clone(), m);
                let want = if cut == rec.len() { Some(i as u64) } else { prev };
                check_state(fmt, i, &f, want, &snaps, &contents, &bs, &mut c, &format!("record cut {cut}/{}", rec.len()));
            }
        } else {
            let mut tmp = mpath.clone().into_os_string();
            tmp.push(".tmp");
            let cuts: Vec<usize> = if every_byte { (0..=new_m.len()).collect() } else { cut_points(new_m.len()) };
            for cut in cuts {
                let mut f = base.clone();
                f.insert(PathBuf::from(&tmp), new_m[..cut].to_vec());
                check_state(fmt, i, &f, prev, &snaps, &contents, &bs, &mut c, &format!("MANIFEST.tmp cut {cut}/{}", new_m.len()));
            }
            let mut f = base.clone();
            f.insert(mpath.clone(), new_m.clone());
            check_state(fmt, i, &f, Some(i as u64), &snaps, &contents, &bs, &mut c, "complete");
        }
    }
    if fmt == LogFormat::V4 {
        assert!(snaps.last().unwrap().keys().any(|p| p.starts_with(v4log::DICT_DIR) || p.components().any(|c| c.as_os_str() == v4log::DICT_DIR)), "V4: a dictionary object was written");
    }
    eprintln!("P1 {fmt:?} every_byte={every_byte}: states={} opened={} verified={} identical={}", c.states, c.opened, c.verified, c.identical);
    c
}

/// Quick form in the normal suite: the cuts 0, 1, half, all-but-one and all of every record.
#[test]
fn p1_power_cut_quick_all_formats() {
    for fmt in [LogFormat::V1, LogFormat::V3, LogFormat::V4] {
        let c = sweep(fmt, false);
        assert!(c.states > 0 && c.identical == c.states);
    }
}

/// Full P1 (every byte; about 15 minutes): `cargo test --bin kore-self tests_p1 -- --ignored`.
#[test]
#[ignore]
fn p1_power_cut_at_every_byte_v1() {
    let c = sweep(LogFormat::V1, true);
    assert!(c.states > 0 && c.identical == c.states);
}

#[test]
#[ignore]
fn p1_power_cut_at_every_byte_v3_default() {
    assert_eq!(DEFAULT_FORMAT, LogFormat::V3);
    let c = sweep(LogFormat::V3, true);
    assert!(c.states > 0 && c.identical == c.states);
}

#[test]
#[ignore]
fn p1_power_cut_at_every_byte_v4_dictionary() {
    let c = sweep(LogFormat::V4, true);
    assert!(c.states > 0 && c.identical == c.states);
}
