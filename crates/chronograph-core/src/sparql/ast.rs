//! The abstract syntax of SPARQL queries and updates, as the parser produces it.
//!
//! Prefixed names are expanded and relative IRIs resolved while parsing, so every IRI here is
//! absolute. Blank nodes of graph patterns become hidden variables named `_:label` (labels the
//! query wrote) or `_:#n` (anonymous ones), which cannot clash with query variables. Reified
//! triples and annotations are written out as the triples they stand for.

use std::sync::Arc;

use crate::rdf::{Iri, Term, Triple};

/// A variable name (without `?` or `$`); hidden variables start with `_:`.
pub(crate) type Var = Arc<str>;

/// A subject or object of a pattern or template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TermPat {
    /// A variable (or a hidden variable for a blank node of a graph pattern).
    Var(Var),
    /// A blank node of a template (a fresh blank node per solution), by label.
    Blank(Arc<str>),
    /// An IRI, a literal or a triple term.
    Term(Term),
    /// A triple term with a variable or a blank node in it, or one that RDF does not have because
    /// its subject is a literal or a triple term.
    Triple(Arc<TemplateTriple>),
}

impl TermPat {
    pub(crate) fn var(&self) -> Option<&Var> {
        match self {
            TermPat::Var(v) => Some(v),
            _ => None,
        }
    }

    /// The triple term `<<( subject predicate object )>>`.
    pub(crate) fn triple(subject: TermPat, predicate: TermPat, object: TermPat) -> TermPat {
        match (subject, predicate, object) {
            (TermPat::Term(s), TermPat::Term(Term::Iri(p)), TermPat::Term(o))
                if s.is_resource() =>
            {
                TermPat::Term(Term::from(Triple::unchecked(s, p, o)))
            }
            (subject, predicate, object) => TermPat::Triple(Arc::new(TemplateTriple {
                subject,
                predicate,
                object,
            })),
        }
    }

    /// How many levels of triple terms this has (see [`Term::nesting`]).
    pub(crate) fn nesting(&self) -> usize {
        match self {
            TermPat::Term(t) => t.nesting(),
            TermPat::Triple(t) => 1 + t.object.nesting(),
            TermPat::Var(_) | TermPat::Blank(_) => 0,
        }
    }

    /// Calls `f` with every variable, also inside triple terms.
    pub(crate) fn each_var<'a>(&'a self, f: &mut dyn FnMut(&'a Var)) {
        match self {
            TermPat::Var(v) => f(v),
            TermPat::Triple(t) => {
                for part in [&t.subject, &t.predicate, &t.object] {
                    part.each_var(f);
                }
            }
            TermPat::Blank(_) | TermPat::Term(_) => {}
        }
    }
}

/// A property path (section 9 of SPARQL 1.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Path {
    Iri(Iri),
    Inverse(Box<Path>),
    Sequence(Vec<Path>),
    Alternative(Vec<Path>),
    ZeroOrMore(Box<Path>),
    OneOrMore(Box<Path>),
    ZeroOrOne(Box<Path>),
    /// `!(...)`: IRIs that must not be the predicate, forward and inverse (`^iri`).
    Negated(Vec<(Iri, bool)>),
}

/// The predicate of a triple pattern: a variable, or a path (a plain IRI is a path of one
/// step).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pred {
    Var(Var),
    Path(Path),
}

/// A triple pattern of a graph pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TriplePattern {
    pub(crate) subject: TermPat,
    pub(crate) predicate: Pred,
    pub(crate) object: TermPat,
}

impl TriplePattern {
    /// Calls `f` with every variable (hidden ones included), also inside triple terms.
    pub(crate) fn each_var<'a>(&'a self, f: &mut dyn FnMut(&'a Var)) {
        self.subject.each_var(f);
        if let Pred::Var(v) = &self.predicate {
            f(v);
        }
        self.object.each_var(f);
    }
}

/// A triple of a template (CONSTRUCT, INSERT, DELETE) or of a triple term: the predicate is a
/// variable or an IRI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TemplateTriple {
    pub(crate) subject: TermPat,
    pub(crate) predicate: TermPat,
    pub(crate) object: TermPat,
}

/// A quad of an update template: a triple and its graph (`None` for the default graph, or the
/// graph of a `WITH` clause).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuadPattern {
    pub(crate) graph: Option<TermPat>,
    pub(crate) triple: TemplateTriple,
}

/// Inline data (`VALUES`): variables and rows of terms (`None` for `UNDEF`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Values {
    pub(crate) vars: Vec<Var>,
    pub(crate) rows: Vec<Vec<Option<Term>>>,
}

/// One element of a group graph pattern.
#[derive(Clone, Debug)]
pub(crate) enum Elem {
    /// A block of triple patterns (one basic graph pattern, with paths).
    Triples(Vec<TriplePattern>),
    Filter(Expr),
    Optional(Group),
    Minus(Group),
    /// `{ A } UNION { B } ...` (a single group is a nested group).
    Union(Vec<Group>),
    Graph(TermPat, Group),
    Service {
        silent: bool,
        name: TermPat,
        group: Group,
        /// The declarations that hold for the group, and the group as it is written.
        prologue: Arc<str>,
        text: Arc<str>,
    },
    /// `BIND(expression AS ?var)`, with the byte offset of the variable for errors.
    Bind(Expr, Var, usize),
    Values(Values),
}

/// A group graph pattern: elements, or a subquery.
#[derive(Clone, Debug)]
pub(crate) enum Group {
    Elems(Vec<Elem>),
    SubSelect(Box<Query>),
}

/// Comparison operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CmpOp {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

/// Arithmetic operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
}

/// Built-in functions (section 17.4 of SPARQL 1.1 and of SPARQL 1.2), by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Builtin {
    Str,
    Lang,
    LangMatches,
    Datatype,
    Iri,
    Bnode,
    Rand,
    Abs,
    Ceil,
    Floor,
    Round,
    Concat,
    Substr,
    StrLen,
    Replace,
    UCase,
    LCase,
    EncodeForUri,
    Contains,
    StrStarts,
    StrEnds,
    StrBefore,
    StrAfter,
    Year,
    Month,
    Day,
    Hours,
    Minutes,
    Seconds,
    Timezone,
    Tz,
    Now,
    Uuid,
    StrUuid,
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
    Coalesce,
    If,
    StrLang,
    StrDt,
    SameTerm,
    IsIri,
    IsBlank,
    IsLiteral,
    IsNumeric,
    Regex,
    LangDir,
    StrLangDir,
    HasLang,
    HasLangDir,
    Triple,
    Subject,
    Predicate,
    Object,
    IsTriple,
}

impl Builtin {
    /// The name of the function in a query.
    pub(crate) fn name(self) -> String {
        match self {
            Builtin::EncodeForUri => "ENCODE_FOR_URI".into(),
            f => format!("{f:?}").to_uppercase(),
        }
    }

    /// The built-in called `name` (case-insensitive) and its arity: `(min, max)`, `max` `None`
    /// for any number.
    pub(crate) fn lookup(name: &str) -> Option<(Builtin, usize, Option<usize>)> {
        use Builtin::*;
        let upper = name.to_ascii_uppercase();
        Some(match upper.as_str() {
            "STR" => (Str, 1, Some(1)),
            "LANG" => (Lang, 1, Some(1)),
            "LANGMATCHES" => (LangMatches, 2, Some(2)),
            "DATATYPE" => (Datatype, 1, Some(1)),
            "IRI" | "URI" => (Iri, 1, Some(1)),
            "BNODE" => (Bnode, 0, Some(1)),
            "RAND" => (Rand, 0, Some(0)),
            "ABS" => (Abs, 1, Some(1)),
            "CEIL" => (Ceil, 1, Some(1)),
            "FLOOR" => (Floor, 1, Some(1)),
            "ROUND" => (Round, 1, Some(1)),
            "CONCAT" => (Concat, 0, None),
            "SUBSTR" => (Substr, 2, Some(3)),
            "STRLEN" => (StrLen, 1, Some(1)),
            "REPLACE" => (Replace, 3, Some(4)),
            "UCASE" => (UCase, 1, Some(1)),
            "LCASE" => (LCase, 1, Some(1)),
            "ENCODE_FOR_URI" => (EncodeForUri, 1, Some(1)),
            "CONTAINS" => (Contains, 2, Some(2)),
            "STRSTARTS" => (StrStarts, 2, Some(2)),
            "STRENDS" => (StrEnds, 2, Some(2)),
            "STRBEFORE" => (StrBefore, 2, Some(2)),
            "STRAFTER" => (StrAfter, 2, Some(2)),
            "YEAR" => (Year, 1, Some(1)),
            "MONTH" => (Month, 1, Some(1)),
            "DAY" => (Day, 1, Some(1)),
            "HOURS" => (Hours, 1, Some(1)),
            "MINUTES" => (Minutes, 1, Some(1)),
            "SECONDS" => (Seconds, 1, Some(1)),
            "TIMEZONE" => (Timezone, 1, Some(1)),
            "TZ" => (Tz, 1, Some(1)),
            "NOW" => (Now, 0, Some(0)),
            "UUID" => (Uuid, 0, Some(0)),
            "STRUUID" => (StrUuid, 0, Some(0)),
            "MD5" => (Md5, 1, Some(1)),
            "SHA1" => (Sha1, 1, Some(1)),
            "SHA256" => (Sha256, 1, Some(1)),
            "SHA384" => (Sha384, 1, Some(1)),
            "SHA512" => (Sha512, 1, Some(1)),
            "COALESCE" => (Coalesce, 0, None),
            "IF" => (If, 3, Some(3)),
            "STRLANG" => (StrLang, 2, Some(2)),
            "STRDT" => (StrDt, 2, Some(2)),
            "SAMETERM" => (SameTerm, 2, Some(2)),
            "ISIRI" | "ISURI" => (IsIri, 1, Some(1)),
            "ISBLANK" => (IsBlank, 1, Some(1)),
            "ISLITERAL" => (IsLiteral, 1, Some(1)),
            "ISNUMERIC" => (IsNumeric, 1, Some(1)),
            "REGEX" => (Regex, 2, Some(3)),
            "LANGDIR" => (LangDir, 1, Some(1)),
            "STRLANGDIR" => (StrLangDir, 3, Some(3)),
            "HASLANG" => (HasLang, 1, Some(1)),
            "HASLANGDIR" => (HasLangDir, 1, Some(1)),
            "TRIPLE" => (Triple, 3, Some(3)),
            "SUBJECT" => (Subject, 1, Some(1)),
            "PREDICATE" => (Predicate, 1, Some(1)),
            "OBJECT" => (Object, 1, Some(1)),
            "ISTRIPLE" => (IsTriple, 1, Some(1)),
            _ => return None,
        })
    }
}

/// Aggregate functions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AggFunc {
    Count,
    Sum,
    Min,
    Max,
    Avg,
    Sample,
    GroupConcat,
}

/// An aggregate call: `COUNT(*)` has no expression.
#[derive(Clone, Debug)]
pub(crate) struct Aggregate {
    pub(crate) func: AggFunc,
    pub(crate) distinct: bool,
    pub(crate) expr: Option<Expr>,
    pub(crate) separator: Option<String>,
}

/// An expression. A chain of operators is one node, however long it is, so the depth of the
/// tree is bounded by the nesting of the text (see `parser::MAX_NESTING`).
#[derive(Clone, Debug)]
pub(crate) enum Expr {
    Var(Var),
    Term(Term),
    /// `a || b || ...`.
    Or(Vec<Expr>),
    /// `a && b && ...`.
    And(Vec<Expr>),
    Not(Box<Expr>),
    Cmp(CmpOp, Box<Expr>, Box<Expr>),
    In(Box<Expr>, Vec<Expr>, bool),
    /// `a + b - ...` or `a * b / ...`, from left to right.
    Arith(Box<Expr>, Vec<(ArithOp, Expr)>),
    Neg(Box<Expr>),
    Plus(Box<Expr>),
    Bound(Var),
    Builtin(Builtin, Vec<Expr>),
    /// A function named by an IRI (XSD casts; anything else is an evaluation error).
    Function(Iri, Vec<Expr>),
    /// `EXISTS { ... }` (`false`) or `NOT EXISTS { ... }` (`true`).
    Exists(Box<Group>, bool),
    Aggregate(Box<Aggregate>),
}

impl Expr {
    /// Whether the expression contains an aggregate (outside nested `EXISTS` patterns).
    pub(crate) fn has_aggregate(&self) -> bool {
        let mut found = false;
        self.visit(&mut |e| {
            if matches!(e, Expr::Aggregate(_)) {
                found = true;
            }
        });
        found
    }

    /// Calls `f` on this expression and every subexpression (not inside `EXISTS` patterns or
    /// aggregates' arguments).
    pub(crate) fn visit(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Cmp(_, a, b) => {
                a.visit(f);
                b.visit(f);
            }
            Expr::Arith(a, rest) => {
                a.visit(f);
                for (_, e) in rest {
                    e.visit(f);
                }
            }
            Expr::Not(a) | Expr::Neg(a) | Expr::Plus(a) => a.visit(f),
            Expr::In(a, list, _) => {
                a.visit(f);
                for e in list {
                    e.visit(f);
                }
            }
            Expr::Or(args) | Expr::And(args) | Expr::Builtin(_, args) | Expr::Function(_, args) => {
                for e in args {
                    e.visit(f);
                }
            }
            Expr::Var(_)
            | Expr::Term(_)
            | Expr::Bound(_)
            | Expr::Exists(..)
            | Expr::Aggregate(_) => {}
        }
    }
}

/// `FROM` and `FROM NAMED` (or `USING` and `USING NAMED`) clauses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DatasetClause {
    pub(crate) default: Vec<Iri>,
    pub(crate) named: Vec<Iri>,
}

/// One projected item of `SELECT`: a variable, or `(expression AS ?var)`.
#[derive(Clone, Debug)]
pub(crate) struct Projection {
    pub(crate) expr: Option<Expr>,
    pub(crate) var: Var,
    pub(crate) position: usize,
}

/// The form of a query.
#[derive(Clone, Debug)]
pub(crate) enum Form {
    Select {
        distinct: bool,
        reduced: bool,
        /// `None` for `SELECT *`.
        projection: Option<Vec<Projection>>,
    },
    Construct(Vec<TemplateTriple>),
    /// `None` for `DESCRIBE *`.
    Describe(Option<Vec<TermPat>>),
    Ask,
}

/// An ordering condition: the expression and whether it is descending.
#[derive(Clone, Debug)]
pub(crate) struct OrderCondition {
    pub(crate) expr: Expr,
    pub(crate) descending: bool,
}

/// A query (or a subquery, which has no dataset clause).
#[derive(Clone, Debug)]
pub(crate) struct Query {
    pub(crate) form: Form,
    pub(crate) dataset: Option<DatasetClause>,
    pub(crate) pattern: Group,
    /// The grouping conditions, each with the variable it is assigned to (`AS ?var`) and the
    /// byte offset of that variable.
    pub(crate) group_by: Vec<(Expr, Option<(Var, usize)>)>,
    /// The conditions of `HAVING` with their byte offsets.
    pub(crate) having: Vec<(Expr, usize)>,
    pub(crate) order_by: Vec<OrderCondition>,
    pub(crate) limit: Option<u64>,
    pub(crate) offset: u64,
    pub(crate) values: Option<Values>,
    /// Byte offset of the query form keyword, for errors.
    pub(crate) position: usize,
    /// The base IRI after the prologue (for `IRI()`).
    pub(crate) base: Option<String>,
}

/// A graph of `CLEAR`, `DROP` and the like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GraphTarget {
    Default,
    Named(Iri),
    AllNamed,
    All,
}

/// An operation of an update request and the base IRI in effect for it (for `IRI()`).
#[derive(Clone, Debug)]
pub(crate) struct Operation {
    pub(crate) op: UpdateOp,
    pub(crate) base: Option<String>,
}

/// What an operation of an update request does.
#[derive(Clone, Debug)]
pub(crate) enum UpdateOp {
    InsertData(Vec<QuadPattern>),
    DeleteData(Vec<QuadPattern>),
    Modify {
        with: Option<Iri>,
        delete: Vec<QuadPattern>,
        insert: Vec<QuadPattern>,
        using: Option<DatasetClause>,
        pattern: Group,
    },
    Load {
        silent: bool,
        source: Iri,
        into: Option<Iri>,
    },
    Clear {
        silent: bool,
        target: GraphTarget,
    },
    Drop {
        silent: bool,
        target: GraphTarget,
    },
    Create {
        silent: bool,
        graph: Iri,
    },
    /// `ADD`, `MOVE` or `COPY` (`kind`) from one graph to another (`None` for the default
    /// graph).
    Transfer {
        kind: TransferKind,
        silent: bool,
        from: Option<Iri>,
        to: Option<Iri>,
    },
}

/// The graph management operations that copy triples between graphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferKind {
    Add,
    Move,
    Copy,
}

impl Query {
    /// Whether it groups its solutions, with `GROUP BY` or by an aggregate alone.
    pub(crate) fn is_grouped(&self) -> bool {
        let items = match &self.form {
            Form::Select { projection, .. } => projection.as_deref().unwrap_or_default(),
            _ => &[],
        };
        let mut items = items.iter().filter_map(|item| item.expr.as_ref());
        !self.group_by.is_empty()
            || items.any(Expr::has_aggregate)
            || self.having.iter().any(|(e, _)| e.has_aggregate())
            || self.order_by.iter().any(|o| o.expr.has_aggregate())
    }
}
