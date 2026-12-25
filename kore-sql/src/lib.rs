//! KORE Layer 21 — KQL Query Language
//!
//! A SQL-like query language that compiles to KORE join/filter/sort ops.
//!
//! ```sql
//! SELECT a.id, b.name, a.score
//! FROM   orders  AS a
//! INNER JOIN customers AS b ON a.cust_id = b.id
//! WHERE  a.score > 80
//! ORDER  BY a.score DESC
//! LIMIT  100
//! ```

pub mod ast;
pub mod fft;
pub mod lexer;
pub mod parser;
pub mod executor;
pub mod rewrite;
pub mod ast_walk;
pub mod general;
pub mod aggs;
pub mod rollup;
pub(crate) mod typedagg;
pub(crate) mod casecol;
pub(crate) mod aggshadow;
pub(crate) mod ordkey;
pub mod desugar;
pub mod hashes;
pub mod arrays;
pub mod structs;
pub mod tz;
pub mod explain;
pub mod testing;
pub mod selfcheck;
pub mod evidence;
pub(crate) mod sipset;
pub(crate) mod semicte;
pub(crate) mod dateaccel;
pub mod keyindex;
pub mod vecexpr;
pub(crate) mod exprkey;
pub mod fusedagg;
pub mod window;
pub mod scalar;
pub mod datetime;
pub mod vec_path;
pub mod spill;
pub mod dml;
pub mod maps;
pub mod hof;
pub(crate) mod bind;
pub(crate) mod spill_ops;
/// [engine-laws] proven data laws (docs/LAWS.md)
pub mod laws;
pub(crate) mod joinchain;
pub(crate) mod joinpre;
pub(crate) mod bandjoin;
pub(crate) mod asof;
pub(crate) mod sfdialect;
pub(crate) mod distinctfast;

pub use ast::*;
pub use selfcheck::{VerifyMode, VerifyEntry, VerifyStats};
pub use evidence::{EvidenceRecord, InputEvidence, TableSource, FileEvidence};
pub use executor::{KqlContext, ExprVal, execute, execute_query};
pub use parser::{parse, parse_query, parse_query_opts};

use kore_core::KoreError;

/// One-shot: parse + execute SQL against a context.
pub fn query(sql: &str, ctx: &KqlContext) -> Result<kore_core::DataBlock, KoreError> {
    // Same entry point as every other caller, so WITH clauses, UNION/INTERSECT/EXCEPT and the
    // vectorized fast path are not silently skipped.
    ctx.query(sql)
}
