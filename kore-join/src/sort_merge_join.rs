//! Sort-Merge Join — sort both sides on the join key, then merge in a single pass.
//!
//! Complexity: O(n log n + m log m)  — scales to tables that don't fit in memory.
//! Handles many-to-many by buffering equal-key groups.

use crate::{hash_join::build_result, join_keys, JoinConfig, JoinKey};
use kore_core::{DataBlock, JoinType, KoreError};
use rayon::prelude::*;
use std::cmp::Ordering;

pub struct SortMergeJoin;

/// Row keys in key order (ties in row order).
fn sorted_keys(block: &DataBlock, col: &str) -> Result<Vec<(JoinKey, usize)>, KoreError> {
    let mut v: Vec<(JoinKey, usize)> = join_keys(block, col)?.into_iter().zip(0..).collect();
    v.par_sort_unstable();
    Ok(v)
}

impl SortMergeJoin {
    /// Output rows are in key order: unmatched NULL keys first, NaN last.
    pub fn join(left: &DataBlock, right: &DataBlock, cfg: &JoinConfig) -> Result<DataBlock, KoreError> {
        let ls = sorted_keys(left, &cfg.left_key)?;
        let rs = sorted_keys(right, &cfg.right_key)?;
        let keep_left = matches!(cfg.join_type, JoinType::Left | JoinType::Full);
        let keep_right = matches!(cfg.join_type, JoinType::Right | JoinType::Full);

        let mut pairs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
        let (mut l, mut r) = (0usize, 0usize);

        while l < ls.len() || r < rs.len() {
            let ord = match (ls.get(l), rs.get(r)) {
                // a NULL key is passed over one row at a time: it matches nothing
                (Some((a, _)), Some((b, _))) => match a.cmp(b) {
                    Ordering::Equal if a.is_null() => Ordering::Less,
                    o => o,
                },
                (Some(_), None) => Ordering::Less,
                _ => Ordering::Greater,
            };
            match ord {
                Ordering::Less => {
                    if keep_left {
                        pairs.push((Some(ls[l].1), None));
                    }
                    l += 1;
                }
                Ordering::Greater => {
                    if keep_right {
                        pairs.push((None, Some(rs[r].1)));
                    }
                    r += 1;
                }
                Ordering::Equal => {
                    let key = &ls[l].0;
                    let l_end = l + ls[l..].iter().take_while(|x| x.0 == *key).count();
                    let r_end = r + rs[r..].iter().take_while(|x| x.0 == *key).count();
                    for &(_, li) in &ls[l..l_end] {
                        for &(_, ri) in &rs[r..r_end] {
                            pairs.push((Some(li), Some(ri)));
                        }
                    }
                    (l, r) = (l_end, r_end);
                }
            }
        }

        build_result(left, right, &pairs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_core::{Column, DataBlock, JoinType};

    #[test]
    fn smj_inner() {
        let left = DataBlock::new(vec![Column::int64("id", vec![Some(3), Some(1), Some(2)])]).unwrap();
        let right = DataBlock::new(vec![
            Column::int64("id", vec![Some(2), Some(4), Some(1)]),
            Column::float64("v", vec![Some(2.0), Some(4.0), Some(1.0)]),
        ])
        .unwrap();
        let cfg = JoinConfig::inner("id", "id");
        let result = SortMergeJoin::join(&left, &right, &cfg).unwrap();
        assert_eq!(result.num_rows, 2);
    }

    #[test]
    fn smj_many_to_many() {
        let left = DataBlock::new(vec![Column::int64("k", vec![Some(1), Some(1), Some(2)])]).unwrap();
        let right = DataBlock::new(vec![Column::int64("k", vec![Some(1), Some(1), Some(3)])]).unwrap();
        let cfg = JoinConfig::inner("k", "k");
        let result = SortMergeJoin::join(&left, &right, &cfg).unwrap();
        assert_eq!(result.num_rows, 4); // 2×2 cross product for key=1
    }

    #[test]
    fn smj_full_outer() {
        let left = DataBlock::new(vec![Column::int64("k", vec![Some(1), Some(2)])]).unwrap();
        let right = DataBlock::new(vec![Column::int64("k", vec![Some(2), Some(3)])]).unwrap();
        let cfg = JoinConfig::new("k", "k", JoinType::Full);
        let result = SortMergeJoin::join(&left, &right, &cfg).unwrap();
        assert_eq!(result.num_rows, 3); // (1,null), (2,2), (null,3)
    }
}
