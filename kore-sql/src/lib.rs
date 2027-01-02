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

// Style only: the index loops of the hot kernels stay as written, and the operator entry points pass their
// state as plain arguments and tuples.
#![allow(clippy::needless_range_loop, clippy::type_complexity, clippy::too_many_arguments)]

pub mod aggs;
pub(crate) mod aggshadow;
pub mod arrays;
pub(crate) mod asof;
pub mod ast;
pub mod ast_walk;
pub(crate) mod bandjoin;
pub(crate) mod bind;
pub(crate) mod casecol;
pub(crate) mod dateaccel;
pub mod datetime;
pub(crate) mod deckeys;
pub mod desugar;
pub(crate) mod distinctfast;
pub mod dml;
pub mod evidence;
pub mod executor;
pub mod explain;
pub(crate) mod exprkey;
pub mod fft;
pub mod fusedagg;
pub mod general;
pub mod hashes;
pub mod hof;
pub(crate) mod joinchain;
pub(crate) mod joinpre;
pub mod keyindex;
/// [engine-laws] proven data laws (docs/LAWS.md)
pub mod laws;
pub mod lexer;
pub mod maps;
pub(crate) mod ordkey;
pub mod parser;
pub mod rewrite;
pub mod rollup;
pub mod scalar;
pub mod selfcheck;
pub(crate) mod semicte;
pub(crate) mod sfdialect;
pub(crate) mod sipset;
pub mod spill;
pub(crate) mod spill_ops;
pub mod structs;
pub mod testing;
pub(crate) mod typedagg;
pub mod tz;
pub mod vec_path;
pub mod vecexpr;
pub mod window;

pub use ast::*;
pub use evidence::{EvidenceRecord, FileEvidence, InputEvidence, TableSource};
pub use executor::{execute, execute_query, ExprVal, KqlContext};
pub use parser::{parse, parse_query, parse_query_opts};
pub use selfcheck::{VerifyEntry, VerifyMode, VerifyStats};

use kore_core::KoreError;

/// One-shot: parse + execute SQL against a context.
pub fn query(sql: &str, ctx: &KqlContext) -> Result<kore_core::DataBlock, KoreError> {
    // Same entry point as every other caller, so WITH clauses, UNION/INTERSECT/EXCEPT and the
    // vectorized fast path are not silently skipped.
    ctx.query(sql)
}
