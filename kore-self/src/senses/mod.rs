//! Senses (docs/senses_design.md). Only T1 exists: voice output of the live checker's open questions.
//! Every sense is local, off by default behind its own controller key and autonomy policy line, stopped by KILL,
//! and stores no raw audio or video (only small KORE rows).

pub mod talk;

#[cfg(test)]
mod tests_talk;
