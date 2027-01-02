//! Scalar SQL function library (Spark SQL semantics). Every function here is a pure function of its
//! already-evaluated arguments; NULL in generally means NULL out. Control-flow functions that must not
//! evaluate all their arguments (COALESCE, IF, ...) live in the executor.

use std::cmp::Ordering;

use crate::datetime::{self as dt, Dt};
use crate::executor::ExprVal;

type V = ExprVal;

// ─── conversions ──────────────────────────────────────────────────────────────

/// Spark's double-to-string: `2.0`, `1.5`, `1.0E-5`, `NaN`, `Infinity`.
pub fn fmt_f64(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    let a = f.abs();
    if a != 0.0 && !(1e-3..1e7).contains(&a) {
        let s = format!("{:e}", f); // 1.5e-5 / 1e20
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let m = if m.contains('.') { m.to_string() } else { format!("{m}.0") };
        return format!("{m}E{e}");
    }
    if f == f.trunc() {
        return format!("{:.1}", f);
    }
    format!("{}", f)
}

pub fn to_str(v: &V) -> Option<String> {
    match v {
        V::Str(s) => Some(s.clone()),
        V::Int(i) => Some(i.to_string()),
        V::Float(f) => Some(fmt_f64(*f)),
        V::Bool(b) => Some(b.to_string()),
        V::Null => None,
    }
}

pub fn parse_f64(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    match t.to_ascii_lowercase().as_str() {
        "nan" => return Some(f64::NAN),
        "inf" | "+inf" | "infinity" | "+infinity" => return Some(f64::INFINITY),
        "-inf" | "-infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    if t.chars().any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E') {
        return None;
    }
    t.parse::<f64>().ok()
}

pub fn num(v: &V) -> Option<f64> {
    match v {
        V::Int(i) => Some(*i as f64),
        V::Float(f) => Some(*f),
        V::Str(s) => parse_f64(s),
        V::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        V::Null => None,
    }
}

fn int(v: &V) -> Option<i64> {
    match v {
        V::Int(i) => Some(*i),
        V::Float(f) => {
            if f.is_nan() {
                None
            } else {
                Some(*f as i64)
            }
        }
        V::Str(s) => str_to_int(s, 64),
        V::Bool(b) => Some(*b as i64),
        V::Null => None,
    }
}

/// Integer part of a numeric string (`" 12 "`, `"1.9"` -> 1); None when not numeric or out of range.
pub fn str_to_int(s: &str, bits: u32) -> Option<i64> {
    let t = s.trim();
    let (neg, body) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (ip, fp) = match body.split_once('.') {
        Some((a, b)) => (a, b),
        None => (body, ""),
    };
    if (ip.is_empty() && fp.is_empty())
        || !ip.chars().all(|c| c.is_ascii_digit())
        || !fp.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let mag: i128 = if ip.is_empty() { 0 } else { ip.parse().ok()? };
    let val = if neg { -mag } else { mag };
    let (lo, hi) = (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1);
    if val < lo || val > hi {
        None
    } else {
        Some(val as i64)
    }
}

// ─── The one DOUBLE comparison rule (docs/SQL_SUPPORT.md) ────────────────────
// NaN = NaN (any sign or payload), NaN is greater than every other value including +Infinity, -0.0 = 0.0.
// Branch-free, so column loops stay vectorisable.

#[inline(always)]
pub fn f64_eq(a: f64, b: f64) -> bool {
    (a == b) | (a.is_nan() & b.is_nan())
}
#[inline(always)]
pub fn f64_lt(a: f64, b: f64) -> bool {
    (a < b) | (!a.is_nan() & b.is_nan())
}
#[inline(always)]
pub fn f64_le(a: f64, b: f64) -> bool {
    (a <= b) | b.is_nan()
}
#[inline]
pub fn f64_cmp(a: f64, b: f64) -> Ordering {
    match a.partial_cmp(&b) {
        Some(o) => o,
        None => a.is_nan().cmp(&b.is_nan()),
    }
}

/// Exact i64 vs f64 ordering (9007199254740993 > 9007199254740992.0, which
/// the f64 conversion of the integer would call equal).
fn cmp_int_float(i: i64, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return Some(Ordering::Less);
    } // NaN is above every number
    if f >= 9223372036854775808.0 {
        return Some(Ordering::Less);
    } // 2^63
    if f < -9223372036854775808.0 {
        return Some(Ordering::Greater);
    }
    let fi = f.trunc() as i64;
    Some(match i.cmp(&fi) {
        Ordering::Equal => {
            if f.fract() > 0.0 {
                Ordering::Less
            } else if f.fract() < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        o => o,
    })
}

/// Exact ordering of two decimal-text values, when both sides carry that
/// shape: plain decimals with a fraction (`5.50` vs `20.50` — how DECIMAL
/// columns and exact SUM / AVG results travel), or either side too large for
/// a double to hold exactly (digit-only included: `99999999999999999999` vs
/// `5`). `None` for ordinary text, which keeps VARCHAR lexical order — in
/// particular digit-only text within a double's exact range (`'5'` vs `'20'`)
/// still compares as text, since it may be an identifier.
pub fn cmp_decimal_text(a: &str, b: &str) -> Option<Ordering> {
    let plain_fraction = |s: &str| {
        let t = s.trim().trim_start_matches(['-', '+']);
        match t.split_once('.') {
            Some((i, f)) => {
                !i.is_empty()
                    && !f.is_empty()
                    && i.bytes().all(|c| c.is_ascii_digit())
                    && f.bytes().all(|c| c.is_ascii_digit())
            }
            None => false,
        }
    };
    let (dx, dy) = (ExactDec::parse(a)?, ExactDec::parse(b)?);
    let big = |d: &ExactDec| d.int_digits() > 15 || d.digits.len() > 17;
    if (plain_fraction(a) && plain_fraction(b)) || big(&dx) || big(&dy) {
        Some(dx.cmp_exact(&dy))
    } else {
        None
    }
}

/// Cheap pre-check for a text value that may be an exact decimal too wide for
/// a double (digit-only included); `wide_decimal_ranks` validates the column.
pub fn may_be_wide_decimal(s: &str) -> bool {
    s.trim().trim_start_matches(['-', '+']).len() > 15 && ExactDec::looks_decimal(s)
}

/// Total-ish ordering of two non-NULL values (numbers numerically, strings lexically).
/// Decimal text (how DECIMAL columns arrive) compared against a number is
/// compared exactly, not through f64: '9007199254740993' > 9007199254740992.0.
/// Text vs text stays lexical (VARCHAR semantics), except decimal-shaped text
/// (see `cmp_decimal_text`): two DECIMAL / exact-aggregate columns compare
/// cell by cell as numbers even where neither cell is wide, so a derived
/// `s < t` over SUM results is numeric, not `"5.50" < "20.50"` as text.
pub fn cmp_vals(a: &V, b: &V) -> Option<Ordering> {
    match (a, b) {
        (V::Int(x), V::Int(y)) => Some(x.cmp(y)),
        (V::Str(x), V::Str(y)) => Some(cmp_decimal_text(x, y).unwrap_or_else(|| cmp_str(x, y))),
        (V::Bool(x), V::Bool(y)) => Some(x.cmp(y)),
        (V::Null, _) | (_, V::Null) => None,
        (V::Int(i), V::Float(f)) => cmp_int_float(*i, *f),
        (V::Float(f), V::Int(i)) => cmp_int_float(*i, *f).map(|o| o.reverse()),
        (V::Str(s), n) | (n, V::Str(s)) if !matches!(n, V::Str(_)) => {
            if let (Some(x), Some(y)) = (ExactDec::parse(s), exact_operand(n, None)) {
                let o = x.cmp_exact(&y);
                return Some(if matches!(a, V::Str(_)) { o } else { o.reverse() });
            }
            let x = parse_f64(s)?;
            let y = num(n)?;
            let o = f64_cmp(x, y);
            Some(if matches!(a, V::Str(_)) { o } else { o.reverse() })
        }
        _ => Some(f64_cmp(num(a)?, num(b)?)),
    }
}

/// String comparison with Spark's DATE/TIMESTAMP promotion: values are plain ISO strings here, so when the two
/// sides have different lengths and both parse as dates/timestamps (`2024-03-15` vs `2024-03-15 00:00:00`) they are
/// compared as instants (a date is midnight); otherwise plain byte order.
#[inline]
pub fn cmp_str(a: &str, b: &str) -> Ordering {
    if a.len() != b.len() && a.len() >= 8 && b.len() >= 8 && a.as_bytes()[4] == b'-' && b.as_bytes()[4] == b'-' {
        if let (Some(x), Some(y)) = (dt::parse(a), dt::parse(b)) {
            return (x.days, x.secs, x.nanos).cmp(&(y.days, y.secs, y.nanos));
        }
    }
    a.cmp(b)
}

/// SQL equality (None = NULL).
pub fn eq_vals(a: &V, b: &V) -> Option<bool> {
    cmp_vals(a, b).map(|o| o == Ordering::Equal)
}

// ─── CAST ─────────────────────────────────────────────────────────────────────

/// `CAST(v AS ty)` lenient form (TRY_CAST / internal conversions): NULL on failure.
pub fn cast(v: V, ty: &str, p: Option<i64>, s: Option<i64>) -> V {
    cast_mode(v, ty, p, s, false)
}

/// Strict CAST: a value that cannot be converted is a loud error (recorded via `set_error`),
/// never a silent NULL. NULL input stays NULL. TRY_CAST keeps the lenient NULL-on-failure form.
pub fn cast_strict(v: V, ty: &str, p: Option<i64>, s: Option<i64>) -> V {
    cast_mode(v, ty, p, s, true)
}

fn cast_mode(v: V, ty: &str, p: Option<i64>, s: Option<i64>, strict: bool) -> V {
    let orig = v.clone();
    let fail = |strict: bool, orig: &V, ty: &str| -> V {
        if strict {
            set_error(format!("CAST failed: cannot cast '{}' to {}", to_str(orig).unwrap_or_default(), ty));
        }
        V::Null
    };
    if matches!(v, V::Null) {
        return V::Null;
    }
    let ty = ty.to_ascii_uppercase();
    match ty.as_str() {
        "INT" | "INTEGER" | "SMALLINT" | "SHORT" | "TINYINT" | "BYTE" | "BIGINT" | "LONG" => {
            let bits = match ty.as_str() {
                "INT" | "INTEGER" => 32,
                "SMALLINT" | "SHORT" => 16,
                "TINYINT" | "BYTE" => 8,
                _ => 64,
            };
            match v {
                V::Int(i) => {
                    if bits == 64 {
                        V::Int(i)
                    } else if strict && i != wrap(i, bits) {
                        fail(strict, &orig, &ty)
                    } else {
                        V::Int(wrap(i, bits))
                    }
                }
                V::Float(f) => {
                    if f.is_nan() || f.is_infinite() {
                        if strict {
                            fail(strict, &orig, &ty)
                        } else {
                            V::Int(0)
                        }
                    } else if bits == 64 {
                        V::Int(f as i64)
                    } else if strict && f.trunc() != sat(f, bits) as f64 {
                        fail(strict, &orig, &ty)
                    } else {
                        V::Int(sat(f, bits))
                    }
                }
                V::Bool(b) => V::Int(b as i64),
                V::Str(s) => str_to_int(&s, bits).map(V::Int).unwrap_or_else(|| fail(strict, &orig, &ty)),
                V::Null => V::Null,
            }
        }
        "FLOAT" | "DOUBLE" | "REAL" => match v {
            V::Str(s) => parse_f64(&s).map(V::Float).unwrap_or_else(|| fail(strict, &orig, &ty)),
            other => num(&other).map(V::Float).unwrap_or_else(|| fail(strict, &orig, &ty)),
        },
        "DECIMAL" | "NUMERIC" | "DEC" => {
            let scale = s.unwrap_or(0);
            let prec = p.unwrap_or(10);
            // Decimals that a double reproduces exactly at the declared scale
            // are stored as doubles; larger ones (e.g.
            // '99999999999999999999.99' as DECIMAL(38,2)) travel as exact
            // decimal text, the same representation Parquet DECIMAL columns
            // use, instead of being silently rounded through f64.
            let text = match &v {
                V::Str(st) => Some(st.trim().to_string()),
                V::Int(i) => Some(i.to_string()),
                V::Float(f) if f.is_finite() => Some(format!("{f}")),
                _ => None,
            };
            match text.as_deref().and_then(|t| exact_decimal_cast(t, prec, scale)) {
                Some(Ok(f)) => V::Float(f),
                Some(Err(DecimalCastErr::Overflow)) => fail(strict, &orig, &ty),
                Some(Err(DecimalCastErr::PrecisionLoss(exact))) => V::Str(exact),
                None if text.as_deref().is_some_and(ExactDec::looks_decimal) => {
                    // plain decimal text the exact path could not take
                    // (precision/scale outside the supported range, or a
                    // magnitude beyond the exact cap): loud, never f64-rounded
                    if strict {
                        set_error(format!(
                            "CAST failed: {} cannot be represented exactly as DECIMAL({prec},{scale}); \
                             refusing to silently round it",
                            text.as_deref().unwrap_or_default()
                        ));
                    }
                    V::Null
                }
                None => {
                    let x = match &v {
                        V::Str(st) => parse_f64(st),
                        other => num(other),
                    };
                    match x {
                        Some(x) if x.is_finite() => {
                            let r = round_half_up(x, scale);
                            // overflow of the declared precision gives NULL
                            let max = 10f64.powi((prec - scale).max(0) as i32);
                            if r.abs() >= max {
                                fail(strict, &orig, &ty)
                            } else {
                                V::Float(r)
                            }
                        }
                        _ => fail(strict, &orig, &ty),
                    }
                }
            }
        }
        "STRING" | "VARCHAR" | "CHAR" | "TEXT" | "CHARACTER" => {
            let st = to_str(&v).unwrap_or_default();
            match (ty.as_str(), p) {
                ("VARCHAR" | "CHAR" | "CHARACTER", Some(n)) if n >= 0 => V::Str(st.chars().take(n as usize).collect()),
                _ => V::Str(st),
            }
        }
        "BOOLEAN" | "BOOL" => match v {
            V::Bool(b) => V::Bool(b),
            V::Int(i) => V::Bool(i != 0),
            V::Float(f) => V::Bool(f != 0.0),
            V::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
                "t" | "true" | "y" | "yes" | "1" => V::Bool(true),
                "f" | "false" | "n" | "no" | "0" => V::Bool(false),
                _ => fail(strict, &orig, &ty),
            },
            V::Null => V::Null,
        },
        "DATE" => to_dt(&v).map(|d| V::Str(dt::fmt_date(d.days))).unwrap_or_else(|| fail(strict, &orig, &ty)),
        "TIMESTAMP" | "TIMESTAMP_NTZ" | "DATETIME" => {
            to_dt(&v).map(|d| V::Str(dt::fmt_ts(d.days, d.secs, d.nanos))).unwrap_or_else(|| fail(strict, &orig, &ty))
        }
        other => {
            set_error(format!("unsupported CAST target type '{}'", other.to_ascii_lowercase()));
            V::Null
        }
    }
}

enum DecimalCastErr {
    /// Rounded value needs more integer digits than DECIMAL(prec, scale) allows.
    Overflow,
    /// Exact rounded decimal text that a double cannot reproduce at `scale`.
    PrecisionLoss(String),
}

/// Exact `CAST(text AS DECIMAL(prec, scale))`: parse the decimal text exactly,
/// round half away from zero at `scale`, check the declared precision, then
/// verify the nearest double formats back to the exact rounded text at that
/// scale. `None` = not plain decimal text (caller falls back to the f64 path,
/// which fails loudly for unparseable input).
fn exact_decimal_cast(text: &str, prec: i64, scale: i64) -> Option<Result<f64, DecimalCastErr>> {
    if !(-38..=38).contains(&scale) || !(1..=76).contains(&prec) {
        return None;
    }
    let t = text.trim();
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (mant, exp10) = match t.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i64>().ok()?),
        None => (t, 0),
    };
    if exp10.abs() > 400 {
        return None;
    }
    let (int_part, frac_part) = match mant.split_once('.') {
        Some((i, f)) => (i, f),
        None => (mant, ""),
    };
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    // value = digits * 10^exp, digits without leading zeros ("0" for zero)
    let mut digits: String = format!("{int_part}{frac_part}").trim_start_matches('0').to_string();
    if digits.is_empty() {
        digits = "0".into();
    }
    let exp = exp10 - frac_part.len() as i64;
    // rounded unscaled integer R = round_half_away(digits * 10^(exp + scale))
    let shift = exp + scale;
    let mut r: String = if digits == "0" {
        "0".into()
    } else if shift >= 0 {
        format!("{digits}{}", "0".repeat(shift as usize))
    } else {
        let drop = (-shift) as usize;
        if drop > digits.len() {
            "0".into() // magnitude below half of the last kept digit
        } else if drop == digits.len() {
            // 0.digits of one unit: rounds up iff first digit >= 5
            if digits.as_bytes()[0] >= b'5' {
                "1".into()
            } else {
                "0".into()
            }
        } else {
            let (keep, dropped) = digits.split_at(digits.len() - drop);
            let mut keep: Vec<u8> = keep.bytes().collect();
            if dropped.as_bytes()[0] >= b'5' {
                // increment digit string with carry
                let mut carry = true;
                for b in keep.iter_mut().rev() {
                    if carry {
                        if *b == b'9' {
                            *b = b'0';
                        } else {
                            *b += 1;
                            carry = false;
                        }
                    }
                }
                if carry {
                    keep.insert(0, b'1');
                }
            }
            String::from_utf8(keep).unwrap_or_default()
        }
    };
    r = r.trim_start_matches('0').to_string();
    if r.is_empty() {
        r = "0".into();
    }
    // precision: integer digits of the rounded value must fit prec - scale
    let int_digits = if r == "0" { 0 } else { (r.len() as i64 - scale).max(0) };
    if int_digits > (prec - scale).max(0) {
        return Some(Err(DecimalCastErr::Overflow));
    }
    // exact rounded text with exactly `scale` fractional digits
    let exact = if scale > 0 {
        let scale = scale as usize;
        let padded = format!("{r:0>width$}", width = scale + 1);
        let (i, f) = padded.split_at(padded.len() - scale);
        format!("{i}.{f}")
    } else if scale < 0 {
        format!("{r}{}", "0".repeat((-scale) as usize))
    } else {
        r.clone()
    };
    let exact = if neg && r != "0" { format!("-{exact}") } else { exact };
    let f: f64 = exact.parse().ok()?;
    if !f.is_finite() {
        return Some(Err(DecimalCastErr::Overflow));
    }
    let f = if f == 0.0 { 0.0 } else { f };
    if format!("{:.*}", scale.max(0) as usize, f) != exact {
        return Some(Err(DecimalCastErr::PrecisionLoss(exact)));
    }
    Some(Ok(f))
}

// ─── exact decimal arithmetic (round3) ────────────────────────────────────────
//
// Decimals are stored as doubles (CAST guard above), and DECIMAL columns arrive
// from Parquet as exact text. The paths that used to lose precision silently —
// big decimal literals, SUM/AVG over decimal text or CAST(.. AS DECIMAL), and
// decimal +/-/* — now compute exactly on digit strings where feasible and
// refuse loudly where not. An exact result is returned as a double only when
// that double reproduces it exactly at its scale (and it is short enough to
// display in full); otherwise it is returned as exact decimal text, the same
// representation Parquet DECIMAL columns already use.

/// Exact decimal: `(-1)^neg * digits * 10^-scale`, `digits` without leading
/// zeros ("0" for zero, which is never negative). Trailing zeros are kept:
/// they carry the scale (1.50 has digits "150", scale 2).
#[derive(Clone, Debug, PartialEq)]
pub struct ExactDec {
    pub neg: bool,
    pub digits: String,
    pub scale: i64,
}

const EXACT_MAX_DIGITS: usize = 400;

impl ExactDec {
    /// Plain decimal text: optional sign, digits with optional fraction,
    /// optional exponent. `None` for anything else (dates, hex, inf, ...),
    /// or for magnitudes beyond the exact-arithmetic cap.
    pub fn parse(text: &str) -> Option<ExactDec> {
        let t = text.trim();
        let (neg, t) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        let (mant, exp10) = match t.split_once(['e', 'E']) {
            Some((m, e)) => (m, e.parse::<i64>().ok()?),
            None => (t, 0),
        };
        if exp10.abs() > EXACT_MAX_DIGITS as i64 {
            return None;
        }
        let (int_part, frac_part) = match mant.split_once('.') {
            Some((i, f)) => (i, f),
            None => (mant, ""),
        };
        if (int_part.is_empty() && frac_part.is_empty())
            || !int_part.bytes().all(|b| b.is_ascii_digit())
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
            || int_part.len() + frac_part.len() > EXACT_MAX_DIGITS
        {
            return None;
        }
        let raw = format!("{int_part}{frac_part}");
        let digits = raw.trim_start_matches('0');
        let scale = frac_part.len() as i64 - exp10;
        if scale.abs() > EXACT_MAX_DIGITS as i64 {
            return None;
        }
        if digits.is_empty() {
            return Some(ExactDec { neg: false, digits: "0".into(), scale: scale.max(0) });
        }
        Some(ExactDec { neg, digits: digits.to_string(), scale })
    }

    /// Does this text look like a decimal number (even if beyond the cap)?
    pub fn looks_decimal(text: &str) -> bool {
        let t = text.trim().trim_start_matches(['-', '+']);
        let (mant, exp) = match t.split_once(['e', 'E']) {
            Some((m, e)) => (m, Some(e.trim_start_matches(['-', '+']))),
            None => (t, None),
        };
        let digits_ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let mant_ok = match mant.split_once('.') {
            Some((i, f)) => {
                (i.is_empty() || digits_ok(i)) && (f.is_empty() || digits_ok(f)) && !(i.is_empty() && f.is_empty())
            }
            None => digits_ok(mant),
        };
        mant_ok && exp.is_none_or(digits_ok)
    }

    pub fn from_i64(i: i64) -> ExactDec {
        ExactDec { neg: i < 0, digits: i.unsigned_abs().to_string(), scale: 0 }
    }

    /// A double read at a declared decimal scale (CAST AS DECIMAL result:
    /// the cast guard proved the double reproduces the value at that scale).
    pub fn from_f64_at_scale(f: f64, scale: i64) -> Option<ExactDec> {
        if !f.is_finite() {
            return None;
        }
        if !(0..=38).contains(&scale) {
            return ExactDec::from_f64_shortest(f);
        }
        ExactDec::parse(&format!("{:.*}", scale as usize, f))
    }

    /// A double read as its shortest decimal representation (0.1 -> "0.1").
    pub fn from_f64_shortest(f: f64) -> Option<ExactDec> {
        if !f.is_finite() {
            return None;
        }
        ExactDec::parse(&format!("{f}"))
    }

    pub fn is_zero(&self) -> bool {
        self.digits == "0"
    }

    /// Integer digits of the value (0 for |x| < 1).
    pub fn int_digits(&self) -> i64 {
        if self.is_zero() {
            0
        } else {
            (self.digits.len() as i64 - self.scale).max(0)
        }
    }

    /// Fixed-point text at this value's own scale (negative scale appends zeros).
    pub fn to_text(&self) -> String {
        let sign = if self.neg { "-" } else { "" };
        if self.scale <= 0 {
            format!("{sign}{}{}", self.digits, "0".repeat((-self.scale) as usize))
        } else {
            let scale = self.scale as usize;
            let padded = format!("{:0>width$}", self.digits, width = scale + 1);
            let (i, f) = padded.split_at(padded.len() - scale);
            format!("{sign}{i}.{f}")
        }
    }

    /// The double that reproduces this exact value at its scale, if one does.
    pub fn exact_f64(&self) -> Option<f64> {
        let text = self.to_text();
        let f: f64 = text.parse().ok()?;
        if !f.is_finite() {
            return None;
        }
        let f = if f == 0.0 { 0.0 } else { f };
        if format!("{:.*}", self.scale.max(0) as usize, f) == text {
            Some(f)
        } else {
            None
        }
    }

    /// Result value: a double when it is exact at this scale and short enough
    /// to display in full, otherwise exact decimal text.
    pub fn to_value(&self) -> V {
        match self.exact_f64() {
            // ... and its shortest text (what JSON and casts print) still shows every digit
            Some(f)
                if self.int_digits() <= 15
                    && ExactDec::from_f64_shortest(f).map_or(false, |d| d.cmp_exact(self) == Ordering::Equal) =>
            {
                V::Float(f)
            }
            _ => V::Str(self.to_text()),
        }
    }

    fn aligned(&self, scale: i64) -> String {
        // magnitude digits re-expressed at `scale` (>= self.scale)
        if self.is_zero() {
            return "0".into();
        }
        format!("{}{}", self.digits, "0".repeat((scale - self.scale) as usize))
    }

    pub fn add(&self, other: &ExactDec) -> ExactDec {
        let scale = self.scale.max(other.scale);
        let (a, b) = (self.aligned(scale), other.aligned(scale));
        let (neg, digits) = if self.neg == other.neg {
            (self.neg, add_mag(&a, &b))
        } else {
            match cmp_mag(&a, &b) {
                Ordering::Greater => (self.neg, sub_mag(&a, &b)),
                Ordering::Less => (other.neg, sub_mag(&b, &a)),
                Ordering::Equal => (false, "0".into()),
            }
        };
        let digits = digits.trim_start_matches('0');
        if digits.is_empty() {
            ExactDec { neg: false, digits: "0".into(), scale: scale.max(0) }
        } else {
            ExactDec { neg, digits: digits.to_string(), scale }
        }
    }

    pub fn sub(&self, other: &ExactDec) -> ExactDec {
        let flipped = ExactDec { neg: !other.neg && !other.is_zero(), ..other.clone() };
        self.add(&flipped)
    }

    pub fn mul(&self, other: &ExactDec) -> ExactDec {
        if self.is_zero() || other.is_zero() {
            return ExactDec { neg: false, digits: "0".into(), scale: (self.scale + other.scale).max(0) };
        }
        ExactDec {
            neg: self.neg != other.neg,
            digits: mul_mag(&self.digits, &other.digits),
            scale: self.scale + other.scale,
        }
    }

    pub fn cmp_exact(&self, other: &ExactDec) -> Ordering {
        match (self.neg, other.neg) {
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        let mag = match (self.is_zero(), other.is_zero()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => {
                // position of the decimal point decides first, then the digits
                let ea = self.digits.len() as i64 - self.scale;
                let eb = other.digits.len() as i64 - other.scale;
                ea.cmp(&eb).then_with(|| {
                    let n = self.digits.len().max(other.digits.len());
                    let a = format!("{:0<n$}", self.digits);
                    let b = format!("{:0<n$}", other.digits);
                    a.cmp(&b)
                })
            }
        };
        if self.neg {
            mag.reverse()
        } else {
            mag
        }
    }

    /// Exact quotient by a count (AVG), when it terminates within
    /// `extra_scale` digits past this value's scale. Trailing zeros are
    /// trimmed but not below this value's own scale.
    pub fn div_exact(&self, n: u64, extra_scale: i64) -> Option<ExactDec> {
        if n == 0 {
            return None;
        }
        let num = format!("{}{}", self.digits, "0".repeat(extra_scale.max(0) as usize));
        let (q, rem) = divmod_small(&num, n);
        if rem != 0 {
            return None;
        }
        let mut out = ExactDec { neg: self.neg && q != "0", digits: q, scale: self.scale + extra_scale.max(0) };
        let floor = self.scale.max(0);
        while out.scale > floor && out.digits.len() > 1 && out.digits.ends_with('0') {
            out.digits.pop();
            out.scale -= 1;
        }
        Some(out)
    }

    /// Quotient by a count rounded half away from zero at `target_scale`
    /// (AVG of a non-terminating decimal: Spark rounds at scale + 4).
    pub fn div_rounded(&self, n: u64, target_scale: i64) -> ExactDec {
        if n == 0 || self.is_zero() {
            return ExactDec { neg: false, digits: "0".into(), scale: target_scale.max(0) };
        }
        // unscaled quotient = round(digits * 10^(target_scale - scale) / n)
        let shift = target_scale - self.scale;
        let (num, den): (String, u128) = if shift >= 0 {
            (format!("{}{}", self.digits, "0".repeat(shift as usize)), n as u128)
        } else if shift >= -18 {
            (self.digits.clone(), n as u128 * 10u128.pow((-shift) as u32))
        } else {
            return ExactDec { neg: false, digits: "0".into(), scale: target_scale.max(0) };
        };
        // long division by a u128 denominator
        let mut q = String::with_capacity(num.len());
        let mut rem: u128 = 0;
        for b in num.bytes() {
            let cur = rem * 10 + (b - b'0') as u128;
            let d = cur / den;
            rem = cur % den;
            if !q.is_empty() || d > 0 {
                q.push((b'0' + d as u8) as char);
            }
        }
        if q.is_empty() {
            q = "0".into();
        }
        if rem * 2 >= den {
            q = add_mag(&q, "1");
        }
        let q = q.trim_start_matches('0');
        if q.is_empty() {
            ExactDec { neg: false, digits: "0".into(), scale: target_scale.max(0) }
        } else {
            ExactDec { neg: self.neg, digits: q.to_string(), scale: target_scale }
        }
    }
}

fn cmp_mag(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn add_mag(a: &str, b: &str) -> String {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
    let (mut i, mut j, mut carry) = (a.len(), b.len(), 0u8);
    while i > 0 || j > 0 || carry > 0 {
        let da = if i > 0 {
            i -= 1;
            a[i] - b'0'
        } else {
            0
        };
        let db = if j > 0 {
            j -= 1;
            b[j] - b'0'
        } else {
            0
        };
        let s = da + db + carry;
        out.push(b'0' + s % 10);
        carry = s / 10;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `a - b` for magnitudes with a >= b.
fn sub_mag(a: &str, b: &str) -> String {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut out = Vec::with_capacity(a.len());
    let (mut i, mut j, mut borrow) = (a.len(), b.len(), 0i16);
    while i > 0 {
        i -= 1;
        let db = if j > 0 {
            j -= 1;
            (b[j] - b'0') as i16
        } else {
            0
        };
        let mut d = (a[i] - b'0') as i16 - db - borrow;
        if d < 0 {
            d += 10;
            borrow = 1;
        } else {
            borrow = 0;
        }
        out.push(b'0' + d as u8);
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn mul_mag(a: &str, b: &str) -> String {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut acc = vec![0u32; a.len() + b.len()];
    for (i, &da) in a.iter().enumerate() {
        for (j, &db) in b.iter().enumerate() {
            acc[i + j + 1] += (da - b'0') as u32 * (db - b'0') as u32;
        }
    }
    for k in (1..acc.len()).rev() {
        acc[k - 1] += acc[k] / 10;
        acc[k] %= 10;
    }
    let s: String = acc.iter().map(|d| (b'0' + *d as u8) as char).collect();
    let s = s.trim_start_matches('0');
    if s.is_empty() {
        "0".into()
    } else {
        s.to_string()
    }
}

fn divmod_small(a: &str, n: u64) -> (String, u64) {
    let mut out = String::with_capacity(a.len());
    let mut rem: u128 = 0;
    for b in a.bytes() {
        let cur = rem * 10 + (b - b'0') as u128;
        let q = cur / n as u128;
        rem = cur % n as u128;
        if !out.is_empty() || q > 0 {
            out.push((b'0' + q as u8) as char);
        }
    }
    (if out.is_empty() { "0".into() } else { out }, rem as u64)
}

/// Decimal type of an expression, if it has one: `(scale, is_decimal)`.
/// CAST AS DECIMAL(p,s) and decimal literals are decimal-typed; integer
/// literals are neutral (scale 0, not decimal); `+ - *` of known operands is
/// decimal-typed when either side is. Columns and other expressions are
/// unknown (`None`) — a DOUBLE column keeps IEEE arithmetic.
pub fn decimal_expr_scale(e: &crate::ast::Expr) -> Option<(i64, bool)> {
    decimal_expr_scale_with(e, &|_| None)
}

/// `decimal_expr_scale` where `col` gives the scale of a column known to be DECIMAL.
pub fn decimal_expr_scale_with(
    e: &crate::ast::Expr,
    col: &dyn Fn(&crate::ast::Expr) -> Option<i64>,
) -> Option<(i64, bool)> {
    use crate::ast::{BinOpKind, Expr};
    match e {
        Expr::Int(_) => Some((0, false)),
        Expr::Col(_) | Expr::QualCol(..) => col(e).map(|s| (s, true)),
        // exact decimal text: a big decimal literal, or a quoted decimal with
        // a fraction (plain integer text stays VARCHAR-typed here)
        Expr::Str(s) if s.contains('.') || s.trim_start_matches(['-', '+']).len() > 15 => {
            ExactDec::parse(s).map(|d| (d.scale, true))
        }
        Expr::Float(f) if f.is_finite() => {
            let t = format!("{f}");
            let scale = t.split_once('.').map_or(0, |(_, frac)| frac.len() as i64);
            Some((scale, true))
        }
        Expr::FuncCall { name, args } if matches!(name.as_str(), "CAST" | "TRY_CAST" | "CONVERT") => {
            match args.get(1) {
                Some(Expr::Col(t)) if matches!(t.as_str(), "DECIMAL" | "NUMERIC" | "DEC") => Some((
                    match args.get(3) {
                        Some(Expr::Int(s)) => *s,
                        _ => 0,
                    },
                    true,
                )),
                _ => None,
            }
        }
        Expr::BinOp { op, left, right } if matches!(op, BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul) => {
            let (ls, ld) = decimal_expr_scale_with(left, col)?;
            let (rs, rd) = decimal_expr_scale_with(right, col)?;
            if !ld && !rd {
                return None;
            }
            let scale = if matches!(op, BinOpKind::Mul) { ls + rs } else { ls.max(rs) };
            Some((scale, true))
        }
        _ => None,
    }
}

/// One operand as an exact decimal: text parsed exactly, integers exactly,
/// doubles at their declared decimal scale when known, else shortest form.
pub fn exact_operand(v: &V, scale: Option<i64>) -> Option<ExactDec> {
    match v {
        V::Str(s) => ExactDec::parse(s),
        V::Int(i) => Some(ExactDec::from_i64(*i)),
        V::Float(f) => match scale {
            Some(s) => ExactDec::from_f64_at_scale(*f, s),
            None => ExactDec::from_f64_shortest(*f),
        },
        _ => None,
    }
}

/// Exact `+ - *` when the operands are decimal-typed (decimal literal,
/// CAST AS DECIMAL, exact decimal text) or either value is decimal text
/// (a DECIMAL column): computed on digit strings, never through f64.
/// `None` = not a decimal operation (DOUBLE arithmetic stays IEEE).
/// A decimal operand beyond the exact cap is a loud error, not a rounding.
pub fn decimal_binop(
    op: &crate::ast::BinOpKind,
    le: &crate::ast::Expr,
    re: &crate::ast::Expr,
    lv: &V,
    rv: &V,
) -> Option<V> {
    use crate::ast::BinOpKind;
    if !matches!(op, BinOpKind::Add | BinOpKind::Sub | BinOpKind::Mul) {
        return None;
    }
    if matches!(lv, V::Null) || matches!(rv, V::Null) {
        return None;
    }
    let (ld, rd) = (decimal_expr_scale(le), decimal_expr_scale(re));
    let typed = match (ld, rd) {
        (Some((_, a)), Some((_, b))) => a || b,
        _ => false,
    };
    let texty = |v: &V| matches!(v, V::Str(s) if ExactDec::looks_decimal(s));
    let numeric = |v: &V| matches!(v, V::Int(_) | V::Float(_)) || texty(v);
    if !(typed || texty(lv) && numeric(rv) || texty(rv) && numeric(lv)) {
        return None;
    }
    let operand = |v: &V, d: Option<(i64, bool)>| -> Option<ExactDec> {
        match v {
            V::Str(s) => ExactDec::parse(s),
            _ => exact_operand(v, d.map(|(scale, _)| scale)),
        }
    };
    let (Some(a), Some(b)) = (operand(lv, ld), operand(rv, rd)) else {
        // a decimal-looking operand we cannot take exactly (beyond the cap)
        // must not fall through to silent f64 rounding
        if texty(lv) || texty(rv) {
            set_error("decimal arithmetic: operand exceeds the exact-decimal limit; refusing to silently round it");
            return Some(V::Null);
        }
        return None;
    };
    let out = match op {
        BinOpKind::Add => a.add(&b),
        BinOpKind::Sub => a.sub(&b),
        _ => a.mul(&b),
    };
    // decimal text in, exact text out (scale preserved); numeric operands
    // keep a double result when one reproduces the exact value
    Some(if matches!(lv, V::Str(_)) || matches!(rv, V::Str(_)) { V::Str(out.to_text()) } else { out.to_value() })
}

/// Exact SUM / AVG over decimal values, or `None` when the inputs are not
/// decimal (integer sums and DOUBLE aggregates keep their existing paths).
/// `declared_scale` is the scale of a decimal-typed argument expression
/// (CAST AS DECIMAL, decimal literal); without it, decimal-text inputs
/// (DECIMAL columns) still aggregate exactly. AVG is exact when the quotient
/// terminates, otherwise rounded half away from zero at scale + 4 (Spark).
///
/// The result is a number (docs/SUM_TEXT_NUMERIC.md): a double when one reproduces the exact value, so every
/// consumer (ORDER BY, comparisons, MIN/MAX, windows, derived tables) sees a numeric value; exact text only
/// when no double can. `free_text`: the text values have no common scale (a VARCHAR of numbers, not a DECIMAL
/// column), so digits past a double's precision are not significant and the nearest double is the result.
pub fn exact_sum_avg(
    name: &str,
    vals: &[&V],
    declared_scale: Option<i64>,
    free_text: bool,
) -> Option<Result<V, String>> {
    if vals.is_empty() {
        return None;
    }
    let any_text = vals.iter().any(|v| matches!(v, V::Str(_)));
    if declared_scale.is_none() {
        if !any_text {
            return None;
        }
        // untyped text aggregates keep the old coercion unless every text
        // value is decimal-looking
        if vals.iter().any(|v| matches!(v, V::Str(s) if !ExactDec::looks_decimal(s))) {
            return None;
        }
    }
    let mut sum = ExactDec { neg: false, digits: "0".into(), scale: 0 };
    let mut in_scale = declared_scale.unwrap_or(0);
    for v in vals {
        let d = match v {
            V::Str(s) => ExactDec::parse(s),
            V::Int(i) => Some(ExactDec::from_i64(*i)),
            V::Float(f) => exact_operand(v, declared_scale).filter(|_| f.is_finite()),
            _ => None,
        };
        let Some(d) = d else {
            return Some(Err(format!(
                "{name}: decimal input cannot be represented exactly; refusing to silently round it"
            )));
        };
        in_scale = in_scale.max(d.scale);
        sum = sum.add(&d);
    }
    let out = if name == "AVG" {
        let n = vals.len() as u64;
        match sum.div_exact(n, 38) {
            // exact quotient, but keep at least the input scale (0.10, 0.20 -> 0.15; 1.00, 3.00 -> 2.00)
            Some(q) if q.scale >= in_scale => q,
            Some(q) => {
                let pad = in_scale - q.scale;
                if q.is_zero() {
                    ExactDec { scale: in_scale.max(0), ..q }
                } else {
                    ExactDec { digits: format!("{}{}", q.digits, "0".repeat(pad as usize)), scale: in_scale, ..q }
                }
            }
            // a VARCHAR of numbers has no scale to round at: enough digits for the nearest double
            None => sum.div_rounded(n, in_scale.max(0) + if free_text { 40 } else { 4 }),
        }
    } else {
        sum
    };
    if free_text && out.int_digits() <= 15 {
        if let Ok(f) = out.to_text().parse::<f64>() {
            return Some(Ok(V::Float(if f == 0.0 { 0.0 } else { f })));
        }
    }
    Some(Ok(out.to_value()))
}

/// Exact decimal text produced by arithmetic as an engine value: a double when one reproduces it.
pub fn decimal_text_value(v: V) -> V {
    match &v {
        V::Str(s) => ExactDec::parse(s).map(|d| d.to_value()).unwrap_or(v),
        _ => v,
    }
}

/// The common non-zero scale of a text column whose values are all plain decimals: the form DECIMAL columns
/// arrive in from Parquet. `None` for any other text.
pub fn fixed_scale<'a>(mut vals: impl Iterator<Item = &'a str>) -> Option<i64> {
    let scale = |s: &str| -> Option<i64> {
        let (i, f) = s.strip_prefix('-').unwrap_or(s).split_once('.')?;
        let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
        if digits(i) && digits(f) {
            Some(f.len() as i64)
        } else {
            None
        }
    };
    let first = scale(vals.next()?)?;
    if vals.all(|s| scale(s) == Some(first)) {
        Some(first)
    } else {
        None
    }
}

/// Exact values of a text column that holds decimals too wide for a double (`None` for every other column).
/// Such a column is numeric (exact SUM / AVG results, wide DECIMAL columns), so it is ordered by these values
/// and not as text. Digit-only wide values count too (a SUM past 15 digits, `CAST(.. AS DECIMAL(38,0))`):
/// every value in the column must parse as a plain decimal, and cell comparison already reads such text
/// numerically (`cmp_decimal_text`), so ordering it as text would contradict `WHERE`.
fn wide_decimals(c: &kore_core::ColumnData) -> Option<Vec<Option<ExactDec>>> {
    let kore_core::ColumnData::Str(v) = c else { return None };
    if !v.iter().flatten().any(|s| may_be_wide_decimal(s)) {
        return None;
    }
    let mut wide = false;
    let mut out = Vec::with_capacity(v.len());
    for s in v {
        out.push(match s {
            None => None,
            Some(s) => {
                if !s.as_bytes().first().is_some_and(|b| b.is_ascii_digit() || *b == b'-') {
                    return None;
                }
                let d = ExactDec::parse(s)?;
                wide |= matches!(d.to_value(), V::Str(_));
                Some(d)
            }
        });
    }
    if wide {
        Some(out)
    } else {
        None
    }
}

/// Order-preserving integer ranks of a `wide_decimals` column (equal values share a rank, NULL stays NULL).
pub fn wide_decimal_ranks(c: &kore_core::ColumnData) -> Option<kore_core::ColumnData> {
    let v = wide_decimals(c)?;
    let mut ix: Vec<usize> = (0..v.len()).filter(|&i| v[i].is_some()).collect();
    let cmp = |a: usize, b: usize| match (&v[a], &v[b]) {
        (Some(x), Some(y)) => x.cmp_exact(y),
        _ => Ordering::Equal,
    };
    ix.sort_by(|&a, &b| cmp(a, b));
    let mut out = vec![None; v.len()];
    let mut rank = 0i64;
    for (k, &i) in ix.iter().enumerate() {
        if k > 0 && cmp(ix[k - 1], i) != Ordering::Equal {
            rank += 1;
        }
        out[i] = Some(rank);
    }
    Some(kore_core::ColumnData::Int64(out))
}

fn wrap(i: i64, bits: u32) -> i64 {
    match bits {
        32 => i as i32 as i64,
        16 => i as i16 as i64,
        8 => i as i8 as i64,
        _ => i,
    }
}

fn sat(f: f64, bits: u32) -> i64 {
    let (lo, hi) = (-(1i64 << (bits - 1)) as f64, ((1i64 << (bits - 1)) - 1) as f64);
    f.trunc().max(lo).min(hi) as i64
}

// ─── rounding ─────────────────────────────────────────────────────────────────

/// Round to `scale` decimal places, ties away from zero, working on the shortest decimal
/// representation of the double (so 1.005 rounds to 1.01 as Spark's BigDecimal does).
pub fn round_half_up(f: f64, scale: i64) -> f64 {
    round_dec(f, scale, false)
}
pub fn round_half_even(f: f64, scale: i64) -> f64 {
    round_dec(f, scale, true)
}

fn round_dec(f: f64, scale: i64, even: bool) -> f64 {
    if !f.is_finite() || f == 0.0 {
        return f;
    }
    let neg = f < 0.0;
    let s = format!("{:e}", f.abs());
    let (mant, exp) = s.split_once('e').unwrap();
    let e: i64 = exp.parse().unwrap();
    let digits: Vec<u8> = mant.bytes().filter(|b| b.is_ascii_digit()).map(|b| b - b'0').collect();
    let keep = e + 1 + scale; // number of leading digits kept
    let k: u128 = if keep < 0 {
        0
    } else if keep as usize >= digits.len() {
        return f;
    } else {
        let keep = keep as usize;
        let mut k: u128 = digits[..keep].iter().fold(0u128, |a, &d| a * 10 + d as u128);
        let next = digits[keep];
        let rest_zero = digits[keep + 1..].iter().all(|&d| d == 0);
        let up = if next > 5 || (next == 5 && !rest_zero) {
            true
        } else if next == 5 {
            if even {
                k % 2 == 1
            } else {
                true
            }
        } else {
            false
        };
        if up {
            k += 1;
        }
        k
    };
    let r = k as f64 / 10f64.powi(scale as i32);
    let r = if scale < 0 { k as f64 * 10f64.powi((-scale) as i32) } else { r };
    if neg {
        -r
    } else {
        r
    }
}

// ─── dates ────────────────────────────────────────────────────────────────────

pub fn to_dt(v: &V) -> Option<Dt> {
    match v {
        V::Str(s) => dt::parse(s),
        V::Int(i) => dt::from_yyyymmdd(*i),
        _ => None,
    }
}

fn date_v(d: Dt) -> V {
    V::Str(dt::fmt_date(d.days))
}
fn ts_v(d: Dt) -> V {
    V::Str(dt::fmt_ts(d.days, d.secs, d.nanos))
}

pub fn date_part(field: &str, d: &Dt) -> Option<V> {
    let (y, m, day) = d.ymd();
    Some(V::Int(match field.trim().to_ascii_lowercase().as_str() {
        "year" | "years" | "y" | "yyyy" | "yy" | "yr" => y,
        "quarter" | "qtr" => (m - 1) / 3 + 1,
        "month" | "months" | "mon" | "mm" => m,
        "week" | "weeks" | "w" => d.iso_week(),
        "day" | "days" | "d" | "dd" | "dayofmonth" => day,
        "dayofweek" | "dow" => (d.weekday() + 1) % 7 + 1,
        "dayofweek_iso" | "isodow" => d.weekday() + 1,
        "doy" | "dayofyear" => d.day_of_year(),
        "hour" | "hours" | "h" | "hh" => d.secs / 3600,
        "minute" | "minutes" | "min" | "mi" => (d.secs / 60) % 60,
        "second" | "seconds" | "sec" | "s" | "ss" => d.secs % 60,
        "epoch" => d.epoch_secs(),
        _ => return None,
    }))
}

// ─── strings ──────────────────────────────────────────────────────────────────

fn substr(s: &str, start: i64, len: Option<i64>) -> String {
    // ASCII text (the common case) slices by bytes without materialising a char vector
    if s.is_ascii() {
        let n = s.len() as i64;
        let from = if start > 0 {
            start - 1
        } else if start < 0 {
            n + start
        } else {
            0
        };
        let (lo, hi) = match len {
            Some(l) if l <= 0 => return String::new(),
            Some(l) => (from, from.saturating_add(l)),
            None => (from, n),
        };
        let (lo, hi) = (lo.max(0), hi.min(n));
        return if lo >= hi { String::new() } else { s[lo as usize..hi as usize].to_string() };
    }
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len() as i64;
    // 1-based; 0 behaves like 1; negative counts from the end
    let from = if start > 0 {
        start - 1
    } else if start < 0 {
        n + start
    } else {
        0
    };
    let (lo, hi) = match len {
        Some(l) if l <= 0 => return String::new(),
        Some(l) => (from, from.saturating_add(l)),
        None => (from, n),
    };
    let (lo, hi) = (lo.max(0), hi.min(n));
    if lo >= hi {
        String::new()
    } else {
        chars[lo as usize..hi as usize].iter().collect()
    }
}

fn pad(s: &str, len: i64, p: &str, left: bool) -> String {
    if len <= 0 {
        return String::new();
    }
    let len = len as usize;
    let n = s.chars().count();
    if n >= len {
        return s.chars().take(len).collect();
    }
    if p.is_empty() {
        return s.to_string();
    }
    let fill: String = p.chars().cycle().take(len - n).collect();
    if left {
        format!("{fill}{s}")
    } else {
        format!("{s}{fill}")
    }
}

fn trim_chars(s: &str, set: &str, lead: bool, trail: bool) -> String {
    let f = |c: char| set.contains(c);
    let mut t: &str = s;
    if lead {
        t = t.trim_start_matches(f);
    }
    if trail {
        t = t.trim_end_matches(f);
    }
    t.to_string()
}

thread_local! {
    static EVAL_ERROR: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Record a failure raised while evaluating a scalar function (the row interpreter has no error channel); the
/// operator that ran the expression picks it up with `take_error`.
pub fn set_error(msg: impl Into<String>) {
    EVAL_ERROR.with(|e| {
        let mut e = e.borrow_mut();
        if e.is_none() {
            *e = Some(msg.into());
        }
    });
}

pub fn take_error() -> Option<String> {
    EVAL_ERROR.with(|e| e.borrow_mut().take())
}

fn regex_of(p: &str) -> Option<regex::Regex> {
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::HashMap<String, Option<regex::Regex>>> = std::cell::RefCell::new(Default::default());
    }
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(r) = c.get(p) {
            return r.clone();
        }
        let r = regex::Regex::new(p).map_err(|e| set_error(format!("unsupported regular expression '{p}': {e}"))).ok();
        if c.len() > 256 {
            c.clear();
        }
        c.insert(p.to_string(), r.clone());
        r
    })
}

/// Java-style `$1` group references in a replacement string become Rust `${1}`.
fn java_replacement(r: &str) -> String {
    let mut out = String::new();
    let cs: Vec<char> = r.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '\\' && i + 1 < cs.len() {
            if cs[i + 1] == '$' {
                out.push_str("$$");
            } else {
                out.push(cs[i + 1]);
            }
            i += 2;
            continue;
        }
        if cs[i] == '$' && i + 1 < cs.len() && cs[i + 1].is_ascii_digit() {
            out.push_str("${");
            out.push(cs[i + 1]);
            out.push('}');
            i += 2;
            continue;
        }
        out.push(cs[i]);
        i += 1;
    }
    out
}

/// `get_json_object(json, '$.a.b[0].c')` on the JSONPath subset Spark documents (keys, ['keys'], [index]).
fn json_get(json: &str, path: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let p = path.strip_prefix('$')?;
    let cs: Vec<char> = p.chars().collect();
    let mut cur = &v;
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '.' => {
                i += 1;
                let st = i;
                while i < cs.len() && cs[i] != '.' && cs[i] != '[' {
                    i += 1;
                }
                let key: String = cs[st..i].iter().collect();
                cur = cur.get(&key)?;
            }
            '[' => {
                i += 1;
                if cs.get(i) == Some(&'\'') {
                    i += 1;
                    let st = i;
                    while i < cs.len() && cs[i] != '\'' {
                        i += 1;
                    }
                    let key: String = cs[st..i].iter().collect();
                    i += 1; // closing quote
                    cur = cur.get(&key)?;
                } else {
                    let st = i;
                    while i < cs.len() && cs[i] != ']' {
                        i += 1;
                    }
                    let idx: usize = cs[st..i].iter().collect::<String>().trim().parse().ok()?;
                    cur = cur.get(idx)?;
                }
                if cs.get(i) != Some(&']') {
                    return None;
                }
                i += 1;
            }
            _ => return None,
        }
    }
    match cur {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn to_base(mut n: u64, base: u32) -> String {
    if n == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while n > 0 {
        digits.push(std::char::from_digit((n % base as u64) as u32, base).unwrap().to_ascii_uppercase());
        n /= base as u64;
    }
    digits.iter().rev().collect()
}

fn levenshtein(a: &str, b: &str) -> i64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + if a[i - 1] == b[j - 1] { 0 } else { 1 });
        }
        prev = cur;
    }
    prev[b.len()] as i64
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for ch in bytes.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if ch.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if ch.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn java_format(fmt: &str, args: &[V]) -> String {
    let cs: Vec<char> = fmt.chars().collect();
    let mut out = String::new();
    let (mut i, mut ai) = (0, 0);
    while i < cs.len() {
        if cs[i] != '%' {
            out.push(cs[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= cs.len() {
            break;
        }
        if cs[i] == '%' {
            out.push('%');
            i += 1;
            continue;
        }
        if cs[i] == 'n' {
            out.push('\n');
            i += 1;
            continue;
        }
        let mut flags = String::new();
        while i < cs.len() && "-+0 ,#(".contains(cs[i]) {
            flags.push(cs[i]);
            i += 1;
        }
        let mut width = String::new();
        while i < cs.len() && cs[i].is_ascii_digit() {
            width.push(cs[i]);
            i += 1;
        }
        let mut prec: Option<usize> = None;
        if i < cs.len() && cs[i] == '.' {
            i += 1;
            let mut p = String::new();
            while i < cs.len() && cs[i].is_ascii_digit() {
                p.push(cs[i]);
                i += 1;
            }
            prec = p.parse().ok();
        }
        let Some(&conv) = cs.get(i) else { break };
        i += 1;
        let arg = args.get(ai).cloned().unwrap_or(V::Null);
        ai += 1;
        let mut body = match conv {
            'd' => match int(&arg) {
                Some(n) => {
                    let mut s = n.abs().to_string();
                    if flags.contains(',') {
                        s = group3(&s);
                    }
                    if n < 0 {
                        format!("-{s}")
                    } else if flags.contains('+') {
                        format!("+{s}")
                    } else {
                        s
                    }
                }
                None => "null".into(),
            },
            'f' => match num(&arg) {
                Some(x) => {
                    let mut s = format!("{:.*}", prec.unwrap_or(6), x.abs());
                    if flags.contains(',') {
                        let (a, b) = s
                            .split_once('.')
                            .map(|(a, b)| (a.to_string(), format!(".{b}")))
                            .unwrap_or((s.clone(), String::new()));
                        s = format!("{}{}", group3(&a), b);
                    }
                    if x < 0.0 {
                        format!("-{s}")
                    } else if flags.contains('+') {
                        format!("+{s}")
                    } else {
                        s
                    }
                }
                None => "null".into(),
            },
            'e' | 'E' => num(&arg)
                .map(|x| {
                    // Java: d.dddddde+XX (sign and at least two exponent digits)
                    let s = format!("{:.*e}", prec.unwrap_or(6), x);
                    let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
                    let ev: i32 = e.parse().unwrap_or(0);
                    let r = format!("{m}e{}{:02}", if ev < 0 { '-' } else { '+' }, ev.abs());
                    if conv == 'E' {
                        r.to_uppercase()
                    } else {
                        r
                    }
                })
                .unwrap_or("null".into()),
            'o' => int(&arg).map(|n| format!("{:o}", n)).unwrap_or("null".into()),
            's' | 'S' => {
                let s = to_str(&arg).unwrap_or("null".into());
                let s = match prec {
                    Some(p) => s.chars().take(p).collect(),
                    None => s,
                };
                if conv == 'S' {
                    s.to_uppercase()
                } else {
                    s
                }
            }
            'x' => int(&arg).map(|n| format!("{:x}", n)).unwrap_or("null".into()),
            'X' => int(&arg).map(|n| format!("{:X}", n)).unwrap_or("null".into()),
            'c' => int(&arg).and_then(|n| char::from_u32(n as u32)).map(|c| c.to_string()).unwrap_or("null".into()),
            'b' | 'B' => match &arg {
                V::Null => "false".into(),
                V::Bool(b) => b.to_string(),
                _ => "true".into(),
            },
            _ => String::new(),
        };
        if let Ok(w) = width.parse::<usize>() {
            let n = body.chars().count();
            if n < w {
                let fill = w - n;
                if flags.contains('-') {
                    body.push_str(&" ".repeat(fill));
                } else if flags.contains('0') && matches!(conv, 'd' | 'f') {
                    let (sign, digits) = if body.starts_with('-') || body.starts_with('+') {
                        body.split_at(1)
                    } else {
                        ("", body.as_str())
                    };
                    body = format!("{sign}{}{digits}", "0".repeat(fill));
                } else {
                    body = format!("{}{body}", " ".repeat(fill));
                }
            }
        }
        out.push_str(&body);
    }
    out
}

fn group3(digits: &str) -> String {
    let n = digits.len();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (n - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

// ─── the function table ───────────────────────────────────────────────────────

/// Functions that must see their arguments unevaluated (handled by the executor).
pub fn is_lazy(name: &str) -> bool {
    matches!(
        name,
        "COALESCE" | "NVL" | "IFNULL" | "IF" | "IIF" | "NVL2" | "SEQUENCE" | "INTERVAL" | "GROUPING" | "GROUPING_ID"
    )
}

/// Evaluate a pure scalar function. None = not a function of this library.
pub fn call(name: &str, a: &[V]) -> Option<V> {
    let arg = |i: usize| a.get(i).unwrap_or(&V::Null);
    let n = a.len();
    let s = |i: usize| to_str(arg(i));
    let f = |i: usize| num(arg(i));
    let k = |i: usize| int(arg(i));
    // NULL-propagating helper: all listed arguments must be non-NULL
    macro_rules! nn { ($($i:expr),*) => { $( if matches!(arg($i), V::Null) { return Some(V::Null); } )* } }
    macro_rules! get {
        ($e:expr) => {
            match $e {
                Some(v) => v,
                None => return Some(V::Null),
            }
        };
    }
    macro_rules! math1 {
        ($fun:expr) => {{
            nn!(0);
            let x = get!(f(0));
            V::Float($fun(x))
        }};
    }

    if name.starts_with("__SF_") {
        return crate::sfdialect::call(name, a);
    }
    Some(match name {
        // ── strings ──
        "UPPER" | "UCASE" => {
            nn!(0);
            V::Str(get!(s(0)).to_uppercase())
        }
        "LOWER" | "LCASE" => {
            nn!(0);
            V::Str(get!(s(0)).to_lowercase())
        }
        "LENGTH" | "CHAR_LENGTH" | "CHARACTER_LENGTH" | "LEN" => {
            nn!(0);
            V::Int(get!(s(0)).chars().count() as i64)
        }
        "OCTET_LENGTH" => {
            nn!(0);
            V::Int(get!(s(0)).len() as i64)
        }
        "BIT_LENGTH" => {
            nn!(0);
            V::Int(get!(s(0)).len() as i64 * 8)
        }
        "TRIM" | "BTRIM" => {
            nn!(0);
            if n >= 2 {
                nn!(1);
                V::Str(trim_chars(&get!(s(0)), &get!(s(1)), true, true))
            } else {
                V::Str(trim_chars(&get!(s(0)), " ", true, true))
            }
        }
        // Spark: ltrim(trimStr, str) / rtrim(trimStr, str), btrim(str, trimStr)
        "LTRIM" => {
            nn!(0);
            if n >= 2 {
                nn!(1);
                V::Str(trim_chars(&get!(s(1)), &get!(s(0)), true, false))
            } else {
                V::Str(trim_chars(&get!(s(0)), " ", true, false))
            }
        }
        "RTRIM" => {
            nn!(0);
            if n >= 2 {
                nn!(1);
                V::Str(trim_chars(&get!(s(1)), &get!(s(0)), false, true))
            } else {
                V::Str(trim_chars(&get!(s(0)), " ", false, true))
            }
        }
        "__TRIM_BOTH" | "__TRIM_LEADING" | "__TRIM_TRAILING" => {
            // TRIM(BOTH|LEADING|TRAILING chars FROM str) is rewritten by the parser to (str, chars)
            nn!(0, 1);
            V::Str(trim_chars(&get!(s(0)), &get!(s(1)), name != "__TRIM_TRAILING", name != "__TRIM_LEADING"))
        }
        "SPLIT" => {
            nn!(0, 1);
            let (text, pat) = (get!(s(0)), get!(s(1)));
            let limit = if n >= 3 { get!(k(2)) } else { -1 };
            let re = get!(regex_of(&pat));
            let parts: Vec<&str> =
                if limit > 0 { re.splitn(&text, limit as usize).collect() } else { re.split(&text).collect() };
            crate::arrays::encode(&parts.into_iter().map(|p| V::Str(p.to_string())).collect::<Vec<_>>())
        }
        "SUBSTR" | "SUBSTRING" | "MID" => {
            nn!(0, 1);
            let st = get!(s(0));
            let start = get!(k(1));
            let len = if n >= 3 {
                if matches!(arg(2), V::Null) {
                    return Some(V::Null);
                }
                Some(get!(k(2)))
            } else {
                None
            };
            V::Str(substr(&st, start, len))
        }
        "LEFT" => {
            nn!(0, 1);
            let l = get!(k(1));
            V::Str(if l <= 0 { String::new() } else { get!(s(0)).chars().take(l as usize).collect() })
        }
        "RIGHT" => {
            nn!(0, 1);
            let l = get!(k(1));
            let st = get!(s(0));
            let c: Vec<char> = st.chars().collect();
            V::Str(if l <= 0 { String::new() } else { c[c.len().saturating_sub(l as usize)..].iter().collect() })
        }
        "CONCAT" => {
            let mut out = String::new();
            for v in a {
                match to_str(v) {
                    Some(x) => out.push_str(&x),
                    None => return Some(V::Null),
                }
            }
            V::Str(out)
        }
        "CONCAT_WS" => {
            nn!(0);
            let sep = get!(s(0));
            // array arguments contribute their (non-NULL) elements
            let mut parts: Vec<String> = Vec::new();
            for v in &a[1..] {
                match crate::arrays::decode(v) {
                    Some(items) => parts.extend(items.iter().filter_map(to_str)),
                    None => {
                        if let Some(t) = to_str(v) {
                            parts.push(t);
                        }
                    }
                }
            }
            V::Str(parts.join(&sep))
        }
        "REPLACE" => {
            nn!(0, 1);
            let from = get!(s(1));
            let to = if n >= 3 {
                nn!(2);
                get!(s(2))
            } else {
                String::new()
            };
            let st = get!(s(0));
            V::Str(if from.is_empty() { st } else { st.replace(&from, &to) })
        }
        "REPEAT" => {
            nn!(0, 1);
            let c = get!(k(1));
            V::Str(if c <= 0 { String::new() } else { get!(s(0)).repeat(c as usize) })
        }
        "REVERSE" => {
            nn!(0);
            if crate::arrays::is_array(arg(0)) {
                return crate::arrays::call("REVERSE", a);
            }
            V::Str(get!(s(0)).chars().rev().collect())
        }
        "LPAD" => {
            nn!(0, 1);
            let p = if n >= 3 { get!(s(2)) } else { " ".into() };
            V::Str(pad(&get!(s(0)), get!(k(1)), &p, true))
        }
        "RPAD" => {
            nn!(0, 1);
            let p = if n >= 3 { get!(s(2)) } else { " ".into() };
            V::Str(pad(&get!(s(0)), get!(k(1)), &p, false))
        }
        "INSTR" | "STRPOS" => {
            nn!(0, 1);
            let h = get!(s(0));
            let nd = get!(s(1));
            V::Int(h.find(&nd).map(|p| h[..p].chars().count() as i64 + 1).unwrap_or(0))
        }
        "CHARINDEX" => {
            nn!(0, 1);
            let nd = get!(s(0));
            let h = get!(s(1));
            // CHARINDEX(sub, s, start): search from character `start` (1-based), the position stays absolute
            let skip = if n >= 3 && !crate::testing::no_charindex_start() {
                nn!(2);
                (get!(k(2)) - 1).max(0) as usize
            } else {
                0
            };
            let off = h.char_indices().nth(skip).map(|(b, _)| b);
            match off {
                None => V::Int(0),
                Some(b) => {
                    V::Int(h[b..].find(&nd).map(|p| (skip + h[b..b + p].chars().count()) as i64 + 1).unwrap_or(0))
                }
            }
        }
        "LOCATE" | "POSITION" => {
            nn!(0, 1);
            let nd = get!(s(0));
            let h = get!(s(1));
            let from = if n >= 3 { get!(k(2)).max(1) as usize - 1 } else { 0 };
            let hc: Vec<char> = h.chars().collect();
            if from > hc.len() {
                V::Int(0)
            } else {
                let tail: String = hc[from..].iter().collect();
                V::Int(tail.find(&nd).map(|p| (from + tail[..p].chars().count()) as i64 + 1).unwrap_or(0))
            }
        }
        "INITCAP" => {
            nn!(0);
            let mut out = String::new();
            let mut start = true;
            for c in get!(s(0)).chars() {
                if c.is_whitespace() {
                    start = true;
                    out.push(c);
                } else if start {
                    out.extend(c.to_uppercase());
                    start = false;
                } else {
                    out.extend(c.to_lowercase());
                }
            }
            V::Str(out)
        }
        "SPACE" => {
            nn!(0);
            V::Str(" ".repeat(get!(k(0)).max(0) as usize))
        }
        "ASCII" | "ORD" => {
            nn!(0);
            V::Int(get!(s(0)).chars().next().map(|c| c as i64).unwrap_or(0))
        }
        "CHR" | "CHAR" => {
            nn!(0);
            let c = get!(k(0));
            V::Str(if c < 0 {
                String::new()
            } else {
                char::from_u32((c % 256) as u32).map(|c| c.to_string()).unwrap_or_default()
            })
        }
        "TRANSLATE" => {
            nn!(0, 1, 2);
            let (from, to): (Vec<char>, Vec<char>) = (get!(s(1)).chars().collect(), get!(s(2)).chars().collect());
            V::Str(
                get!(s(0))
                    .chars()
                    .filter_map(|c| match from.iter().position(|&x| x == c) {
                        Some(i) => to.get(i).copied(),
                        None => Some(c),
                    })
                    .collect(),
            )
        }
        "SPLIT_PART" => {
            nn!(0, 1, 2);
            let (st, sep, idx) = (get!(s(0)), get!(s(1)), get!(k(2)));
            if idx == 0 {
                return Some(V::Null);
            }
            let parts: Vec<&str> = if sep.is_empty() { vec![st.as_str()] } else { st.split(sep.as_str()).collect() };
            let i = if idx > 0 { idx - 1 } else { parts.len() as i64 + idx };
            V::Str(if i >= 0 { parts.get(i as usize).copied().unwrap_or("").to_string() } else { String::new() })
        }
        "SUBSTRING_INDEX" => {
            nn!(0, 1, 2);
            let (st, d, c) = (get!(s(0)), get!(s(1)), get!(k(2)));
            if d.is_empty() || c == 0 {
                return Some(V::Str(String::new()));
            }
            let parts: Vec<&str> = st.split(d.as_str()).collect();
            let m = parts.len() as i64;
            V::Str(if c > 0 {
                if c >= m {
                    st
                } else {
                    parts[..c as usize].join(&d)
                }
            } else if -c >= m {
                st
            } else {
                parts[(m + c) as usize..].join(&d)
            })
        }
        "OVERLAY" => {
            nn!(0, 1, 2);
            let (st, rep, pos) = (get!(s(0)), get!(s(1)), get!(k(2)));
            let len = if n >= 4 { get!(k(3)) } else { rep.chars().count() as i64 };
            let c: Vec<char> = st.chars().collect();
            let p = (pos - 1).clamp(0, c.len() as i64) as usize;
            let e = (p as i64 + len.max(0)).min(c.len() as i64) as usize;
            V::Str(format!("{}{}{}", c[..p].iter().collect::<String>(), rep, c[e..].iter().collect::<String>()))
        }
        "STARTSWITH" => {
            nn!(0, 1);
            V::Bool(get!(s(0)).starts_with(&get!(s(1))))
        }
        "ENDSWITH" => {
            nn!(0, 1);
            V::Bool(get!(s(0)).ends_with(&get!(s(1))))
        }
        "CONTAINS" => {
            nn!(0, 1);
            V::Bool(get!(s(0)).contains(&get!(s(1))))
        }
        "LEVENSHTEIN" => {
            nn!(0, 1);
            V::Int(levenshtein(&get!(s(0)), &get!(s(1))))
        }
        "FORMAT_STRING" | "PRINTF" => {
            nn!(0);
            V::Str(java_format(&get!(s(0)), &a[1..]))
        }
        "FORMAT_NUMBER" => {
            nn!(0, 1);
            let (x, d) = (get!(f(0)), get!(k(1)).max(0) as usize);
            // Spark documents HALF_EVEN; Rust's float formatting rounds the exact binary value, ties to even
            let r = format!("{:.*}", d, x.abs());
            let (ip, fp) =
                r.split_once('.').map(|(a, b)| (a.to_string(), format!(".{b}"))).unwrap_or((r.clone(), String::new()));
            V::Str(format!("{}{}{}", if x < 0.0 { "-" } else { "" }, group3(&ip), fp))
        }
        "BASE64" => {
            nn!(0);
            V::Str(base64(get!(s(0)).as_bytes()))
        }
        "HEX" => {
            nn!(0);
            match arg(0) {
                V::Int(i) => V::Str(format!("{:X}", i)),
                o => V::Str(get!(to_str(o)).bytes().map(|b| format!("{:02X}", b)).collect()),
            }
        }
        "UNHEX" => {
            nn!(0);
            let h = get!(s(0));
            let bytes: Option<Vec<u8>> =
                (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect();
            V::Str(String::from_utf8_lossy(&get!(bytes)).to_string())
        }
        "TO_CHAR" | "TO_VARCHAR" => {
            nn!(0);
            if n >= 2 {
                if let Some(d) = to_dt(arg(0)) {
                    return Some(V::Str(dt::format_pattern(&d, &get!(s(1)))));
                }
            }
            V::Str(get!(s(0)))
        }
        // ── regular expressions ──
        "REGEXP_REPLACE" => {
            nn!(0, 1);
            let rep = if n >= 3 { get!(s(2)) } else { String::new() };
            let re = get!(regex_of(&get!(s(1))));
            V::Str(re.replace_all(&get!(s(0)), java_replacement(&rep).as_str()).to_string())
        }
        "REGEXP_EXTRACT" => {
            nn!(0, 1);
            let idx = if n >= 3 { get!(k(2)).max(0) as usize } else { 1 };
            let re = get!(regex_of(&get!(s(1))));
            V::Str(
                re.captures(&get!(s(0))).and_then(|c| c.get(idx).map(|m| m.as_str().to_string())).unwrap_or_default(),
            )
        }
        "REGEXP_LIKE" | "RLIKE" | "REGEXP" => {
            nn!(0, 1);
            V::Bool(get!(regex_of(&get!(s(1)))).is_match(&get!(s(0))))
        }
        "REGEXP_COUNT" => {
            nn!(0, 1);
            V::Int(get!(regex_of(&get!(s(1)))).find_iter(&get!(s(0))).count() as i64)
        }
        "REGEXP_INSTR" => {
            nn!(0, 1);
            let st = get!(s(0));
            V::Int(
                get!(regex_of(&get!(s(1)))).find(&st).map(|m| st[..m.start()].chars().count() as i64 + 1).unwrap_or(0),
            )
        }
        // ── math ──
        "ABS" => match arg(0) {
            V::Int(i) => match i.checked_abs() {
                Some(v) => V::Int(v),
                None => {
                    set_error("integer overflow: ABS(BIGINT_MIN) exceeds BIGINT range");
                    V::Null
                }
            },
            V::Null => V::Null,
            o => V::Float(get!(num(o)).abs()),
        },
        "SIGN" | "SIGNUM" => {
            nn!(0);
            let x = get!(f(0));
            V::Float(if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                x
            })
        }
        "ROUND" | "BROUND" => {
            nn!(0);
            let sc = if n >= 2 {
                nn!(1);
                get!(k(1))
            } else {
                0
            };
            let even = name == "BROUND";
            match arg(0) {
                V::Int(i) => {
                    if sc >= 0 {
                        V::Int(*i)
                    } else {
                        V::Int(round_dec(*i as f64, sc, even) as i64)
                    }
                }
                o => {
                    let x = get!(num(o));
                    V::Float(round_dec(x, sc, even))
                }
            }
        }
        "FLOOR" | "CEIL" | "CEILING" => {
            nn!(0);
            if n >= 2 {
                let sc = get!(k(1));
                let x = get!(f(0));
                let m = 10f64.powi(sc as i32);
                return Some(V::Float(if name == "FLOOR" { (x * m).floor() / m } else { (x * m).ceil() / m }));
            }
            match arg(0) {
                V::Int(i) => V::Int(*i),
                o => {
                    let x = get!(num(o));
                    if x.is_finite() {
                        V::Int(if name == "FLOOR" { x.floor() } else { x.ceil() } as i64)
                    } else {
                        V::Float(x)
                    }
                }
            }
        }
        "TRUNC" if matches!(arg(0), V::Int(_) | V::Float(_)) => {
            nn!(0);
            let sc = if n >= 2 { get!(k(1)) } else { 0 };
            let m = 10f64.powi(sc as i32);
            V::Float((get!(f(0)) * m).trunc() / m)
        }
        "TRUNCATE" => {
            nn!(0);
            let sc = if n >= 2 { get!(k(1)) } else { 0 };
            let m = 10f64.powi(sc as i32);
            V::Float((get!(f(0)) * m).trunc() / m)
        }
        "SQRT" => math1!(f64::sqrt),
        "CBRT" => math1!(f64::cbrt),
        "EXP" => math1!(f64::exp),
        "EXPM1" => math1!(f64::exp_m1),
        "LN" => {
            nn!(0);
            let x = get!(f(0));
            if x <= 0.0 {
                V::Null
            } else {
                V::Float(x.ln())
            }
        }
        "LOG" if n == 1 => {
            nn!(0);
            let x = get!(f(0));
            if x <= 0.0 {
                V::Null
            } else {
                V::Float(x.ln())
            }
        }
        "LOG" => {
            nn!(0, 1);
            let (b, x) = (get!(f(0)), get!(f(1)));
            if b <= 0.0 || x <= 0.0 {
                V::Null
            } else {
                V::Float(x.ln() / b.ln())
            }
        }
        "LOG10" => {
            nn!(0);
            let x = get!(f(0));
            if x <= 0.0 {
                V::Null
            } else {
                V::Float(x.log10())
            }
        }
        "LOG2" => {
            nn!(0);
            let x = get!(f(0));
            if x <= 0.0 {
                V::Null
            } else {
                V::Float(x.log2())
            }
        }
        "LOG1P" => math1!(f64::ln_1p),
        "POWER" | "POW" => {
            nn!(0, 1);
            V::Float(get!(f(0)).powf(get!(f(1))))
        }
        "SIN" => math1!(f64::sin),
        "COS" => math1!(f64::cos),
        "TAN" => math1!(f64::tan),
        "ASIN" => math1!(f64::asin),
        "ACOS" => math1!(f64::acos),
        "ATAN" => math1!(f64::atan),
        "SINH" => math1!(f64::sinh),
        "COSH" => math1!(f64::cosh),
        "TANH" => math1!(f64::tanh),
        "COT" => math1!(|x: f64| 1.0 / x.tan()),
        "DEGREES" => math1!(f64::to_degrees),
        "RADIANS" => math1!(f64::to_radians),
        "ATAN2" => {
            nn!(0, 1);
            V::Float(get!(f(0)).atan2(get!(f(1))))
        }
        "HYPOT" => {
            nn!(0, 1);
            V::Float(get!(f(0)).hypot(get!(f(1))))
        }
        "PI" => V::Float(std::f64::consts::PI),
        "E" => V::Float(std::f64::consts::E),
        "FACTORIAL" => {
            nn!(0);
            let x = get!(k(0));
            if !(0..=20).contains(&x) {
                V::Null
            } else {
                V::Int((1..=x).product())
            }
        }
        "MOD" | "PMOD" | "REMAINDER" => {
            nn!(0, 1);
            let pm = name == "PMOD";
            match (arg(0), arg(1)) {
                (V::Int(x), V::Int(y)) => {
                    if *y == 0 {
                        V::Null
                    } else {
                        let r = x.wrapping_rem(*y);
                        V::Int(if pm && r < 0 { ((r as i128 + *y as i128) % *y as i128) as i64 } else { r })
                    }
                }
                _ => {
                    let (x, y) = (get!(f(0)), get!(f(1)));
                    if y == 0.0 {
                        V::Null
                    } else {
                        let r = x % y;
                        V::Float(if pm && r < 0.0 { (r + y) % y } else { r })
                    }
                }
            }
        }
        "DIV" => {
            nn!(0, 1);
            if let (V::Int(x), V::Int(y)) = (arg(0), arg(1)) {
                if *y == 0 {
                    V::Null
                } else {
                    match x.checked_div(*y) {
                        Some(v) => V::Int(v),
                        None => {
                            set_error(format!("integer overflow: {x} DIV {y} exceeds BIGINT range"));
                            V::Null
                        }
                    }
                }
            } else {
                let (x, y) = (get!(f(0)), get!(f(1)));
                if y == 0.0 {
                    V::Null
                } else {
                    V::Int((x / y).trunc() as i64)
                }
            }
        }
        "TRY_DIVIDE" => {
            nn!(0, 1);
            let (x, y) = (get!(f(0)), get!(f(1)));
            if y == 0.0 {
                V::Null
            } else {
                V::Float(x / y)
            }
        }
        "TRY_ADD" | "TRY_SUBTRACT" | "TRY_MULTIPLY" => {
            nn!(0, 1);
            match (arg(0), arg(1)) {
                (V::Int(x), V::Int(y)) => match name {
                    "TRY_ADD" => x.checked_add(*y),
                    "TRY_SUBTRACT" => x.checked_sub(*y),
                    _ => x.checked_mul(*y),
                }
                .map(V::Int)
                .unwrap_or(V::Null),
                _ => {
                    let (x, y) = (get!(f(0)), get!(f(1)));
                    V::Float(match name {
                        "TRY_ADD" => x + y,
                        "TRY_SUBTRACT" => x - y,
                        _ => x * y,
                    })
                }
            }
        }
        "DECODE" if n >= 3 => {
            // DECODE(expr, search1, result1, ..., [default]); NULL matches NULL
            let key = arg(0);
            let mut i = 1;
            while i + 1 < n {
                let hit = match (key, arg(i)) {
                    (V::Null, V::Null) => true,
                    (V::Null, _) | (_, V::Null) => false,
                    (a, b) => eq_vals(a, b) == Some(true),
                };
                if hit {
                    return Some(arg(i + 1).clone());
                }
                i += 2;
            }
            if i < n {
                arg(i).clone()
            } else {
                V::Null
            }
        }
        "ELT" => {
            nn!(0);
            let i = get!(k(0));
            if i < 1 || i as usize >= n {
                V::Null
            } else {
                arg(i as usize).clone()
            }
        }
        "FIELD" => {
            nn!(0);
            V::Int(a[1..].iter().position(|v| eq_vals(arg(0), v) == Some(true)).map(|p| p as i64 + 1).unwrap_or(0))
        }
        "FIND_IN_SET" => {
            nn!(0, 1);
            let needle = get!(s(0));
            V::Int(get!(s(1)).split(',').position(|x| x == needle).map(|p| p as i64 + 1).unwrap_or(0))
        }
        "GET_JSON_OBJECT" => {
            nn!(0, 1);
            match json_get(&get!(s(0)), &get!(s(1))) {
                Some(v) => V::Str(v),
                None => V::Null,
            }
        }
        "REGEXP_SUBSTR" => {
            nn!(0, 1);
            let st = get!(s(0));
            match get!(regex_of(&get!(s(1)))).find(&st) {
                Some(m) => V::Str(m.as_str().to_string()),
                None => V::Null,
            }
        }
        "CONV" => {
            nn!(0, 1, 2);
            let (fb, tb) = (get!(k(1)), get!(k(2)));
            if !(2..=36).contains(&fb) || !(2..=36).contains(&tb.abs()) {
                return Some(V::Null);
            }
            match u64::from_str_radix(get!(s(0)).trim(), fb as u32) {
                Ok(v) => V::Str(to_base(v, tb.unsigned_abs() as u32)),
                Err(_) => V::Null,
            }
        }
        "BIN" => {
            nn!(0);
            V::Str(format!("{:b}", get!(k(0))))
        }
        "UNBASE64" => {
            nn!(0);
            let t = get!(s(0));
            let mut bits = 0u32;
            let mut nb = 0;
            let mut out = Vec::new();
            for ch in t.bytes().filter(|b| *b != b'=') {
                let v = match ch {
                    b'A'..=b'Z' => ch - b'A',
                    b'a'..=b'z' => ch - b'a' + 26,
                    b'0'..=b'9' => ch - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return Some(V::Null),
                } as u32;
                bits = (bits << 6) | v;
                nb += 6;
                if nb >= 8 {
                    nb -= 8;
                    out.push(((bits >> nb) & 0xff) as u8);
                }
            }
            V::Str(String::from_utf8_lossy(&out).to_string())
        }
        "NEGATIVE" => {
            nn!(0);
            match arg(0) {
                V::Int(i) => match i.checked_neg() {
                    Some(v) => V::Int(v),
                    None => {
                        set_error("integer overflow: -BIGINT_MIN exceeds BIGINT range");
                        V::Null
                    }
                },
                o => V::Float(-get!(num(o))),
            }
        }
        "POSITIVE" => arg(0).clone(),
        "RINT" => math1!(|x: f64| round_half_even(x, 0)),
        "TIMESTAMP_SECONDS" => {
            nn!(0);
            let d = Dt::from_epoch_secs(get!(k(0)));
            ts_v(d)
        }
        "TIMESTAMP_MILLIS" => {
            nn!(0);
            let ms = get!(k(0));
            let mut d = Dt::from_epoch_secs(ms.div_euclid(1000));
            d.nanos = ms.rem_euclid(1000) * 1_000_000;
            ts_v(d)
        }
        "UNIX_DATE" => {
            nn!(0);
            V::Int(get!(to_dt(arg(0))).days)
        }
        "DATE_FROM_UNIX_DATE" => {
            nn!(0);
            V::Str(dt::fmt_date(get!(k(0))))
        }
        "CURRENT_DATABASE" | "CURRENT_SCHEMA" => V::Str("default".into()),
        "VERSION" => V::Str("3.5.0 kore".into()),
        "MD5" => {
            nn!(0);
            V::Str(crate::hashes::md5(get!(s(0)).as_bytes()))
        }
        "SHA1" | "SHA" => {
            nn!(0);
            V::Str(crate::hashes::sha1(get!(s(0)).as_bytes()))
        }
        "SHA2" => {
            nn!(0, 1);
            match crate::hashes::sha2(get!(s(0)).as_bytes(), get!(k(1))) {
                Some(h) => V::Str(h),
                None => V::Null,
            }
        }
        "CRC32" => {
            nn!(0);
            V::Int(crate::hashes::crc32(get!(s(0)).as_bytes()) as i64)
        }
        "SOUNDEX" => {
            nn!(0);
            V::Str(crate::hashes::soundex(&get!(s(0))))
        }
        "BITAND" => {
            nn!(0, 1);
            V::Int(get!(k(0)) & get!(k(1)))
        }
        "BITOR" => {
            nn!(0, 1);
            V::Int(get!(k(0)) | get!(k(1)))
        }
        "BITXOR" => {
            nn!(0, 1);
            V::Int(get!(k(0)) ^ get!(k(1)))
        }
        "BITNOT" => {
            nn!(0);
            V::Int(!get!(k(0)))
        }
        "SHIFTLEFT" => {
            nn!(0, 1);
            V::Int(get!(k(0)).wrapping_shl(get!(k(1)) as u32))
        }
        "SHIFTRIGHT" => {
            nn!(0, 1);
            V::Int(get!(k(0)).wrapping_shr(get!(k(1)) as u32))
        }
        "BIT_COUNT" => {
            nn!(0);
            V::Int(get!(k(0)).count_ones() as i64)
        }
        "WIDTH_BUCKET" => {
            nn!(0, 1, 2, 3);
            let (v, lo, hi, nb) = (get!(f(0)), get!(f(1)), get!(f(2)), get!(k(3)));
            if nb <= 0 || lo == hi {
                return Some(V::Null);
            }
            let b = if lo < hi {
                if v < lo {
                    0
                } else if v >= hi {
                    nb + 1
                } else {
                    ((v - lo) / (hi - lo) * nb as f64).floor() as i64 + 1
                }
            } else if v > lo {
                0
            } else if v <= hi {
                nb + 1
            } else {
                ((lo - v) / (lo - hi) * nb as f64).floor() as i64 + 1
            };
            V::Int(b)
        }
        "RAND" | "RANDOM" | "UUID" => {
            use std::sync::atomic::{AtomicU64, Ordering as O};
            use std::time::{SystemTime, UNIX_EPOCH};
            static CTR: AtomicU64 = AtomicU64::new(0x9E3779B97F4A7C15);
            let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_nanos() as u64;
            let mut x = CTR.fetch_add(0x9E3779B97F4A7C15, O::Relaxed) ^ t.wrapping_mul(0xBF58476D1CE4E5B9);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D049BB133111EB);
            x ^= x >> 31;
            if name == "UUID" {
                V::Str(format!(
                    "{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}",
                    x as u32,
                    (x >> 32) as u16,
                    (x >> 48) as u16 & 0xfff,
                    (x >> 20) as u16 & 0xfff,
                    x & 0xffff_ffff_ffff
                ))
            } else {
                V::Float((x >> 11) as f64 / (1u64 << 53) as f64)
            }
        }
        // ── comparison-style ──
        "GREATEST" | "LEAST" => {
            let mut best: Option<&V> = None;
            for v in a {
                if matches!(v, V::Null) {
                    continue;
                }
                best = match best {
                    None => Some(v),
                    Some(b) => match cmp_vals(v, b) {
                        Some(Ordering::Greater) if name == "GREATEST" => Some(v),
                        Some(Ordering::Less) if name == "LEAST" => Some(v),
                        _ => Some(b),
                    },
                };
            }
            best.cloned().unwrap_or(V::Null)
        }
        "NULLIF" => {
            if matches!(arg(0), V::Null) || eq_vals(arg(0), arg(1)) == Some(true) {
                V::Null
            } else {
                arg(0).clone()
            }
        }
        "ISNULL" if n == 1 => V::Bool(matches!(arg(0), V::Null)),
        "ISNULL" => {
            if matches!(arg(0), V::Null) {
                arg(1).clone()
            } else {
                arg(0).clone()
            }
        }
        "ISNOTNULL" => V::Bool(!matches!(arg(0), V::Null)),
        "ISNAN" => V::Bool(matches!(arg(0), V::Float(x) if x.is_nan())),
        "NANVL" => {
            if matches!(arg(0), V::Float(x) if x.is_nan()) {
                arg(1).clone()
            } else {
                arg(0).clone()
            }
        }
        "TYPEOF" => V::Str(
            match arg(0) {
                V::Int(_) => "bigint",
                V::Float(_) => "double",
                V::Str(_) => "string",
                V::Bool(_) => "boolean",
                V::Null => "void",
            }
            .into(),
        ),
        "CAST_TO" => V::Null,
        "ASSERT_TRUE" => arg(0).clone(),
        // ── dates and times ──
        "YEAR" | "MONTH" | "DAY" | "DAYOFMONTH" | "DAYOFWEEK" | "DAYOFYEAR" | "QUARTER" | "WEEKOFYEAR" | "HOUR"
        | "MINUTE" | "SECOND" | "WEEK" => {
            let d = get!(to_dt(arg(0)));
            let field = match name {
                "WEEKOFYEAR" => "week",
                "DAYOFMONTH" => "day",
                o => o,
            };
            get!(date_part(field, &d))
        }
        "WEEKDAY" => V::Int(get!(to_dt(arg(0))).weekday()),
        "EXTRACT" | "DATE_PART" | "DATEPART" => {
            nn!(0, 1);
            let d = get!(to_dt(arg(1)));
            get!(date_part(&get!(s(0)), &d))
        }
        "LAST_DAY" => {
            let d = get!(to_dt(arg(0)));
            let (y, m, _) = d.ymd();
            date_v(Dt { days: dt::days_from_civil(y, m, dt::days_in_month(y, m)), secs: 0, nanos: 0, has_time: false })
        }
        "ADD_MONTHS" => {
            nn!(0, 1);
            date_v(get!(to_dt(arg(0))).add_months(get!(k(1))))
        }
        "DATE_ADD" | "DATEADD" | "TIMESTAMPADD" | "DAYS_ADD" if n == 3 || (n == 2 && name == "DAYS_ADD") => {
            nn!(0, 1, 2);
            let unit = get!(dt::norm_unit(&get!(s(0))));
            let d = get!(to_dt(arg(2)));
            let r = get!(dt::add_unit(&d, unit, get!(k(1))));
            if d.has_time || matches!(unit, "hour" | "minute" | "second") {
                ts_v(r)
            } else {
                date_v(r)
            }
        }
        "DATE_ADD" | "DAYS_ADD" | "ADDDATE" => {
            nn!(0, 1);
            date_v(get!(to_dt(arg(0))).add_days(get!(k(1))))
        }
        "DATE_SUB" | "SUBDATE" => {
            nn!(0, 1);
            date_v(get!(to_dt(arg(0))).add_days(-get!(k(1))))
        }
        "DATEDIFF" | "TIMESTAMPDIFF" | "DATE_DIFF" if n == 3 => {
            nn!(0, 1, 2);
            let unit = get!(dt::norm_unit(&get!(s(0))));
            V::Int(get!(dt::diff_units(unit, &get!(to_dt(arg(1))), &get!(to_dt(arg(2))))))
        }
        "DATEDIFF" | "DATE_DIFF" => {
            nn!(0, 1);
            V::Int(get!(to_dt(arg(0))).days - get!(to_dt(arg(1))).days)
        }
        "MONTHS_BETWEEN" => {
            nn!(0, 1);
            let round = if n >= 3 { matches!(arg(2), V::Bool(true)) } else { true };
            V::Float(dt::months_between(&get!(to_dt(arg(0))), &get!(to_dt(arg(1))), round))
        }
        "NEXT_DAY" => {
            nn!(0, 1);
            date_v(get!(dt::next_day(&get!(to_dt(arg(0))), &get!(s(1)))))
        }
        "TRUNC" => {
            nn!(0, 1);
            let d = get!(to_dt(arg(0)));
            let u = get!(dt::norm_unit(&get!(s(1))));
            if matches!(u, "year" | "quarter" | "month" | "week") {
                date_v(get!(dt::trunc(&d, u)))
            } else {
                V::Null
            }
        }
        "DATE_TRUNC" => {
            nn!(0, 1);
            let u = get!(dt::norm_unit(&get!(s(0))));
            let d = get!(to_dt(arg(1)));
            ts_v(get!(dt::trunc(&d, u)))
        }
        "MAKE_DATE" => {
            nn!(0, 1, 2);
            let (y, m, d) = (get!(k(0)), get!(k(1)), get!(k(2)));
            if !dt::valid_ymd(y, m, d) {
                return Some(V::Null);
            }
            V::Str(dt::fmt_date(dt::days_from_civil(y, m, d)))
        }
        "MAKE_TIMESTAMP" => {
            nn!(0, 1, 2, 3, 4, 5);
            let (y, mo, d, h, mi) = (get!(k(0)), get!(k(1)), get!(k(2)), get!(k(3)), get!(k(4)));
            let sec = get!(f(5));
            if !dt::valid_ymd(y, mo, d)
                || !(0..24).contains(&h)
                || !(0..60).contains(&mi)
                || !(0.0..60.0).contains(&sec)
            {
                return Some(V::Null);
            }
            let whole = sec.floor();
            let mut t = Dt::from_epoch_secs(dt::days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + whole as i64);
            t.nanos = ((sec - whole) * 1e9).round() as i64;
            ts_v(t)
        }
        "FROM_UTC_TIMESTAMP" | "TO_UTC_TIMESTAMP" => {
            nn!(0, 1);
            let d = get!(to_dt(arg(0)));
            let tz = get!(s(1));
            let secs = d.epoch_secs();
            let r = if name == "FROM_UTC_TIMESTAMP" {
                crate::tz::offset_at_utc(&tz, secs).map(|o| secs + o)
            } else {
                crate::tz::local_to_utc(&tz, secs)
            };
            match r {
                Ok(e) => {
                    let mut t = Dt::from_epoch_secs(e);
                    t.nanos = d.nanos;
                    ts_v(t)
                }
                Err(m) => {
                    set_error(m);
                    V::Null
                }
            }
        }
        "UNIX_SECONDS" => {
            nn!(0);
            V::Int(get!(to_dt(arg(0))).epoch_secs())
        }
        "UNIX_MILLIS" => {
            nn!(0);
            let d = get!(to_dt(arg(0)));
            V::Int(d.epoch_secs() * 1000 + d.nanos / 1_000_000)
        }
        "UNIX_MICROS" => {
            nn!(0);
            let d = get!(to_dt(arg(0)));
            V::Int(d.epoch_secs() * 1_000_000 + d.nanos / 1000)
        }
        "CURRENT_TIMEZONE" => V::Str("UTC".into()),
        "REGEXP_EXTRACT_ALL" => {
            nn!(0, 1);
            let idx = if n >= 3 { get!(k(2)).max(0) as usize } else { 1 };
            let re = get!(regex_of(&get!(s(1))));
            let text = get!(s(0));
            let out: Vec<V> = re
                .captures_iter(&text)
                .map(|c| V::Str(c.get(idx).map(|m| m.as_str().to_string()).unwrap_or_default()))
                .collect();
            crate::arrays::encode(&out)
        }
        "JSON_ARRAY_LENGTH" => {
            nn!(0);
            match serde_json::from_str::<serde_json::Value>(&get!(s(0))) {
                Ok(serde_json::Value::Array(a)) => V::Int(a.len() as i64),
                _ => V::Null,
            }
        }
        "TO_JSON" => {
            nn!(0);
            V::Str(crate::structs::value_to_json(arg(0)).to_string())
        }
        "FROM_JSON" => {
            nn!(0, 1);
            let schema = get!(s(1)).trim().to_string();
            let parsed = match serde_json::from_str::<serde_json::Value>(&get!(s(0))) {
                Ok(j) => j,
                Err(_) => return Some(V::Null),
            };
            let ls = schema.to_ascii_lowercase();
            if ls.starts_with("array<") || ls.starts_with("map<") || ls.starts_with("struct<") {
                crate::structs::json_to_value(&parsed, &schema)
            } else if crate::structs::parse_schema(&schema)
                .filter(|f| f.len() > 1 || ls.contains(' ') || ls.contains(':'))
                .is_some()
            {
                crate::structs::json_to_value(&parsed, &format!("struct<{}>", schema))
            } else {
                set_error("from_json: unsupported schema (use ARRAY<..>, MAP<..>, STRUCT<..> or a DDL list like 'a INT, b STRING')");
                V::Null
            }
        }
        "TO_DATE" | "DATE" => {
            nn!(0);
            if n >= 2 {
                nn!(1);
                let d = get!(dt::parse_pattern(&get!(s(0)), &get!(s(1))));
                date_v(d)
            } else {
                date_v(get!(to_dt(arg(0))))
            }
        }
        "TO_TIMESTAMP" | "TIMESTAMP" | "TO_TIMESTAMP_NTZ" => {
            nn!(0);
            if n >= 2 {
                nn!(1);
                ts_v(get!(dt::parse_pattern(&get!(s(0)), &get!(s(1)))))
            } else {
                ts_v(get!(to_dt(arg(0))))
            }
        }
        "DATE_FORMAT" => {
            nn!(0, 1);
            V::Str(dt::format_pattern(&get!(to_dt(arg(0))), &get!(s(1))))
        }
        "UNIX_TIMESTAMP" | "TO_UNIX_TIMESTAMP" => {
            if n == 0 {
                return Some(V::Int(dt::now().epoch_secs()));
            }
            nn!(0);
            let d = if n >= 2 { get!(dt::parse_pattern(&get!(s(0)), &get!(s(1)))) } else { get!(to_dt(arg(0))) };
            V::Int(d.epoch_secs())
        }
        "FROM_UNIXTIME" => {
            nn!(0);
            let d = Dt::from_epoch_secs(get!(k(0)));
            V::Str(dt::format_pattern(&d, &if n >= 2 { get!(s(1)) } else { "yyyy-MM-dd HH:mm:ss".into() }))
        }
        "CURRENT_DATE" | "CURDATE" | "TODAY" => date_v(dt::now()),
        "NOW" | "CURRENT_TIMESTAMP" | "LOCALTIMESTAMP" | "GETDATE" => {
            let mut d = dt::now();
            d.nanos = 0;
            ts_v(d)
        }
        "DAYNAME" => V::Str(dt::DAY_NAMES[get!(to_dt(arg(0))).weekday() as usize].to_string()),
        "MONTHNAME" => V::Str(dt::MONTH_NAMES[(get!(to_dt(arg(0))).ymd().1 - 1) as usize].to_string()),
        // ── casts spelled as functions ──
        "STRING" => cast(arg(0).clone(), "STRING", None, None),
        "INT" | "INTEGER" => cast(arg(0).clone(), "INT", None, None),
        "BIGINT" | "LONG" => cast(arg(0).clone(), "BIGINT", None, None),
        "DOUBLE" | "FLOAT" => cast(arg(0).clone(), "DOUBLE", None, None),
        "BOOLEAN" => cast(arg(0).clone(), "BOOLEAN", None, None),
        _ => return crate::arrays::call(name, a),
    })
}

/// Names that exist as scalar functions, for "unknown function" detection.
pub fn is_known(name: &str) -> bool {
    crate::sfdialect::is_known(name)
        || is_lazy(name)
        || crate::maps::names().contains(&name)
        || crate::structs::names().contains(&name)
        || crate::hof::names().contains(&name)
        || matches!(
            name,
            "CAST"
                | "TRY_CAST"
                | "CONVERT"
                | "MAP"
                | "UPPER"
                | "UCASE"
                | "LOWER"
                | "LCASE"
                | "LENGTH"
                | "CHAR_LENGTH"
                | "CHARACTER_LENGTH"
                | "LEN"
                | "OCTET_LENGTH"
                | "BIT_LENGTH"
                | "TRIM"
                | "BTRIM"
                | "LTRIM"
                | "RTRIM"
                | "__TRIM_BOTH"
                | "__TRIM_LEADING"
                | "__TRIM_TRAILING"
                | "SUBSTR"
                | "SUBSTRING"
                | "MID"
                | "LEFT"
                | "RIGHT"
                | "CONCAT"
                | "CONCAT_WS"
                | "REPLACE"
                | "REPEAT"
                | "REVERSE"
                | "LPAD"
                | "RPAD"
                | "INSTR"
                | "STRPOS"
                | "CHARINDEX"
                | "LOCATE"
                | "POSITION"
                | "INITCAP"
                | "SPACE"
                | "ASCII"
                | "ORD"
                | "CHR"
                | "CHAR"
                | "TRANSLATE"
                | "SPLIT_PART"
                | "SUBSTRING_INDEX"
                | "OVERLAY"
                | "STARTSWITH"
                | "ENDSWITH"
                | "CONTAINS"
                | "LEVENSHTEIN"
                | "FORMAT_STRING"
                | "PRINTF"
                | "FORMAT_NUMBER"
                | "BASE64"
                | "HEX"
                | "UNHEX"
                | "TO_CHAR"
                | "TO_VARCHAR"
                | "REGEXP_REPLACE"
                | "REGEXP_EXTRACT"
                | "REGEXP_LIKE"
                | "RLIKE"
                | "REGEXP"
                | "REGEXP_COUNT"
                | "REGEXP_INSTR"
                | "ABS"
                | "SIGN"
                | "SIGNUM"
                | "ROUND"
                | "BROUND"
                | "FLOOR"
                | "CEIL"
                | "CEILING"
                | "TRUNC"
                | "TRUNCATE"
                | "SQRT"
                | "CBRT"
                | "EXP"
                | "EXPM1"
                | "LN"
                | "LOG"
                | "LOG10"
                | "LOG2"
                | "LOG1P"
                | "POWER"
                | "POW"
                | "SIN"
                | "COS"
                | "TAN"
                | "ASIN"
                | "ACOS"
                | "ATAN"
                | "SINH"
                | "COSH"
                | "TANH"
                | "COT"
                | "DEGREES"
                | "RADIANS"
                | "ATAN2"
                | "HYPOT"
                | "PI"
                | "E"
                | "FACTORIAL"
                | "DECODE"
                | "ELT"
                | "FIELD"
                | "FIND_IN_SET"
                | "GET_JSON_OBJECT"
                | "REGEXP_SUBSTR"
                | "CONV"
                | "BIN"
                | "UNBASE64"
                | "NEGATIVE"
                | "POSITIVE"
                | "RINT"
                | "TIMESTAMP_SECONDS"
                | "TIMESTAMP_MILLIS"
                | "UNIX_DATE"
                | "DATE_FROM_UNIX_DATE"
                | "CURRENT_DATABASE"
                | "CURRENT_SCHEMA"
                | "VERSION"
                | "SEQUENCE"
                | "MD5"
                | "SHA1"
                | "SHA"
                | "SHA2"
                | "CRC32"
                | "SOUNDEX"
                | "HASH"
                | "XXHASH64"
                | "TRY_DIVIDE"
                | "TRY_ADD"
                | "TRY_SUBTRACT"
                | "TRY_MULTIPLY"
                | "MOD"
                | "PMOD"
                | "REMAINDER"
                | "DIV"
                | "BITAND"
                | "BITOR"
                | "BITXOR"
                | "BITNOT"
                | "SHIFTLEFT"
                | "SHIFTRIGHT"
                | "BIT_COUNT"
                | "WIDTH_BUCKET"
                | "RAND"
                | "RANDOM"
                | "UUID"
                | "GREATEST"
                | "LEAST"
                | "NULLIF"
                | "ISNULL"
                | "ISNOTNULL"
                | "ISNAN"
                | "NANVL"
                | "TYPEOF"
                | "ASSERT_TRUE"
                | "YEAR"
                | "MONTH"
                | "DAY"
                | "DAYOFMONTH"
                | "DAYOFWEEK"
                | "DAYOFYEAR"
                | "QUARTER"
                | "WEEKOFYEAR"
                | "HOUR"
                | "MINUTE"
                | "SECOND"
                | "WEEK"
                | "WEEKDAY"
                | "EXTRACT"
                | "DATE_PART"
                | "DATEPART"
                | "LAST_DAY"
                | "ADD_MONTHS"
                | "DATE_ADD"
                | "DATEADD"
                | "TIMESTAMPADD"
                | "DAYS_ADD"
                | "ADDDATE"
                | "DATE_SUB"
                | "SUBDATE"
                | "DATEDIFF"
                | "TIMESTAMPDIFF"
                | "DATE_DIFF"
                | "MONTHS_BETWEEN"
                | "NEXT_DAY"
                | "DATE_TRUNC"
                | "MAKE_DATE"
                | "TO_DATE"
                | "DATE"
                | "TO_TIMESTAMP"
                | "TIMESTAMP"
                | "TO_TIMESTAMP_NTZ"
                | "DATE_FORMAT"
                | "UNIX_TIMESTAMP"
                | "TO_UNIX_TIMESTAMP"
                | "FROM_UNIXTIME"
                | "CURRENT_DATE"
                | "CURDATE"
                | "TODAY"
                | "NOW"
                | "CURRENT_TIMESTAMP"
                | "LOCALTIMESTAMP"
                | "GETDATE"
                | "DAYNAME"
                | "MONTHNAME"
                | "STRING"
                | "INT"
                | "INTEGER"
                | "BIGINT"
                | "LONG"
                | "DOUBLE"
                | "FLOAT"
                | "BOOLEAN"
                | "SPLIT"
                | "SIZE"
                | "CARDINALITY"
                | "ARRAY_SIZE"
                | "ELEMENT_AT"
                | "ARRAY_CONTAINS"
                | "ARRAY_POSITION"
                | "ARRAY_JOIN"
                | "SORT_ARRAY"
                | "ARRAY_SORT"
                | "ARRAY_DISTINCT"
                | "ARRAY_UNION"
                | "ARRAY_INTERSECT"
                | "ARRAY_EXCEPT"
                | "ARRAYS_OVERLAP"
                | "ARRAY_MAX"
                | "ARRAY_MIN"
                | "ARRAY_REMOVE"
                | "ARRAY_COMPACT"
                | "ARRAY_APPEND"
                | "ARRAY_PREPEND"
                | "ARRAY_REPEAT"
                | "SLICE"
                | "FLATTEN"
                | "STRFTIME"
                | "FORMAT_DATE"
                | "EXTRACT_YEAR"
                | "EXTRACT_MONTH"
                | "EXTRACT_DAY"
                | "CHARINDEX_"
                | "ISNUMERIC"
                | "PROPERCASE"
                | "POSITION_OF"
                | "ARRAY"
                | "EXPLODE"
                | "MAKE_TIMESTAMP"
                | "UNIX_SECONDS"
                | "UNIX_MILLIS"
                | "UNIX_MICROS"
                | "FROM_UTC_TIMESTAMP"
                | "TO_UTC_TIMESTAMP"
                | "CURRENT_TIMEZONE"
                | "REGEXP_EXTRACT_ALL"
                | "JSON_ARRAY_LENGTH"
                | "TO_JSON"
                | "FROM_JSON"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(x: &str) -> V {
        V::Str(x.into())
    }
    fn st(v: Option<V>) -> String {
        to_str(&v.unwrap()).unwrap_or_else(|| "NULL".into())
    }

    #[test]
    fn rounding_follows_decimal_representation() {
        assert_eq!(round_half_up(1.005, 2), 1.01);
        assert_eq!(round_half_up(2.5, 0), 3.0);
        assert_eq!(round_half_up(-2.5, 0), -3.0);
        assert_eq!(round_half_even(2.5, 0), 2.0);
        assert_eq!(round_half_up(1234.0, -2), 1200.0);
        assert_eq!(round_half_up(0.5, 0), 1.0);
    }
    #[test]
    fn substr_edges() {
        assert_eq!(substr("Hello", -3, None), "llo");
        assert_eq!(substr("Hello", 0, Some(2)), "He");
        assert_eq!(substr("Hello", 2, Some(100)), "ello");
        assert_eq!(substr("Hello", 9, Some(2)), "");
    }
    #[test]
    fn float_text() {
        assert_eq!(fmt_f64(2.0), "2.0");
        assert_eq!(fmt_f64(1.5), "1.5");
        assert_eq!(fmt_f64(0.00001), "1.0E-5");
    }
    #[test]
    fn dates() {
        assert_eq!(st(call("DATE_ADD", &[s("2024-01-31"), V::Int(1)])), "2024-02-01");
        assert_eq!(st(call("ADD_MONTHS", &[s("2024-01-31"), V::Int(1)])), "2024-02-29");
        assert_eq!(st(call("DATEDIFF", &[s("2024-03-01"), s("2024-02-01")])), "29");
        assert_eq!(st(call("DATE_FORMAT", &[s("2024-03-05"), s("yyyy/MM/dd")])), "2024/03/05");
    }
}
