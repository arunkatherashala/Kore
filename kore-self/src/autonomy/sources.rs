//! L2.6 source refresh: `source_checkouts` (hand-edited, reserved name, one local git checkout per line) is read
//! on each tick. HEAD is read directly from the `.git` files (HEAD, loose ref, packed-refs; linked worktrees via
//! `commondir`): no network, no git process. A changed HEAD makes the checkout's `docs` folder a set of watched
//! sources, so the existing loop ingest re-ingests the files whose content changed.

use std::path::{Path, PathBuf};

pub const FILE: &str = "source_checkouts";
const MAX_CHECKOUTS: usize = 16;
const MAX_DOCS: usize = 64;

#[derive(Debug, Clone)]
pub struct Checkout {
    pub name: String,
    pub path: PathBuf,
}

pub fn checkouts(owner: &str) -> Vec<Checkout> {
    let Ok(t) = std::fs::read_to_string(crate::safety::owner_dir(owner).join(FILE)) else { return vec![] };
    t.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim().trim_matches('"'))
        .filter(|l| !l.is_empty())
        .filter_map(|l| Path::new(l).canonicalize().ok())
        .filter(|p| p.is_dir())
        .take(MAX_CHECKOUTS)
        .map(|p| Checkout { name: p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "checkout".into()), path: p })
        .collect()
}

fn git_dir(path: &Path) -> Option<PathBuf> {
    let g = path.join(".git");
    if g.is_dir() {
        return Some(g);
    }
    let t = std::fs::read_to_string(&g).ok()?;
    let d = t.trim().strip_prefix("gitdir:")?.trim();
    let p = Path::new(d);
    Some(if p.is_absolute() { p.to_path_buf() } else { path.join(p) })
}

fn is_sha(s: &str) -> bool {
    s.len() >= 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Current commit of the checkout (or the symbolic ref text when it cannot be resolved), None if not a checkout.
pub fn read_head(path: &Path) -> Option<String> {
    let gd = git_dir(path)?;
    let head = std::fs::read_to_string(gd.join("HEAD")).ok()?;
    let head = head.trim();
    let Some(r) = head.strip_prefix("ref:").map(str::trim) else { return Some(head.to_string()) };
    let common = std::fs::read_to_string(gd.join("commondir")).ok().map(|c| {
        let c = c.trim();
        if Path::new(c).is_absolute() { PathBuf::from(c) } else { gd.join(c) }
    });
    for d in std::iter::once(&gd).chain(common.as_ref()) {
        if let Ok(s) = std::fs::read_to_string(d.join(r)) {
            if is_sha(s.trim()) {
                return Some(s.trim().to_string());
            }
        }
        if let Ok(p) = std::fs::read_to_string(d.join("packed-refs")) {
            if let Some(l) = p.lines().find(|l| l.trim_end().ends_with(&format!(" {r}"))) {
                if let Some(sha) = l.split_whitespace().next().filter(|s| is_sha(s)) {
                    return Some(sha.to_string());
                }
            }
        }
    }
    Some(format!("ref:{r}"))
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut es: Vec<_> = rd.flatten().collect();
    es.sort_by_key(|e| e.file_name());
    for e in es {
        if out.len() >= MAX_DOCS {
            return;
        }
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&p, out),
            Ok(t) if t.is_file() && p.extension().map_or(false, |x| x == "md" || x == "txt") => out.push(p),
            _ => {}
        }
    }
}

/// Doc files (`*.md`, `*.txt`, at most 64) under `<checkout>/docs`.
pub fn docs(c: &Checkout) -> Vec<PathBuf> {
    let mut v = Vec::new();
    walk(&c.path.join("docs"), &mut v);
    v
}

/// Canonical docs folders of all configured checkouts: extra allowed roots for `daily::resolve_source`.
pub fn docs_roots(owner: &str) -> Vec<PathBuf> {
    checkouts(owner).iter().filter_map(|c| c.path.join("docs").canonicalize().ok()).filter(|p| p.is_dir()).collect()
}
