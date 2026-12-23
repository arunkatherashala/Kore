//! The one fixed, human-written harness of the ARU code writer (docs/ARU_WRITER.md): loads every
//! file in `kore-self/tests/generated/` and checks each regression case against the brain's real
//! fact resolver. A file not named `<name>_aru.<ext>`, an unreadable table or a failing case fails.

use crate::aru_failures::{self, Subjects};
use crate::aru_writer;
use std::path::Path;

/// Check every `_aru` file of a folder against the real subjects but a given fact resolver.
pub fn run_dir(dir: &Path, subject: &dyn Fn(&[aru_writer::Obs]) -> Option<String>) -> Result<(usize, usize), Vec<String>> {
    run_dir_with(dir, &Subjects { fact: subject, ..aru_failures::real() })
}

/// Check every `_aru` file of a folder; returns (files, cases) checked.
pub fn run_dir_with(dir: &Path, subjects: &Subjects) -> Result<(usize, usize), Vec<String>> {
    let mut errs = Vec::new();
    let (mut files, mut cases) = (0, 0);
    let Ok(rd) = std::fs::read_dir(dir) else { return Ok((0, 0)) };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
        if !stem.ends_with("_aru") {
            errs.push(format!("{name}: generated files must be named <name>_aru.<ext>"));
            continue;
        }
        files += 1;
        if !name.ends_with(".kore") {
            errs.push(format!("{name}: only _aru.kore tables are run by this harness"));
            continue;
        }
        match aru_writer::read_table(&e.path()) {
            Err(x) => errs.push(x),
            Ok(cs) => {
                for c in &cs {
                    cases += 1;
                    if let Err(x) = aru_failures::check(c, subjects) {
                        errs.push(format!("{name}: {x}"));
                    }
                }
            }
        }
    }
    if errs.is_empty() { Ok((files, cases)) } else { Err(errs) }
}

#[test]
fn generated_aru_regression_cases_pass() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("generated");
    let r = run_dir(&dir, &aru_writer::resolve);
    assert!(r.is_ok(), "{r:?}");
}
