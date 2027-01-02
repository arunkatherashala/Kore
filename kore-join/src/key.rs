//! The one join-key equality used by every join in this crate and by kore-sortmerge (docs/reviews/E6_JOINKEY_EXIT.md).
//!
//! * NULL matches nothing, not even NULL (see [`JoinKey::matches`]).
//! * Numbers match by exact value, whatever their type: an integral float in the i64 range becomes `Int`, so
//!   `1` = `1.0`, `-0.0` = `0.0`, and nothing is rounded through f64 above 2^53.
//! * NaN equals NaN (every payload) and sorts after every number, as in kore-sql GROUP BY / DISTINCT (a column-to-column `a = b` filter still says NaN <> NaN).
//! * Any other pair of different types never matches.
//!
//! The order is total and consistent with equality: NULL, numbers, booleans, text, arrays, maps. NULL == NULL holds
//! for `Eq` / `Ord` (so keys can be sorted and stored); only `matches` applies the SQL rule.

use kore_core::{DataBlock, KoreError, Value};
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JoinKey {
    Null,
    /// Every integer, and every float with an exact i64 value.
    Int(i64),
    /// Bits of a float with no i64 value (fractional, out of range, infinite or the canonical NaN).
    Float(u64),
    Bool(bool),
    Str(String),
    Array(Vec<JoinKey>),
    Map(Vec<(JoinKey, JoinKey)>),
}

const TWO_63: f64 = 9_223_372_036_854_775_808.0;

impl JoinKey {
    pub fn from_f64(f: f64) -> Self {
        if f.is_nan() {
            JoinKey::Float(f64::NAN.to_bits())
        } else if f.fract() == 0.0 && (-TWO_63..TWO_63).contains(&f) {
            JoinKey::Int(f as i64)
        } else {
            JoinKey::Float(f.to_bits())
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, JoinKey::Null)
    }

    /// SQL join equality: NULL matches nothing.
    pub fn matches(&self, other: &Self) -> bool {
        !self.is_null() && self == other
    }

    fn rank(&self) -> u8 {
        match self {
            JoinKey::Null => 0,
            JoinKey::Int(_) | JoinKey::Float(_) => 1,
            JoinKey::Bool(_) => 2,
            JoinKey::Str(_) => 3,
            JoinKey::Array(_) => 4,
            JoinKey::Map(_) => 5,
        }
    }
}

impl From<&Value> for JoinKey {
    fn from(v: &Value) -> Self {
        match v {
            Value::Null => JoinKey::Null,
            Value::Int(i) => JoinKey::Int(*i),
            Value::Float(f) => JoinKey::from_f64(*f),
            Value::Bool(b) => JoinKey::Bool(*b),
            Value::Str(s) => JoinKey::Str(s.clone()),
            Value::Array(a) => JoinKey::Array(a.iter().map(JoinKey::from).collect()),
            Value::Map(m) => JoinKey::Map(m.iter().map(|(k, v)| (k.into(), v.into())).collect()),
        }
    }
}

/// Order of an integer and a non-NaN float that has no i64 value.
fn int_vs_float(i: i64, f: f64) -> Ordering {
    if f >= TWO_63 {
        return Ordering::Less;
    }
    if f < -TWO_63 {
        return Ordering::Greater;
    }
    // f has a fraction here, so it is never equal to i
    if i <= f.floor() as i64 {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

impl Ord for JoinKey {
    fn cmp(&self, other: &Self) -> Ordering {
        use JoinKey::*;
        match (self, other) {
            (Int(a), Int(b)) => a.cmp(b),
            (Float(a), Float(b)) => {
                let (x, y) = (f64::from_bits(*a), f64::from_bits(*b));
                x.partial_cmp(&y).unwrap_or_else(|| x.is_nan().cmp(&y.is_nan()))
            }
            (Int(i), Float(f)) => {
                let f = f64::from_bits(*f);
                if f.is_nan() {
                    Ordering::Less
                } else {
                    int_vs_float(*i, f)
                }
            }
            (Float(_), Int(_)) => other.cmp(self).reverse(),
            (Bool(a), Bool(b)) => a.cmp(b),
            (Str(a), Str(b)) => a.cmp(b),
            (Array(a), Array(b)) => a.cmp(b),
            (Map(a), Map(b)) => a.cmp(b),
            _ => self.rank().cmp(&other.rank()),
        }
    }
}

impl PartialOrd for JoinKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The key of every row of column `col`.
pub fn join_keys(block: &DataBlock, col: &str) -> Result<Vec<JoinKey>, KoreError> {
    let c = block.column(col).ok_or_else(|| KoreError::ColumnNotFound(col.into()))?;
    Ok((0..block.num_rows).map(|r| JoinKey::from(&c.data.get_value(r))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_is_total_and_agrees_with_equality() {
        let floats = [
            f64::NEG_INFINITY,
            -1e300,
            -TWO_63,
            -1.5,
            -0.0,
            0.0,
            0.5,
            1.0,
            9007199254740992.0,
            TWO_63,
            1e300,
            f64::INFINITY,
            f64::NAN,
        ];
        let ints = [i64::MIN, -2, -1, 0, 1, (1 << 53) + 1, i64::MAX];
        let mut keys: Vec<JoinKey> = floats.iter().map(|&f| JoinKey::from_f64(f)).collect();
        keys.extend(ints.iter().map(|&i| JoinKey::Int(i)));
        keys.extend([
            JoinKey::Null,
            JoinKey::Bool(false),
            JoinKey::Str(String::new()),
            JoinKey::Array(vec![]),
            JoinKey::Map(vec![]),
        ]);
        for a in &keys {
            for b in &keys {
                assert_eq!(a.cmp(b), b.cmp(a).reverse(), "{a:?} {b:?}");
                assert_eq!(a.cmp(b) == Ordering::Equal, a == b, "{a:?} {b:?}");
                for c in &keys {
                    if a <= b && b <= c {
                        assert!(a <= c, "{a:?} {b:?} {c:?}");
                    }
                }
            }
        }
        assert!(JoinKey::Int(-2) < JoinKey::from_f64(-1.5) && JoinKey::from_f64(-1.5) < JoinKey::Int(-1));
        assert!(!JoinKey::Null.matches(&JoinKey::Null));
    }

    #[test]
    fn nested_values_never_collide_with_text() {
        let a = vec![Value::Int(1)];
        let text = Value::Str(format!("{a:?}"));
        assert_ne!(JoinKey::from(&Value::Array(a)), JoinKey::from(&text));
        let m = vec![(Value::Int(1), Value::Int(2))];
        let text = Value::Str(format!("{m:?}"));
        assert_ne!(JoinKey::from(&Value::Map(m)), JoinKey::from(&text));
    }
}
