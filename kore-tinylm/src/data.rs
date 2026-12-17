//! Training text assembly and the deterministic train/val split.
//!
//! Sources (fixed, local only): `<repo>/README.md`, `<repo>/GUIDE.md`, `<repo>/docs/*.md`,
//! `<repo>/kore-self/src/**/*.rs`, and `<engine_docs>/**/*.md`. Files are read in sorted path
//! order; e-mail addresses are replaced with `<email>`. Each file is cut into ~16 KiB blocks at
//! line boundaries; every 20th block (global index % 20 == 19) is validation (5%).

use std::path::{Path, PathBuf};

pub const BLOCK: usize = 16 * 1024;

fn walk(dir: &Path, ext: &str, recursive: bool, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if recursive {
                walk(&p, ext, recursive, out);
            }
        } else if p.extension().and_then(|x| x.to_str()) == Some(ext) {
            out.push(p);
        }
    }
}

pub fn source_files(repo: &Path, engine_docs: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for f in ["README.md", "GUIDE.md"] {
        let p = repo.join(f);
        if p.is_file() {
            v.push(p);
        }
    }
    walk(&repo.join("docs"), "md", false, &mut v);
    walk(&repo.join("kore-self").join("src"), "rs", true, &mut v);
    walk(engine_docs, "md", true, &mut v);
    v.sort();
    v.dedup();
    v
}

/// Replace e-mail addresses (word@word.tld) with `<email>`.
pub fn scrub_emails(s: &str) -> String {
    let b = s.as_bytes();
    let is_local = |c: u8| c.is_ascii_alphanumeric() || b"._%+-".contains(&c);
    let is_dom = |c: u8| c.is_ascii_alphanumeric() || b".-".contains(&c);
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'@' {
            let mut st = i;
            while st > last && is_local(b[st - 1]) {
                st -= 1;
            }
            let mut en = i + 1;
            while en < b.len() && is_dom(b[en]) {
                en += 1;
            }
            while en > i + 1 && b[en - 1] == b'.' {
                en -= 1;
            }
            let dom = &s[i + 1..en];
            if st < i && dom.contains('.') && !dom.starts_with('.') && dom.rsplit('.').next().is_some_and(|t| t.len() >= 2 && t.bytes().all(|c| c.is_ascii_alphabetic())) {
                out.push_str(&s[last..st]);
                out.push_str("<email>");
                last = en;
                i = en;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&s[last..]);
    out
}

pub struct Corpus {
    /// (text, is_last_block_of_file)
    pub train: Vec<(String, bool)>,
    pub val: Vec<(String, bool)>,
    pub n_files: usize,
    pub bytes: usize,
}

pub fn build(files: &[PathBuf]) -> Corpus {
    let mut train = Vec::new();
    let mut val = Vec::new();
    let mut gi = 0usize;
    let mut bytes = 0usize;
    let mut n_files = 0;
    for f in files {
        let Ok(raw) = std::fs::read(f) else { continue };
        let text = scrub_emails(&String::from_utf8_lossy(&raw).replace("\r\n", "\n"));
        if text.trim().is_empty() {
            continue;
        }
        n_files += 1;
        bytes += text.len();
        let mut start = 0;
        while start < text.len() {
            let mut end = (start + BLOCK).min(text.len());
            if end < text.len() {
                if let Some(nl) = text[start..end].rfind('\n') {
                    if nl > 0 {
                        end = start + nl + 1;
                    }
                }
                while !text.is_char_boundary(end) {
                    end += 1;
                }
            }
            let last = end >= text.len();
            let blk = (text[start..end].to_string(), last);
            if gi % 20 == 19 {
                val.push(blk);
            } else {
                train.push(blk);
            }
            gi += 1;
            start = end;
        }
    }
    Corpus { train, val, n_files, bytes }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_emails_only() {
        assert_eq!(scrub_emails("mail a.b-c@x-y.example.com now"), "mail <email> now");
        assert_eq!(scrub_emails("x @ y, foo@bar, #[derive] a@b.c1"), "x @ y, foo@bar, #[derive] a@b.c1");
        assert_eq!(scrub_emails("<a@b.io>."), "<<email>>.");
    }
}
