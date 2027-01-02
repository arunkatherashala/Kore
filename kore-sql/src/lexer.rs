//! KQL lexer — converts raw SQL text into a flat Vec<Token>.

use kore_core::KoreError;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    // ─── Keywords ─────────────────────────────────────────────────
    Select,
    From,
    Where,
    Join,
    On,
    Inner,
    Left,
    Full,
    Outer,
    Right,
    As,
    Group,
    By,
    Order,
    Asc,
    Desc,
    Limit,
    And,
    Or,
    Not,
    Distinct,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    Is,
    Null,
    Having,
    Union,
    All,
    With,
    Like,
    ILike,
    In,
    Case,
    When,
    Then,
    Else,
    End,
    Between,
    Intersect,
    Except,
    Merge,
    Extract,
    Cross,
    Create,
    Drop,
    View,
    Temp,
    // ─── Spark SQL keywords ──────────────────────────────────────
    Array,
    Map,
    Explode,
    Pivot,
    Unpivot,
    Lateral,
    For,
    // ─── Window function keywords ─────────────────────────────────
    Over,
    Partition,
    Rows,
    Range,
    Unbounded,
    Preceding,
    Following,
    Current,
    // ─── Punctuation / operators ──────────────────────────────────
    Star,
    Comma,
    Dot,
    LParen,
    RParen,
    Semicolon,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Slash,
    Percent,
    NullSafeEq,
    Ampersand,
    Pipe,
    Caret,
    Tilde,
    Concat, // ||
    /// `::` (postfix cast, `x::INT`)
    DoubleColon,
    LBracket,
    RBracket, // [ ]
    // ─── Literals ─────────────────────────────────────────────────
    Ident(String),
    Int(i64),
    Float(f64),
    /// Exact decimal literal text a double cannot reproduce at its written
    /// scale (or a Spark `BD` literal, or an integer beyond i64): carried as
    /// exact decimal text, like DECIMAL column values.
    Decimal(String),
    Str(String),
    /// Query hint: `/*+ BROADCAST(t) */` → Hint("BROADCAST(t)")
    Hint(String),
    // ─── Meta ─────────────────────────────────────────────────────
    Eof,
}

pub struct Lexer {
    chars: Vec<char>,
    pos: usize,
    /// `"abc"` is a string literal (Spark) instead of a quoted identifier (standard SQL, the default).
    dquote_strings: bool,
    /// The names read from `"..."` identifiers so far (for error hints, `dquoted_names`).
    dq_names: Vec<String>,
    /// Lex `::` (the postfix cast of the Snowflake dialect, docs/SF_COVERAGE.md); off by default.
    double_colon: bool,
}

/// The identifiers written in double quotes in `sql` (standard reading), in order. Used only to word the
/// "column not found" error (docs/DQUOTE_IDENT.md); empty when `sql` does not lex.
pub(crate) fn dquoted_names(sql: &str) -> Vec<String> {
    if !sql.contains('"') {
        return Vec::new();
    }
    let mut l = Lexer::with_dquote_strings(sql, false);
    match l.tokenize() {
        Ok(_) => l.dq_names,
        Err(_) => Vec::new(),
    }
}

impl Lexer {
    pub fn new(input: &str) -> Self {
        Self::with_dquote_strings(input, crate::testing::dquote_string())
    }

    /// `dquote_strings`: read `"abc"` as a string literal (Spark) instead of a quoted identifier (docs/DQUOTE_IDENT.md).
    pub fn with_dquote_strings(input: &str, dquote_strings: bool) -> Self {
        Self { chars: input.chars().collect(), pos: 0, dquote_strings, dq_names: Vec::new(), double_colon: false }
    }

    /// Accept `x::type` (Snowflake dialect).
    pub(crate) fn with_double_colon(mut self, on: bool) -> Self {
        self.double_colon = on;
        self
    }

    pub fn tokenize(&mut self) -> Result<Vec<Token>, KoreError> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next()?;
            let done = tok == Token::Eof;
            tokens.push(tok);
            if done {
                break;
            }
        }
        Ok(tokens)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn peek2(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }
    #[allow(dead_code)]
    fn advance(&mut self) -> char {
        let c = self.chars[self.pos];
        self.pos += 1;
        c
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            while self.peek().map_or(false, |c| c.is_whitespace()) {
                self.pos += 1;
            }
            if self.peek() == Some('-') && self.peek2() == Some('-') {
                while self.peek().map_or(false, |c| c != '\n') {
                    self.pos += 1;
                }
            } else if self.peek() == Some('/') && self.peek2() == Some('*') {
                // Block comment — but NOT hint (/*+ is handled in next())
                if self.chars.get(self.pos + 2).copied() == Some('+') {
                    break; // let next() handle it as a Hint token
                }
                self.pos += 2;
                while self.pos + 1 < self.chars.len() {
                    if self.chars[self.pos] == '*' && self.chars[self.pos + 1] == '/' {
                        self.pos += 2;
                        break;
                    }
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn next(&mut self) -> Result<Token, KoreError> {
        self.skip_whitespace_and_comments();
        let Some(c) = self.peek() else {
            return Ok(Token::Eof);
        };
        Ok(match c {
            '*' => {
                self.pos += 1;
                Token::Star
            }
            ',' => {
                self.pos += 1;
                Token::Comma
            }
            '.' if self.peek2().map_or(false, |c| c.is_ascii_digit()) => self.read_number()?,
            '.' => {
                self.pos += 1;
                Token::Dot
            }
            '(' => {
                self.pos += 1;
                Token::LParen
            }
            ')' => {
                self.pos += 1;
                Token::RParen
            }
            ';' => {
                self.pos += 1;
                Token::Semicolon
            }
            '+' => {
                self.pos += 1;
                Token::Plus
            }
            '-' => {
                self.pos += 1;
                Token::Minus
            }
            '/' => {
                // /*+ ... */ → Hint token
                if self.peek2() == Some('*') && self.chars.get(self.pos + 2).copied() == Some('+') {
                    self.pos += 3; // skip /*+
                    while self.peek().map_or(false, |c| c.is_whitespace()) {
                        self.pos += 1;
                    }
                    let start = self.pos;
                    while self.pos + 1 < self.chars.len() {
                        if self.chars[self.pos] == '*' && self.chars[self.pos + 1] == '/' {
                            break;
                        }
                        self.pos += 1;
                    }
                    let hint: String = self.chars[start..self.pos].iter().collect();
                    self.pos += 2; // skip */
                    Token::Hint(hint.trim().to_string())
                } else {
                    self.pos += 1;
                    Token::Slash
                }
            }
            '%' => {
                self.pos += 1;
                Token::Percent
            }
            ':' if self.peek2() == Some(':') && self.double_colon && !crate::testing::no_sf_syntax() => {
                self.pos += 2;
                Token::DoubleColon
            }
            '[' => {
                self.pos += 1;
                Token::LBracket
            }
            ']' => {
                self.pos += 1;
                Token::RBracket
            }
            '=' => {
                self.pos += 1;
                if self.peek() == Some('=') {
                    self.pos += 1;
                }
                Token::Eq
            }
            '!' if self.peek2() == Some('=') => {
                self.pos += 2;
                Token::Ne
            }
            '<' => {
                if self.peek2() == Some('=') && self.chars.get(self.pos + 2).copied() == Some('>') {
                    self.pos += 3;
                    Token::NullSafeEq
                } else if self.peek2() == Some('=') {
                    self.pos += 2;
                    Token::Le
                } else if self.peek2() == Some('>') {
                    self.pos += 2;
                    Token::Ne
                }
                // <> = !=
                else {
                    self.pos += 1;
                    Token::Lt
                }
            }
            '>' => {
                if self.peek2() == Some('=') {
                    self.pos += 2;
                    Token::Ge
                } else {
                    self.pos += 1;
                    Token::Gt
                }
            }
            '\'' => self.read_str('\'')?,
            // "abc" is a quoted identifier (standard SQL, DuckDB), like Spark's `abc`. docs/DQUOTE_IDENT.md;
            // KqlContext::set_dquote_strings(true) / SET dquote = 'string' selects the Spark reading (string literal).
            '"' if self.dquote_strings => self.read_str('"')?,
            '"' => self.read_quoted_ident('"')?,
            '`' => self.read_quoted_ident('`')?,
            '|' if self.peek2() == Some('|') => {
                self.pos += 2;
                Token::Concat
            }
            '|' => {
                self.pos += 1;
                Token::Pipe
            }
            '&' => {
                self.pos += 1;
                Token::Ampersand
            }
            '^' => {
                self.pos += 1;
                Token::Caret
            }
            '~' => {
                self.pos += 1;
                Token::Tilde
            }
            c if c.is_ascii_digit() => self.read_number()?,
            c if c.is_alphabetic() || c == '_' => self.read_ident(),
            other => {
                return Err(KoreError::InvalidArgument(format!("unexpected char {:?} at pos {}", other, self.pos)))
            }
        })
    }

    fn read_str(&mut self, quote: char) -> Result<Token, KoreError> {
        self.pos += 1; // skip opening quote
        let mut s = String::new();
        loop {
            match self.peek() {
                None => return Err(KoreError::InvalidArgument("unterminated string".into())),
                Some(c) if c == quote => {
                    // a doubled quote is an escaped quote
                    if self.peek2() == Some(quote) {
                        s.push(quote);
                        self.pos += 2;
                        continue;
                    }
                    self.pos += 1;
                    break;
                }
                Some('\\') => {
                    // Spark escapes; \% and \_ keep their backslash so LIKE can still see them
                    match self.peek2() {
                        Some('n') => {
                            s.push('\n');
                            self.pos += 2;
                        }
                        Some('t') => {
                            s.push('\t');
                            self.pos += 2;
                        }
                        Some('r') => {
                            s.push('\r');
                            self.pos += 2;
                        }
                        Some('0') => {
                            s.push('\0');
                            self.pos += 2;
                        }
                        Some('\'') => {
                            s.push('\'');
                            self.pos += 2;
                        }
                        Some('"') => {
                            s.push('"');
                            self.pos += 2;
                        }
                        Some('\\') => {
                            s.push('\\');
                            self.pos += 2;
                        }
                        _ => {
                            s.push('\\');
                            self.pos += 1;
                        }
                    }
                }
                Some(c) => {
                    s.push(c);
                    self.pos += 1;
                }
            }
        }
        Ok(Token::Str(s))
    }

    /// `abc` or "abc": a doubled quote inside is one quote character; no backslash escapes.
    fn read_quoted_ident(&mut self, quote: char) -> Result<Token, KoreError> {
        self.pos += 1;
        let mut s = String::new();
        loop {
            match self.peek() {
                None => return Err(KoreError::InvalidArgument("unterminated quoted identifier".into())),
                Some(c) if c == quote => {
                    if self.peek2() == Some(quote) {
                        s.push(quote);
                        self.pos += 2;
                        continue;
                    }
                    self.pos += 1;
                    break;
                }
                Some(c) => {
                    s.push(c);
                    self.pos += 1;
                }
            }
        }
        // DuckDB / PostgreSQL: a zero-length delimited identifier is an error
        if s.is_empty() && quote == '"' {
            return Err(KoreError::InvalidArgument("zero-length delimited identifier \"\"".into()));
        }
        if quote == '"' {
            self.dq_names.push(s.clone());
        }
        Ok(Token::Ident(s))
    }

    fn read_number(&mut self) -> Result<Token, KoreError> {
        let start = self.pos;
        let mut is_float = false;
        let mut has_dot = false;
        while self.peek().map_or(false, |c| c.is_ascii_digit() || c == '.') {
            if self.peek() == Some('.') {
                is_float = true;
                has_dot = true;
            }
            self.pos += 1;
        }
        // scientific notation (a DOUBLE literal, as in DuckDB/Spark)
        let mut has_exp = false;
        if self.peek() == Some('e') || self.peek() == Some('E') {
            is_float = true;
            has_exp = true;
            self.pos += 1;
            if self.peek() == Some('+') || self.peek() == Some('-') {
                self.pos += 1;
            }
            while self.peek().map_or(false, |c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        // Spark literal suffixes: 10L, 1.5D, 2F, 3Y, 4S, 1.5BD
        let suffix_end = {
            let mut e = self.pos;
            while self.chars.get(e).map_or(false, |c| c.is_ascii_alphabetic()) {
                e += 1;
            }
            e
        };
        let suffix: String = self.chars[self.pos..suffix_end].iter().collect::<String>().to_ascii_uppercase();
        let next_ok = !self.chars.get(suffix_end).map_or(false, |c| c.is_alphanumeric() || *c == '_');
        let mut suffix_taken = "";
        if next_ok && matches!(suffix.as_str(), "L" | "Y" | "S" | "D" | "F" | "BD") {
            self.pos = suffix_end;
            suffix_taken = match suffix.as_str() {
                "D" => "D",
                "F" => "F",
                "BD" => "BD",
                _ => "",
            };
            if matches!(suffix.as_str(), "D" | "F" | "BD") {
                is_float = true;
            }
        }
        // A plain decimal literal (no exponent, no D/F double suffix) that a
        // double cannot reproduce exactly at its written scale — or that is
        // too wide to display in full — stays exact decimal text instead of
        // silently rounding: 99999999999999999999.99, 9007199254740993.0,
        // 0.123456789012345678901234567890. Spark's BD suffix is exact too.
        if !has_exp && suffix_taken != "D" && suffix_taken != "F" && (has_dot || suffix_taken == "BD") {
            if let Some(d) = crate::scalar::ExactDec::parse(&s) {
                if suffix_taken == "BD" || d.exact_f64().is_none() || d.int_digits() > 15 {
                    return Ok(Token::Decimal(d.to_text()));
                }
            } else if crate::scalar::ExactDec::looks_decimal(&s) {
                return Err(KoreError::InvalidArgument(format!(
                    "decimal literal {s} exceeds the exact-decimal limit; refusing to silently round it"
                )));
            }
        }
        if is_float {
            s.parse::<f64>().map(Token::Float).map_err(|_| KoreError::InvalidArgument(format!("bad float: {s}")))
        } else {
            match s.parse::<i64>() {
                Ok(n) => Ok(Token::Int(n)),
                // an integer beyond i64 is exact decimal text, not an error
                Err(_) if crate::scalar::ExactDec::parse(&s).is_some() => {
                    Ok(Token::Decimal(crate::scalar::ExactDec::parse(&s).unwrap().to_text()))
                }
                Err(_) => Err(KoreError::InvalidArgument(format!("bad int: {s}"))),
            }
        }
    }

    fn read_ident(&mut self) -> Token {
        let start = self.pos;
        while self.peek().map_or(false, |c| c.is_alphanumeric() || c == '_') {
            self.pos += 1;
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        match s.to_ascii_uppercase().as_str() {
            "SELECT" => Token::Select,
            "FROM" => Token::From,
            "WHERE" => Token::Where,
            "JOIN" => Token::Join,
            "ON" => Token::On,
            "INNER" => Token::Inner,
            "LEFT" => Token::Left,
            "RIGHT" => Token::Right,
            "FULL" => Token::Full,
            "OUTER" => Token::Outer,
            "AS" => Token::As,
            "GROUP" => Token::Group,
            "BY" => Token::By,
            "ORDER" => Token::Order,
            "ASC" => Token::Asc,
            "DESC" => Token::Desc,
            "LIMIT" => Token::Limit,
            "AND" => Token::And,
            "OR" => Token::Or,
            "NOT" => Token::Not,
            "DISTINCT" => Token::Distinct,
            "COUNT" => Token::Count,
            "SUM" => Token::Sum,
            "AVG" => Token::Avg,
            "MIN" => Token::Min,
            "MAX" => Token::Max,
            "IS" => Token::Is,
            "NULL" => Token::Null,
            "HAVING" => Token::Having,
            "UNION" => Token::Union,
            "ALL" => Token::All,
            "WITH" => Token::With,
            "LIKE" => Token::Like,
            "ILIKE" => Token::ILike,
            "IN" => Token::In,
            "CASE" => Token::Case,
            "WHEN" => Token::When,
            "THEN" => Token::Then,
            "ELSE" => Token::Else,
            "END" => Token::End,
            "BETWEEN" => Token::Between,
            // window
            "OVER" => Token::Over,
            "PARTITION" => Token::Partition,
            "ROWS" => Token::Rows,
            "RANGE" => Token::Range,
            "UNBOUNDED" => Token::Unbounded,
            "PRECEDING" => Token::Preceding,
            "FOLLOWING" => Token::Following,
            "CURRENT" => Token::Current,
            "INTERSECT" => Token::Intersect,
            "EXCEPT" => Token::Except,
            "MERGE" => Token::Merge,
            "EXTRACT" => Token::Extract,
            "CROSS" => Token::Cross,
            "CREATE" => Token::Create,
            "DROP" => Token::Drop,
            "VIEW" => Token::View,
            "TEMP" | "TEMPORARY" => Token::Temp,
            "ARRAY" => Token::Array,
            "MAP" => Token::Map,
            "EXPLODE" => Token::Explode,
            "PIVOT" => Token::Pivot,
            "UNPIVOT" => Token::Unpivot,
            "LATERAL" => Token::Lateral,
            "FOR" => Token::For,
            _ => Token::Ident(s),
        }
    }
}
