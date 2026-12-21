//! Lexer and recursive-descent parser of the query language (see the [module docs](super)).

use crate::attrs::Value;
use crate::error::{Error, Result};

/// A parsed query: `MATCH` clauses then a `RETURN` clause.
#[derive(Debug)]
pub(crate) struct Query {
    pub(crate) matches: Vec<MatchClause>,
    pub(crate) ret: Return,
}

#[derive(Debug)]
pub(crate) struct MatchClause {
    pub(crate) patterns: Vec<Pattern>,
    pub(crate) filter: Option<Expr>,
}

#[derive(Debug)]
pub(crate) struct Pattern {
    pub(crate) start: NodePat,
    pub(crate) steps: Vec<(RelPat, NodePat)>,
}

#[derive(Debug)]
pub(crate) struct NodePat {
    pub(crate) var: Option<String>,
    /// All of these labels.
    pub(crate) labels: Vec<String>,
    pub(crate) props: Vec<(String, Expr)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
    Out,
    In,
    Both,
}

#[derive(Debug)]
pub(crate) struct RelPat {
    pub(crate) var: Option<String>,
    /// Any of these types.
    pub(crate) types: Vec<String>,
    pub(crate) props: Vec<(String, Expr)>,
    pub(crate) dir: Dir,
    /// Variable length: minimum and optional maximum number of edges (64-bit on every target,
    /// so that bounds never wrap where `usize` is narrower).
    pub(crate) hops: Option<(u64, Option<u64>)>,
}

#[derive(Debug)]
pub(crate) struct Return {
    pub(crate) distinct: bool,
    /// `RETURN *`.
    pub(crate) star: bool,
    /// Expressions and column names.
    pub(crate) items: Vec<(Expr, String)>,
    /// Sort keys, `true` for descending.
    pub(crate) order: Vec<(Expr, bool)>,
    pub(crate) skip: Option<Expr>,
    pub(crate) limit: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinOp {
    Or,
    Xor,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    StartsWith,
    EndsWith,
    Contains,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Expr {
    Lit(Value),
    Null,
    Param(String),
    Var(String),
    Prop(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    List(Vec<Expr>),
    Map(Vec<(String, Expr)>),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    IsNull(Box<Expr>, bool),
    Call {
        name: String,
        distinct: bool,
        star: bool,
        args: Vec<Expr>,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    /// A backtick-quoted name (never a keyword).
    Quoted(String),
    Int(i64),
    /// `9223372036854775808`, valid only after a unary minus.
    MinMagnitude,
    Float(f64),
    Str(String),
    Param(String),
    Sym(&'static str),
    End,
}

pub(crate) fn syntax_error(message: impl Into<String>, position: usize) -> Error {
    Error::QuerySyntax {
        message: message.into(),
        position,
    }
}

/// Multi-character symbols first, so the longest match wins.
const SYMBOLS: [&str; 23] = [
    "<>", "!=", "<=", ">=", "..", "<", ">", "(", ")", "[", "]", "{", "}", ",", ":", ".", "|", "*",
    "+", "-", "/", "%", "=",
];

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Lexer<'a> {
    /// The tokens with the byte offsets where each starts and ends.
    fn tokens(src: &'a str) -> Result<Vec<(Tok, usize, usize)>> {
        let mut lx = Lexer { src, pos: 0 };
        let mut out = Vec::new();
        loop {
            lx.skip_space()?;
            let start = lx.pos;
            let Some(c) = lx.peek() else {
                out.push((Tok::End, start, start));
                return Ok(out);
            };
            let tok = if c.is_ascii_digit() {
                lx.number()?
            } else if c.is_alphabetic() || c == '_' {
                Tok::Ident(
                    lx.take_while(|c| c.is_alphanumeric() || c == '_')
                        .to_owned(),
                )
            } else if c == '`' {
                lx.pos += 1;
                let text = lx.take_while(|c| c != '`');
                if lx.peek() != Some('`') {
                    return Err(syntax_error("unterminated quoted name", start));
                }
                lx.pos += 1;
                Tok::Quoted(text.to_owned())
            } else if c == '\'' || c == '"' {
                Tok::Str(lx.string(c)?)
            } else if c == '$' {
                lx.pos += 1;
                let text = lx.take_while(|c| c.is_alphanumeric() || c == '_');
                if text.is_empty() {
                    return Err(syntax_error("expected a parameter name after '$'", start));
                }
                Tok::Param(text.to_owned())
            } else if c == ';' && lx.src[lx.pos + 1..].trim().is_empty() {
                lx.pos = lx.src.len();
                continue;
            } else {
                let rest = &lx.src[lx.pos..];
                match SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
                    Some(s) => {
                        lx.pos += s.len();
                        Tok::Sym(s)
                    }
                    None => {
                        return Err(syntax_error(format!("unexpected character {c:?}"), start));
                    }
                }
            };
            out.push((tok, start, lx.pos));
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn take_while(&mut self, f: impl Fn(char) -> bool) -> &'a str {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if !f(c) {
                break;
            }
            self.pos += c.len_utf8();
        }
        &self.src[start..self.pos]
    }

    fn skip_space(&mut self) -> Result<()> {
        loop {
            self.take_while(char::is_whitespace);
            let rest = &self.src[self.pos..];
            if rest.starts_with("//") {
                self.take_while(|c| c != '\n');
            } else if let Some(body) = rest.strip_prefix("/*") {
                match body.find("*/") {
                    Some(end) => self.pos += end + 4,
                    None => return Err(syntax_error("unterminated comment", self.pos)),
                }
            } else {
                return Ok(());
            }
        }
    }

    fn number(&mut self) -> Result<Tok> {
        let start = self.pos;
        self.take_while(|c| c.is_ascii_digit());
        let rest = &self.src[self.pos..];
        let fraction = rest.starts_with('.') && rest[1..].starts_with(|c: char| c.is_ascii_digit());
        let exponent = |s: &str| {
            let b = s.as_bytes();
            !b.is_empty()
                && (b[0] == b'e' || b[0] == b'E')
                && (b.get(1).is_some_and(u8::is_ascii_digit)
                    || (matches!(b.get(1), Some(b'+' | b'-'))
                        && b.get(2).is_some_and(u8::is_ascii_digit)))
        };
        if fraction || exponent(rest) {
            if fraction {
                self.pos += 1;
                self.take_while(|c| c.is_ascii_digit());
            }
            if exponent(&self.src[self.pos..]) {
                self.pos += 1;
                if self.src[self.pos..].starts_with(['+', '-']) {
                    self.pos += 1;
                }
                self.take_while(|c| c.is_ascii_digit());
            }
            return self.src[start..self.pos]
                .parse()
                .map(Tok::Float)
                .map_err(|_| syntax_error("malformed number", start));
        }
        if self.peek().is_some_and(|c| c.is_alphabetic() || c == '_') {
            return Err(syntax_error("malformed number", start));
        }
        match self.src[start..self.pos].parse::<u64>() {
            Ok(n) if n <= i64::MAX as u64 => Ok(Tok::Int(n as i64)),
            Ok(n) if n == 1 << 63 => Ok(Tok::MinMagnitude),
            _ => Err(syntax_error(
                "integer literal outside the 64-bit range",
                start,
            )),
        }
    }

    fn string(&mut self, quote: char) -> Result<String> {
        let start = self.pos;
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(syntax_error("unterminated string", start));
            };
            self.pos += c.len_utf8();
            match c {
                c if c == quote => return Ok(out),
                '\\' => {
                    let at = self.pos - 1;
                    let Some(e) = self.peek() else {
                        return Err(syntax_error("unterminated string", start));
                    };
                    self.pos += e.len_utf8();
                    out.push(match e {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        'b' => '\u{8}',
                        'f' => '\u{c}',
                        '0' => '\0',
                        '\\' | '\'' | '"' => e,
                        'u' => {
                            // Exactly four hexadecimal digits (`from_str_radix` alone would
                            // also take a sign).
                            let hex = self.src.get(self.pos..self.pos + 4).unwrap_or("");
                            let code = (hex.len() == 4
                                && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                            .then(|| u32::from_str_radix(hex, 16).ok())
                            .flatten()
                            .and_then(char::from_u32)
                            .ok_or_else(|| syntax_error("invalid \\u escape", at))?;
                            self.pos += 4;
                            code
                        }
                        other => {
                            return Err(syntax_error(format!("unknown escape \\{other}"), at));
                        }
                    });
                }
                c => out.push(c),
            }
        }
    }
}

/// Parses a query; `QuerySyntax` with the byte offset of the first problem.
pub(crate) fn parse(text: &str) -> Result<Query> {
    let toks = Lexer::tokens(text)?;
    Parser {
        src: text,
        toks,
        i: 0,
    }
    .query()
}

struct Parser<'a> {
    src: &'a str,
    /// Tokens with their start and end offsets.
    toks: Vec<(Tok, usize, usize)>,
    i: usize,
}

/// Words that cannot name a variable without backticks.
const RESERVED: [&str; 27] = [
    "match",
    "optional",
    "where",
    "return",
    "distinct",
    "as",
    "order",
    "by",
    "asc",
    "ascending",
    "desc",
    "descending",
    "skip",
    "limit",
    "and",
    "or",
    "xor",
    "not",
    "in",
    "starts",
    "ends",
    "contains",
    "is",
    "with",
    "null",
    "true",
    "false",
];

impl Parser<'_> {
    fn tok(&self) -> &Tok {
        &self.toks[self.i].0
    }

    /// Where the current token starts.
    fn pos(&self) -> usize {
        self.toks[self.i].1
    }

    /// Where the last token consumed ends (before any comment or terminator after it).
    fn end_of_last(&self) -> usize {
        self.i.checked_sub(1).map_or(0, |last| self.toks[last].2)
    }

    fn error<T>(&self, expected: &str) -> Result<T> {
        let found = match self.tok() {
            Tok::End => "the end of the query".to_owned(),
            _ => {
                let (_, start, end) = &self.toks[self.i];
                format!("{:?}", &self.src[*start..*end])
            }
        };
        Err(syntax_error(
            format!("expected {expected}, found {found}"),
            self.pos(),
        ))
    }

    fn keyword(&self, word: &str) -> bool {
        matches!(self.tok(), Tok::Ident(s) if s.eq_ignore_ascii_case(word))
    }

    fn eat_keyword(&mut self, word: &str) -> bool {
        let found = self.keyword(word);
        if found {
            self.i += 1;
        }
        found
    }

    fn expect_keyword(&mut self, word: &str) -> Result<()> {
        if self.eat_keyword(word) {
            Ok(())
        } else {
            self.error(&word.to_ascii_uppercase())
        }
    }

    fn sym(&self, s: &str) -> bool {
        matches!(self.tok(), Tok::Sym(t) if *t == s)
    }

    fn eat(&mut self, s: &str) -> bool {
        let found = self.sym(s);
        if found {
            self.i += 1;
        }
        found
    }

    fn expect(&mut self, s: &str) -> Result<()> {
        if self.eat(s) {
            Ok(())
        } else {
            self.error(&format!("'{s}'"))
        }
    }

    /// A variable or column name: an identifier that is not a reserved word, or a quoted name.
    fn name(&mut self, what: &str) -> Result<String> {
        match self.tok().clone() {
            Tok::Quoted(s) => {
                self.i += 1;
                Ok(s)
            }
            Tok::Ident(s) if !RESERVED.contains(&s.to_ascii_lowercase().as_str()) => {
                self.i += 1;
                Ok(s)
            }
            _ => self.error(what),
        }
    }

    /// A property key, label or type: any identifier (reserved words included) or a quoted name.
    fn key(&mut self, what: &str) -> Result<String> {
        match self.tok().clone() {
            Tok::Quoted(s) | Tok::Ident(s) => {
                self.i += 1;
                Ok(s)
            }
            _ => self.error(what),
        }
    }

    fn query(&mut self) -> Result<Query> {
        let mut matches = Vec::new();
        loop {
            for unsupported in [
                "optional", "with", "unwind", "create", "merge", "delete", "set",
            ] {
                if self.keyword(unsupported) {
                    return Err(syntax_error(
                        format!(
                            "{} is not supported (queries are read-only MATCH ... RETURN)",
                            unsupported.to_ascii_uppercase()
                        ),
                        self.pos(),
                    ));
                }
            }
            if !self.eat_keyword("match") {
                break;
            }
            let mut patterns = vec![self.pattern()?];
            while self.eat(",") {
                patterns.push(self.pattern()?);
            }
            let filter = if self.eat_keyword("where") {
                Some(self.expr()?)
            } else {
                None
            };
            matches.push(MatchClause { patterns, filter });
        }
        if !self.eat_keyword("return") {
            return self.error("MATCH or RETURN");
        }
        let ret = self.ret()?;
        if *self.tok() != Tok::End {
            return self.error("ORDER BY, SKIP, LIMIT or the end of the query");
        }
        Ok(Query { matches, ret })
    }

    fn ret(&mut self) -> Result<Return> {
        let distinct = self.eat_keyword("distinct");
        let mut items = Vec::new();
        let star = self.eat("*");
        if !star {
            loop {
                let start = self.pos();
                let expr = self.expr()?;
                // The item's own text: no comment or terminator that follows it.
                let end = self.end_of_last();
                let column = if self.eat_keyword("as") {
                    self.name("a column name")?
                } else {
                    self.src[start..end].to_owned()
                };
                items.push((expr, column));
                if !self.eat(",") {
                    break;
                }
            }
        }
        let mut order = Vec::new();
        if self.eat_keyword("order") {
            self.expect_keyword("by")?;
            loop {
                let expr = self.expr()?;
                let desc = if self.eat_keyword("desc") || self.eat_keyword("descending") {
                    true
                } else {
                    let _ = self.eat_keyword("asc") || self.eat_keyword("ascending");
                    false
                };
                order.push((expr, desc));
                if !self.eat(",") {
                    break;
                }
            }
        }
        let skip = if self.eat_keyword("skip") {
            Some(self.expr()?)
        } else {
            None
        };
        let limit = if self.eat_keyword("limit") {
            Some(self.expr()?)
        } else {
            None
        };
        Ok(Return {
            distinct,
            star,
            items,
            order,
            skip,
            limit,
        })
    }

    fn pattern(&mut self) -> Result<Pattern> {
        let start = self.node()?;
        let mut steps = Vec::new();
        while self.sym("-") || self.sym("<") {
            let rel = self.rel()?;
            steps.push((rel, self.node()?));
        }
        Ok(Pattern { start, steps })
    }

    fn props(&mut self) -> Result<Vec<(String, Expr)>> {
        let mut out = Vec::new();
        if !self.eat("{") || self.eat("}") {
            return Ok(out);
        }
        loop {
            let key = self.key("a property key")?;
            self.expect(":")?;
            out.push((key, self.expr()?));
            if self.eat("}") {
                return Ok(out);
            }
            self.expect(",")?;
        }
    }

    fn node(&mut self) -> Result<NodePat> {
        self.expect("(")?;
        let var = if matches!(self.tok(), Tok::Ident(_) | Tok::Quoted(_)) {
            Some(self.name("a variable")?)
        } else {
            None
        };
        let mut labels = Vec::new();
        while self.eat(":") {
            labels.push(self.key("a label")?);
        }
        let props = self.props()?;
        self.expect(")")?;
        Ok(NodePat { var, labels, props })
    }

    fn rel(&mut self) -> Result<RelPat> {
        let left = self.eat("<");
        self.expect("-")?;
        let (mut var, mut types, mut props, mut hops) = (None, Vec::new(), Vec::new(), None);
        if self.eat("[") {
            if matches!(self.tok(), Tok::Ident(_) | Tok::Quoted(_)) {
                var = Some(self.name("a variable")?);
            }
            if self.eat(":") {
                types.push(self.key("a relationship type")?);
                while self.eat("|") {
                    let _ = self.eat(":");
                    types.push(self.key("a relationship type")?);
                }
            }
            if self.eat("*") {
                let bound = |p: &mut Self| -> Option<u64> {
                    match *p.tok() {
                        Tok::Int(n) => {
                            let n = u64::try_from(n).ok()?;
                            p.i += 1;
                            Some(n)
                        }
                        _ => None,
                    }
                };
                let at = self.pos();
                let low = bound(self);
                let (min, max) = if self.eat("..") {
                    (low.unwrap_or(1), bound(self))
                } else {
                    (low.unwrap_or(1), low)
                };
                if max.is_some_and(|m| m < min) {
                    return Err(syntax_error("the maximum length is below the minimum", at));
                }
                hops = Some((min, max));
            }
            props = self.props()?;
            self.expect("]")?;
        }
        self.expect("-")?;
        let right = self.eat(">");
        let dir = match (left, right) {
            (true, true) => {
                return Err(syntax_error(
                    "a relationship pattern points in one direction or none",
                    self.pos(),
                ));
            }
            (true, false) => Dir::In,
            (false, true) => Dir::Out,
            (false, false) => Dir::Both,
        };
        Ok(RelPat {
            var,
            types,
            props,
            dir,
            hops,
        })
    }

    pub(crate) fn expr(&mut self) -> Result<Expr> {
        self.logical(0)
    }

    /// `OR`, then `XOR`, then `AND`, each left-associative.
    fn logical(&mut self, level: usize) -> Result<Expr> {
        const LEVELS: [(&str, BinOp); 3] =
            [("or", BinOp::Or), ("xor", BinOp::Xor), ("and", BinOp::And)];
        if level == LEVELS.len() {
            return self.not_expr();
        }
        let mut left = self.logical(level + 1)?;
        while self.eat_keyword(LEVELS[level].0) {
            let right = self.logical(level + 1)?;
            left = Expr::Binary(LEVELS[level].1, Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn not_expr(&mut self) -> Result<Expr> {
        if self.eat_keyword("not") {
            return Ok(Expr::Not(Box::new(self.not_expr()?)));
        }
        self.comparison()
    }

    /// Comparisons: `=`, `<>`, `<`, `<=`, `>`, `>=` between predicate expressions; a chain like
    /// `a < b < c` means `a < b AND b < c`.
    fn comparison(&mut self) -> Result<Expr> {
        let mut left = self.predicate()?;
        let mut chain: Vec<Expr> = Vec::new();
        loop {
            let op = match self.tok() {
                Tok::Sym("=") => BinOp::Eq,
                Tok::Sym("<>") | Tok::Sym("!=") => BinOp::Ne,
                Tok::Sym("<") => BinOp::Lt,
                Tok::Sym("<=") => BinOp::Le,
                Tok::Sym(">") => BinOp::Gt,
                Tok::Sym(">=") => BinOp::Ge,
                _ => break,
            };
            self.i += 1;
            let right = self.predicate()?;
            chain.push(Expr::Binary(op, Box::new(left), Box::new(right.clone())));
            left = right;
        }
        Ok(chain
            .into_iter()
            .reduce(|a, b| Expr::Binary(BinOp::And, Box::new(a), Box::new(b)))
            .unwrap_or(left))
    }

    /// The string, list and null predicates (`IN`, `STARTS WITH`, `ENDS WITH`, `CONTAINS`,
    /// `IS [NOT] NULL`), applied left to right and binding tighter than comparisons, as in
    /// openCypher: `x IN list IS NULL` is `(x IN list) IS NULL`, and `a = x IN list` is
    /// `a = (x IN list)`.
    fn predicate(&mut self) -> Result<Expr> {
        let mut left = self.additive()?;
        loop {
            if self.eat_keyword("is") {
                let negated = self.eat_keyword("not");
                self.expect_keyword("null")?;
                left = Expr::IsNull(Box::new(left), negated);
                continue;
            }
            let op = match self.tok() {
                Tok::Ident(s) if s.eq_ignore_ascii_case("in") => BinOp::In,
                Tok::Ident(s) if s.eq_ignore_ascii_case("contains") => BinOp::Contains,
                Tok::Ident(s) if s.eq_ignore_ascii_case("starts") => BinOp::StartsWith,
                Tok::Ident(s) if s.eq_ignore_ascii_case("ends") => BinOp::EndsWith,
                _ => return Ok(left),
            };
            self.i += 1;
            if matches!(op, BinOp::StartsWith | BinOp::EndsWith) {
                self.expect_keyword("with")?;
            }
            let right = self.additive()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
    }

    fn additive(&mut self) -> Result<Expr> {
        let mut left = self.multiplicative()?;
        loop {
            let op = if self.eat("+") {
                BinOp::Add
            } else if self.eat("-") {
                BinOp::Sub
            } else {
                return Ok(left);
            };
            left = Expr::Binary(op, Box::new(left), Box::new(self.multiplicative()?));
        }
    }

    fn multiplicative(&mut self) -> Result<Expr> {
        let mut left = self.unary()?;
        loop {
            let op = if self.eat("*") {
                BinOp::Mul
            } else if self.eat("/") {
                BinOp::Div
            } else if self.eat("%") {
                BinOp::Mod
            } else {
                return Ok(left);
            };
            left = Expr::Binary(op, Box::new(left), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Expr> {
        if self.eat("-") {
            // Negative literals fold, so that -9223372036854775808 is representable.
            if let Tok::MinMagnitude = self.tok() {
                self.i += 1;
                return self.postfix_of(Expr::Lit(Value::Int(i64::MIN)));
            }
            if let Tok::Int(_) | Tok::Float(_) = self.tok() {
                if let Tok::Int(n) = *self.tok() {
                    self.i += 1;
                    return self.postfix_of(Expr::Lit(Value::Int(-n)));
                }
                if let Tok::Float(x) = *self.tok() {
                    self.i += 1;
                    return self.postfix_of(Expr::Lit(Value::Float(-x)));
                }
            }
            return Ok(Expr::Neg(Box::new(self.unary()?)));
        }
        if self.eat("+") {
            return self.unary();
        }
        let atom = self.atom()?;
        self.postfix_of(atom)
    }

    fn postfix_of(&mut self, mut e: Expr) -> Result<Expr> {
        loop {
            if self.eat(".") {
                let key = self.key("a property key")?;
                e = Expr::Prop(Box::new(e), key);
            } else if self.eat("[") {
                let index = self.expr()?;
                self.expect("]")?;
                e = Expr::Index(Box::new(e), Box::new(index));
            } else {
                return Ok(e);
            }
        }
    }

    fn atom(&mut self) -> Result<Expr> {
        let tok = self.tok().clone();
        match tok {
            Tok::Int(n) => {
                self.i += 1;
                Ok(Expr::Lit(Value::Int(n)))
            }
            Tok::Float(x) => {
                self.i += 1;
                Ok(Expr::Lit(Value::Float(x)))
            }
            Tok::MinMagnitude => Err(syntax_error(
                "integer literal outside the 64-bit range",
                self.pos(),
            )),
            Tok::Str(s) => {
                self.i += 1;
                Ok(Expr::Lit(Value::from(s.as_str())))
            }
            Tok::Param(name) => {
                self.i += 1;
                Ok(Expr::Param(name))
            }
            Tok::Sym("(") => {
                self.i += 1;
                let e = self.expr()?;
                self.expect(")")?;
                Ok(e)
            }
            Tok::Sym("[") => {
                self.i += 1;
                let mut items = Vec::new();
                if !self.eat("]") {
                    loop {
                        items.push(self.expr()?);
                        if self.eat("]") {
                            break;
                        }
                        self.expect(",")?;
                    }
                }
                Ok(Expr::List(items))
            }
            Tok::Sym("{") => Ok(Expr::Map(self.props()?)),
            Tok::Ident(s) if s.eq_ignore_ascii_case("true") => {
                self.i += 1;
                Ok(Expr::Lit(Value::Bool(true)))
            }
            Tok::Ident(s) if s.eq_ignore_ascii_case("false") => {
                self.i += 1;
                Ok(Expr::Lit(Value::Bool(false)))
            }
            Tok::Ident(s) if s.eq_ignore_ascii_case("null") => {
                self.i += 1;
                Ok(Expr::Null)
            }
            Tok::Ident(name) if matches!(self.toks.get(self.i + 1), Some((Tok::Sym("("), ..))) => {
                self.i += 2;
                let distinct = self.eat_keyword("distinct");
                let star_at = self.pos();
                let star = self.eat("*");
                if distinct && star {
                    return Err(syntax_error(
                        "DISTINCT cannot be combined with *: use count(*) or count(DISTINCT x)",
                        star_at,
                    ));
                }
                let mut args = Vec::new();
                if !star && !self.sym(")") {
                    loop {
                        args.push(self.expr()?);
                        if !self.eat(",") {
                            break;
                        }
                    }
                }
                self.expect(")")?;
                Ok(Expr::Call {
                    name: name.to_ascii_lowercase(),
                    distinct,
                    star,
                    args,
                })
            }
            Tok::Ident(_) | Tok::Quoted(_) => Ok(Expr::Var(self.name("an expression")?)),
            _ => self.error("an expression"),
        }
    }
}
