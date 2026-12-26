//! Lexer and recursive-descent parser of the query language (see the [module docs](super)).

use crate::attrs::Value;
use crate::error::{Error, Result};

/// A parsed statement: one or more single queries combined with `UNION` or `UNION ALL`.
#[derive(Debug)]
pub(crate) struct Statement {
    pub(crate) parts: Vec<SingleQuery>,
    /// Whether the parts are combined with `UNION ALL` (duplicates kept); `false` for `UNION`
    /// and for a single part.
    pub(crate) union_all: bool,
    /// The bodies of `EXISTS { ... }` subqueries and pattern predicates, referenced by
    /// [`Expr::Exists`].
    pub(crate) subqueries: Vec<SingleQuery>,
    /// For each subquery, whether it is a pattern predicate (`(a)-->(b)` in `WHERE`, or
    /// `exists((a)-->(b))`), which can only test a pattern of bound variables, rather than
    /// `EXISTS { ... }`.
    pub(crate) predicates: Vec<bool>,
}

/// A sequence of clauses.
#[derive(Debug)]
pub(crate) struct SingleQuery {
    pub(crate) clauses: Vec<Clause>,
}

/// One clause with the byte offset of its first keyword.
#[derive(Debug)]
pub(crate) struct Clause {
    pub(crate) at: usize,
    pub(crate) kind: ClauseKind,
}

#[derive(Debug)]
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
    With(Projection),
    Return(Projection),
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
    /// Whether a property map was written, even an empty one (`(n {})`).
    pub(crate) has_props: bool,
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

/// The body of `WITH` and `RETURN`.
#[derive(Debug)]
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
#[derive(Debug)]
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
#[derive(Debug)]
pub(crate) enum RemoveItem {
    Property { target: Expr, key: String },
    Labels { var: String, labels: Vec<String> },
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
    Not(Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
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
    Exists(usize),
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
const SYMBOLS: [&str; 24] = [
    "<>", "!=", "<=", ">=", "+=", "..", "<", ">", "(", ")", "[", "]", "{", "}", ",", ":", ".", "|",
    "*", "+", "-", "/", "%", "=",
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

/// Parses a statement; `QuerySyntax` with the byte offset of the first problem. With
/// `read_only`, a clause that changes the graph is a syntax error at its keyword.
pub(crate) fn parse(text: &str, read_only: bool) -> Result<Statement> {
    let toks = Lexer::tokens(text)?;
    Parser {
        src: text,
        toks,
        i: 0,
        read_only,
        in_where: false,
        subqueries: Vec::new(),
        predicates: Vec::new(),
    }
    .statement()
}

struct Parser<'a> {
    src: &'a str,
    /// Tokens with their start and end offsets.
    toks: Vec<(Tok, usize, usize)>,
    i: usize,
    read_only: bool,
    /// Whether the expression being parsed belongs to a `WHERE` condition, the only place where
    /// a bare pattern is a predicate.
    in_where: bool,
    subqueries: Vec<SingleQuery>,
    predicates: Vec<bool>,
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

/// Keywords of the clauses that change the graph.
const WRITE_CLAUSES: [&str; 7] = [
    "create", "merge", "set", "remove", "delete", "detach", "foreach",
];

/// Where a single query appears: on its own (`Top`), as a part of a `UNION`, or as the body of
/// an `EXISTS` subquery.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Top,
    Subquery,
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

    /// A variable or column name: an identifier that is not a reserved word, or a quoted name.
    fn name(&mut self, what: &str) -> Result<String> {
        let name = match self.tok() {
            Tok::Quoted(s) => s.clone(),
            Tok::Ident(s) if !RESERVED.iter().any(|r| s.eq_ignore_ascii_case(r)) => s.clone(),
            _ => return self.error(what),
        };
        self.i += 1;
        Ok(name)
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
        let mut parts = vec![self.single_query(Context::Top)?];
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
            parts.push(self.single_query(Context::Top)?);
        }
        if *self.tok() != Tok::End {
            return self.error("ORDER BY, SKIP, LIMIT, UNION or the end of the query");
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
        Ok(Statement {
            parts,
            union_all: union_all.unwrap_or(false),
            subqueries: std::mem::take(&mut self.subqueries),
            predicates: std::mem::take(&mut self.predicates),
        })
    }

    /// Clauses up to `UNION`, the end of the statement or (in a subquery) the closing brace.
    fn single_query(&mut self, context: Context) -> Result<SingleQuery> {
        let mut clauses = Vec::new();
        while let Some(clause) = self.clause(context)? {
            let ends = matches!(clause.kind, ClauseKind::Return(_));
            clauses.push(clause);
            if ends {
                break;
            }
        }
        let last = clauses.last().map(|c| &c.kind);
        let complete = match last {
            None => false,
            Some(ClauseKind::Return(_)) => true,
            Some(kind) if kind.writes() => true,
            Some(_) => context == Context::Subquery,
        };
        if !complete {
            return self.error(if clauses.is_empty() {
                if self.read_only {
                    "MATCH, OPTIONAL MATCH, UNWIND, WITH or RETURN"
                } else {
                    "a clause (MATCH, UNWIND, WITH, RETURN, CREATE, MERGE, SET, REMOVE, DELETE or \
                     FOREACH)"
                }
            } else if self.read_only {
                "a clause or RETURN (a query ends with RETURN)"
            } else {
                "a clause, RETURN or an update clause (a statement ends with RETURN or a clause \
                 that changes the graph)"
            });
        }
        Ok(SingleQuery { clauses })
    }

    /// The next clause, or `None` if the current token does not start one.
    fn clause(&mut self, context: Context) -> Result<Option<Clause>> {
        let at = self.pos();
        let Tok::Ident(word) = self.tok() else {
            return Ok(None);
        };
        let word = word.to_ascii_lowercase();
        if WRITE_CLAUSES.contains(&word.as_str()) {
            if context == Context::Subquery {
                return Err(syntax_error(
                    format!(
                        "{} cannot appear in an EXISTS subquery, which only reads the graph",
                        word.to_ascii_uppercase()
                    ),
                    at,
                ));
            }
            if self.read_only {
                return Err(syntax_error(
                    format!(
                        "{} changes the graph, but query is read-only: run the statement with \
                         execute on a workspace (cg.execute in Python)",
                        if word == "detach" {
                            "DETACH DELETE".to_owned()
                        } else {
                            word.to_ascii_uppercase()
                        }
                    ),
                    at,
                ));
            }
        }
        let kind = match word.as_str() {
            "match" => {
                self.i += 1;
                self.match_clause(false)?
            }
            "optional" => {
                self.i += 1;
                self.expect_keyword("match")?;
                self.match_clause(true)?
            }
            "unwind" => {
                self.i += 1;
                let expr = self.expr()?;
                self.expect_keyword("as")?;
                let var = self.name("a variable")?;
                ClauseKind::Unwind { expr, var }
            }
            "with" => {
                self.i += 1;
                ClauseKind::With(self.projection(true)?)
            }
            "return" => {
                self.i += 1;
                ClauseKind::Return(self.projection(false)?)
            }
            "create" => {
                self.i += 1;
                ClauseKind::Create(self.patterns()?)
            }
            "merge" => {
                self.i += 1;
                let pattern = self.pattern()?;
                let (mut on_create, mut on_match) = (Vec::new(), Vec::new());
                while self.eat_keyword("on") {
                    let create = if self.eat_keyword("create") {
                        true
                    } else if self.eat_keyword("match") {
                        false
                    } else {
                        return self.error("CREATE or MATCH after ON");
                    };
                    self.expect_keyword("set")?;
                    let items = self.set_items()?;
                    if create {
                        on_create.extend(items);
                    } else {
                        on_match.extend(items);
                    }
                }
                ClauseKind::Merge {
                    pattern,
                    on_create,
                    on_match,
                }
            }
            "set" => {
                self.i += 1;
                ClauseKind::Set(self.set_items()?)
            }
            "remove" => {
                self.i += 1;
                let mut items = vec![self.remove_item()?];
                while self.eat(",") {
                    items.push(self.remove_item()?);
                }
                ClauseKind::Remove(items)
            }
            "delete" | "detach" => {
                self.i += 1;
                let detach = word == "detach";
                if detach {
                    self.expect_keyword("delete")?;
                }
                let mut targets = vec![self.expr()?];
                while self.eat(",") {
                    targets.push(self.expr()?);
                }
                ClauseKind::Delete { detach, targets }
            }
            "foreach" => {
                self.i += 1;
                self.expect("(")?;
                let var = self.name("a variable")?;
                self.expect_keyword("in")?;
                let list = self.expr()?;
                self.expect("|")?;
                let mut body = Vec::new();
                while !self.sym(")") {
                    let start = self.pos();
                    match self.clause(context)? {
                        Some(c) if c.kind.writes() => body.push(c),
                        Some(_) => {
                            return Err(syntax_error(
                                "FOREACH may contain only clauses that change the graph (CREATE, \
                                 MERGE, SET, REMOVE, DELETE, FOREACH)",
                                start,
                            ));
                        }
                        None => return self.error("a clause that changes the graph or ')'"),
                    }
                }
                if body.is_empty() {
                    return self.error("a clause that changes the graph");
                }
                self.expect(")")?;
                ClauseKind::Foreach { var, list, body }
            }
            _ => return Ok(None),
        };
        Ok(Some(Clause { at, kind }))
    }

    /// Parses a part of the statement with bare patterns allowed as predicates or not.
    fn patterns_as_predicates<T>(
        &mut self,
        allowed: bool,
        parse: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let outer = std::mem::replace(&mut self.in_where, allowed);
        let parsed = parse(self);
        self.in_where = outer;
        parsed
    }

    /// `WHERE` and its condition, if they come next.
    fn where_condition(&mut self) -> Result<Option<Expr>> {
        if !self.eat_keyword("where") {
            return Ok(None);
        }
        self.patterns_as_predicates(true, Self::expr).map(Some)
    }

    fn match_clause(&mut self, optional: bool) -> Result<ClauseKind> {
        let patterns = self.patterns()?;
        let filter = self.where_condition()?;
        Ok(ClauseKind::Match {
            optional,
            patterns,
            filter,
        })
    }

    fn patterns(&mut self) -> Result<Vec<Pattern>> {
        let mut patterns = vec![self.pattern()?];
        while self.eat(",") {
            patterns.push(self.pattern()?);
        }
        Ok(patterns)
    }

    /// The body of `WITH` (`with`) or `RETURN`.
    fn projection(&mut self, with: bool) -> Result<Projection> {
        let distinct = self.eat_keyword("distinct");
        let mut items = Vec::new();
        let star = self.eat("*");
        if !star || self.eat(",") {
            loop {
                let start = self.pos();
                let expr = self.expr()?;
                // The item's own text: no comment or terminator that follows it.
                let end = self.end_of_last();
                let column = if self.eat_keyword("as") {
                    self.name("a column name")?
                } else if with {
                    match &expr {
                        Expr::Var(name) => name.clone(),
                        _ => {
                            return Err(syntax_error(
                                "an expression in WITH needs a name: add AS and a variable",
                                start,
                            ));
                        }
                    }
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
        let filter = if with { self.where_condition()? } else { None };
        Ok(Projection {
            distinct,
            star,
            items,
            order,
            skip,
            limit,
            filter,
        })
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
    fn property_target(&mut self) -> Result<(Expr, String)> {
        let mut target = self.atom()?;
        let mut key = None;
        while self.eat(".") {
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
        if self.name_then(&["="]) {
            return Err(syntax_error(
                "named paths (p = ...) are not supported",
                self.pos(),
            ));
        }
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
        let has_props = self.sym("{");
        let props = self.patterns_as_predicates(false, Self::props)?;
        self.expect(")")?;
        Ok(NodePat {
            var,
            labels,
            props,
            has_props,
        })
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
            props = self.patterns_as_predicates(false, Self::props)?;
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

    /// A pattern of at least one relationship at the current token, or `None` (consuming
    /// nothing) if the tokens do not form one: how `(a)-->(b)` in an expression is told apart
    /// from a parenthesized expression.
    fn try_relationship_pattern(&mut self) -> Option<Pattern> {
        let (start, registered) = (self.i, self.subqueries.len());
        let parsed = (|| -> Result<Option<Pattern>> {
            let node = self.node()?;
            if !(self.sym("-") || self.sym("<")) {
                return Ok(None);
            }
            let mut steps = Vec::new();
            while self.sym("-") || self.sym("<") {
                let rel = self.rel()?;
                steps.push((rel, self.node()?));
            }
            Ok(Some(Pattern { start: node, steps }))
        })();
        match parsed {
            Ok(Some(pattern)) => Some(pattern),
            _ => {
                self.i = start;
                self.subqueries.truncate(registered);
                self.predicates.truncate(registered);
                None
            }
        }
    }

    /// Registers a subquery (`pattern`: see [`Statement::predicates`]) and returns the
    /// expression that tests it.
    fn subquery(&mut self, query: SingleQuery, pattern: bool) -> Expr {
        self.subqueries.push(query);
        self.predicates.push(pattern);
        Expr::Exists(self.subqueries.len() - 1)
    }

    /// The body of `EXISTS { ... }` after the opening brace, up to and including the closing
    /// one: clauses, or patterns with an optional `WHERE`.
    fn exists_body(&mut self) -> Result<Expr> {
        let starts_clause = matches!(self.tok(), Tok::Ident(w) if {
            let w = w.to_ascii_lowercase();
            ["match", "optional", "unwind", "with", "return"].contains(&w.as_str())
                || WRITE_CLAUSES.contains(&w.as_str())
        });
        let query = self.patterns_as_predicates(false, |p| {
            if starts_clause {
                return p.single_query(Context::Subquery);
            }
            let at = p.pos();
            let kind = p.match_clause(false)?;
            Ok(SingleQuery {
                clauses: vec![Clause { at, kind }],
            })
        })?;
        self.expect("}")?;
        Ok(self.subquery(query, false))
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

    /// Property lookups, indexes, slices and label predicates after an atom.
    fn postfix_of(&mut self, mut e: Expr) -> Result<Expr> {
        loop {
            if self.eat(".") {
                let key = self.key("a property key")?;
                e = Expr::Prop(Box::new(e), key);
            } else if self.eat("[") {
                if self.eat("..") {
                    let to = if self.sym("]") {
                        None
                    } else {
                        Some(Box::new(self.expr()?))
                    };
                    self.expect("]")?;
                    e = Expr::Slice(Box::new(e), None, to);
                    continue;
                }
                let index = self.expr()?;
                if self.eat("..") {
                    let to = if self.sym("]") {
                        None
                    } else {
                        Some(Box::new(self.expr()?))
                    };
                    self.expect("]")?;
                    e = Expr::Slice(Box::new(e), Some(Box::new(index)), to);
                    continue;
                }
                self.expect("]")?;
                e = Expr::Index(Box::new(e), Box::new(index));
            } else if self.sym(":") && matches!(self.peek_tok(1), Tok::Ident(_) | Tok::Quoted(_)) {
                let labels = self.labels()?;
                e = Expr::HasLabels(Box::new(e), labels);
            } else {
                return Ok(e);
            }
        }
    }

    /// `var IN list` at the start of a comprehension or quantifier.
    fn binding_in(&mut self) -> Result<(String, Expr)> {
        let var = self.name("a variable")?;
        self.expect_keyword("in")?;
        Ok((var, self.expr()?))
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
                let start = self.pos();
                if let Some(pattern) = self.try_relationship_pattern() {
                    if !self.in_where {
                        return Err(syntax_error(
                            "a pattern can be used as a predicate only in WHERE; elsewhere test \
                             it with EXISTS { MATCH ... }",
                            start,
                        ));
                    }
                    let at = self.toks[self.i].1;
                    let query = SingleQuery {
                        clauses: vec![Clause {
                            at,
                            kind: ClauseKind::Match {
                                optional: false,
                                patterns: vec![pattern],
                                filter: None,
                            },
                        }],
                    };
                    return Ok(self.subquery(query, true));
                }
                self.i += 1;
                let e = self.expr()?;
                self.expect(")")?;
                Ok(e)
            }
            Tok::Sym("[") => {
                self.i += 1;
                // `[x IN list ...]` is a list comprehension, as in openCypher.
                if matches!(self.tok(), Tok::Ident(_) | Tok::Quoted(_)) && self.keyword_at(1, "in")
                {
                    let (var, list) = self.binding_in()?;
                    let filter = if self.eat_keyword("where") {
                        Some(Box::new(self.expr()?))
                    } else {
                        None
                    };
                    let map = if self.eat("|") {
                        Some(Box::new(self.expr()?))
                    } else {
                        None
                    };
                    self.expect("]")?;
                    return Ok(Expr::ListComp {
                        var,
                        list: Box::new(list),
                        filter,
                        map,
                    });
                }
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
            Tok::Ident(s) if s.eq_ignore_ascii_case("case") => {
                self.i += 1;
                self.case_expr()
            }
            Tok::Ident(s)
                if s.eq_ignore_ascii_case("exists")
                    && matches!(self.peek_tok(1), Tok::Sym("{")) =>
            {
                self.i += 2;
                self.exists_body()
            }
            Tok::Ident(s)
                if s.eq_ignore_ascii_case("exists")
                    && matches!(self.peek_tok(1), Tok::Sym("(")) =>
            {
                self.i += 2;
                if let Some(pattern) = self.try_relationship_pattern() {
                    self.expect(")")?;
                    let at = self.pos();
                    let query = SingleQuery {
                        clauses: vec![Clause {
                            at,
                            kind: ClauseKind::Match {
                                optional: false,
                                patterns: vec![pattern],
                                filter: None,
                            },
                        }],
                    };
                    return Ok(self.subquery(query, true));
                }
                // `exists(n.key)`: whether the property is set.
                let e = self.expr()?;
                self.expect(")")?;
                Ok(Expr::IsNull(Box::new(e), true))
            }
            Tok::Ident(s)
                if matches!(self.peek_tok(1), Tok::Sym("("))
                    && matches!(self.peek_tok(2), Tok::Ident(_) | Tok::Quoted(_))
                    && self.keyword_at(3, "in")
                    && quantifier(&s).is_some() =>
            {
                let kind = quantifier(&s).expect("checked above");
                self.i += 2;
                let (var, list) = self.binding_in()?;
                self.expect_keyword("where")?;
                let pred = self.expr()?;
                self.expect(")")?;
                Ok(Expr::Quantified {
                    kind,
                    var,
                    list: Box::new(list),
                    pred: Box::new(pred),
                })
            }
            Tok::Ident(name) if matches!(self.peek_tok(1), Tok::Sym("(")) => {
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

    /// `CASE` after its keyword: simple (`CASE x WHEN value THEN ...`) or searched (`CASE WHEN
    /// condition THEN ...`).
    fn case_expr(&mut self) -> Result<Expr> {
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
