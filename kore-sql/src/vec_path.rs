use crate::ast::Query;
use crate::executor::KqlContext;
use kore_core::{DataBlock, KoreError};

pub fn try_vectorized(_query: &Query, _ctx: &KqlContext) -> Option<Result<DataBlock, KoreError>> {
    None
}
