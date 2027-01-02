//! Layer 15 — KoreJoin
//!
//! Three join strategies mirroring Spark SQL's physical plans:
//!   • Hash Join        — O(n) build + O(m) probe; best for medium tables
//!   • Broadcast Join   — broadcast the smaller side; ideal when one side fits in memory
//!   • Sort-Merge Join  — O(n log n + m log m); handles arbitrarily large tables

// Style only: index loops in the numeric kernels stay as written.
#![allow(clippy::needless_range_loop)]

pub mod broadcast_join;
pub mod hash_join;
pub mod key;
pub mod sort_merge_join;
pub mod switches;
pub mod typed_keys;

pub use broadcast_join::BroadcastJoin;
pub use hash_join::{
    clone_column, gather_rows, is_identity, join_text_row_ids, serial_join, set_no_dict_gather, set_no_identity_gather,
    set_no_text_join, set_serial_join, take_rows_par, text_join_on, text_keys, HashJoin,
};
pub use key::{join_keys, JoinKey};
pub use sort_merge_join::SortMergeJoin;

use kore_core::JoinType;

/// Unified join configuration
#[derive(Debug, Clone)]
pub struct JoinConfig {
    pub left_key: String,
    pub right_key: String,
    pub join_type: JoinType,
}

impl JoinConfig {
    pub fn new(left_key: &str, right_key: &str, join_type: JoinType) -> Self {
        Self { left_key: left_key.into(), right_key: right_key.into(), join_type }
    }

    pub fn inner(left_key: &str, right_key: &str) -> Self {
        Self::new(left_key, right_key, JoinType::Inner)
    }

    pub fn left(left_key: &str, right_key: &str) -> Self {
        Self::new(left_key, right_key, JoinType::Left)
    }
}
