//! Lexer and recursive-descent parser of the Datalog language (see the [module docs](super)).

use std::collections::BTreeMap;

use crate::error::{Error, Result};
use crate::rdf::lex::hex_digits;
use crate::rdf::{RDF, vocab, xsd};

use super::term::Term;

/// A parsed program: its clauses in text order.
pub(crate) struct ProgramAst {
    pub(crate) clauses: Vec<ClauseAst>,
}

/// The name of a clause and its position.
pub(crate) type Label = Option<(String, usize)>;

/// A fact (`body` empty) or a rule, with the byte range of its text.
#[derive(Clone)]
pub(crate) struct ClauseAst {
    pub(crate) head: AtomAst,
    pub(crate) body: Vec<LitAst>,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// Whether the clause has a body (`:-`), even an empty one is not allowed.
    pub(crate) is_rule: bool,
    /// The name that `@rule "name"` before the clause gives it, and the position of that name.
    pub(crate) label: Label,
}

#[derive(Clone)]
pub(crate) struct AtomAst {
    pub(crate) name: String,
    pub(crate) pos: usize,
    pub(crate) args: Vec<ArgAst>,
}

#[derive(Clone)]
pub(crate) enum ArgAst {
    Var(String, usize),
    Wild(usize),
    Const(Term, usize),
}

impl ArgAst {
    pub(crate) fn pos(&self) -> usize {
        match self {
            ArgAst::Var(_, p) | ArgAst::Wild(p) | ArgAst::Const(_, p) => *p,
        }
    }
}

#[derive(Clone)]
pub(crate) enum LitAst {
    Atom(AtomAst),
    Neg(AtomAst),
    Test {
        neg: bool,
        test: TestFn,
        args: Vec<ExprAst>,
        pos: usize,
    },
    Cmp {
        op: CmpOp,
        lhs: ExprAst,
        rhs: ExprAst,
        pos: usize,
    },
    /// The body holds no aggregates (the parser refuses them).
    Agg {
        var: String,
        var_pos: usize,
        func: AggFn,
        expr: Option<ExprAst>,
        body: Vec<LitAst>,
        pos: usize,
    },
}

#[derive(Clone)]
pub(crate) enum ExprAst {
    Var(String, usize),
    Const(Term),
    Neg(Box<ExprAst>),
    /// Operands joined by operators of one precedence, applied from the left. One node however
    /// long the chain, so that a tree is only as deep as its text is nested.
    Chain(Box<ExprAst>, Vec<(BinOp, ExprAst)>),
    Call(Func, Vec<ExprAst>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

/// Built-in functions of expressions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Func {
    Strlen,
    Concat,
    Substr,
    Lower,
    Upper,
    ToString,
    ToInt,
    /// See [`LITERAL_FUNCS`].
    DataValue,
    IllTyped,
}

/// Built-in tests (body literals that hold or not).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestFn {
    StartsWith,
    EndsWith,
    Contains,
    /// See [`LITERAL_TESTS`].
    InDatatype,
    /// Whether both arguments are the node ID of an RDF term. No program can write it.
    IsTerm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AggFn {
    Count,
    Sum,
    Min,
    Max,
}

const FUNCS: [(&str, Func, usize, bool); 7] = [
    ("strlen", Func::Strlen, 1, false),
    ("concat", Func::Concat, 1, true),
    ("substr", Func::Substr, 3, false),
    ("lower", Func::Lower, 1, false),
    ("upper", Func::Upper, 1, false),
    ("to_string", Func::ToString, 1, false),
    ("to_int", Func::ToInt, 1, false),
];

const TESTS: [(&str, TestFn); 3] = [
    ("starts_with", TestFn::StartsWith),
    ("ends_with", TestFn::EndsWith),
    ("contains", TestFn::Contains),
];

/// Functions of the node IDs of RDF literals for the rule sets of this crate ([`parse_rules`]): the
/// data value of a literal, and the datatype whose lexical space does not have it. A program of a
/// user may give these names to relations of its own.
const LITERAL_FUNCS: [(&str, Func, usize, bool); 2] = [
    ("data_value", Func::DataValue, 1, false),
    ("ill_typed", Func::IllTyped, 1, false),
];

/// The same for tests: whether a data value is one of a datatype.
const LITERAL_TESTS: [(&str, TestFn); 1] = [("in_datatype", TestFn::InDatatype)];

impl Func {
    pub(super) fn name(self) -> &'static str {
        let mut all = FUNCS.iter().chain(&LITERAL_FUNCS);
        all.find(|f| f.1 == self)
            .expect("every function has a name")
            .0
    }
}

impl TestFn {
    pub(super) fn name(self) -> &'static str {
        let mut all = TESTS.iter().chain(&LITERAL_TESTS);
        all.find(|t| t.1 == self).map_or("is_term", |t| t.0)
    }
}

fn agg_fn(name: &str) -> Option<AggFn> {
    Some(match name {
        "count" => AggFn::Count,
        "sum" => AggFn::Sum,
        "min" => AggFn::Min,
        "max" => AggFn::Max,
        _ => return None,
    })
}

/// Prefixes every program starts with (a `@prefix` directive may redefine them).
pub(crate) const DEFAULT_PREFIXES: [(&str, &str); 4] = [
    ("owl", vocab::OWL),
    ("rdf", RDF),
    ("rdfs", vocab::RDFS),
    ("xsd", xsd::NS),
];

pub(crate) fn syntax_error(message: impl Into<String>, position: usize) -> Error {
    Error::QuerySyntax {
        message: message.into(),
        position,
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    /// A name starting with a lowercase letter: relations, keywords, built-ins.
    Lower(String),
    /// A variable: a name starting with an uppercase letter or `_` and a letter.
    Upper(String),
    /// The anonymous variable `_`.
    Wild,
    Str(String),
    /// The magnitude of an integer literal (a minus sign is a separate token).
    Int(u128),
    Float(f64),
    Iri(String),
    PName(String, String),
    /// `@prefix`.
    Prefix,
    /// `@rule` (see [`Dialect::Own`]).
    Rule,
    Sym(&'static str),
    End,
}

/// Longest symbols first.
const SYMBOLS: [&str; 20] = [
    ":-", "!=", "<=", ">=", "(", ")", ",", ".", "!", "<", ">", "=", "+", "-", "*", "/", "%", ":",
    "{", "}",
];

/// Who has written a program.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialect {
    /// The user of an index.
    Program,
    /// This crate, for a rule set: it may use [`LITERAL_FUNCS`] and [`LITERAL_TESTS`].
    RuleSet,
    /// Somebody who adds rules to a rule set of this crate and may name them (`@rule "name"`).
    Own,
}

/// A part of a program in one line and without comments.
pub(super) fn one_line(text: &str) -> String {
    let mut lx = Lexer { src: text, pos: 0 };
    let (mut out, mut last) = (String::with_capacity(text.len()), 0);
    while let Ok(Some((_, start))) = lx.next(Dialect::Own) {
        if start > last && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&text[start..lx.pos]);
        last = lx.pos;
    }
    out
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic()
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_local_start(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_local_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn is_iri_char(c: char) -> bool {
    !(c <= ' ' || matches!(c, '<' | '>' | '"' | '{' | '}' | '|' | '^' | '`' | '\\'))
}

impl<'a> Lexer<'a> {
    /// The tokens of `src` from byte `from` on, each with the byte where it starts.
    fn tokens(src: &'a str, from: usize, dialect: Dialect) -> Result<Vec<(Tok, usize)>> {
        let mut lx = Lexer { src, pos: from };
        let mut out = Vec::new();
        while let Some(token) = lx.next(dialect)? {
            out.push(token);
        }
        out.push((Tok::End, lx.pos));
        Ok(out)
    }

    /// The next token, or `None` at the end.
    fn next(&mut self, dialect: Dialect) -> Result<Option<(Tok, usize)>> {
        crate::cancel::poll();
        self.skip_space()?;
        let start = self.pos;
        let Some(c) = self.peek() else {
            return Ok(None);
        };
        let tok = if c.is_ascii_digit() {
            self.number()?
        } else if c == '"' || c == '\'' {
            Tok::Str(self.string(c)?)
        } else if c == '<'
            && let Some(iri) = self.iri()
        {
            Tok::Iri(iri)
        } else if c == '@' {
            self.pos += 1;
            match (self.take_while(is_name_char), dialect) {
                ("prefix", _) => Tok::Prefix,
                ("rule", Dialect::Own) => Tok::Rule,
                (_, Dialect::Own) => {
                    return Err(syntax_error("expected @prefix or @rule", start));
                }
                _ => return Err(syntax_error("expected @prefix", start)),
            }
        } else if c == '_' && !self.src[self.pos + 1..].starts_with(is_name_char) {
            self.pos += 1;
            Tok::Wild
        } else if c == '_' && !self.src[self.pos + 1..].starts_with(is_name_start) {
            return Err(syntax_error(
                "a variable that starts with _ needs a letter after it",
                start,
            ));
        } else if is_name_start(c) || c == '_' {
            let name = self.take_while(is_name_char).to_owned();
            let rest = &self.src[self.pos..];
            if c != '_'
                && let Some(local) = rest.strip_prefix(':')
                && local.starts_with(is_local_start)
            {
                self.pos += 1;
                let mut local = self.take_while(is_local_char);
                // A local name does not end with a dot (the clause terminator follows).
                while let Some(shorter) = local.strip_suffix('.') {
                    self.pos -= 1;
                    local = shorter;
                }
                Tok::PName(name, local.to_owned())
            } else if c.is_ascii_lowercase() {
                Tok::Lower(name)
            } else {
                Tok::Upper(name)
            }
        } else {
            let rest = &self.src[self.pos..];
            match SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
                Some(s) => {
                    self.pos += s.len();
                    Tok::Sym(s)
                }
                None => {
                    return Err(syntax_error(format!("unexpected character {c:?}"), start));
                }
            }
        };
        Ok(Some((tok, start)))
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
        let mut float = false;
        let rest = &self.src[self.pos..];
        if rest.starts_with('.') && rest[1..].starts_with(|c: char| c.is_ascii_digit()) {
            float = true;
            self.pos += 1;
            self.take_while(|c| c.is_ascii_digit());
        }
        let rest = &self.src[self.pos..];
        if rest.starts_with(['e', 'E']) {
            let exp = rest[1..].strip_prefix(['+', '-']).unwrap_or(&rest[1..]);
            if exp.starts_with(|c: char| c.is_ascii_digit()) {
                float = true;
                self.pos += rest.len() - exp.len();
                self.take_while(|c| c.is_ascii_digit());
            }
        }
        let text = &self.src[start..self.pos];
        if float {
            text.parse::<f64>()
                .map(Tok::Float)
                .map_err(|_| syntax_error("invalid number", start))
        } else {
            text.parse::<u128>()
                .map(Tok::Int)
                .map_err(|_| syntax_error("integer literal out of range", start))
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
            let at = self.pos;
            self.pos += c.len_utf8();
            match c {
                c if c == quote => return Ok(out),
                '\\' => {
                    let Some(e) = self.peek() else {
                        return Err(syntax_error("unterminated string", start));
                    };
                    self.pos += e.len_utf8();
                    match e {
                        '\\' | '"' | '\'' => out.push(e),
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        'u' | 'U' => {
                            let n = if e == 'u' { 4 } else { 8 };
                            let code = hex_digits(self.src, self.pos, n)
                                .and_then(char::from_u32)
                                .ok_or_else(|| syntax_error("invalid \\u escape", at))?;
                            self.pos += n;
                            out.push(code);
                        }
                        _ => return Err(syntax_error(format!("invalid escape \\{e}"), at)),
                    }
                }
                _ => out.push(c),
            }
        }
    }

    /// An IRI `<scheme:...>` at the current position, consumed; `None` (nothing consumed) if
    /// the text there is not one (then `<` is a comparison).
    fn iri(&mut self) -> Option<String> {
        let rest = &self.src[self.pos + 1..];
        let scheme_end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c)))?;
        if scheme_end == 0
            || !rest.starts_with(|c: char| c.is_ascii_alphabetic())
            || !rest[scheme_end..].starts_with(':')
        {
            return None;
        }
        let body_end = rest.find(|c: char| !is_iri_char(c))?;
        if !rest[body_end..].starts_with('>') {
            return None;
        }
        let iri = rest[..body_end].to_owned();
        self.pos += body_end + 2;
        Some(iri)
    }
}

/// How deep parentheses, function calls and signs may nest. Everything that recurses over a
/// program (the parser, the compiler, the evaluation of expressions, dropping them) recurses at
/// most a few calls per level, which the 1 MB stack of the WebAssembly build has to hold.
pub(crate) const MAX_NESTING: usize = 128;

/// The atoms, negated atoms and aggregates one body may hold. The evaluation recurses once per
/// atom it joins, and every one of them has a join plan over all the others, so that this also keeps
/// the size of the plans linear in the length of the program.
pub(crate) const MAX_ATOMS: usize = 128;

struct Parser {
    toks: Vec<(Tok, usize)>,
    i: usize,
    prefixes: BTreeMap<String, String>,
    /// Levels of nesting around the current token (see [`Parser::nested`]).
    depth: usize,
    in_aggregate: bool,
    dialect: Dialect,
}

/// Parses a program (see the [module documentation](super)).
pub(crate) fn parse(src: &str) -> Result<ProgramAst> {
    parse_with(src, 0, Dialect::Program)
}

/// Parses a rule set of this crate, which may use [`LITERAL_FUNCS`] and [`LITERAL_TESTS`] as well.
pub(crate) fn parse_rules(src: &str) -> Result<ProgramAst> {
    parse_with(src, 0, Dialect::RuleSet)
}

/// Parses the clauses that somebody adds to a rule set of this crate: the text of `src` from byte
/// `from` on. `@rule "name"` before a clause names it. Positions are those in `src`.
pub(crate) fn parse_own(src: &str, from: usize) -> Result<ProgramAst> {
    parse_with(src, from, Dialect::Own)
}

fn parse_with(src: &str, from: usize, dialect: Dialect) -> Result<ProgramAst> {
    let toks = Lexer::tokens(src, from, dialect)?;
    let prefixes = DEFAULT_PREFIXES
        .iter()
        .map(|(p, iri)| (p.to_string(), iri.to_string()))
        .collect();
    let mut p = Parser {
        toks,
        i: 0,
        prefixes,
        depth: 0,
        in_aggregate: false,
        dialect,
    };
    let mut clauses = Vec::new();
    while *p.peek() != Tok::End {
        if *p.peek() == Tok::Prefix {
            p.directive()?;
        } else {
            clauses.push(p.clause()?);
        }
    }
    Ok(ProgramAst { clauses })
}

impl Parser {
    fn func(&self, name: &str) -> Option<(Func, usize, bool)> {
        let literal = LITERAL_FUNCS
            .iter()
            .filter(|_| self.dialect == Dialect::RuleSet);
        let found = FUNCS.iter().chain(literal).find(|f| f.0 == name)?;
        Some((found.1, found.2, found.3))
    }

    fn test_fn(&self, name: &str) -> Option<TestFn> {
        let literal = LITERAL_TESTS
            .iter()
            .filter(|_| self.dialect == Dialect::RuleSet);
        let found = TESTS.iter().chain(literal).find(|t| t.0 == name)?;
        Some(found.1)
    }

    /// Why a lowercase name cannot name a relation, if it cannot.
    fn reserved(&self, name: &str) -> Option<&'static str> {
        if matches!(name, "not" | "true" | "false") {
            Some("a keyword")
        } else if self.func(name).is_some() {
            Some("a built-in function")
        } else if self.test_fn(name).is_some() {
            Some("a built-in test")
        } else {
            None
        }
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.i].0
    }

    fn peek_at(&self, k: usize) -> &Tok {
        &self.toks[(self.i + k).min(self.toks.len() - 1)].0
    }

    fn pos(&self) -> usize {
        self.toks[self.i].1
    }

    fn next(&mut self) -> Tok {
        crate::cancel::poll();
        let t = self.toks[self.i].0.clone();
        if self.i + 1 < self.toks.len() {
            self.i += 1;
        }
        t
    }

    fn is(&self, sym: &str) -> bool {
        matches!(self.peek(), Tok::Sym(s) if *s == sym)
    }

    fn eat(&mut self, sym: &str) -> bool {
        if self.is(sym) {
            self.next();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, sym: &str, what: &str) -> Result<()> {
        if self.eat(sym) {
            Ok(())
        } else {
            Err(syntax_error(format!("expected {what}"), self.pos()))
        }
    }

    /// Parses what the current token opens one level deeper. Every rule of the grammar that can
    /// contain itself goes through here.
    fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth == MAX_NESTING {
            return Err(syntax_error(
                format!("nested more than {MAX_NESTING} levels deep"),
                self.pos(),
            ));
        }
        self.depth += 1;
        let out = parse(self);
        self.depth -= 1;
        out
    }

    fn directive(&mut self) -> Result<()> {
        self.next();
        let at = self.pos();
        let name = match self.next() {
            Tok::Lower(n) | Tok::Upper(n) => n,
            _ => return Err(syntax_error("expected a prefix name", at)),
        };
        self.expect(":", "':' after the prefix name")?;
        let at = self.pos();
        let Tok::Iri(iri) = self.next() else {
            return Err(syntax_error("expected an IRI in angle brackets", at));
        };
        self.expect(".", "'.' after the @prefix directive")?;
        self.prefixes.insert(name, iri);
        Ok(())
    }

    fn clause(&mut self) -> Result<ClauseAst> {
        let label = if *self.peek() == Tok::Rule {
            self.next();
            let at = self.pos();
            let Tok::Str(name) = self.next() else {
                return Err(syntax_error(
                    "expected the name of the rule in quotes after @rule",
                    at,
                ));
            };
            Some((name, at))
        } else {
            None
        };
        let start = self.pos();
        let head = self.atom()?;
        let is_rule = self.eat(":-");
        let body = if is_rule { self.body()? } else { Vec::new() };
        if !self.is(".") {
            let what = if is_rule {
                "',' or '.' after a literal"
            } else {
                "':-' or '.' after the head"
            };
            return Err(syntax_error(format!("expected {what}"), self.pos()));
        }
        let end = self.pos() + 1;
        self.next();
        Ok(ClauseAst {
            head,
            body,
            start,
            end,
            is_rule,
            label,
        })
    }

    /// The literals of a rule or of an aggregate.
    fn body(&mut self) -> Result<Vec<LitAst>> {
        let mut body = Vec::new();
        let mut atoms = 0;
        loop {
            let pos = self.pos();
            let lit = self.literal()?;
            if !matches!(lit, LitAst::Test { .. } | LitAst::Cmp { .. }) {
                atoms += 1;
                if atoms > MAX_ATOMS {
                    return Err(syntax_error(
                        format!(
                            "more than {MAX_ATOMS} atoms and aggregates in one body (move some \
                             of them to a rule of their own)"
                        ),
                        pos,
                    ));
                }
            }
            body.push(lit);
            if !self.eat(",") {
                return Ok(body);
            }
        }
    }

    fn atom(&mut self) -> Result<AtomAst> {
        let pos = self.pos();
        let name = match self.next() {
            Tok::Lower(n) => n,
            Tok::Upper(_) | Tok::Wild => {
                return Err(syntax_error(
                    "expected a relation name (relation names start with a lowercase letter)",
                    pos,
                ));
            }
            _ => return Err(syntax_error("expected a relation name", pos)),
        };
        if let Some(what) = self.reserved(&name) {
            return Err(syntax_error(
                format!("{name:?} is {what} and cannot name a relation"),
                pos,
            ));
        }
        let mut args = Vec::new();
        if self.eat("(") && !self.eat(")") {
            loop {
                args.push(self.arg()?);
                if self.eat(")") {
                    break;
                }
                self.expect(",", "',' or ')' in the argument list")?;
            }
        }
        Ok(AtomAst { name, pos, args })
    }

    fn arg(&mut self) -> Result<ArgAst> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Upper(v) => {
                self.next();
                Ok(ArgAst::Var(v, pos))
            }
            Tok::Wild => {
                self.next();
                Ok(ArgAst::Wild(pos))
            }
            _ => match self.constant()? {
                Some(t) => Ok(ArgAst::Const(t, pos)),
                None => Err(syntax_error("expected a variable, '_' or a constant", pos)),
            },
        }
    }

    /// A constant at the current position (with an optional minus sign for numbers), consumed;
    /// `None` (nothing consumed) if there is none.
    fn constant(&mut self) -> Result<Option<Term>> {
        let pos = self.pos();
        let negative = self.is("-") && matches!(self.peek_at(1), Tok::Int(_) | Tok::Float(_));
        if negative {
            self.next();
        }
        let t = match self.peek().clone() {
            Tok::Int(m) => {
                let value = if negative {
                    0i128.checked_sub_unsigned(m)
                } else {
                    i128::try_from(m).ok()
                };
                Term::Int(value.ok_or_else(|| syntax_error("integer literal out of range", pos))?)
            }
            Tok::Float(x) => Term::Float(if negative { -x } else { x }),
            Tok::Str(s) => Term::from(s),
            Tok::Iri(iri) => Term::from(iri),
            Tok::PName(prefix, local) => match self.prefixes.get(&prefix) {
                Some(iri) => Term::from(format!("{iri}{local}")),
                None => {
                    return Err(syntax_error(
                        format!("undeclared prefix {prefix:?} (declare it with @prefix)"),
                        pos,
                    ));
                }
            },
            Tok::Lower(w) if w == "true" => Term::Bool(true),
            Tok::Lower(w) if w == "false" => Term::Bool(false),
            _ => return Ok(None),
        };
        self.next();
        Ok(Some(t))
    }

    fn literal(&mut self) -> Result<LitAst> {
        let pos = self.pos();
        let negated = self.is("!")
            || (matches!(self.peek(), Tok::Lower(w) if w == "not")
                && matches!(self.peek_at(1), Tok::Lower(_)));
        if negated {
            self.next();
            if let Tok::Lower(name) = self.peek().clone()
                && let Some(test) = self.test_fn(&name)
            {
                return self.test(test, true, pos);
            }
            return Ok(LitAst::Neg(self.atom()?));
        }
        if let Tok::Lower(name) = self.peek().clone() {
            if let Some(test) = self.test_fn(&name) {
                return self.test(test, false, pos);
            }
            if self.func(&name).is_none() && name != "true" && name != "false" {
                return Ok(LitAst::Atom(self.atom()?));
            }
        }
        if let (Tok::Upper(var), Tok::Sym("="), Tok::Lower(agg)) =
            (self.peek().clone(), self.peek_at(1), self.peek_at(2))
            && let Some(f) = agg_fn(agg)
        {
            // None of these names is a function, so this can only be an aggregate: a parenthesis
            // that follows opens its expression, as in `S = sum (W + 1) * 2 : { ... }`.
            if self.in_aggregate {
                return Err(syntax_error("aggregates cannot be nested", pos));
            }
            self.next();
            self.next();
            self.next();
            return self.aggregate(var, pos, f, pos);
        }
        let lhs = self.expr()?;
        let at = self.pos();
        let op = match self.peek() {
            Tok::Sym("=") => CmpOp::Eq,
            Tok::Sym("!=") => CmpOp::Ne,
            Tok::Sym("<") => CmpOp::Lt,
            Tok::Sym("<=") => CmpOp::Le,
            Tok::Sym(">") => CmpOp::Gt,
            Tok::Sym(">=") => CmpOp::Ge,
            _ => {
                return Err(syntax_error(
                    "expected a comparison (=, !=, <, <=, >, >=)",
                    at,
                ));
            }
        };
        self.next();
        let rhs = self.expr()?;
        Ok(LitAst::Cmp { op, lhs, rhs, pos })
    }

    fn test(&mut self, test: TestFn, neg: bool, pos: usize) -> Result<LitAst> {
        let at = self.pos();
        self.next();
        let args = self.call_args()?;
        if args.len() != 2 {
            return Err(syntax_error("this test takes 2 arguments", at));
        }
        Ok(LitAst::Test {
            neg,
            test,
            args,
            pos,
        })
    }

    fn aggregate(
        &mut self,
        var: String,
        var_pos: usize,
        func: AggFn,
        pos: usize,
    ) -> Result<LitAst> {
        let expr = if func == AggFn::Count {
            None
        } else {
            Some(self.expr()?)
        };
        self.expect(":", "':' before the aggregate's body")?;
        self.expect("{", "'{' to open the aggregate's body")?;
        self.in_aggregate = true;
        let body = self.body()?;
        self.in_aggregate = false;
        self.expect("}", "',' or '}' in the aggregate's body")?;
        Ok(LitAst::Agg {
            var,
            var_pos,
            func,
            expr,
            body,
            pos,
        })
    }

    fn call_args(&mut self) -> Result<Vec<ExprAst>> {
        self.expect("(", "'('")?;
        let mut args = Vec::new();
        if self.eat(")") {
            return Ok(args);
        }
        loop {
            args.push(self.expr()?);
            if self.eat(")") {
                return Ok(args);
            }
            self.expect(",", "',' or ')' in the argument list")?;
        }
    }

    fn expr(&mut self) -> Result<ExprAst> {
        self.chain(Self::product, |op| match op {
            "+" => Some(BinOp::Add),
            "-" => Some(BinOp::Sub),
            _ => None,
        })
    }

    fn product(&mut self) -> Result<ExprAst> {
        self.chain(Self::unary, |op| match op {
            "*" => Some(BinOp::Mul),
            "/" => Some(BinOp::Div),
            "%" => Some(BinOp::Mod),
            _ => None,
        })
    }

    /// One operand, or several joined by the operators that `op` knows.
    fn chain(
        &mut self,
        operand: fn(&mut Self) -> Result<ExprAst>,
        op: fn(&str) -> Option<BinOp>,
    ) -> Result<ExprAst> {
        let first = operand(self)?;
        let mut rest = Vec::new();
        while let Tok::Sym(sym) = self.peek()
            && let Some(op) = op(sym)
        {
            self.next();
            rest.push((op, operand(self)?));
        }
        Ok(if rest.is_empty() {
            first
        } else {
            ExprAst::Chain(Box::new(first), rest)
        })
    }

    fn unary(&mut self) -> Result<ExprAst> {
        if self.is("-") && !matches!(self.peek_at(1), Tok::Int(_) | Tok::Float(_)) {
            return self.nested(|p| {
                p.next();
                Ok(ExprAst::Neg(Box::new(p.unary()?)))
            });
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<ExprAst> {
        let pos = self.pos();
        if let Some(t) = self.constant()? {
            return Ok(ExprAst::Const(t));
        }
        match self.peek().clone() {
            Tok::Upper(v) => {
                self.next();
                Ok(ExprAst::Var(v, pos))
            }
            Tok::Wild => Err(syntax_error("'_' cannot appear in an expression", pos)),
            Tok::Lower(name) => {
                let Some((f, arity, variadic)) = self.func(&name) else {
                    return Err(syntax_error(
                        format!(
                            "unknown function {name:?} (relations cannot appear in expressions)"
                        ),
                        pos,
                    ));
                };
                let args = self.nested(|p| {
                    p.next();
                    p.call_args()
                })?;
                if args.len() < arity || (!variadic && args.len() > arity) {
                    let n = if variadic {
                        format!("at least {arity}")
                    } else {
                        arity.to_string()
                    };
                    return Err(syntax_error(
                        format!("{name} takes {n} argument(s), not {}", args.len()),
                        pos,
                    ));
                }
                Ok(ExprAst::Call(f, args))
            }
            Tok::Sym("(") => self.nested(|p| {
                p.next();
                let e = p.expr()?;
                p.expect(")", "')'")?;
                Ok(e)
            }),
            _ => Err(syntax_error("expected an expression", pos)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(src: &str) -> (String, usize) {
        match parse(src) {
            Err(Error::QuerySyntax { message, position }) => (message, position),
            Err(e) => panic!("unexpected error {e}"),
            Ok(_) => panic!("{src:?} parsed"),
        }
    }

    #[test]
    fn programs_parse() {
        let p = parse(
            "@prefix ex: <http://example.org/> .\n\
             // a comment\n\
             tc(X, Y) :- edge(X, Y).\n\
             tc(X, Z) :- tc(X, Y), edge(Y, Z), X != Z, !blocked(Z), not stop(Z).\n\
             deg(X, N) :- node(X), N = count : { edge(X, _) }.\n\
             w(X, S) :- node(X), S = sum W + 1 : { edge(X, _, W), W >= -3 }.\n\
             t(ex:a, rdf:type, <http://x.org/y>, 'it\\'s', -1.5e3, true).\n\
             z :- p(X), Y = concat(X, \"!\"), strlen(Y) > 2, starts_with(Y, \"a\").",
        )
        .unwrap();
        assert_eq!(p.clauses.len(), 6);
        let fact = &p.clauses[4];
        assert!(!fact.is_rule);
        match &fact.head.args[0] {
            ArgAst::Const(Term::Str(s), _) => assert_eq!(&**s, "http://example.org/a"),
            _ => panic!(),
        }
        match &fact.head.args[1] {
            ArgAst::Const(Term::Str(s), _) => {
                assert_eq!(&**s, "http://www.w3.org/1999/02/22-rdf-syntax-ns#type")
            }
            _ => panic!(),
        }
        assert!(matches!(&fact.head.args[4], ArgAst::Const(Term::Float(x), _) if *x == -1500.0));
        assert_eq!(p.clauses[5].head.args.len(), 0);
    }

    #[test]
    fn errors_have_positions() {
        assert_eq!(err("p(X) :- q(X)").1, 12);
        assert_eq!(err("p(X) :- q(X), ex:a = X.").1, 14);
        assert_eq!(err("P(X) :- q(X).").1, 0);
        assert_eq!(err("count(X) :- q(X), strlen(X, Y) = 1.").1, 18);
        assert_eq!(err("p(\"abc).").1, 2);
        assert_eq!(
            err("p(X) :- q(X), X = 99999999999999999999999999999999999999999.").1,
            18
        );
        assert_eq!(err("contains(X) :- q(X).").1, 0);
        assert_eq!(err("p(X) :- q(X) /* open").1, 13);
    }
}
