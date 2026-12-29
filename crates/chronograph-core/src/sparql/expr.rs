//! Expressions and the function library (sections 17.2–17.5): effective boolean values, the
//! operator mapping, the built-in functions, casts, and the order of `ORDER BY`. The operators and
//! functions of triple terms and base directions are those of SPARQL 1.2.
//!
//! Errors inside expressions follow the specification: they make a filter false, leave a
//! `BIND` variable unbound and are skipped by `COUNT`. A few conditions are not expression
//! errors but abort the whole query, because ignoring them would silently change the answer:
//! `NOW()` without a time, and resource limits.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::Arc;

use super::Boxed as Result;
use super::algebra::{CExpr, Exists, Member, PTerm};
use super::ast::{ArithOp, Builtin, CmpOp};
use super::change::new_label;
use super::eval::{Eval, Row};
use super::hash::{Hash, hex_digest};
use super::numeric::{Dec, Num, Op as NumOp, f64_to_dec, is_numeric_type};
use super::pipeline::Cursor;
use super::store::{Store, Tid, checked_triple_id, triple_parts};
use crate::error::Error;
use crate::rdf::{
    BaseDirection, Literal, MAX_NESTING, RDF_DIR_LANG_STRING, RDF_LANG_STRING, Term,
    is_language_tag, xsd,
};

/// Why an expression has no value.
#[derive(Debug)]
pub(crate) enum Fail {
    /// An expression error (a type error, an unbound variable, ...).
    Expr,
    /// An error that aborts the query.
    Hard(Box<Error>),
}

impl From<Box<Error>> for Fail {
    fn from(e: Box<Error>) -> Fail {
        Fail::Hard(e)
    }
}

pub(super) type Er<T> = std::result::Result<T, Fail>;

pub(super) fn bad<T>() -> Er<T> {
    Err(Fail::Expr)
}

/// A triple term that no snapshot could hold.
pub(crate) fn too_deep() -> Error {
    Error::LimitExceeded(format!(
        "a triple term nested more than {MAX_NESTING} levels deep"
    ))
}

/// A value: a term of the store, or a computed one.
#[derive(Clone, Debug)]
pub(crate) enum Val {
    Id(Tid),
    Iri(Arc<str>),
    Blank(Arc<str>),
    /// A string: lexical form and language tag (with `--ltr` / `--rtl` for a direction).
    Str(String, Option<Arc<str>>),
    Bool(bool),
    Num(Num),
    /// Another literal: lexical form and datatype.
    Lit(String, Arc<str>),
    /// A triple term, by its node ID.
    Triple(String),
}

impl Val {
    pub(crate) fn integer(n: u64) -> Val {
        Val::Num(Num::Int(crate::bigint::BigInt::from(n)))
    }
}

/// A literal seen through its parts.
#[derive(Clone, Debug)]
pub(crate) struct LitView<'a> {
    pub(crate) lex: Cow<'a, str>,
    pub(crate) dt: Cow<'a, str>,
    /// The language tag with its direction suffix, if any.
    pub(crate) lang: Option<Cow<'a, str>>,
}

/// A term seen through its kind.
#[derive(Clone, Debug)]
pub(crate) enum View<'a> {
    Iri(Cow<'a, str>),
    Blank(Cow<'a, str>),
    Lit(LitView<'a>),
    Triple(Cow<'a, str>),
}

fn unescape(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('b') => out.push('\u{8}'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('f') => out.push('\u{C}'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            Some('U') => {
                let hex: String = chars.by_ref().take(8).collect();
                if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Decodes a node ID (known to be canonical) without validating it.
pub(crate) fn decode(id: &str) -> View<'_> {
    if let Some(label) = id.strip_prefix("_:") {
        return View::Blank(Cow::Borrowed(label));
    }
    if id.starts_with("<<(") {
        return View::Triple(Cow::Borrowed(id));
    }
    if !id.starts_with('"') {
        return View::Iri(Cow::Borrowed(id));
    }
    let b = id.as_bytes();
    let mut i = 1;
    let mut escaped = false;
    while i < b.len() && b[i] != b'"' {
        if b[i] == b'\\' {
            escaped = true;
            i += 1;
        }
        i += 1;
    }
    let body = &id[1..i.min(id.len())];
    let lex = if escaped {
        Cow::Owned(unescape(body))
    } else {
        Cow::Borrowed(body)
    };
    let rest = id.get(i + 1..).unwrap_or("");
    if let Some(dt) = rest.strip_prefix("^^<") {
        return View::Lit(LitView {
            lex,
            dt: Cow::Borrowed(&dt[..dt.len().saturating_sub(1)]),
            lang: None,
        });
    }
    if let Some(tag) = rest.strip_prefix('@') {
        let dt = if tag.contains("--") {
            RDF_DIR_LANG_STRING
        } else {
            RDF_LANG_STRING
        };
        return View::Lit(LitView {
            lex,
            dt: Cow::Borrowed(dt),
            lang: Some(Cow::Borrowed(tag)),
        });
    }
    View::Lit(LitView {
        lex,
        dt: Cow::Borrowed(xsd::STRING),
        lang: None,
    })
}

/// The view of a value.
pub(crate) fn view<'a>(store: &'a Store, v: &'a Val) -> View<'a> {
    match v {
        Val::Id(t) => decode(store.id(*t)),
        Val::Iri(i) => View::Iri(Cow::Borrowed(i)),
        Val::Blank(b) => View::Blank(Cow::Borrowed(b)),
        Val::Str(s, lang) => View::Lit(LitView {
            lex: Cow::Borrowed(s),
            dt: Cow::Borrowed(match lang {
                Some(l) if l.contains("--") => RDF_DIR_LANG_STRING,
                Some(_) => RDF_LANG_STRING,
                None => xsd::STRING,
            }),
            lang: lang.as_deref().map(Cow::Borrowed),
        }),
        Val::Bool(b) => View::Lit(LitView {
            lex: Cow::Borrowed(if *b { "true" } else { "false" }),
            dt: Cow::Borrowed(xsd::BOOLEAN),
            lang: None,
        }),
        Val::Num(n) => View::Lit(LitView {
            lex: Cow::Owned(n.lexical()),
            dt: Cow::Borrowed(n.datatype()),
            lang: None,
        }),
        Val::Lit(lex, dt) => View::Lit(LitView {
            lex: Cow::Borrowed(lex),
            dt: Cow::Borrowed(dt),
            lang: None,
        }),
        Val::Triple(id) => View::Triple(Cow::Borrowed(id)),
    }
}

/// The node ID of a computed value.
fn node_id(v: &Val) -> Option<String> {
    let lit = |lex: &str, dt: Option<&str>, lang: Option<&str>| {
        let (language, direction) = match lang {
            Some(l) => match l.split_once("--") {
                Some((tag, d)) => (Some(tag), BaseDirection::parse(d)),
                None => (Some(l), None),
            },
            None => (None, None),
        };
        Term::Literal(Literal::unchecked(
            lex.into(),
            dt.map(Into::into),
            language.map(Into::into),
            direction,
        ))
        .to_node_id()
    };
    Some(match v {
        Val::Id(_) => return None,
        Val::Iri(i) => i.to_string(),
        Val::Blank(b) => format!("_:{b}"),
        Val::Str(s, lang) => lit(s, None, lang.as_deref()),
        Val::Bool(b) => lit(if *b { "true" } else { "false" }, Some(xsd::BOOLEAN), None),
        Val::Num(n) => lit(&n.lexical(), Some(n.datatype()), None),
        Val::Lit(lex, dt) => lit(lex, Some(dt), None),
        Val::Triple(id) => id.clone(),
    })
}

fn is_string_dt(dt: &str) -> bool {
    dt == xsd::STRING
}

/// The XML Schema whitespace collapse of a lexical form, for casts from strings.
fn collapse(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
}

/// A literal's value class for comparisons.
pub(super) enum Typed {
    Num(Num),
    Str(String),
    Lang(String, String),
    Bool(bool),
    DateTime(xsd::Value),
    Date(xsd::Value),
    /// A literal of another datatype or an ill-typed one: only identical terms are equal.
    Opaque,
    /// A triple term, by its node ID.
    Triple(String),
    /// An IRI or a blank node.
    Resource,
}

pub(super) fn typed(v: &View<'_>) -> Typed {
    let l = match v {
        View::Lit(l) => l,
        View::Triple(id) => return Typed::Triple(id.to_string()),
        View::Iri(_) | View::Blank(_) => return Typed::Resource,
    };
    if let Some(lang) = &l.lang {
        return Typed::Lang(l.lex.to_string(), lang.to_string());
    }
    let dt: &str = &l.dt;
    if is_string_dt(dt) {
        return Typed::Str(l.lex.to_string());
    }
    if is_numeric_type(dt) {
        return match Num::parse(&l.lex, dt) {
            Some(n) => Typed::Num(n),
            None => Typed::Opaque,
        };
    }
    match dt {
        xsd::BOOLEAN => match &*l.lex {
            "true" | "1" => Typed::Bool(true),
            "false" | "0" => Typed::Bool(false),
            _ => Typed::Opaque,
        },
        xsd::DATE_TIME | xsd::DATE_TIME_STAMP => match xsd::parse(&l.lex, dt) {
            Some(Ok(v)) => Typed::DateTime(v),
            _ => Typed::Opaque,
        },
        xsd::DATE => match xsd::parse(&l.lex, dt) {
            Some(Ok(v)) => Typed::Date(v),
            _ => Typed::Opaque,
        },
        _ => Typed::Opaque,
    }
}

/// `A = B` for values of the supported datatypes; `same` says whether they are the same term, which
/// decides for all others. ([`Constants`] says the same of a value and many constants at once, so what
/// changes here changes there.)
///
/// [`Constants`]: super::constants::Constants
fn equal_values(a: Typed, b: Typed, same: impl FnOnce() -> bool) -> Er<bool> {
    match (a, b) {
        (Typed::Num(x), Typed::Num(y)) => Ok(Num::compare(&x, &y) == Some(Ordering::Equal)),
        (Typed::Str(x), Typed::Str(y)) => Ok(x == y),
        (Typed::Lang(x, lx), Typed::Lang(y, ly)) => Ok(x == y && lx == ly),
        (Typed::Bool(x), Typed::Bool(y)) => Ok(x == y),
        (Typed::DateTime(x), Typed::DateTime(y)) | (Typed::Date(x), Typed::Date(y)) => {
            xsd::equal(&x, &y).ok_or(Fail::Expr)
        }
        (Typed::Triple(x), Typed::Triple(y)) => equal_triples(&x, &y),
        // No literal with a datatype is a string with a language, whatever its value is.
        (Typed::Lang(..) | Typed::Resource | Typed::Triple(_), _)
        | (_, Typed::Lang(..) | Typed::Resource | Typed::Triple(_)) => Ok(same()),
        (Typed::Opaque, _) | (_, Typed::Opaque) => {
            if same() {
                Ok(true)
            } else {
                bad()
            }
        }
        _ => Ok(false),
    }
}

/// `A = B` for triple terms, given by their node IDs: `=` on each of their parts, joined by `&&`
/// (section 17.3 of SPARQL 1.2), so an object that cannot be compared matters only if the subjects
/// and the predicates are equal.
fn equal_triples(mut a: &str, mut b: &str) -> Er<bool> {
    while let (Some(x), Some(y)) = (triple_parts(a), triple_parts(b)) {
        if x[..2] != y[..2] {
            return Ok(false);
        }
        (a, b) = (x[2], y[2]);
    }
    equal_values(typed(&decode(a)), typed(&decode(b)), || a == b)
}

/// The order of `ORDER BY`, `MIN` and `MAX` on one term, computed once per term.
#[derive(Clone, Debug)]
pub(crate) enum SortKey {
    Blank(String),
    Iri(String),
    /// Numbers by exact value (NaN last).
    Num(Exact),
    Bool(bool),
    /// Date-times on the time line (a value without time zone as if UTC).
    DateTime((i128, String)),
    Date((i128, String)),
    Str(String),
    Lang(String, String),
    Other(String, String),
    /// Triple terms by subject, then predicate, then object.
    Triple(Box<(SortKey, String, SortKey)>),
}

/// A number as an exact value, for a total order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Exact {
    NegInf,
    Finite(Dec),
    PosInf,
    NaN,
}

fn exact(n: &Num) -> Exact {
    match n {
        Num::Int(_) | Num::Dec(_) => Exact::Finite(n.to_dec().expect("exact")),
        Num::Float(_) | Num::Double(_) => {
            let x = n.to_f64();
            if x.is_nan() {
                Exact::NaN
            } else if x == f64::INFINITY {
                Exact::PosInf
            } else if x == f64::NEG_INFINITY {
                Exact::NegInf
            } else {
                Exact::Finite(f64_to_dec(x).expect("finite"))
            }
        }
    }
}

fn sort_rank(k: &SortKey) -> u8 {
    match k {
        SortKey::Blank(_) => 0,
        SortKey::Iri(_) => 1,
        SortKey::Num(_) => 2,
        SortKey::Bool(_) => 3,
        SortKey::DateTime(_) => 4,
        SortKey::Date(_) => 5,
        SortKey::Str(_) => 6,
        SortKey::Lang(..) => 7,
        SortKey::Other(..) => 8,
        SortKey::Triple(_) => 9,
    }
}

/// The order of `ORDER BY`: unbound, blank nodes, IRIs, literals (numbers, booleans, date-times,
/// dates, strings, language-tagged strings, other datatypes), triple terms. Different terms with the
/// same value are equal (`1`, `01` and `1.0`), so the next condition decides, and in the end the
/// order of the solutions.
pub(crate) fn compare_keys(a: Option<&SortKey>, b: Option<&SortKey>) -> Ordering {
    let (a, b) = match (a, b) {
        (None, None) => return Ordering::Equal,
        (None, _) => return Ordering::Less,
        (_, None) => return Ordering::Greater,
        (Some(a), Some(b)) => (a, b),
    };
    let r = sort_rank(a).cmp(&sort_rank(b));
    if r != Ordering::Equal {
        return r;
    }
    match (a, b) {
        (SortKey::Blank(x), SortKey::Blank(y))
        | (SortKey::Iri(x), SortKey::Iri(y))
        | (SortKey::Str(x), SortKey::Str(y)) => x.cmp(y),
        (SortKey::Triple(x), SortKey::Triple(y)) => compare_keys(Some(&x.0), Some(&y.0))
            .then_with(|| x.1.cmp(&y.1))
            .then_with(|| compare_keys(Some(&x.2), Some(&y.2))),
        (SortKey::Num(x), SortKey::Num(y)) => x.cmp(y),
        (SortKey::Bool(x), SortKey::Bool(y)) => x.cmp(y),
        (SortKey::DateTime(x), SortKey::DateTime(y)) | (SortKey::Date(x), SortKey::Date(y)) => {
            x.cmp(y)
        }
        (SortKey::Lang(x, lx), SortKey::Lang(y, ly))
        | (SortKey::Other(x, lx), SortKey::Other(y, ly)) => x.cmp(y).then_with(|| lx.cmp(ly)),
        _ => Ordering::Equal,
    }
}

fn days_from_civil(year: i64, month: u8, day: u8) -> i128 {
    let y = i128::from(year) - i128::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i128::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i128::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Seconds since 1970 in UTC (a value without time zone as if UTC) and the padded fraction.
pub(super) fn instant(v: &xsd::Value) -> (i128, String) {
    let (date, h, m, s, frac) = match v {
        xsd::Value::DateTime(t) => (&t.date, t.hour, t.minute, t.second, t.fraction.to_string()),
        xsd::Value::Date(d) => (d, 0, 0, 0, String::new()),
        _ => unreachable!("a date or a date-time"),
    };
    let secs = days_from_civil(date.year, date.month, date.day) * 86_400
        + i128::from(h) * 3600
        + i128::from(m) * 60
        + i128::from(s)
        - i128::from(date.tz.unwrap_or(0)) * 60;
    let mut frac = frac;
    while frac.len() < 24 {
        frac.push('0');
    }
    (secs, frac)
}

/// The key of a view.
fn key_of(v: &View<'_>, id: &str) -> SortKey {
    match v {
        View::Blank(b) => SortKey::Blank(b.to_string()),
        View::Iri(i) => SortKey::Iri(i.to_string()),
        View::Triple(t) => match triple_parts(t) {
            Some([s, p, o]) => SortKey::Triple(Box::new((
                key_of(&decode(s), s),
                p.to_owned(),
                key_of(&decode(o), o),
            ))),
            None => SortKey::Other(String::new(), id.to_string()),
        },
        View::Lit(l) => match typed(v) {
            Typed::Num(n) => SortKey::Num(exact(&n)),
            Typed::Bool(b) => SortKey::Bool(b),
            Typed::DateTime(x) => SortKey::DateTime(instant(&x)),
            Typed::Date(x) => SortKey::Date(instant(&x)),
            Typed::Str(s) => SortKey::Str(s),
            Typed::Lang(s, lang) => SortKey::Lang(s, lang),
            _ => SortKey::Other(l.dt.to_string(), id.to_string()),
        },
    }
}

/// Basic language range matching (RFC 4647 section 3.3.1), case-insensitive. No range matches the
/// empty tag, and the empty range no tag.
fn lang_matches(tag: &str, range: &str) -> bool {
    if tag.is_empty() || range.is_empty() || range == "*" {
        return !tag.is_empty() && !range.is_empty();
    }
    let (tag, range) = (tag.to_ascii_lowercase(), range.to_ascii_lowercase());
    tag == range || (tag.starts_with(&range) && tag.as_bytes().get(range.len()) == Some(&b'-'))
}

fn encode_for_uri(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl Eval<'_> {
    /// The value of `e` in `row`.
    pub(crate) fn expr(&mut self, e: &CExpr, row: &Row) -> Er<Val> {
        match e {
            CExpr::Var(s) => {
                let t = self.lookup(row, *s);
                if t.is_bound() { Ok(Val::Id(t)) } else { bad() }
            }
            CExpr::Const(t) => Ok(Val::Id(*t)),
            CExpr::Bound(s) => Ok(Val::Bool(self.lookup(row, *s).is_bound())),
            CExpr::Or(args) => self.connective(args, row, true),
            CExpr::And(args) => self.connective(args, row, false),
            CExpr::Not(a) => self
                .expr(a, row)
                .and_then(|v| self.ebv(&v))
                .map(|b| Val::Bool(!b)),
            CExpr::Cmp(op, a, b) => self.comparison(*op, a, b, row),
            CExpr::In(a, list, negated) => self.membership(a, list, *negated, row),
            CExpr::Arith(a, rest) => self.arithmetic(a, rest, row),
            CExpr::Neg(a) => self.number(a, row).map(|n| Val::Num(n.neg())),
            CExpr::Plus(a) => self.number(a, row).map(Val::Num),
            CExpr::Exists(e) => self.exists(e, row).map(Val::Bool),
            CExpr::Unknown => bad(),
            CExpr::Cast(dt, a) => self.expr(a, row).and_then(|x| self.cast(dt, &x)),
            CExpr::Builtin(b, args) => self.builtin(*b, args, row),
        }
    }

    fn comparison(&mut self, op: CmpOp, a: &CExpr, b: &CExpr, row: &Row) -> Er<Val> {
        let x = self.expr(a, row)?;
        let y = self.expr(b, row)?;
        self.compare(op, &x, &y).map(Val::Bool)
    }

    /// `a IN (list)` or, `negated`, `a NOT IN (list)`.
    fn membership(&mut self, a: &CExpr, list: &[Member], negated: bool, row: &Row) -> Er<Val> {
        let x = self.expr(a, row)?;
        let mut error = false;
        for member in list {
            let found = match member {
                Member::Expr(item) => self.expr(item, row).and_then(|y| self.equal(&x, &y)),
                Member::Constants(constants) => {
                    self.store.equated += 1;
                    constants.contains(&self.id_of(&x))
                }
            };
            match found {
                Ok(true) => return Ok(Val::Bool(!negated)),
                Ok(false) => {}
                Err(Fail::Expr) => error = true,
                Err(hard) => return Err(hard),
            }
        }
        if error { bad() } else { Ok(Val::Bool(negated)) }
    }

    fn number(&mut self, e: &CExpr, row: &Row) -> Er<Num> {
        let v = self.expr(e, row)?;
        self.num(&v).ok_or(Fail::Expr)
    }

    fn arithmetic(&mut self, a: &CExpr, rest: &[(ArithOp, CExpr)], row: &Row) -> Er<Val> {
        let mut x = self.expr(a, row)?;
        for (op, b) in rest {
            let y = self.expr(b, row)?;
            x = self.calculate(*op, &x, &y)?;
        }
        Ok(x)
    }

    fn calculate(&self, op: ArithOp, x: &Val, y: &Val) -> Er<Val> {
        let (Some(x), Some(y)) = (self.num(x), self.num(y)) else {
            return bad();
        };
        let op = match op {
            ArithOp::Add => NumOp::Add,
            ArithOp::Sub => NumOp::Sub,
            ArithOp::Mul => NumOp::Mul,
            ArithOp::Div => NumOp::Div,
        };
        Num::op(op, &x, &y).map(Val::Num).ok_or(Fail::Expr)
    }

    /// The value of `EXISTS`: whether its pattern has a solution with the variables bound in
    /// `row` (and around it) replaced by their values.
    fn exists(&mut self, e: &Exists, row: &Row) -> Er<bool> {
        let mut merged = if self.subst.is_empty() {
            vec![super::store::UNBOUND; self.slots]
        } else {
            self.subst.clone()
        };
        for (m, &t) in merged.iter_mut().zip(row.iter()) {
            if t.is_bound() {
                *m = t;
            }
        }
        for &(outer, inner) in &e.same {
            merged[inner] = merged[outer];
        }
        for &(slot, parts, object) in &e.terms {
            let parts = parts.map(|part| match part {
                PTerm::Const(t) => t,
                PTerm::Var(s) => merged[s],
            });
            if parts.iter().all(|t| t.is_bound())
                && let Some(term) = self.store.triple(parts, object).map_err(Box::new)?
            {
                merged[slot] = term;
            }
        }
        let subst = std::mem::replace(&mut self.subst, merged);
        let eager = std::mem::replace(&mut self.eager, e.stateful);
        let found = Cursor::new(&e.pattern).any(self);
        self.subst = subst;
        self.eager = eager;
        let holds = found? != e.negated;
        if let Some(trace) = &mut self.store.trace {
            trace.count(e, u64::from(holds), 1);
        }
        Ok(holds)
    }

    /// `||` (`decisive` is true) or `&&` (false) with the three-valued logic of section 17.2:
    /// the first operand with the decisive value decides; without one, an error is the result
    /// if any operand raised one.
    fn connective(&mut self, args: &[CExpr], row: &Row, decisive: bool) -> Er<Val> {
        let mut error = false;
        for a in args {
            match self.expr(a, row).and_then(|v| self.ebv(&v)) {
                Ok(b) if b == decisive => return Ok(Val::Bool(decisive)),
                Ok(_) => {}
                Err(Fail::Expr) => error = true,
                Err(hard) => return Err(hard),
            }
        }
        if error {
            bad()
        } else {
            Ok(Val::Bool(!decisive))
        }
    }

    /// The effective boolean value of `e` in `row`: `false` on an expression error.
    pub(crate) fn ebv_of(&mut self, e: &CExpr, row: &mut Row) -> Result<bool> {
        self.begin(row);
        match self.expr(e, row).and_then(|v| self.ebv(&v)) {
            Ok(b) => Ok(b),
            Err(Fail::Expr) => Ok(false),
            Err(Fail::Hard(e)) => Err(e),
        }
    }

    /// The value of `e` as a term ID, `None` on an expression error.
    pub(crate) fn value_tid(&mut self, e: &CExpr, row: &mut Row) -> Result<Option<Tid>> {
        self.begin(row);
        match self.expr(e, row) {
            Ok(v) => Ok(Some(self.intern_val(v))),
            Err(Fail::Expr) => Ok(None),
            Err(Fail::Hard(e)) => Err(e),
        }
    }

    /// The node ID of a value.
    fn id_of<'a>(&'a self, v: &Val) -> Cow<'a, str> {
        match v {
            Val::Id(t) => Cow::Borrowed(self.store.id(*t)),
            other => Cow::Owned(node_id(other).expect("a computed value")),
        }
    }

    pub(crate) fn intern_val(&mut self, v: Val) -> Tid {
        match &v {
            Val::Id(t) => *t,
            other => {
                let id = node_id(other).expect("a computed value");
                self.store.intern_id(&id)
            }
        }
    }

    pub(crate) fn integer(&mut self, n: u64) -> Tid {
        self.intern_val(Val::integer(n))
    }

    fn ebv(&self, v: &Val) -> Er<bool> {
        match v {
            Val::Bool(b) => return Ok(*b),
            Val::Num(n) => return Ok(!n.is_zero_or_nan()),
            Val::Str(s, _) => return Ok(!s.is_empty()),
            _ => {}
        }
        let vw = view(self.store, v);
        let View::Lit(l) = &vw else {
            return bad();
        };
        if l.lang.is_some() || is_string_dt(&l.dt) {
            return Ok(!l.lex.is_empty());
        }
        if &*l.dt == xsd::BOOLEAN {
            return Ok(matches!(&*l.lex, "true" | "1"));
        }
        if is_numeric_type(&l.dt) {
            return Ok(Num::parse(&l.lex, &l.dt).is_some_and(|n| !n.is_zero_or_nan()));
        }
        bad()
    }

    pub(crate) fn num(&self, v: &Val) -> Option<Num> {
        match v {
            Val::Num(n) => Some(n.clone()),
            Val::Id(_) | Val::Lit(..) => {
                let vw = view(self.store, v);
                let View::Lit(l) = vw else { return None };
                if l.lang.is_some() {
                    return None;
                }
                Num::parse(&l.lex, &l.dt)
            }
            _ => None,
        }
    }

    /// The lexical form and language of a string literal (simple, `xsd:string` or
    /// language-tagged).
    pub(crate) fn string_lit(&self, v: &Val) -> Option<(String, Option<Arc<str>>)> {
        match v {
            Val::Str(s, l) => Some((s.clone(), l.clone())),
            Val::Id(_) => match view(self.store, v) {
                View::Lit(l) if l.lang.is_some() => {
                    Some((l.lex.into_owned(), l.lang.map(|x| Arc::from(&*x))))
                }
                View::Lit(l) if is_string_dt(&l.dt) => Some((l.lex.into_owned(), None)),
                _ => None,
            },
            _ => None,
        }
    }

    /// A simple literal or `xsd:string` (no language tag).
    fn simple(&self, v: &Val) -> Option<String> {
        match self.string_lit(v) {
            Some((s, None)) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn sort_key(&self, t: Tid) -> SortKey {
        let id = self.store.id(t);
        key_of(&decode(id), id)
    }

    pub(crate) fn order_cmp(&self, a: Option<Tid>, b: Option<Tid>) -> Ordering {
        let ka = a.map(|t| self.sort_key(t));
        let kb = b.map(|t| self.sort_key(t));
        compare_keys(ka.as_ref(), kb.as_ref()).then_with(|| self.exact_cmp(&[a], &[b]))
    }

    /// The order of values that are equal otherwise, if there is one ([`Settings::exact_order`]).
    ///
    /// [`Settings::exact_order`]: super::eval::Settings::exact_order
    pub(super) fn exact_cmp(&self, a: &[Option<Tid>], b: &[Option<Tid>]) -> Ordering {
        if !self.settings.exact_order {
            return Ordering::Equal;
        }
        let id = |t: &Option<Tid>| t.map(|t| self.store.id(t));
        a.iter().map(id).cmp(b.iter().map(id))
    }

    pub(crate) fn add_values(&self, a: &Val, b: &Val) -> Er<Val> {
        let (Some(x), Some(y)) = (self.num(a), self.num(b)) else {
            return bad();
        };
        Num::op(NumOp::Add, &x, &y).map(Val::Num).ok_or(Fail::Expr)
    }

    pub(crate) fn divide_values(&self, a: &Val, b: &Val) -> Er<Val> {
        let (Some(x), Some(y)) = (self.num(a), self.num(b)) else {
            return bad();
        };
        Num::op(NumOp::Div, &x, &y).map(Val::Num).ok_or(Fail::Expr)
    }

    /// Whether two values are the same term.
    fn same_term(&mut self, a: &Val, b: &Val) -> bool {
        if let (Val::Id(x), Val::Id(y)) = (a, b) {
            return x == y;
        }
        let x = self.intern_val(a.clone());
        let y = self.intern_val(b.clone());
        x == y
    }

    /// `A = B` under the operator mapping: values of the supported datatypes compare by value
    /// (different value spaces are unequal), other terms by identity; two different literals
    /// of which one has an unsupported datatype (or an ill-typed form) are an error.
    fn equal(&mut self, a: &Val, b: &Val) -> Er<bool> {
        self.store.equated += 1;
        // A term equals itself unless its value is NaN ("NaN"^^xsd:double and ^^xsd:float), also as
        // the object of a triple term.
        if let (Val::Id(x), Val::Id(y)) = (a, b)
            && x == y
            && !["\"NaN\"^^", "<<("]
                .iter()
                .any(|start| self.store.id(*x).starts_with(start))
        {
            return Ok(true);
        }
        let (ta, tb) = {
            let (va, vb) = (view(self.store, a), view(self.store, b));
            (typed(&va), typed(&vb))
        };
        equal_values(ta, tb, || self.same_term(a, b))
    }

    /// `TRIPLE(s, p, o)`: an expression error if RDF has no such triple term.
    fn triple_value(&self, parts: &[Val]) -> Er<Val> {
        let [s, p, o] = [0, 1, 2].map(|i| self.id_of(&parts[i]));
        match checked_triple_id([&s, &p, &o]).map_err(Box::new)? {
            Some(id) => Ok(Val::Triple(id)),
            None => bad(),
        }
    }

    fn compare(&mut self, op: CmpOp, a: &Val, b: &Val) -> Er<bool> {
        match op {
            CmpOp::Eq => return self.equal(a, b),
            CmpOp::Ne => return self.equal(a, b).map(|e| !e),
            _ => {}
        }
        let (ta, tb) = {
            let (va, vb) = (view(self.store, a), view(self.store, b));
            (typed(&va), typed(&vb))
        };
        let order = match (ta, tb) {
            (Typed::Num(x), Typed::Num(y)) => match Num::compare(&x, &y) {
                Some(o) => o,
                None => return Ok(false),
            },
            (Typed::Str(x), Typed::Str(y)) => x.cmp(&y),
            (Typed::Bool(x), Typed::Bool(y)) => x.cmp(&y),
            (Typed::DateTime(x), Typed::DateTime(y)) | (Typed::Date(x), Typed::Date(y)) => {
                xsd::compare(&x, &y).ok_or(Fail::Expr)?
            }
            _ => return bad(),
        };
        Ok(match op {
            CmpOp::Lt => order == Ordering::Less,
            CmpOp::Gt => order == Ordering::Greater,
            CmpOp::Le => order != Ordering::Greater,
            CmpOp::Ge => order != Ordering::Less,
            CmpOp::Eq | CmpOp::Ne => unreachable!("handled above"),
        })
    }

    fn uuid(&mut self) -> String {
        let (a, b) = (self.random.next(), self.random.next());
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&a.to_be_bytes());
        bytes[8..].copy_from_slice(&b.to_be_bytes());
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let h: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        format!(
            "{}-{}-{}-{}-{}",
            &h[..8],
            &h[8..12],
            &h[12..16],
            &h[16..20],
            &h[20..]
        )
    }

    /// A fresh blank node label that nothing in the store uses.
    pub(crate) fn fresh_blank(&mut self) -> Arc<str> {
        if self.settings.update {
            self.bnodes += 1;
            return new_label("sparql", self.bnodes);
        }
        loop {
            self.bnodes += 1;
            let label = format!("sparql{}", self.bnodes);
            if !self.store.uses_label(&label) {
                return label.into();
            }
        }
    }

    fn builtin(&mut self, b: Builtin, args: &[CExpr], row: &Row) -> Er<Val> {
        match b {
            // The functional forms evaluate their arguments themselves.
            Builtin::Coalesce => self.coalesce(args, row),
            Builtin::If => {
                let c = self.expr(&args[0], row).and_then(|c| self.ebv(&c))?;
                self.expr(&args[if c { 1 } else { 2 }], row)
            }
            _ if args.is_empty() => self.generate(b),
            Builtin::Bnode => {
                let v = self.expr(&args[0], row)?;
                match self.simple(&v) {
                    Some(s) => Ok(Val::Blank(self.blank_for(row.scope(), s))),
                    None => bad(),
                }
            }
            _ => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.expr(a, row)?);
                }
                self.apply(b, &vals)
            }
        }
    }

    fn coalesce(&mut self, args: &[CExpr], row: &Row) -> Er<Val> {
        for a in args {
            match self.expr(a, row) {
                Err(Fail::Expr) => {}
                decided => return decided,
            }
        }
        bad()
    }

    /// The functions without arguments.
    fn generate(&mut self, b: Builtin) -> Er<Val> {
        Ok(match b {
            Builtin::Bnode => Val::Blank(self.fresh_blank()),
            Builtin::Rand => Val::Num(Num::Double(
                (self.random.next() >> 11) as f64 / (1u64 << 53) as f64,
            )),
            Builtin::Now => match &self.settings.now {
                Some(l) => Val::Lit(l.lexical().to_string(), xsd::DATE_TIME.into()),
                None => {
                    return Err(Fail::Hard(Box::new(Error::InvalidArgument(
                        "NOW() needs the time of the query: pass the `now` option (Chronograph \
                         never reads a clock)"
                            .into(),
                    ))));
                }
            },
            Builtin::Uuid => Val::Iri(format!("urn:uuid:{}", self.uuid()).into()),
            Builtin::StrUuid => Val::Str(self.uuid(), None),
            Builtin::Concat => Val::Str(String::new(), None),
            _ => unreachable!("the parser checks the number of arguments"),
        })
    }

    fn apply(&mut self, b: Builtin, v: &[Val]) -> Er<Val> {
        use Builtin::*;
        match b {
            Str => match view(self.store, &v[0]) {
                View::Lit(l) => Ok(Val::Str(l.lex.into_owned(), None)),
                View::Iri(i) => Ok(Val::Str(i.into_owned(), None)),
                _ => bad(),
            },
            Lang => match view(self.store, &v[0]) {
                View::Lit(l) => Ok(Val::Str(
                    l.lang
                        .map(|t| t.split("--").next().unwrap_or("").to_string())
                        .unwrap_or_default(),
                    None,
                )),
                _ => bad(),
            },
            LangMatches => {
                let (Some(tag), Some(range)) = (self.simple(&v[0]), self.simple(&v[1])) else {
                    return bad();
                };
                Ok(Val::Bool(lang_matches(&tag, &range)))
            }
            Datatype => match view(self.store, &v[0]) {
                View::Lit(l) => Ok(Val::Iri(l.dt.into_owned().into())),
                _ => bad(),
            },
            Iri => match view(self.store, &v[0]) {
                View::Iri(i) => Ok(Val::Iri(i.into_owned().into())),
                View::Lit(l) if l.lang.is_none() && is_string_dt(&l.dt) => {
                    let s = l.lex.into_owned();
                    let absolute = if crate::rdf::iri::is_absolute(&s) {
                        s
                    } else {
                        match &self.settings.base {
                            Some(base) => {
                                crate::rdf::iri::resolve(base, &s).map_err(|_| Fail::Expr)?
                            }
                            None => return bad(),
                        }
                    };
                    crate::rdf::iri::check_absolute(&absolute).map_err(|_| Fail::Expr)?;
                    Ok(Val::Iri(absolute.into()))
                }
                _ => bad(),
            },
            Abs | Ceil | Floor | Round => {
                let Some(n) = self.num(&v[0]) else {
                    return bad();
                };
                Ok(Val::Num(match b {
                    Abs => n.abs(),
                    Ceil => n.ceil(),
                    Floor => n.floor(),
                    _ => n.round(),
                }))
            }
            Concat => {
                let mut out = String::new();
                let mut lang: Option<Option<Arc<str>>> = None;
                for x in v {
                    let Some((s, l)) = self.string_lit(x) else {
                        return bad();
                    };
                    out.push_str(&s);
                    lang = Some(match lang {
                        None => l,
                        Some(prev) if prev == l => prev,
                        Some(_) => None,
                    });
                }
                Ok(Val::Str(out, lang.flatten()))
            }
            Substr => {
                let Some((s, lang)) = self.string_lit(&v[0]) else {
                    return bad();
                };
                let Some(start) = self.num(&v[1]) else {
                    return bad();
                };
                let len = match v.get(2) {
                    Some(x) => match self.num(x) {
                        Some(n) => Some(n),
                        None => return bad(),
                    },
                    None => None,
                };
                // XPath computes with doubles; exact numbers need no rounding.
                let position = |n: Num| match n.round() {
                    Num::Float(x) => Num::Double(f64::from(x)),
                    n => n,
                };
                let start = position(start);
                let end = match len {
                    Some(n) => match Num::op(NumOp::Add, &start, &position(n)) {
                        Some(end) => chars_before(&end).unwrap_or(0),
                        None => return bad(),
                    },
                    None => usize::MAX,
                };
                let first = chars_before(&start).unwrap_or(usize::MAX);
                let n = end.saturating_sub(first);
                Ok(Val::Str(s.chars().skip(first).take(n).collect(), lang))
            }
            StrLen => {
                let Some((s, _)) = self.string_lit(&v[0]) else {
                    return bad();
                };
                Ok(Val::integer(s.chars().count() as u64))
            }
            UCase | LCase => {
                let Some((s, lang)) = self.string_lit(&v[0]) else {
                    return bad();
                };
                Ok(Val::Str(
                    if b == UCase {
                        s.to_uppercase()
                    } else {
                        s.to_lowercase()
                    },
                    lang,
                ))
            }
            EncodeForUri => {
                let Some((s, _)) = self.string_lit(&v[0]) else {
                    return bad();
                };
                Ok(Val::Str(encode_for_uri(&s), None))
            }
            Contains | StrStarts | StrEnds | StrBefore | StrAfter => {
                let (Some((a, la)), Some((x, lx))) =
                    (self.string_lit(&v[0]), self.string_lit(&v[1]))
                else {
                    return bad();
                };
                // Compatible arguments: the second has no language tag or the same one.
                if lx.is_some() && lx != la {
                    return bad();
                }
                Ok(match b {
                    Contains => Val::Bool(a.contains(&*x)),
                    StrStarts => Val::Bool(a.starts_with(&*x)),
                    StrEnds => Val::Bool(a.ends_with(&*x)),
                    StrBefore => match a.find(&*x) {
                        Some(i) => Val::Str(a[..i].to_string(), la),
                        None => Val::Str(String::new(), None),
                    },
                    _ => match a.find(&*x) {
                        Some(i) => Val::Str(a[i + x.len()..].to_string(), la),
                        None => Val::Str(String::new(), None),
                    },
                })
            }
            Year | Month | Day | Hours | Minutes | Seconds | Timezone | Tz => {
                self.date_part(b, &v[0])
            }
            Md5 | Sha1 | Sha256 | Sha384 | Sha512 => {
                let Some(s) = self.simple(&v[0]) else {
                    return bad();
                };
                let algorithm = match b {
                    Md5 => Hash::Md5,
                    Sha1 => Hash::Sha1,
                    Sha256 => Hash::Sha256,
                    Sha384 => Hash::Sha384,
                    _ => Hash::Sha512,
                };
                Ok(Val::Str(hex_digest(algorithm, &s), None))
            }
            StrLang => {
                let (Some(s), Some(tag)) = (self.simple(&v[0]), self.simple(&v[1])) else {
                    return bad();
                };
                if !is_language_tag(&tag) {
                    return bad();
                }
                Ok(Val::Str(s, Some(tag.to_ascii_lowercase().into())))
            }
            StrDt => {
                let Some(s) = self.simple(&v[0]) else {
                    return bad();
                };
                let View::Iri(dt) = view(self.store, &v[1]) else {
                    return bad();
                };
                if dt == RDF_LANG_STRING || dt == RDF_DIR_LANG_STRING {
                    return bad();
                }
                if dt == xsd::STRING {
                    return Ok(Val::Str(s, None));
                }
                Ok(Val::Lit(s, dt.into_owned().into()))
            }
            SameTerm => {
                let (a, c) = (v[0].clone(), v[1].clone());
                Ok(Val::Bool(self.same_term(&a, &c)))
            }
            IsIri => Ok(Val::Bool(matches!(view(self.store, &v[0]), View::Iri(_)))),
            IsBlank => Ok(Val::Bool(matches!(view(self.store, &v[0]), View::Blank(_)))),
            IsLiteral => Ok(Val::Bool(matches!(view(self.store, &v[0]), View::Lit(_)))),
            IsNumeric => Ok(Val::Bool(self.num(&v[0]).is_some())),
            LangDir => match view(self.store, &v[0]) {
                View::Lit(l) => {
                    let direction = l.lang.as_deref().and_then(|t| t.split_once("--"));
                    let direction = direction.map_or("", |(_, d)| d);
                    Ok(Val::Str(direction.to_owned(), None))
                }
                _ => bad(),
            },
            HasLang | HasLangDir => {
                let View::Lit(l) = view(self.store, &v[0]) else {
                    return Ok(Val::Bool(false));
                };
                let tag = l.lang.as_deref();
                Ok(Val::Bool(
                    tag.is_some_and(|t| b == HasLang || t.contains("--")),
                ))
            }
            StrLangDir => {
                let (Some(s), Some(tag), Some(direction)) =
                    (self.simple(&v[0]), self.simple(&v[1]), self.simple(&v[2]))
                else {
                    return bad();
                };
                if !is_language_tag(&tag) || BaseDirection::parse(&direction).is_none() {
                    return bad();
                }
                let tag = format!("{}--{direction}", tag.to_ascii_lowercase());
                Ok(Val::Str(s, Some(tag.into())))
            }
            Triple => self.triple_value(v),
            Subject | Predicate | Object => {
                let View::Triple(id) = view(self.store, &v[0]) else {
                    return bad();
                };
                let [s, p, o] = triple_parts(&id).ok_or(Fail::Expr)?;
                let part = match b {
                    Subject => s,
                    Predicate => p,
                    _ => o,
                };
                let part = part.to_owned();
                Ok(Val::Id(self.store.intern_id(&part)))
            }
            IsTriple => Ok(Val::Bool(matches!(
                view(self.store, &v[0]),
                View::Triple(_)
            ))),
            Regex => {
                let (Some((text, _)), Some(pattern)) = (self.string_lit(&v[0]), self.simple(&v[1]))
                else {
                    return bad();
                };
                let flags = match v.get(2) {
                    Some(f) => match self.simple(f) {
                        Some(f) => f,
                        None => return bad(),
                    },
                    None => String::new(),
                };
                let Some(re) = self.patterns.get(&pattern, &flags) else {
                    return bad();
                };
                Ok(Val::Bool(re.is_match(&text)))
            }
            Replace => {
                let (Some((text, lang)), Some(pattern), Some(replacement)) = (
                    self.string_lit(&v[0]),
                    self.simple(&v[1]),
                    self.simple(&v[2]),
                ) else {
                    return bad();
                };
                let flags = match v.get(3) {
                    Some(f) => match self.simple(f) {
                        Some(f) => f,
                        None => return bad(),
                    },
                    None => String::new(),
                };
                let Some(re) = self.patterns.get(&pattern, &flags) else {
                    return bad();
                };
                // A pattern that matches "" and an invalid replacement are errors of fn:replace.
                match re.replace(&text, &replacement) {
                    Ok(s) => Ok(Val::Str(s, lang)),
                    Err(_) => bad(),
                }
            }
            Coalesce | If | Bnode | Rand | Now | Uuid | StrUuid => {
                unreachable!("not functions of their arguments' values alone")
            }
        }
    }

    /// `BNODE(str)`: "distinct blank nodes for different simple literals, and the same blank
    /// node for calls with the same simple literal within expressions for one solution mapping"
    /// (section 17.4.2.9).
    fn blank_for(&mut self, scope: u64, s: String) -> Arc<str> {
        let key = (scope, s);
        if let Some(b) = self.bnode_labels.get(&key) {
            return b.clone();
        }
        let b = self.fresh_blank();
        self.bnode_labels.insert(key, b.clone());
        b
    }

    fn date_part(&self, b: Builtin, v: &Val) -> Er<Val> {
        let View::Lit(l) = view(self.store, v) else {
            return bad();
        };
        if l.lang.is_some() || !matches!(&*l.dt, xsd::DATE | xsd::DATE_TIME | xsd::DATE_TIME_STAMP)
        {
            return bad();
        }
        // The fields as written (`24:00:00` is the next day's midnight in the value space).
        let value = xsd::parse(&l.lex, &l.dt);
        let (date, time) = match &value {
            Some(Ok(xsd::Value::Date(d))) => (d, None),
            Some(Ok(xsd::Value::DateTime(t))) => (&t.date, Some(t)),
            _ => return bad(),
        };
        Ok(match b {
            Builtin::Year => Val::Num(Num::Int(crate::bigint::BigInt::from(i128::from(date.year)))),
            Builtin::Month => Val::integer(u64::from(date.month)),
            Builtin::Day => Val::integer(u64::from(date.day)),
            Builtin::Hours => Val::integer(u64::from(time.ok_or(Fail::Expr)?.hour)),
            Builtin::Minutes => Val::integer(u64::from(time.ok_or(Fail::Expr)?.minute)),
            Builtin::Seconds => {
                let t = time.ok_or(Fail::Expr)?;
                let lex = if t.fraction.is_empty() {
                    format!("{}", t.second)
                } else {
                    format!("{}.{}", t.second, t.fraction)
                };
                Val::Num(Num::Dec(Dec::parse(&lex).expect("seconds")))
            }
            Builtin::Timezone => {
                let Some(tz) = date.tz else { return bad() };
                if tz == 0 {
                    return Ok(Val::Lit("PT0S".into(), DAY_TIME_DURATION.into()));
                }
                let sign = if tz < 0 { "-" } else { "" };
                let m = tz.unsigned_abs();
                let (h, mm) = (m / 60, m % 60);
                let mut s = format!("{sign}PT");
                if h > 0 {
                    s.push_str(&format!("{h}H"));
                }
                if mm > 0 {
                    s.push_str(&format!("{mm}M"));
                }
                Val::Lit(s, DAY_TIME_DURATION.into())
            }
            _ => Val::Str(
                match date.tz {
                    None => String::new(),
                    Some(0) => "Z".into(),
                    Some(m) => {
                        let sign = if m < 0 { '-' } else { '+' };
                        let m = m.unsigned_abs();
                        format!("{sign}{:02}:{:02}", m / 60, m % 60)
                    }
                },
                None,
            ),
        })
    }

    /// XPath casts to the XSD datatypes of section 17.5.
    fn cast(&self, dt: &'static str, v: &Val) -> Er<Val> {
        let vw = view(self.store, v);
        let l = match vw {
            View::Iri(i) if dt == xsd::STRING => return Ok(Val::Str(i.into_owned(), None)),
            View::Lit(l) if l.lang.is_none() => l,
            _ => return bad(),
        };
        let source: &str = &l.dt;
        let from_string = is_string_dt(source);
        let n = if is_numeric_type(source) {
            match Num::parse(&l.lex, source) {
                Some(n) => Some(n),
                None => return bad(),
            }
        } else {
            None
        };
        let boolean = if source == xsd::BOOLEAN {
            match &*l.lex {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => return bad(),
            }
        } else {
            None
        };
        let is_time = matches!(source, xsd::DATE_TIME | xsd::DATE_TIME_STAMP | xsd::DATE);
        match dt {
            xsd::STRING => Ok(Val::Str(
                match (&n, boolean) {
                    (Some(n), _) => n.lexical_for_string(),
                    (None, Some(b)) => b.to_string(),
                    _ if is_time => xsd::canonical_lexical(&l.lex, source).ok_or(Fail::Expr)?,
                    _ => l.lex.into_owned(),
                },
                None,
            )),
            xsd::BOOLEAN => {
                if let Some(n) = n {
                    return Ok(Val::Bool(!n.is_zero_or_nan()));
                }
                if let Some(b) = boolean {
                    return Ok(Val::Bool(b));
                }
                if from_string {
                    return match collapse(&l.lex) {
                        "true" | "1" => Ok(Val::Bool(true)),
                        "false" | "0" => Ok(Val::Bool(false)),
                        _ => bad(),
                    };
                }
                bad()
            }
            xsd::DECIMAL | xsd::INTEGER | xsd::FLOAT | xsd::DOUBLE => {
                let n = if let Some(n) = n {
                    n
                } else if let Some(b) = boolean {
                    Num::Int(crate::bigint::BigInt::from(u64::from(b)))
                } else if from_string {
                    let s = collapse(&l.lex);
                    let parsed = match dt {
                        xsd::DECIMAL | xsd::INTEGER => Dec::parse(s).map(Num::Dec),
                        // Not through a double, which would round twice.
                        _ => Num::parse(s, dt),
                    };
                    match parsed {
                        Some(n) if dt != xsd::INTEGER || Num::parse(s, xsd::INTEGER).is_some() => n,
                        _ => return bad(),
                    }
                } else {
                    return bad();
                };
                Ok(Val::Num(match dt {
                    xsd::DOUBLE => Num::Double(n.to_f64()),
                    xsd::FLOAT => Num::Float(n.to_f32()),
                    xsd::DECIMAL => Num::Dec(n.to_dec().ok_or(Fail::Expr)?),
                    _ => {
                        let d = n.to_dec().ok_or(Fail::Expr)?;
                        // Truncate towards zero.
                        let t = if d.is_negative() { d.ceil() } else { d.floor() };
                        Num::Int(t.to_integer().expect("integral"))
                    }
                }))
            }
            xsd::DATE | xsd::DATE_TIME => {
                let (s, datatype) = if from_string {
                    (collapse(&l.lex), dt)
                } else if is_time {
                    (&*l.lex, source)
                } else {
                    return bad();
                };
                let text = match (dt, xsd::parse(s, datatype)) {
                    (xsd::DATE, Some(Ok(xsd::Value::DateTime(t)))) => {
                        xsd::Value::Date(t.date).canonical()
                    }
                    (xsd::DATE_TIME, Some(Ok(xsd::Value::Date(date)))) => {
                        xsd::Value::DateTime(xsd::DateTime {
                            date,
                            hour: 0,
                            minute: 0,
                            second: 0,
                            fraction: "".into(),
                        })
                        .canonical()
                    }
                    (_, Some(Ok(_))) => s.to_string(),
                    _ => return bad(),
                };
                Ok(Val::Lit(text, dt.into()))
            }
            _ => bad(),
        }
    }
}

/// How many characters come before the integral position `p` of a text without end, where 1 is the
/// first position (`None` for NaN).
fn chars_before(p: &Num) -> Option<usize> {
    let exact = |i: &crate::bigint::BigInt| {
        if i.is_negative() {
            return 0;
        }
        i.to_u64()
            .and_then(|i| usize::try_from(i.saturating_sub(1)).ok())
            .unwrap_or(usize::MAX)
    };
    match p {
        Num::Int(i) => Some(exact(i)),
        Num::Dec(d) => d.to_integer().as_ref().map(exact),
        Num::Float(x) => chars_before(&Num::Double(f64::from(*x))),
        Num::Double(x) => (!x.is_nan()).then_some((x - 1.0) as usize),
    }
}

/// `xsd:dayTimeDuration`, the type of `TIMEZONE()`.
const DAY_TIME_DURATION: &str = "http://www.w3.org/2001/XMLSchema#dayTimeDuration";

impl Num {
    /// The string a number casts to (XPath `xs:string()`): integers and decimals without an
    /// exponent (an integral decimal without its fraction); floats and doubles of magnitude
    /// from 10⁻⁶ to below 10⁶ as decimals (`1`, `1.25`), others in canonical form (`1.0E6`).
    fn lexical_for_string(&self) -> String {
        fn plain(x: f64, shortest: String) -> String {
            if x == 0.0 {
                return if x.is_sign_negative() { "-0" } else { "0" }.into();
            }
            if x.is_finite() && (1e-6..1e6).contains(&x.abs()) {
                return shortest;
            }
            String::new()
        }
        match self {
            Num::Int(i) => i.to_string(),
            Num::Dec(d) => {
                let s = d.lexical();
                s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
            }
            Num::Float(x) => {
                let s = plain(f64::from(*x), format!("{x}"));
                if s.is_empty() { self.lexical() } else { s }
            }
            Num::Double(x) => {
                let s = plain(*x, format!("{x}"));
                if s.is_empty() { self.lexical() } else { s }
            }
        }
    }
}
