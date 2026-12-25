//! Question tokens with exact number literals (docs/TIES_R7.md, post-hoc repair). A sign, a decimal point, an exponent
//! or a comparison sign is read or the question is refused; it is never dropped.

/// Words and signs a signed / grouped / scientific number may directly follow.
fn after_comparison(out: &[String]) -> bool {
    let at = |k: usize| out.len().checked_sub(k).map_or("", |i| out[i].as_str());
    match at(1) {
        "over" | "above" | "exceeds" | "exceeding" | "under" | "below" | "than" | "equals" | "is" | ">" | "<" | ">=" | "<=" | "=" => true,
        "least" | "most" => at(2) == "at",
        "to" => at(2) == "equal",
        _ => false,
    }
}

fn dash(c: char) -> bool { matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}') }
fn digits(s: &str) -> bool { !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) }

/// `12`, `1.5`, `.5` -> as SQL text
fn plain(s: &str) -> Option<String> {
    match s.split_once('.') {
        None => digits(s).then(|| s.to_string()),
        Some((a, b)) => ((a.is_empty() || digits(a)) && digits(b)).then(|| format!("{}.{b}", if a.is_empty() { "0" } else { a })),
    }
}

/// `1e3`, `1.5e-3` -> written out
fn scientific(s: &str) -> Option<String> {
    let (m, e) = s.split_once('e')?;
    plain(m)?;
    let x: i32 = e.parse().ok()?;
    if x.abs() > 15 { return None; }
    s.parse::<f64>().ok().filter(|f| f.is_finite()).map(|f| f.to_string())
}

/// `1,000` / `12,345.6` -> without the separators
fn grouped(s: &str) -> Option<String> {
    let (whole, frac) = s.split_once('.').map_or((s, None), |(a, b)| (a, Some(b)));
    let p: Vec<&str> = whole.split(',').collect();
    let ok = p.len() > 1 && p.iter().all(|x| digits(x)) && p[0].len() <= 3 && p[1..].iter().all(|x| x.len() == 3) && frac.map_or(true, digits);
    ok.then(|| s.replace(',', ""))
}

/// The tokens, and why the numbers or signs in the question cannot be read safely (then the question is refused).
pub fn lex(q: &str) -> (Vec<String>, Option<String>) {
    let cs: Vec<char> = q.to_lowercase().chars().collect();
    let at = |i: usize| cs.get(i).copied().unwrap_or(' ');
    let num_at = |i: usize| at(i).is_ascii_digit() || (at(i) == '.' && at(i + 1).is_ascii_digit());
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let (mut out, mut bad): (Vec<String>, Option<String>) = (Vec::new(), None);
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let prev = if i > 0 { cs[i - 1] } else { ' ' };
        let signed = (dash(c) || c == '+') && num_at(i + 1);
        if num_at(i) || signed {
            let from = i;
            let mut j = i + usize::from(signed);
            let start = j;
            while j < cs.len() {
                let (p, x, n) = (at(j.wrapping_sub(1)), cs[j], at(j + 1));
                let inner = j > start && p.is_ascii_digit() && n.is_ascii_digit() && (x == '.' || x == ',' || dash(x));
                let exp = (x == '-' || x == '+') && p == 'e' && n.is_ascii_digit() && plain(&cs[start..j - 1].iter().collect::<String>()).is_some();
                if word(x) || inner || exp || (j == start && x == '.') { j += 1; } else { break; }
            }
            let run: String = cs[start..j].iter().collect();
            let said: String = cs[from..j].iter().collect();
            let mut why = |w: &str| { bad.get_or_insert(format!("the number '{said}' is not clear: {w}")); };
            let minus = matches!(out.last().map(String::as_str), Some("minus" | "negative"));
            if minus && signed { why("two signs"); }
            if minus { out.pop(); }
            let cmp = after_comparison(&out);
            if signed && (word(prev) || dash(prev) || prev == '+') { why("a sign or a hyphen"); }
            if (signed || minus) && !cmp { why("a sign or a hyphen"); }
            let neg = minus || (signed && c != '+');
            let value = plain(&run).or_else(|| if cmp { scientific(&run).or_else(|| grouped(&run)) } else { None });
            match value {
                Some(v) => {
                    let after = (j..cs.len()).find(|&k| cs[k] != ' ').map_or(' ', |k| cs[k]);
                    if after == '%' { why("per cent of what scale"); }
                    if prev == '(' && at(j) == ')' && cmp { why("brackets may mean a negative number"); }
                    if matches!(at(j), '/' | '*' | '^' | ':' | '×' | '+') && num_at(j + 1) { why("a calculation, a date or a time"); }
                    out.push(if neg { format!("-{v}") } else { v });
                }
                None => {
                    if neg || signed { why("a sign or a hyphen"); }
                    if run.chars().any(|x| dash(x) && x != '-') { why("a range"); }
                    if run.contains(',') {
                        if cmp || grouped(&run).is_some() { why("a separator or a list"); }
                        out.extend(run.split(',').map(str::to_string));
                    } else {
                        out.push(run);
                    }
                }
            }
            i = j;
            continue;
        }
        if word(c) {
            let from = i;
            while i < cs.len() && word(cs[i]) { i += 1; }
            out.push(cs[from..i].iter().collect());
            continue;
        }
        match c {
            '>' | '<' | '≥' | '≤' => out.push(match c { '≥' => ">=".into(), '≤' => "<=".into(), _ => c.to_string() }),
            '=' if prev == '!' => { bad.get_or_insert("'!=' is not supported".into()); }
            '=' if matches!(out.last().map(String::as_str), Some(">") | Some("<")) => { let l = out.pop().unwrap(); out.push(format!("{l}=")); }
            '=' => out.push("=".into()),
            '≠' | '≈' | '±' | '~' => { bad.get_or_insert(format!("'{c}' is not supported")); }
            // "- 5", "-$5": a sign, a dash or a subtraction
            _ if dash(c) => {
                let k = (i + 1..cs.len()).find(|&k| cs[k] != ' ' && !matches!(cs[k], '$' | '€' | '£' | '₹' | '¥')).unwrap_or(cs.len());
                if num_at(k) { bad.get_or_insert("a '-' before a number is not clear: a sign or a dash".into()); }
            }
            _ => {}
        }
        i += 1;
    }
    (out, bad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reasoner::{plan_key, Reasoner, World};

    fn sql(q: &str) -> Result<String, String> {
        let b = crate::ask::csv_block("reading_id,station,temp_c,rain\n1,north,-7,0.5\n2,south,3,1.5\n3,north,-2.5,2000\n4,south,8,0.001\n").unwrap();
        let s = [crate::ask::schema_of("readings", &b)];
        Reasoner::new(0).answer(q, &World::new(&s, &[b])).map(|o| o.sql).map_err(|e| e.msg())
    }

    #[test]
    fn signs_and_literals_are_read_exactly_after_a_comparison() {
        for (said, want) in [
            ("below -5", "< -5"), ("under -5", "< -5"), ("above -5", "> -5"), ("over \u{2212}5", "> -5"), ("less than -2.5", "< -2.5"), ("greater than -.5", "> -0.5"), ("over .5", "> 0.5"),
            ("at least -5", ">= -5"), ("at most -5", "<= -5"), ("< -5", "< -5"), ("<-5", "< -5"), (">= -5", ">= -5"), (">=-5", ">= -5"), ("≥ -5", ">= -5"), ("≤ 5", "<= 5"), ("= -5", "= -5"), ("equal to -5", "= -5"),
            ("below minus 5", "< -5"), ("below negative 2.5", "< -2.5"), ("below +5", "< 5"), ("below 5", "< 5"), ("below 5.", "< 5"),
            ("over 1e3", "> 1000"), ("over 1.5e-3", "> 0.0015"), ("over -2e2", "> -200"), ("over 1,000", "> 1000"), ("over -12,345.6", "> -12345.6"),
        ] {
            assert_eq!(sql(&format!("how many readings with temp_c {said}")).as_deref(), Ok(format!("SELECT COUNT(*) AS \"row_count\" FROM \"readings\" WHERE \"temp_c\" {want}").as_str()), "{said}");
        }
    }

    #[test]
    fn unclear_signs_and_literals_are_refused() {
        for said in [
            "below -5%", "below 5%", "below 5 %", "below - 5", "below -$5", "below-5", "below --5", "below minus -5", "below (5)", "-5", "minus 5", "temp_c-5", "5 - 3", "below 5 -3", "5\u{2013}10", "5-10",
            "over 2,5", "over 1,00", "1,000", "100,200", "over 1 000", "over 1e99", "1e3", "over 1/2", "1/2", "!= 5", "≠ 5", "<> 5", "=> 5", "between -5 and 5", "over -2025-01-01", "over 5k",
        ] {
            let a = sql(&format!("how many readings with temp_c {said}"));
            assert!(a.is_err(), "{said}: {a:?}");
        }
    }

    #[test]
    fn other_tokens_are_as_before_and_a_stored_question_keeps_its_sign() {
        let t = |q: &str| lex(q);
        let words = |w: &[&str]| (w.iter().map(|x| x.to_string()).collect::<Vec<_>>(), None);
        assert_eq!(t("Total volume, by depot-name: 2025-01-01 to 2025-02-01?"), words(&["total", "volume", "by", "depot", "name", "2025-01-01", "to", "2025-02-01"]));
        assert_eq!(t("accounts 1,2 and 3"), words(&["accounts", "1", "2", "and", "3"]));
        assert_eq!(plan_key("readings below 5"), "5 below readings");
        assert_ne!(plan_key("readings below -5"), plan_key("readings below 5"));
        assert_ne!(plan_key("readings below 5%"), plan_key("readings below 5"));
    }
}
