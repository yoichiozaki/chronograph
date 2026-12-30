//! Lexer and recursive-descent parser of the query language (see the [module docs](super)).
//!
//! **Depth.** The parser recurses once per level of nesting, and so does everything that walks
//! the tree it builds (planning, evaluation, comparing and dropping expressions). Nesting is
//! therefore limited to [`MAX_DEPTH`] levels, counted in one place ([`Parser::enter`], and
//! [`Parser::wrap`] for operators that follow their operand). Nothing else in a text makes the
//! tree deeper: operators of one precedence form one node however many there are, and items,
//! clauses, patterns and their steps are lists.

use crate::attrs::Value;
use crate::cancel::poll;
use crate::error::{Error, Result};
use crate::rdf::lex::hex_digits;
use std::sync::Arc;

/// The most levels that a statement may nest, and that lists and maps it builds may nest: a
/// parenthesis, a list, a map, an index, the arguments of a call, `CASE`, a comprehension, a
/// subquery, a `FOREACH`, `NOT`, a sign, `.key` and `IS NULL` each count one.
pub(crate) const MAX_DEPTH: usize = 128;

/// A parsed statement: one or more single queries combined with `UNION` or `UNION ALL`.
#[derive(Debug)]
pub(crate) struct Statement {
    pub(crate) parts: Vec<SingleQuery>,
    /// Whether the parts are combined with `UNION ALL` (duplicates kept); `false` for `UNION`
    /// and for a single part.
    pub(crate) union_all: bool,
    /// The subqueries of the expressions, referenced by [`Expr::Exists`], [`Expr::Count`]
    /// and [`Expr::Collect`].
    pub(crate) subqueries: Vec<Arc<Query>>,
    /// What each subquery is.
    pub(crate) kinds: Vec<SubqueryKind>,
    /// How many [`BinOp::In`] there are.
    pub(crate) lists: usize,
}

/// One or more single queries combined with `UNION` or `UNION ALL`: the body of a subquery.
#[derive(Debug, PartialEq)]
pub(crate) struct Query {
    pub(crate) parts: Vec<SingleQuery>,
    /// See [`Statement::union_all`].
    pub(crate) union_all: bool,
}

impl Query {
    /// The query of one part.
    fn of(clauses: Vec<Clause>) -> Self {
        Query {
            parts: vec![SingleQuery { clauses }],
            union_all: false,
        }
    }

    /// The clauses of all parts.
    pub(crate) fn clauses(&self) -> impl Iterator<Item = &Clause> {
        self.parts.iter().flat_map(|part| &part.clauses)
    }
}

/// A sequence of clauses.
#[derive(Debug, PartialEq)]
pub(crate) struct SingleQuery {
    pub(crate) clauses: Vec<Clause>,
}

/// Where a part of a statement stands in its text, in bytes. Parts that differ in nothing else are
/// equal.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Span {
    pub(crate) start: usize,
    pub(crate) end: usize,
}

impl PartialEq for Span {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// One clause with the byte offset of its first keyword.
#[derive(Debug)]
pub(crate) struct Clause {
    pub(crate) at: usize,
    pub(crate) span: Span,
    pub(crate) kind: ClauseKind,
}

impl PartialEq for Clause {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum ClauseKind {
    Match {
        optional: bool,
        patterns: Vec<Pattern>,
        filter: Option<Expr>,
    },
    Unwind {
        expr: Expr,
        var: String,
    },
    With(Box<Projection>),
    Return(Box<Projection>),
    Create(Vec<Pattern>),
    Merge {
        pattern: Pattern,
        on_create: Vec<SetItem>,
        on_match: Vec<SetItem>,
    },
    Set(Vec<SetItem>),
    Remove(Vec<RemoveItem>),
    Delete {
        detach: bool,
        targets: Vec<Expr>,
    },
    Foreach {
        var: String,
        list: Expr,
        body: Vec<Clause>,
    },
}

impl ClauseKind {
    /// Whether the clause changes the graph.
    pub(crate) fn writes(&self) -> bool {
        matches!(
            self,
            ClauseKind::Create(_)
                | ClauseKind::Merge { .. }
                | ClauseKind::Set(_)
                | ClauseKind::Remove(_)
                | ClauseKind::Delete { .. }
                | ClauseKind::Foreach { .. }
        )
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct Pattern {
    /// `p = ...`: the variable of the path.
    pub(crate) path: Option<String>,
    /// `shortestPath(...)` or `allShortestPaths(...)`: a pattern of one relationship.
    pub(crate) shortest: Option<Shortest>,
    pub(crate) start: NodePat,
    pub(crate) steps: Vec<(RelPat, NodePat)>,
}

/// Which of the shortest paths between two nodes a pattern matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shortest {
    One,
    All,
}

/// What a subquery of an expression is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubqueryKind {
    /// `EXISTS { ... }`.
    Exists,
    /// `COUNT { ... }`.
    Count,
    /// A pattern as a condition, which cannot introduce variables.
    Predicate,
    /// `[(a)-->(b) WHERE ... | b.name]`: a `MATCH` and a `RETURN` of one value.
    Comprehension,
}

#[derive(Debug, PartialEq)]
pub(crate) struct NodePat {
    pub(crate) var: Option<String>,
    /// All of these labels.
    pub(crate) labels: Vec<String>,
    pub(crate) props: Vec<(String, Expr)>,
    /// Whether a property map was written, even an empty one (`(n {})`).
    pub(crate) has_props: bool,
    pub(crate) span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
    Out,
    In,
    Both,
}

impl Dir {
    /// The direction from the other end.
    pub(crate) fn reverse(self) -> Dir {
        match self {
            Dir::Out => Dir::In,
            Dir::In => Dir::Out,
            Dir::Both => Dir::Both,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct RelPat {
    pub(crate) var: Option<String>,
    /// Any of these types.
    pub(crate) types: Vec<String>,
    pub(crate) props: Vec<(String, Expr)>,
    pub(crate) dir: Dir,
    /// Variable length: minimum and optional maximum number of edges (64-bit on every target,
    /// so that bounds never wrap where `usize` is narrower).
    pub(crate) hops: Option<(u64, Option<u64>)>,
    pub(crate) span: Span,
}

/// The body of `WITH` and `RETURN`.
#[derive(Debug, PartialEq)]
pub(crate) struct Projection {
    pub(crate) distinct: bool,
    /// `*`: every variable in scope (before the explicit items).
    pub(crate) star: bool,
    /// Expressions and column names.
    pub(crate) items: Vec<(Expr, String)>,
    /// Sort keys, `true` for descending.
    pub(crate) order: Vec<(Expr, bool)>,
    pub(crate) skip: Option<Expr>,
    pub(crate) limit: Option<Expr>,
    /// `WITH ... WHERE`, applied after the page is taken.
    pub(crate) filter: Option<Expr>,
}

/// One item of `SET` (also `ON CREATE SET` and `ON MATCH SET`).
#[derive(Debug, PartialEq)]
pub(crate) enum SetItem {
    /// `target.key = value`.
    Property {
        target: Expr,
        key: String,
        value: Expr,
    },
    /// `var = value`: replaces every property.
    Replace { var: String, value: Expr },
    /// `var += value`: sets the properties of a map.
    Merge { var: String, value: Expr },
    /// `var:Label:...`.
    Labels { var: String, labels: Vec<String> },
}

/// One item of `REMOVE`.
#[derive(Debug, PartialEq)]
pub(crate) enum RemoveItem {
    Property { target: Expr, key: String },
    Labels { var: String, labels: Vec<String> },
}

/// The number of an `IN` or subquery among those of its statement. A copy has the same numbers,
/// and expressions that differ in nothing else are equal.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Nth(pub(crate) usize);

impl PartialEq for Nth {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Nth {}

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
    In(Nth),
    StartsWith,
    EndsWith,
    Contains,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
}

impl BinOp {
    /// The comparison that says the same with its operands exchanged.
    pub(crate) fn turned(self) -> Self {
        match self {
            BinOp::Lt => BinOp::Gt,
            BinOp::Le => BinOp::Ge,
            BinOp::Gt => BinOp::Lt,
            BinOp::Ge => BinOp::Le,
            same => same,
        }
    }
}

/// `all`, `any`, `none` and `single` over a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Quantifier {
    All,
    Any,
    None,
    Single,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Expr {
    Lit(Value),
    Null,
    Param(String),
    Var(String),
    Prop(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    /// `list[from..to]`.
    Slice(Box<Expr>, Option<Box<Expr>>, Option<Box<Expr>>),
    List(Vec<Expr>),
    Map(Vec<(String, Expr)>),
    Neg(Box<Expr>),
    Pos(Box<Expr>),
    Not(Box<Expr>),
    /// Operators of one precedence, applied from left to right: `a + b - c`, `a OR b OR c`.
    Chain(Box<Expr>, Vec<(BinOp, Expr)>),
    /// Comparisons of neighbors, joined like with `AND`: `a < b <= c` is `a < b AND b <= c`,
    /// with `b` evaluated once. (In the `WHERE` of a `MATCH` they are conditions of their own, each checked
    /// as soon as its variables are bound: `b` is evaluated once for those checked together.)
    Compare(Box<Expr>, Vec<(BinOp, Expr)>),
    IsNull(Box<Expr>, bool),
    /// `x:Label:...`: whether a node has every label.
    HasLabels(Box<Expr>, Vec<String>),
    Call {
        name: String,
        distinct: bool,
        star: bool,
        args: Vec<Expr>,
    },
    /// `CASE [operand] WHEN ... THEN ... [ELSE ...] END`.
    Case {
        operand: Option<Box<Expr>>,
        whens: Vec<(Expr, Expr)>,
        default: Option<Box<Expr>>,
    },
    /// `[var IN list WHERE filter | map]`.
    ListComp {
        var: String,
        list: Box<Expr>,
        filter: Option<Box<Expr>>,
        map: Option<Box<Expr>>,
    },
    /// `all(var IN list WHERE pred)` and the other quantifiers.
    Quantified {
        kind: Quantifier,
        var: String,
        list: Box<Expr>,
        pred: Box<Expr>,
    },
    /// Whether subquery `n` of the statement has a result (`EXISTS { ... }`, a pattern
    /// predicate or `exists(pattern)`).
    Exists(Nth, Arc<Query>),
    /// How many results subquery `n` of the statement has (`COUNT { ... }`).
    Count(Nth, Arc<Query>),
    /// The list of what subquery `n` of the statement returns (a pattern comprehension).
    Collect(Nth, Arc<Query>),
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

// Errors are built out of line, here and below: the parser's functions contain each other, and what
// they inline counts once per level of nesting.
#[cold]
#[inline(never)]
pub(crate) fn syntax_error(message: impl Into<String>, position: usize) -> Error {
    Error::QuerySyntax {
        message: message.into(),
        position,
    }
}

/// Multi-character symbols first, so the longest match wins.
const SYMBOLS: [&str; 25] = [
    "<>", "!=", "<=", ">=", "+=", "..", "<", ">", "(", ")", "[", "]", "{", "}", ",", ":", ".", "|",
    "*", "+", "-", "/", "%", "=", "^",
];

/// The part `span` of a statement in one line and without comments.
pub(crate) fn one_line(text: &str, span: Span) -> String {
    let text = &text[span.start..span.end];
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (_, start, end) in Lexer::tokens(text).into_iter().flatten() {
        if start > last && start < end {
            out.push(' ');
        }
        out.push_str(&text[start..end]);
        last = end;
    }
    out
}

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
            poll();
            lx.skip_space()?;
            let start = lx.pos;
            let Some(c) = lx.peek() else {
                out.push((Tok::End, start, start));
                return Ok(out);
            };
            let digit = |c: char| c.is_ascii_digit();
            let tok = if digit(c) || c == '.' && src[start + 1..].starts_with(digit) {
                lx.number()?
            } else if c.is_alphabetic() || c == '_' {
                Tok::Ident(
                    lx.take_while(|c| c.is_alphanumeric() || c == '_')
                        .to_owned(),
                )
            } else if c == '`' {
                lx.pos += 1;
                let mut text = String::new();
                loop {
                    text.push_str(lx.take_while(|c| c != '`'));
                    if lx.peek() != Some('`') {
                        return Err(syntax_error("unterminated quoted name", start));
                    }
                    lx.pos += 1;
                    if lx.peek() != Some('`') {
                        break;
                    }
                    text.push('`');
                    lx.pos += 1;
                }
                Tok::Quoted(text)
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
            let value: f64 = self.src[start..self.pos]
                .parse()
                .map_err(|_| syntax_error("malformed number", start))?;
            if !value.is_finite() {
                return Err(syntax_error("floating-point literal out of range", start));
            }
            return Ok(Tok::Float(value));
        }
        let digits = &self.src[start..self.pos];
        let radix = match self.peek() {
            Some('x' | 'X') if digits == "0" => 16,
            Some('o' | 'O') if digits == "0" => 8,
            Some(c) if c.is_alphabetic() || c == '_' => {
                return Err(syntax_error("malformed number", start));
            }
            _ => 10,
        };
        let digits = if radix == 10 {
            digits
        } else {
            self.pos += 1;
            let digits = self.take_while(|c| c.is_alphanumeric() || c == '_');
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return Err(syntax_error("malformed number", start));
            }
            digits
        };
        match u64::from_str_radix(digits, radix) {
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
                            let code = hex_digits(self.src, self.pos, 4)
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

/// Parses a statement; `QuerySyntax` with the byte offset of the first problem. With
/// `read_only`, a clause that changes the graph is a syntax error at its keyword.
pub(crate) fn parse(text: &str, read_only: bool) -> Result<Statement> {
    let toks = Lexer::tokens(text)?;
    Parser {
        src: text,
        closing: closing_brackets(&toks),
        toks,
        i: 0,
        read_only,
        in_where: false,
        depth: 0,
        deepest: 0,
        subqueries: Vec::new(),
        kinds: Vec::new(),
        lists: 0,
    }
    .statement()
}

/// For each opening bracket among `toks`, the token that closes it (elsewhere, and for a bracket
/// that stays open, the last token). A closing bracket of another kind closes it too: the parser
/// reports that when it gets there.
fn closing_brackets(toks: &[(Tok, usize, usize)]) -> Vec<usize> {
    let mut closing = vec![toks.len() - 1; toks.len()];
    let mut open = Vec::new();
    for (i, (tok, ..)) in toks.iter().enumerate() {
        match tok {
            Tok::Sym("(" | "[" | "{") => open.push(i),
            Tok::Sym(")" | "]" | "}") => {
                if let Some(start) = open.pop() {
                    closing[start] = i;
                }
            }
            _ => {}
        }
    }
    closing
}

struct Parser<'a> {
    src: &'a str,
    /// Tokens with their start and end offsets.
    toks: Vec<(Tok, usize, usize)>,
    /// See [`closing_brackets`].
    closing: Vec<usize>,
    i: usize,
    read_only: bool,
    /// Whether the expression being parsed belongs to a `WHERE` condition (of a clause, a
    /// comprehension or a quantifier), the only place where a bare pattern is a predicate.
    in_where: bool,
    /// The levels of nesting around the current token.
    depth: usize,
    /// The deepest level within the operand being parsed, or parsed last.
    deepest: usize,
    subqueries: Vec<Arc<Query>>,
    kinds: Vec<SubqueryKind>,
    lists: usize,
}

/// Words that cannot name a variable without backticks.
const RESERVED: [&str; 28] = [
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
    "case",
];

/// Keywords that start the clauses that only read.
const READ_CLAUSES: [&str; 5] = ["match", "optional", "unwind", "with", "return"];

/// Keywords that start the clauses that change the graph.
const WRITE_CLAUSES: [&str; 7] = [
    "create", "merge", "set", "remove", "delete", "detach", "foreach",
];

/// Where a single query appears: on its own (`Top`), as a part of a `UNION`, or as the body of
/// an `EXISTS` or `COUNT` subquery.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Top,
    Subquery(&'static str),
}

impl Parser<'_> {
    fn tok(&self) -> &Tok {
        &self.toks[self.i].0
    }

    fn peek_tok(&self, ahead: usize) -> &Tok {
        &self.toks[(self.i + ahead).min(self.toks.len() - 1)].0
    }

    /// Where the current token starts.
    fn pos(&self) -> usize {
        self.toks[self.i].1
    }

    /// Where the last token consumed ends (before any comment or terminator after it).
    fn end_of_last(&self) -> usize {
        self.i.checked_sub(1).map_or(0, |last| self.toks[last].2)
    }

    /// What was consumed from byte `start` on.
    fn since(&self, start: usize) -> Span {
        Span {
            start,
            end: self.end_of_last(),
        }
    }

    #[cold]
    #[inline(never)]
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

    fn keyword_at(&self, ahead: usize, word: &str) -> bool {
        matches!(self.peek_tok(ahead), Tok::Ident(s) if s.eq_ignore_ascii_case(word))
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

    /// Refuses a level of nesting more than [`MAX_DEPTH`] below `depth`.
    fn check_depth(&self, depth: usize) -> Result<()> {
        if depth <= MAX_DEPTH {
            Ok(())
        } else {
            Err(self.too_deep())
        }
    }

    #[cold]
    #[inline(never)]
    fn too_deep(&self) -> Error {
        syntax_error(
            format!("nested more than {MAX_DEPTH} levels deep"),
            self.pos(),
        )
    }

    /// Enters a level of nesting; whoever enters one lowers `depth` again behind it (an error
    /// ends the parse, so then it does not matter). Every recursion of the parser passes here,
    /// so this bounds its stack and the depth of the tree.
    fn enter(&mut self) -> Result<()> {
        self.check_depth(self.depth)?;
        self.depth += 1;
        self.deepest = self.deepest.max(self.depth);
        Ok(())
    }

    /// Counts an operator that applies to the operand parsed last, all of which comes to lie one
    /// level deeper: `x.a.b` nests like `b(a(x))`.
    fn wrap(&mut self) -> Result<()> {
        self.check_depth(self.deepest)?;
        self.deepest += 1;
        Ok(())
    }

    fn is_name(tok: &Tok) -> bool {
        match tok {
            Tok::Quoted(_) => true,
            Tok::Ident(s) => !RESERVED.iter().any(|r| s.eq_ignore_ascii_case(r)),
            _ => false,
        }
    }

    /// A variable or column name: an identifier that is not a reserved word, or a quoted name.
    fn name(&mut self, what: &str) -> Result<String> {
        match self.tok() {
            tok @ (Tok::Quoted(s) | Tok::Ident(s)) if Self::is_name(tok) => {
                let name = s.clone();
                self.i += 1;
                Ok(name)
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

    fn statement(&mut self) -> Result<Statement> {
        let Query { parts, union_all } = self.union(Context::Top)?;
        if *self.tok() != Tok::End {
            return self.error("ORDER BY, SKIP, LIMIT, UNION or the end of the query");
        }
        Ok(Statement {
            parts,
            union_all,
            subqueries: std::mem::take(&mut self.subqueries),
            kinds: std::mem::take(&mut self.kinds),
            lists: self.lists,
        })
    }

    /// Single queries with `UNION` or `UNION ALL` between them.
    fn union(&mut self, context: Context) -> Result<Query> {
        let mut parts = vec![self.single_query(context)?];
        let mut union_all = None;
        while self.keyword("union") {
            let at = self.pos();
            self.i += 1;
            let all = self.eat_keyword("all");
            if union_all.is_some_and(|previous| previous != all) {
                return Err(syntax_error(
                    "UNION and UNION ALL cannot be mixed in one statement",
                    at,
                ));
            }
            union_all = Some(all);
            parts.push(self.single_query(context)?);
        }
        if parts.len() > 1
            && let Some(part) = parts.iter().find(|p| {
                !matches!(
                    p.clauses.last().map(|c| &c.kind),
                    Some(ClauseKind::Return(_))
                )
            })
        {
            let at = part.clauses.last().map_or(0, |c| c.at);
            return Err(syntax_error(
                "every part of a UNION must end with RETURN",
                at,
            ));
        }
        Ok(Query {
            parts,
            union_all: union_all.unwrap_or(false),
        })
    }

    /// Clauses up to `UNION`, the end of the statement or (in a subquery) the closing brace.
    fn single_query(&mut self, context: Context) -> Result<SingleQuery> {
        let mut clauses = Vec::new();
        while self.clause(context, &mut clauses)? {
            if matches!(clauses.last(), Some(c) if matches!(c.kind, ClauseKind::Return(_))) {
                break;
            }
        }
        self.check_complete(context, &clauses)?;
        Ok(SingleQuery { clauses })
    }

    /// Refuses clauses after which a query (or a subquery) cannot end.
    fn check_complete(&self, context: Context, clauses: &[Clause]) -> Result<()> {
        let complete = match clauses.last().map(|c| &c.kind) {
            None => false,
            Some(ClauseKind::Return(_)) => true,
            Some(kind) if kind.writes() => true,
            Some(_) => matches!(context, Context::Subquery(_)),
        };
        if complete {
            return Ok(());
        }
        self.error(if clauses.is_empty() {
            if self.read_only {
                "MATCH, OPTIONAL MATCH, UNWIND, WITH or RETURN"
            } else {
                "a clause (MATCH, UNWIND, WITH, RETURN, CREATE, MERGE, SET, REMOVE, DELETE or \
                 FOREACH)"
            }
        } else if self.read_only {
            "a clause or RETURN (a query ends with RETURN)"
        } else {
            "a clause, RETURN or an update clause (a statement ends with RETURN or a clause that \
             changes the graph)"
        })
    }

    /// The keyword at the current token that starts a clause, in lowercase.
    fn clause_word(&self) -> Option<&'static str> {
        let Tok::Ident(word) = self.tok() else {
            return None;
        };
        let mut words = READ_CLAUSES.iter().chain(&WRITE_CLAUSES);
        words.find(|w| word.eq_ignore_ascii_case(w)).copied()
    }

    /// Refuses the clause `word`, which changes the graph, where it cannot stand.
    fn check_write(&self, word: &str, context: Context) -> Result<()> {
        let message = if let Context::Subquery(what) = context {
            format!(
                "{} cannot appear in {what} subquery, which only reads the graph",
                word.to_ascii_uppercase()
            )
        } else if self.read_only {
            format!(
                "{} changes the graph, but query is read-only: run the statement with execute on \
                 a workspace (cg.execute in Python)",
                if word == "detach" {
                    "DETACH DELETE".to_owned()
                } else {
                    word.to_ascii_uppercase()
                }
            )
        } else {
            return Ok(());
        };
        Err(syntax_error(message, self.pos()))
    }

    /// Adds the next clause to `clauses`; `false` if the current token does not start one.
    ///
    /// Clauses and expressions contain each other, so every kind of clause has a function of its
    /// own, which is not inlined: a level of nesting takes the stack of one of them, not of all.
    fn clause(&mut self, context: Context, clauses: &mut Vec<Clause>) -> Result<bool> {
        let at = self.pos();
        let Some(word) = self.clause_word() else {
            return Ok(false);
        };
        if WRITE_CLAUSES.contains(&word) {
            self.check_write(word, context)?;
        }
        self.i += 1;
        let kind = match word {
            "match" => self.match_clause(false),
            "optional" => self.optional_match(),
            "unwind" => self.unwind(),
            "with" => self.with(),
            "return" => self.return_items(),
            "create" => self.create(),
            "merge" => self.merge(),
            "set" => self.set(),
            "remove" => self.remove(),
            "delete" => self.delete(false),
            "detach" => self.detach_delete(),
            _ => self.foreach(context),
        }?;
        let span = self.since(at);
        clauses.push(Clause { at, span, kind });
        Ok(true)
    }

    fn optional_match(&mut self) -> Result<ClauseKind> {
        self.expect_keyword("match")?;
        self.match_clause(true)
    }

    #[inline(never)]
    fn match_clause(&mut self, optional: bool) -> Result<ClauseKind> {
        let patterns = self.patterns()?;
        let filter = self.where_condition()?;
        Ok(ClauseKind::Match {
            optional,
            patterns,
            filter,
        })
    }

    /// `WHERE` and its condition, if they come next.
    fn where_condition(&mut self) -> Result<Option<Expr>> {
        if !self.eat_keyword("where") {
            return Ok(None);
        }
        self.condition().map(Some)
    }

    /// The condition after `WHERE`, the only place for a bare pattern.
    fn condition(&mut self) -> Result<Expr> {
        let outer = std::mem::replace(&mut self.in_where, true);
        let condition = self.expr()?;
        self.in_where = outer;
        Ok(condition)
    }

    #[inline(never)]
    fn unwind(&mut self) -> Result<ClauseKind> {
        let expr = self.expr()?;
        self.expect_keyword("as")?;
        let var = self.name("a variable")?;
        Ok(ClauseKind::Unwind { expr, var })
    }

    fn with(&mut self) -> Result<ClauseKind> {
        self.projection(true).map(ClauseKind::With)
    }

    fn return_items(&mut self) -> Result<ClauseKind> {
        self.projection(false).map(ClauseKind::Return)
    }

    #[inline(never)]
    fn create(&mut self) -> Result<ClauseKind> {
        let mut patterns = vec![self.pattern_to_create()?];
        while self.eat(",") {
            patterns.push(self.pattern_to_create()?);
        }
        Ok(ClauseKind::Create(patterns))
    }

    #[inline(never)]
    fn merge(&mut self) -> Result<ClauseKind> {
        let pattern = self.pattern_to_create()?;
        let (mut on_create, mut on_match) = (Vec::new(), Vec::new());
        while self.eat_keyword("on") {
            let items = if self.eat_keyword("create") {
                &mut on_create
            } else if self.eat_keyword("match") {
                &mut on_match
            } else {
                return self.error("CREATE or MATCH after ON");
            };
            self.expect_keyword("set")?;
            items.extend(self.set_items()?);
        }
        Ok(ClauseKind::Merge {
            pattern,
            on_create,
            on_match,
        })
    }

    fn set(&mut self) -> Result<ClauseKind> {
        self.set_items().map(ClauseKind::Set)
    }

    #[inline(never)]
    fn remove(&mut self) -> Result<ClauseKind> {
        let mut items = vec![self.remove_item()?];
        while self.eat(",") {
            items.push(self.remove_item()?);
        }
        Ok(ClauseKind::Remove(items))
    }

    fn detach_delete(&mut self) -> Result<ClauseKind> {
        self.expect_keyword("delete")?;
        self.delete(true)
    }

    #[inline(never)]
    fn delete(&mut self, detach: bool) -> Result<ClauseKind> {
        let mut targets = vec![self.expr()?];
        while self.eat(",") {
            targets.push(self.expr()?);
        }
        Ok(ClauseKind::Delete { detach, targets })
    }

    /// `(name IN list | clause ...)`, one level of nesting.
    #[inline(never)]
    fn foreach(&mut self, context: Context) -> Result<ClauseKind> {
        self.enter()?;
        self.expect("(")?;
        let var = self.name("a variable")?;
        self.expect_keyword("in")?;
        let list = self.expr()?;
        self.expect("|")?;
        let mut body = Vec::new();
        while !self.sym(")") {
            if !self.clause(context, &mut body)? {
                return self.error("a clause that changes the graph or ')'");
            }
            if let Some(c) = body.last().filter(|c| !c.kind.writes()) {
                return Err(syntax_error(
                    "FOREACH may contain only clauses that change the graph (CREATE, MERGE, SET, \
                     REMOVE, DELETE, FOREACH)",
                    c.at,
                ));
            }
        }
        if body.is_empty() {
            return self.error("a clause that changes the graph");
        }
        self.expect(")")?;
        self.depth -= 1;
        Ok(ClauseKind::Foreach { var, list, body })
    }

    fn patterns(&mut self) -> Result<Vec<Pattern>> {
        let mut patterns = vec![self.pattern()?];
        while self.eat(",") {
            patterns.push(self.pattern()?);
        }
        Ok(patterns)
    }

    /// The body of `WITH` (`with`) or `RETURN`.
    fn projection(&mut self, with: bool) -> Result<Box<Projection>> {
        let mut p = Box::new(Projection {
            distinct: self.eat_keyword("distinct"),
            star: self.eat("*"),
            items: Vec::new(),
            order: Vec::new(),
            skip: None,
            limit: None,
            filter: None,
        });
        if !p.star || self.eat(",") {
            self.items(with, &mut p.items)?;
        }
        if self.eat_keyword("order") {
            self.expect_keyword("by")?;
            self.sort_keys(&mut p.order)?;
        }
        p.skip = self.count("skip")?;
        p.limit = self.count("limit")?;
        if with {
            p.filter = self.where_condition()?;
        }
        Ok(p)
    }

    /// `SKIP` or `LIMIT` and its expression, if it comes next.
    fn count(&mut self, keyword: &str) -> Result<Option<Expr>> {
        if !self.eat_keyword(keyword) {
            return Ok(None);
        }
        self.expr().map(Some)
    }

    fn items(&mut self, with: bool, out: &mut Vec<(Expr, String)>) -> Result<()> {
        loop {
            out.push(self.item(with)?);
            if !self.eat(",") {
                return Ok(());
            }
        }
    }

    /// An item of `WITH` or `RETURN` with its column name.
    fn item(&mut self, with: bool) -> Result<(Expr, String)> {
        let start = self.pos();
        let expr = self.expr()?;
        // The item's own text: no comment or terminator that follows it.
        let end = self.end_of_last();
        let column = if self.eat_keyword("as") {
            self.name("a column name")?
        } else if !with {
            self.src[start..end].to_owned()
        } else if let Expr::Var(name) = &expr {
            name.clone()
        } else {
            return Err(syntax_error(
                "an expression in WITH needs a name: add AS and a variable",
                start,
            ));
        };
        Ok((expr, column))
    }

    /// The items of `ORDER BY`, each with `true` for descending.
    fn sort_keys(&mut self, out: &mut Vec<(Expr, bool)>) -> Result<()> {
        loop {
            let expr = self.expr()?;
            let desc = self.eat_keyword("desc") || self.eat_keyword("descending");
            if !desc {
                let _ = self.eat_keyword("asc") || self.eat_keyword("ascending");
            }
            out.push((expr, desc));
            if !self.eat(",") {
                return Ok(());
            }
        }
    }

    fn set_items(&mut self) -> Result<Vec<SetItem>> {
        let mut items = vec![self.set_item()?];
        while self.eat(",") {
            items.push(self.set_item()?);
        }
        Ok(items)
    }

    /// Whether the current token is a name followed by `next`.
    fn name_then(&self, next: &[&str]) -> bool {
        matches!(self.tok(), Tok::Ident(_) | Tok::Quoted(_))
            && matches!(self.peek_tok(1), Tok::Sym(s) if next.contains(s))
    }

    fn set_item(&mut self) -> Result<SetItem> {
        if self.name_then(&["=", "+=", ":"]) {
            let var = self.name("a variable")?;
            if self.eat("=") {
                return Ok(SetItem::Replace {
                    var,
                    value: self.expr()?,
                });
            }
            if self.eat("+=") {
                return Ok(SetItem::Merge {
                    var,
                    value: self.expr()?,
                });
            }
            return Ok(SetItem::Labels {
                var,
                labels: self.labels()?,
            });
        }
        let (target, key) = self.property_target()?;
        self.expect("=")?;
        Ok(SetItem::Property {
            target,
            key,
            value: self.expr()?,
        })
    }

    fn remove_item(&mut self) -> Result<RemoveItem> {
        if self.name_then(&[":"]) {
            let var = self.name("a variable")?;
            return Ok(RemoveItem::Labels {
                var,
                labels: self.labels()?,
            });
        }
        let (target, key) = self.property_target()?;
        Ok(RemoveItem::Property { target, key })
    }

    /// `:A:B...` (at least one label).
    fn labels(&mut self) -> Result<Vec<String>> {
        let mut labels = Vec::new();
        while self.eat(":") {
            labels.push(self.key("a label")?);
        }
        if labels.is_empty() {
            return self.error("':' and a label");
        }
        Ok(labels)
    }

    /// `expr.key`: an atom followed by at least one property lookup; the last key is returned
    /// separately from the expression of the element it belongs to.
    #[inline(never)]
    fn property_target(&mut self) -> Result<(Expr, String)> {
        self.deepest = self.depth;
        let mut target = self.atom()?;
        let mut key = None;
        while self.sym(".") {
            self.wrap()?;
            self.i += 1;
            let next = self.key("a property key")?;
            if let Some(previous) = key.replace(next) {
                target = Expr::Prop(Box::new(target), previous);
            }
        }
        match key {
            Some(key) => Ok((target, key)),
            None => self.error("'.' and a property key"),
        }
    }

    fn pattern(&mut self) -> Result<Pattern> {
        let path = self.path_name()?;
        let at = self.pos();
        let shortest = self.shortest();
        let start = self.node()?;
        let mut steps = Vec::new();
        while self.sym("-") || self.sym("<") {
            let rel = self.rel()?;
            steps.push((rel, self.node()?));
        }
        if let Some(shortest) = shortest {
            self.expect(")")?;
            check_shortest(shortest, &steps, at)?;
        }
        Ok(Pattern {
            path,
            shortest,
            start,
            steps,
        })
    }

    /// A pattern of `CREATE` or `MERGE`.
    fn pattern_to_create(&mut self) -> Result<Pattern> {
        let at = self.pos();
        let pattern = self.pattern()?;
        match pattern.shortest {
            None => Ok(pattern),
            Some(shortest) => Err(syntax_error(
                format!("{}() can only stand in MATCH", shortest.name()),
                at,
            )),
        }
    }

    /// `name =` before a pattern.
    fn path_name(&mut self) -> Result<Option<String>> {
        if !self.name_then(&["="]) {
            return Ok(None);
        }
        let name = self.name("a variable")?;
        self.expect("=")?;
        Ok(Some(name))
    }

    /// `shortestPath(` or `allShortestPaths(`.
    fn shortest(&mut self) -> Option<Shortest> {
        let Tok::Ident(name) = self.tok() else {
            return None;
        };
        let shortest = Shortest::named(name)?;
        if !self.sym_at(self.i + 1, "(") {
            return None;
        }
        self.i += 2;
        Some(shortest)
    }

    /// The property map of a pattern. Its values are not conditions, even if the pattern is.
    fn pattern_props(&mut self) -> Result<Vec<(String, Expr)>> {
        let outer = std::mem::replace(&mut self.in_where, false);
        let props = self.props()?;
        self.in_where = outer;
        Ok(props)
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
        let start = self.pos();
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
        let has_props = self.sym("{");
        let props = self.pattern_props()?;
        self.expect(")")?;
        Ok(NodePat {
            var,
            labels,
            props,
            has_props,
            span: self.since(start),
        })
    }

    fn rel(&mut self) -> Result<RelPat> {
        let start = self.pos();
        let left = self.eat("<");
        self.expect("-")?;
        let mut rel = RelPat {
            var: None,
            types: Vec::new(),
            props: Vec::new(),
            dir: Dir::Both,
            hops: None,
            span: self.since(start),
        };
        if self.eat("[") {
            self.rel_head(&mut rel)?;
            rel.props = self.pattern_props()?;
            self.expect("]")?;
        }
        self.expect("-")?;
        rel.dir = match (left, self.eat(">")) {
            (true, false) => Dir::In,
            (false, true) => Dir::Out,
            (false, false) | (true, true) => Dir::Both,
        };
        rel.span = self.since(start);
        Ok(rel)
    }

    /// The variable, the types and the length of a relationship: what cannot nest, in a function of its own
    /// so that it takes no stack at every level.
    #[inline(never)]
    fn rel_head(&mut self, rel: &mut RelPat) -> Result<()> {
        if matches!(self.tok(), Tok::Ident(_) | Tok::Quoted(_)) {
            rel.var = Some(self.name("a variable")?);
        }
        if self.eat(":") {
            rel.types.push(self.key("a relationship type")?);
            while self.eat("|") {
                let _ = self.eat(":");
                rel.types.push(self.key("a relationship type")?);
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
            let low = bound(self);
            let (min, max) = if self.eat("..") {
                (low.unwrap_or(1), bound(self))
            } else {
                (low.unwrap_or(1), low)
            };
            rel.hops = Some((min, max));
        }
        Ok(())
    }

    fn sym_at(&self, i: usize, s: &str) -> bool {
        matches!(self.toks.get(i), Some((Tok::Sym(t), ..)) if *t == s)
    }

    fn key_at(&self, i: usize) -> bool {
        matches!(self.toks.get(i), Some((Tok::Ident(_) | Tok::Quoted(_), ..)))
    }

    fn name_at(&self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|(tok, ..)| Self::is_name(tok))
    }

    /// The token after the property map at token `i`, or `i` if there is none. What the map
    /// holds is not looked at, so that lookahead never walks nested expressions.
    fn after_props(&self, i: usize) -> usize {
        if self.sym_at(i, "{") {
            self.closing[i] + 1
        } else {
            i
        }
    }

    /// The token after the node pattern at token `i` (`(name:Label {...})`), if there is one.
    fn after_node(&self, mut i: usize) -> Option<usize> {
        if !self.sym_at(i, "(") {
            return None;
        }
        i += 1;
        i += usize::from(self.name_at(i));
        while self.sym_at(i, ":") && self.key_at(i + 1) {
            i += 2;
        }
        i = self.after_props(i);
        self.sym_at(i, ")").then_some(i + 1)
    }

    /// The token after the relationship pattern at token `i` (`-->`, `<-[name:TYPE*1..2 {...}]-`),
    /// if there is one.
    fn after_rel(&self, mut i: usize) -> Option<usize> {
        i += usize::from(self.sym_at(i, "<"));
        if !self.sym_at(i, "-") {
            return None;
        }
        i += 1;
        if self.sym_at(i, "[") {
            i += 1;
            i += usize::from(self.name_at(i));
            let mut separator = ":";
            while self.sym_at(i, separator) {
                i += 1;
                i += usize::from(separator == "|" && self.sym_at(i, ":"));
                if !self.key_at(i) {
                    return None;
                }
                i += 1;
                separator = "|";
            }
            let number = |i: usize| matches!(self.toks.get(i), Some((Tok::Int(_), ..)));
            if self.sym_at(i, "*") {
                i += 1;
                i += usize::from(number(i));
                if self.sym_at(i, "..") {
                    i += 1;
                    i += usize::from(number(i));
                }
            }
            i = self.after_props(i);
            if !self.sym_at(i, "]") {
                return None;
            }
            i += 1;
        }
        if !self.sym_at(i, "-") {
            return None;
        }
        i += 1;
        Some(i + usize::from(self.sym_at(i, ">")))
    }

    /// The pattern of at least one relationship at the current token, or `None` (consuming
    /// nothing) if the tokens do not form one: how `(a)-->(b)` in an expression is told apart
    /// from a parenthesized expression. It is decided by looking ahead: parsing a pattern first
    /// and an expression after it failed would take twice as long at every level of nesting.
    fn relationship_pattern(&mut self) -> Result<Option<Pattern>> {
        if self.after_relationship_pattern(self.i).is_none() {
            return Ok(None);
        }
        let start = self.node()?;
        let mut steps = Vec::new();
        while self.after_step(self.i).is_some() {
            let rel = self.rel()?;
            steps.push((rel, self.node()?));
        }
        Ok(Some(Pattern {
            path: None,
            shortest: None,
            start,
            steps,
        }))
    }

    /// The token after the relationship and the node at token `i`, if they are there.
    fn after_step(&self, i: usize) -> Option<usize> {
        self.after_rel(i).and_then(|i| self.after_node(i))
    }

    /// The token after the pattern of at least one relationship at token `i`, if it is one.
    fn after_relationship_pattern(&self, i: usize) -> Option<usize> {
        let mut end = self.after_step(self.after_node(i)?)?;
        while let Some(next) = self.after_step(end) {
            end = next;
        }
        Some(end)
    }

    /// Registers a subquery and returns the expression that evaluates it.
    fn subquery(&mut self, query: Query, kind: SubqueryKind) -> Expr {
        let query = Arc::new(query);
        self.subqueries.push(query.clone());
        self.kinds.push(kind);
        let n = Nth(self.subqueries.len() - 1);
        match kind {
            SubqueryKind::Comprehension => Expr::Collect(n, query),
            SubqueryKind::Count => Expr::Count(n, query),
            SubqueryKind::Exists | SubqueryKind::Predicate => Expr::Exists(n, query),
        }
    }

    /// Whether a pattern comprehension follows the opening bracket: a pattern is only one before
    /// `WHERE` or `|`, as a list may also start with a pattern predicate.
    fn pattern_comprehension_follows(&self) -> bool {
        let name = if self.name_then(&["="]) { 2 } else { 0 };
        let end = self.after_relationship_pattern(self.i + name);
        end.is_some_and(|end| self.sym_at(end, "|") || self.keyword_at(end - self.i, "where"))
    }

    /// The pattern comprehension after its opening bracket. (Its parts are put together in a
    /// function of its own, so that their copies are not on the stack at every level.)
    #[inline(never)]
    fn pattern_comprehension(&mut self) -> Result<Expr> {
        let at = self.pos();
        let pattern = self.pattern()?;
        let filter = self.where_condition()?;
        let matched = self.since(at);
        self.expect("|")?;
        let start = self.pos();
        let item = self.expr()?;
        let returned = self.since(start);
        self.expect("]")?;
        Ok(self.collected(at, (pattern, filter, matched), (item, returned)))
    }

    /// `[pattern WHERE filter | item]` at `at` as the subquery whose rows are its elements.
    #[inline(never)]
    fn collected(
        &mut self,
        at: usize,
        (pattern, filter, matched): (Pattern, Option<Expr>, Span),
        (item, returned): (Expr, Span),
    ) -> Expr {
        let clauses = [
            (
                matched,
                ClauseKind::Match {
                    optional: false,
                    patterns: vec![pattern],
                    filter,
                },
            ),
            (
                returned,
                ClauseKind::Return(Box::new(Projection {
                    distinct: false,
                    star: false,
                    items: vec![(item, "value".to_owned())],
                    order: Vec::new(),
                    skip: None,
                    limit: None,
                    filter: None,
                })),
            ),
        ];
        let clauses = clauses
            .into_iter()
            .map(|(span, kind)| Clause { at, span, kind })
            .collect();
        self.subquery(Query::of(clauses), SubqueryKind::Comprehension)
    }

    /// The predicate that tests `pattern`.
    fn pattern_predicate(&mut self, pattern: Pattern) -> Expr {
        let clause = Clause {
            at: self.pos(),
            span: self.since(pattern.start.span.start),
            kind: ClauseKind::Match {
                optional: false,
                patterns: vec![pattern],
                filter: None,
            },
        };
        self.subquery(Query::of(vec![clause]), SubqueryKind::Predicate)
    }

    /// The body of `EXISTS { ... }` or `COUNT { ... }` after the opening brace, up to and including
    /// the closing one: a query, or patterns with an optional `WHERE`.
    fn subquery_body(&mut self, kind: SubqueryKind) -> Result<Expr> {
        let outer = std::mem::replace(&mut self.in_where, false);
        let query = if self.clause_word().is_some() {
            let what = match kind {
                SubqueryKind::Count => "a COUNT",
                _ => "an EXISTS",
            };
            self.union(Context::Subquery(what))?
        } else {
            self.bare_match()?
        };
        self.expect("}")?;
        self.in_where = outer;
        Ok(self.subquery(query, kind))
    }

    /// Patterns with an optional `WHERE`, as the query that matches them.
    #[inline(never)]
    fn bare_match(&mut self) -> Result<Query> {
        let at = self.pos();
        let kind = self.match_clause(false)?;
        let span = self.since(at);
        Ok(Query::of(vec![Clause { at, span, kind }]))
    }

    /// An expression, one level of nesting deeper than what surrounds it.
    fn expr(&mut self) -> Result<Expr> {
        let around = self.deepest;
        self.enter()?;
        let e = self.operators()?;
        self.depth -= 1;
        self.deepest = self.deepest.max(around);
        Ok(e)
    }

    /// Operands joined by operators, an operator-precedence parser: the chains of weaker
    /// operators wait in `open` while their next operand is read, so that neither the levels of
    /// precedence nor the length of a chain need the stack.
    fn operators(&mut self) -> Result<Expr> {
        let mut open: Vec<Open> = Vec::new();
        loop {
            // `NOT` stands only where a logical operator (or nothing) comes before it.
            while open.last().is_none_or(|o| o.level() <= Level::Not) && self.eat_keyword("not") {
                self.enter()?;
                open.push(Open::Not);
            }
            self.deepest = self.depth;
            let mut operand = self.unary()?;
            // Arithmetic binds tighter than `IS NULL`, so none can follow it.
            let mut tightest = Level::Power;
            while self.keyword("is") {
                operand = self.null_test(&mut open, operand)?;
                tightest = Level::Predicate;
            }
            let Some((level, op)) = self.operator(tightest)? else {
                return Ok(self.close(&mut open, None, operand));
            };
            self.join(&mut open, level, op, operand);
        }
    }

    /// `IS NULL` or `IS NOT NULL` after an operand.
    #[inline(never)]
    fn null_test(&mut self, open: &mut Vec<Open>, operand: Expr) -> Result<Expr> {
        let operand = self.close(open, Some(Level::Comparison), operand);
        self.wrap()?;
        self.i += 1;
        let negated = self.eat_keyword("not");
        self.expect_keyword("null")?;
        Ok(Expr::IsNull(Box::new(operand), negated))
    }

    /// Puts `operand` and the operator `op` of level `level` after it on the open chain of that
    /// level, or on a new one.
    #[inline(never)]
    fn join(&mut self, open: &mut Vec<Open>, level: Level, op: BinOp, operand: Expr) {
        let operand = self.close(open, Some(level), operand);
        match open.last_mut() {
            Some(Open::Chain(chain)) if chain.level == level => {
                chain.rest.push((chain.op, operand));
                chain.op = op;
                chain.deepest = chain.deepest.max(self.deepest);
            }
            _ => open.push(Open::Chain(Chain {
                level,
                first: operand,
                rest: Vec::new(),
                op,
                deepest: self.deepest,
            })),
        }
    }

    /// Ends the open chains that bind tighter than `level` (all of them for `None`), the last
    /// operand of the last one being `operand`, and returns what they make.
    fn close(&mut self, open: &mut Vec<Open>, level: Option<Level>, mut operand: Expr) -> Expr {
        while open.last().is_some_and(|o| Some(o.level()) > level) {
            operand = match open.pop() {
                Some(Open::Chain(mut chain)) => {
                    self.deepest = self.deepest.max(chain.deepest);
                    chain.rest.push((chain.op, operand));
                    let first = Box::new(chain.first);
                    if chain.level == Level::Comparison {
                        Expr::Compare(first, chain.rest)
                    } else {
                        Expr::Chain(first, chain.rest)
                    }
                }
                _ => {
                    self.depth -= 1;
                    Expr::Not(Box::new(operand))
                }
            };
        }
        operand
    }

    /// The next binary operator and how tightly it binds, if one comes next that binds no tighter
    /// than `tightest`. The string and list predicates bind tighter than comparisons, as in
    /// openCypher: `a = x IN list` is `a = (x IN list)`; so does `IS NULL`: `x IN list IS NULL`
    /// is `(x IN list) IS NULL`.
    #[inline(never)]
    fn operator(&mut self, tightest: Level) -> Result<Option<(Level, BinOp)>> {
        let found = match self.tok() {
            Tok::Sym(s) => match *s {
                "=" => (Level::Comparison, BinOp::Eq),
                "<>" | "!=" => (Level::Comparison, BinOp::Ne),
                "<" => (Level::Comparison, BinOp::Lt),
                "<=" => (Level::Comparison, BinOp::Le),
                ">" => (Level::Comparison, BinOp::Gt),
                ">=" => (Level::Comparison, BinOp::Ge),
                "+" => (Level::Additive, BinOp::Add),
                "-" => (Level::Additive, BinOp::Sub),
                "*" => (Level::Multiplicative, BinOp::Mul),
                "/" => (Level::Multiplicative, BinOp::Div),
                "%" => (Level::Multiplicative, BinOp::Mod),
                "^" => (Level::Power, BinOp::Pow),
                _ => return Ok(None),
            },
            Tok::Ident(s) => {
                let is = |word: &str| s.eq_ignore_ascii_case(word);
                match () {
                    () if is("or") => (Level::Or, BinOp::Or),
                    () if is("xor") => (Level::Xor, BinOp::Xor),
                    () if is("and") => (Level::And, BinOp::And),
                    () if is("in") => (Level::Predicate, BinOp::In(Nth(self.lists))),
                    () if is("contains") => (Level::Predicate, BinOp::Contains),
                    () if is("starts") => (Level::Predicate, BinOp::StartsWith),
                    () if is("ends") => (Level::Predicate, BinOp::EndsWith),
                    () => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        if found.0 > tightest {
            return Ok(None);
        }
        self.i += 1;
        match found.1 {
            BinOp::StartsWith | BinOp::EndsWith => self.expect_keyword("with")?,
            BinOp::In(_) => self.lists += 1,
            _ => {}
        }
        Ok(Some(found))
    }

    /// Signs and the operand after them.
    fn unary(&mut self) -> Result<Expr> {
        poll();
        let depth = self.depth;
        let start = self.i;
        let literal = self.signs()?;
        let signs = self.depth - depth;
        let atom = match literal {
            Some(value) => Expr::Lit(value),
            None => self.atom()?,
        };
        let e = self.postfix_of(atom)?;
        self.depth = depth;
        Ok((start..start + signs).rev().fold(e, |e, i| {
            if self.sym_at(i, "-") {
                Expr::Neg(Box::new(e))
            } else {
                Expr::Pos(Box::new(e))
            }
        }))
    }

    /// Signs, each a level of nesting, and the literal that the last one
    /// negates (so that -9223372036854775808 is representable).
    #[inline(never)]
    fn signs(&mut self) -> Result<Option<Value>> {
        loop {
            if self.eat("-") {
                let literal = match *self.tok() {
                    Tok::MinMagnitude => Some(Value::Int(i64::MIN)),
                    Tok::Int(n) => Some(Value::Int(-n)),
                    Tok::Float(x) => Some(Value::Float(-x)),
                    _ => None,
                };
                if literal.is_some() {
                    self.i += 1;
                    return Ok(literal);
                }
            } else if !self.eat("+") {
                return Ok(None);
            }
            self.enter()?;
        }
    }

    /// Property lookups, indexes, slices and label predicates after an atom.
    #[inline(never)]
    fn postfix_of(&mut self, mut e: Expr) -> Result<Expr> {
        loop {
            let labels = self.sym(":") && self.key_at(self.i + 1);
            if !labels && !self.sym(".") && !self.sym("[") {
                return Ok(e);
            }
            self.wrap()?;
            e = if labels {
                Expr::HasLabels(Box::new(e), self.labels()?)
            } else if self.eat(".") {
                Expr::Prop(Box::new(e), self.key("a property key")?)
            } else {
                self.i += 1;
                self.subscript(e)?
            };
        }
    }

    /// `x[i]` or `x[from..to]` after its opening bracket.
    fn subscript(&mut self, x: Expr) -> Result<Expr> {
        let from = if self.sym("..") {
            None
        } else {
            let from = Box::new(self.expr()?);
            if !self.sym("..") {
                self.expect("]")?;
                return Ok(Expr::Index(Box::new(x), from));
            }
            Some(from)
        };
        self.expect("..")?;
        let to = if self.sym("]") {
            None
        } else {
            Some(Box::new(self.expr()?))
        };
        self.expect("]")?;
        Ok(Expr::Slice(Box::new(x), from, to))
    }

    /// `var IN list` at the start of a comprehension or quantifier.
    fn binding_in(&mut self) -> Result<(String, Expr)> {
        let var = self.name("a variable")?;
        self.expect_keyword("in")?;
        Ok((var, self.expr()?))
    }

    /// An expression without operators around it. (Those with parts have functions of their own,
    /// which are not inlined: a level of nesting takes the stack of one of them, not of all.)
    fn atom(&mut self) -> Result<Expr> {
        let literal = match self.tok() {
            Tok::Int(n) => Expr::Lit(Value::Int(*n)),
            Tok::Float(x) => Expr::Lit(Value::Float(*x)),
            Tok::Str(s) => Expr::Lit(Value::from(s.as_str())),
            Tok::Param(name) => Expr::Param(name.clone()),
            Tok::Ident(s) if s.eq_ignore_ascii_case("true") => Expr::Lit(Value::Bool(true)),
            Tok::Ident(s) if s.eq_ignore_ascii_case("false") => Expr::Lit(Value::Bool(false)),
            Tok::Ident(s) if s.eq_ignore_ascii_case("null") => Expr::Null,
            Tok::MinMagnitude => {
                return Err(syntax_error(
                    "integer literal outside the 64-bit range",
                    self.pos(),
                ));
            }
            Tok::Sym("(") => return self.parenthesis(),
            Tok::Sym("[") => return self.list(),
            Tok::Sym("{") => return Ok(Expr::Map(self.props()?)),
            Tok::Ident(s) if s.eq_ignore_ascii_case("case") => return self.case_expr(),
            Tok::Ident(s) if s.eq_ignore_ascii_case("exists") && self.sym_at(self.i + 1, "{") => {
                self.i += 2;
                return self.subquery_body(SubqueryKind::Exists);
            }
            Tok::Ident(s) if s.eq_ignore_ascii_case("count") && self.sym_at(self.i + 1, "{") => {
                self.i += 2;
                return self.subquery_body(SubqueryKind::Count);
            }
            Tok::Ident(_) if self.sym_at(self.i + 1, "(") => return self.call(),
            Tok::Ident(_) | Tok::Quoted(_) => {
                return Ok(Expr::Var(self.name("an expression")?));
            }
            _ => return self.error("an expression"),
        };
        self.i += 1;
        Ok(literal)
    }

    /// A parenthesized expression, or a pattern as a predicate.
    #[inline(never)]
    fn parenthesis(&mut self) -> Result<Expr> {
        let start = self.pos();
        if let Some(pattern) = self.relationship_pattern()? {
            if !self.in_where {
                return Err(syntax_error(
                    "a pattern can be used as a predicate only in WHERE; elsewhere test it with \
                     EXISTS { MATCH ... }",
                    start,
                ));
            }
            return Ok(self.pattern_predicate(pattern));
        }
        self.i += 1;
        let e = self.expr()?;
        self.expect(")")?;
        Ok(e)
    }

    /// A list, or a list comprehension (`[x IN list ...]` is one, as in openCypher).
    #[inline(never)]
    fn list(&mut self) -> Result<Expr> {
        let end = self.closing[self.i];
        self.i += 1;
        if self.name_at(self.i) && self.keyword_at(1, "in") && !self.has_comma(self.i + 2, end) {
            return self.list_comprehension();
        }
        if self.pattern_comprehension_follows() {
            return self.pattern_comprehension();
        }
        self.list_items()
    }

    /// The list comprehension after its opening bracket.
    #[inline(never)]
    fn list_comprehension(&mut self) -> Result<Expr> {
        let (var, list) = self.binding_in()?;
        let filter = self.where_condition()?.map(Box::new);
        let map = if self.eat("|") {
            Some(Box::new(self.expr()?))
        } else {
            None
        };
        self.expect("]")?;
        Ok(Expr::ListComp {
            var,
            list: Box::new(list),
            filter,
            map,
        })
    }

    /// The items of a list after its opening bracket.
    #[inline(never)]
    fn list_items(&mut self) -> Result<Expr> {
        let mut items = Vec::new();
        if self.eat("]") {
            return Ok(Expr::List(items));
        }
        loop {
            items.push(self.expr()?);
            if self.eat("]") {
                return Ok(Expr::List(items));
            }
            self.expect(",")?;
        }
    }

    /// A top-level comma distinguishes `[x IN xs, ...]` from a comprehension.
    fn has_comma(&self, mut i: usize, end: usize) -> bool {
        while i < end {
            match self.toks[i].0 {
                Tok::Sym(",") => return true,
                Tok::Sym("(" | "[" | "{") => i = self.closing[i] + 1,
                _ => i += 1,
            }
        }
        false
    }

    /// `name(...)`: `exists(...)`, a quantifier or a function call.
    #[inline(never)]
    fn call(&mut self) -> Result<Expr> {
        let Tok::Ident(name) = self.tok() else {
            return self.error("a function name");
        };
        if let Some(shortest) = Shortest::named(name) {
            return Err(syntax_error(
                format!(
                    "{0}() is a pattern of MATCH, not an expression: MATCH p = {0}((a)-[*]-(b))",
                    shortest.name()
                ),
                self.pos(),
            ));
        }
        let name = name.to_ascii_lowercase();
        self.i += 2;
        if name == "exists" {
            return self.exists_call();
        }
        if let Some(kind) = quantifier(&name)
            && self.key_at(self.i)
            && self.keyword_at(1, "in")
        {
            let (var, list) = self.binding_in()?;
            self.expect_keyword("where")?;
            let pred = self.condition()?;
            self.expect(")")?;
            return Ok(Expr::Quantified {
                kind,
                var,
                list: Box::new(list),
                pred: Box::new(pred),
            });
        }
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
            name,
            distinct,
            star,
            args,
        })
    }

    /// `exists((a)-->(b))` or `exists(n.key)` (whether the property is set) after the opening
    /// parenthesis.
    fn exists_call(&mut self) -> Result<Expr> {
        if let Some(pattern) = self.relationship_pattern()? {
            self.expect(")")?;
            return Ok(self.pattern_predicate(pattern));
        }
        let e = self.expr()?;
        self.expect(")")?;
        Ok(Expr::IsNull(Box::new(e), true))
    }

    /// `CASE`: simple (`CASE x WHEN value THEN ...`) or searched (`CASE WHEN condition THEN
    /// ...`).
    fn case_expr(&mut self) -> Result<Expr> {
        self.i += 1;
        let operand = if self.keyword("when") {
            None
        } else {
            Some(Box::new(self.expr()?))
        };
        let mut whens = Vec::new();
        while self.eat_keyword("when") {
            let when = self.expr()?;
            self.expect_keyword("then")?;
            whens.push((when, self.expr()?));
        }
        if whens.is_empty() {
            return self.error("WHEN");
        }
        let default = if self.eat_keyword("else") {
            Some(Box::new(self.expr()?))
        } else {
            None
        };
        self.expect_keyword("end")?;
        Ok(Expr::Case {
            operand,
            whens,
            default,
        })
    }
}

/// How tightly operators bind, the weakest first. Those of one level apply from left to right.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Or,
    Xor,
    And,
    Not,
    Comparison,
    Predicate,
    Additive,
    Multiplicative,
    Power,
}

/// Something whose last operand is still being read (see [`Parser::operators`]).
enum Open {
    Not,
    Chain(Chain),
}

/// Operators of one level.
struct Chain {
    level: Level,
    first: Expr,
    rest: Vec<(BinOp, Expr)>,
    /// The operator before the operand being read.
    op: BinOp,
    /// The deepest level of nesting within the operands so far.
    deepest: usize,
}

impl Open {
    fn level(&self) -> Level {
        match self {
            Open::Not => Level::Not,
            Open::Chain(chain) => chain.level,
        }
    }
}

impl Shortest {
    fn name(self) -> &'static str {
        match self {
            Shortest::One => "shortestPath",
            Shortest::All => "allShortestPaths",
        }
    }

    fn named(name: &str) -> Option<Self> {
        let mut all = [Shortest::One, Shortest::All].into_iter();
        all.find(|s| name.eq_ignore_ascii_case(s.name()))
    }
}

/// Refuses the pattern `steps` in the call `shortest` at the offset `at`, unless it is one
/// relationship of any length from 0 or from 1.
fn check_shortest(shortest: Shortest, steps: &[(RelPat, NodePat)], at: usize) -> Result<()> {
    let name = shortest.name();
    let [(rel, _)] = steps else {
        return Err(syntax_error(
            format!("{name}() needs a pattern of exactly one relationship, like (a)-[*]-(b)"),
            at,
        ));
    };
    if rel.hops.is_some_and(|(min, _)| min > 1) {
        return Err(syntax_error(
            format!("{name}() needs a minimal length of 0 or 1"),
            at,
        ));
    }
    Ok(())
}

fn quantifier(name: &str) -> Option<Quantifier> {
    let is = |word: &str| name.eq_ignore_ascii_case(word);
    match () {
        () if is("all") => Some(Quantifier::All),
        () if is("any") => Some(Quantifier::Any),
        () if is("none") => Some(Quantifier::None),
        () if is("single") => Some(Quantifier::Single),
        () => None,
    }
}
