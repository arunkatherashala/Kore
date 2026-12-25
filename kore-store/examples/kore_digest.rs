//! Print the conformance digest of each file, or the refusal: used by the Python cross tests (E8).
//!
//!   cargo run -p kore-store --example kore_digest -- FILE...
//!
//! Output per file: `== <path> <layout>` then the digest lines, or `== <path> ERROR <message>`.

fn main() {
    let mut failed = false;
    for path in std::env::args().skip(1) {
        let data = match std::fs::read(&path) { Ok(d) => d, Err(e) => { println!("== {path} ERROR {e}"); failed = true; continue } };
        let kind = kore_store::canonical::detect(&data).map(|k| k.name()).unwrap_or_else(|_| "?".into());
        match kore_store::canonical::read(&data) {
            Ok(b) => print!("== {path} {kind}\n{}", kore_store::canonical::digest::text(&b)),
            Err(e) => { println!("== {path} ERROR {}", e.to_string().replace('\n', " ")); failed = true; }
        }
    }
    std::process::exit(if failed { 1 } else { 0 });
}
