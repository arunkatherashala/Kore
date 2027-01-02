//! Explicit equi-join chains on row-id vectors (docs/JOIN_SPEED.md).
//!
//! `FROM a [INNER|LEFT] JOIN b ON x = y [INNER|LEFT] JOIN c ON ...` with single-column `ON` equalities: instead of
//! copying the needed columns of `a`, then gathering every column of both sides at every join, the chain keeps one
//! row-id vector per source table (borrowed from the catalog or owned when it is a derived table), reads each join
//! key in place through its row ids (typed: BIGINT, or text / dictionary codes via `kore_join::typed_keys`), and at
//! the end gathers only the columns the rest of the statement reads, each once.
//!
//! The pairs, their order, the column names (`alias.col`, `_r` on a clash) and the key resolution are those of the
//! join loop in `execute_select` (it is run on names-only blocks with the same functions). Shapes not covered
//! return None and the loop runs as before.

use crate::ast::*;
use crate::executor::{
    derived_block, find_col_in_block, keep_after_on, needs_col, prof_on, resolve_col_name, KqlContext,
};
use kore_core::{Column, ColumnData, DataBlock, JoinType, KoreError};
use kore_join::typed_keys::{self, TextView};
use std::collections::HashSet;

const NONE: u32 = u32::MAX;

enum Src<'a> {
    B(&'a DataBlock),
    O(DataBlock),
}
impl Src<'_> {
    fn get(&self) -> &DataBlock {
        match self {
            Src::B(b) => b,
            Src::O(b) => b,
        }
    }
}

fn names_block(names: &[String]) -> DataBlock {
    DataBlock {
        num_rows: 0,
        columns: names.iter().map(|n| Column { name: n.clone(), data: ColumnData::Int64(Vec::new()) }).collect(),
    }
}

/// The shape test that does not need any data: every join an INNER / LEFT join with a single-column ON equality
/// on a catalog table or derived table (views take the loop); no LIMIT (the loop caps the probe side), no memory limit (spill joins).
fn shape_ok(stmt: &SelectStmt, ctx: &KqlContext) -> bool {
    !crate::testing::no_join_chain()
        && !stmt.joins.is_empty()
        && stmt.limit.is_none()
        && stmt.offset.is_none()
        && ctx.memory_limit().is_none()
        && stmt.lateral_views.is_empty()
        && stmt.pivot.is_none()
        && stmt.unpivot.is_none()
        && kore_join::text_join_on()
        && stmt.joins.iter().all(|j| {
            matches!(j.join_type, JoinKind::Inner | JoinKind::Left)
                && j.on.expr.is_none()
                && !j.on.left_col.is_empty()
                && !j.on.right_col.is_empty()
                && j.using.is_empty()
                && !j.natural
                && j.push_filter.is_none()
                && j.table.values.is_none()
        })
}

/// Run the join chain of `stmt` over the base table `base` (alias `base_alias`). `needed` = the statement's used
/// columns. None = not covered (the caller runs its join loop on a copy of the base table).
pub(crate) fn try_join_chain(
    stmt: &SelectStmt,
    ctx: &KqlContext,
    base: &DataBlock,
    base_alias: &str,
    needed: &HashSet<String>,
) -> Result<Option<DataBlock>, KoreError> {
    if !shape_ok(stmt, ctx) || base.num_rows >= NONE as usize {
        return Ok(None);
    }
    let t0 = std::time::Instant::now();
    let keep_needed =
        |name: &str| needs_col(needed, name.rsplit('.').next().unwrap_or(name)) || needs_col(needed, name);
    let qualify = |n: &str, alias: &str| if n.contains('.') { n.to_string() } else { format!("{alias}.{n}") };

    let mut sources: Vec<Src<'_>> = vec![Src::B(base)];
    let mut ids: Vec<Option<Vec<u32>>> = vec![None];
    // the joined block's columns, as the loop would name them: (name, source, column index)
    let mut cols: Vec<(String, usize, usize)> = Vec::new();
    for (ci, c) in base.columns.iter().enumerate() {
        if keep_needed(&c.name) {
            cols.push((qualify(&c.name, base_alias), 0, ci));
        }
    }
    let mut rows = base.num_rows;

    for join in &stmt.joins {
        let right_name = &join.table.name;
        let right_alias = join.table.alias.as_deref().unwrap_or(right_name.as_str());
        let src = if let Some(subq) = &join.table.subquery {
            Src::O(derived_block(subq, ctx, &join.table.col_aliases)?)
        } else if let Some(b) = ctx.get(right_name) {
            Src::B(b)
        } else {
            return Ok(None);
        };
        let rb = src.get();
        if rb.num_rows >= NONE as usize {
            return Ok(None);
        }
        let rcols: Vec<(String, usize)> = rb
            .columns
            .iter()
            .enumerate()
            .filter(|(_, c)| keep_needed(&c.name))
            .map(|(i, c)| (qualify(&c.name, right_alias), i))
            .filter(|(n, _)| keep_needed(n))
            .collect();

        // key resolution exactly as the loop does it
        let pnames: Vec<String> = cols.iter().map(|c| c.0.clone()).collect();
        let rnames: Vec<String> = rcols.iter().map(|c| c.0.clone()).collect();
        let (pblk, rblk) = (names_block(&pnames), names_block(&rnames));
        let (lk, rk) = {
            let a_in_result = find_col_in_block(&join.on.left_col, &pblk);
            let a_in_right = find_col_in_block(&join.on.left_col, &rblk);
            let b_in_result = find_col_in_block(&join.on.right_col, &pblk);
            let b_in_right = find_col_in_block(&join.on.right_col, &rblk);
            if a_in_result.is_some() && b_in_right.is_some() {
                (a_in_result.unwrap(), b_in_right.unwrap())
            } else if b_in_result.is_some() && a_in_right.is_some() {
                (b_in_result.unwrap(), a_in_right.unwrap())
            } else if a_in_result.is_some() {
                (a_in_result.unwrap(), resolve_col_name(&join.on.right_col, right_alias))
            } else {
                (resolve_col_name(&join.on.left_col, base_alias), resolve_col_name(&join.on.right_col, right_alias))
            }
        };
        let Some(&(_, ls, lci)) = cols.iter().find(|c| c.0 == lk) else { return Ok(None) };
        let Some(&(_, rci)) = rcols.iter().find(|c| c.0 == rk) else { return Ok(None) };
        let jt = if join.join_type == JoinKind::Left { JoinType::Left } else { JoinType::Inner };
        let ldata = &sources[ls].get().columns[lci].data;
        let rdata = &rb.columns[rci].data;
        let lrows = ids[ls].as_deref();
        let (lidx, ridx) = match (ldata, rdata) {
            (ColumnData::Int64(lv), ColumnData::Int64(rv)) => {
                let lv = typed_keys::int_keys_at(lv, lrows);
                kore_join::HashJoin::join_row_ids(&lv, rv, jt)
            }
            (l, r) => match (TextView::of(l), TextView::of(r)) {
                (Some(lt), Some(rt)) => {
                    if typed_keys::typed_keys_on() {
                        typed_keys::join_text_ids(lt, lrows, rt, None, jt)
                    } else {
                        let lg = kore_join::gather_rows(
                            l,
                            &typed_keys::compose_rows(lrows, &(0..rows as u32).collect::<Vec<_>>()),
                        );
                        let (Some(a), Some(b)) = (kore_join::text_keys(&lg), kore_join::text_keys(r)) else {
                            return Ok(None);
                        };
                        kore_join::join_text_row_ids(&a, &b, jt)
                    }
                }
                _ => return Ok(None),
            },
        };
        if lidx.len() >= NONE as usize {
            return Ok(None);
        }

        // compose the row ids of the tables joined so far (unchanged when every left row is kept once, in order)
        if !kore_join::is_identity(&lidx, rows) {
            use rayon::prelude::*;
            let new: Vec<Option<Vec<u32>>> =
                ids.par_iter().map(|b| Some(typed_keys::compose_rows(b.as_deref(), &lidx))).collect();
            ids = new;
        }
        let r_id = kore_join::is_identity(&ridx, rb.num_rows);
        let left_names: HashSet<&str> = pnames.iter().map(|s| s.as_str()).collect();
        let s = sources.len();
        let renamed: Vec<(String, usize, usize)> = rcols
            .into_iter()
            .map(|(n, i)| (if left_names.contains(n.as_str()) { format!("{n}_r") } else { n }, s, i))
            .collect();
        rows = lidx.len();
        drop(lidx);
        sources.push(src);
        ids.push(if r_id { None } else { Some(ridx) });
        cols.extend(renamed);
    }
    if prof_on() {
        eprintln!(
            "[prof] {:>8.1} ms    join chain: row ids n={rows} joins={}",
            t0.elapsed().as_secs_f64() * 1e3,
            stmt.joins.len()
        );
    }

    // only the columns the rest of the statement reads (the ON-only key columns are not gathered)
    let keep = keep_after_on(stmt, stmt.joins.len() - 1, &Some(needed.clone())).unwrap_or_default();
    let mut kept: Vec<(String, usize, usize)> = cols
        .iter()
        .filter(|(n, _, _)| needs_col(&keep, n.rsplit('.').next().unwrap_or(n)) || needs_col(&keep, n))
        .cloned()
        .collect();
    if kept.is_empty() {
        // keep one column so that the block still carries its row count (COUNT(*) over the join)
        match cols.first() {
            Some(c) => kept.push(c.clone()),
            None => return Ok(None),
        }
    }
    // owned sources whose row ids are the identity give their columns away; the rest is gathered in parallel
    let mut out: Vec<Option<Column>> = (0..kept.len()).map(|_| None).collect();
    for (k, (name, s, ci)) in kept.iter().enumerate() {
        if ids[*s].is_none() {
            if let Src::O(b) = &mut sources[*s] {
                out[k] = Some(Column {
                    name: name.clone(),
                    data: std::mem::replace(&mut b.columns[*ci].data, ColumnData::Int64(Vec::new())),
                });
            }
        }
    }
    {
        use rayon::prelude::*;
        let srcs = &sources;
        let ids = &ids;
        out.par_iter_mut().zip(kept.par_iter()).for_each(|(slot, (name, s, ci))| {
            if slot.is_some() {
                return;
            }
            let d = &srcs[*s].get().columns[*ci].data;
            let data = match &ids[*s] {
                Some(ix) => kore_join::gather_rows(d, ix),
                None => kore_join::clone_column(d),
            };
            *slot = Some(Column { name: name.clone(), data });
        });
    }
    let columns: Vec<Column> = out.into_iter().map(|c| c.unwrap()).collect();
    if prof_on() {
        eprintln!(
            "[prof] {:>8.1} ms    join chain: gathered {} of {} cols",
            t0.elapsed().as_secs_f64() * 1e3,
            columns.len(),
            cols.len()
        );
    }
    Ok(Some(DataBlock { columns, num_rows: rows }))
}
