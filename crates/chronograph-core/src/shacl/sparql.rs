//! SHACL-SPARQL: constraints that are SPARQL queries (section 5 of the Recommendation) and
//! constraint components that are defined by queries (section 6).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use super::ValidationResult;
use super::eval::{Eval, kind, literal};
use super::hazards::Hazards;
use super::path::Path;
use super::shapes::{KIND_IRI, KIND_LITERAL, Shape, Triples, is_resource, literal_parts, text};
use super::vocab::*;
use crate::cancel::poll;
use crate::error::{Error, Result};
use crate::rdf::blank::Shared;
use crate::rdf::iri::{check_absolute, is_pn_chars, is_pn_chars_u, is_prefix_name};
use crate::rdf::{Literal, Term, xsd};
use crate::sparql::prebound::{Answer, Kind, Origin, Prebound};
use crate::sparql::store::with_labels;

/// A constraint that a query checks.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SparqlConstraint {
    component: Cow<'static, str>,
    /// The value of `sh:sparql`, if the constraint is one.
    source: Option<Arc<str>>,
    /// `SELECT` returns what violates the constraint, `ASK` whether a value node conforms.
    kind: Kind,
    query: Prebound,
    /// The parameters of the component by name, with their values.
    parameters: Vec<(Arc<str>, Arc<str>)>,
    /// The messages of the constraint, or of the validator or else the component.
    messages: Arc<[Arc<str>]>,
}

impl SparqlConstraint {
    pub(crate) fn reads_shapes(&self) -> bool {
        self.query.binds("shapesGraph")
    }

    pub(crate) fn bind_shape(&mut self, shape: &Arc<str>, graph: &Arc<str>) {
        for (name, term) in [("currentShape", shape), ("shapesGraph", graph)] {
            if self.query.binds(name) {
                self.parameters.push((name.into(), term.clone()));
            }
        }
    }

    /// The query and where the values of its pre-bound variables come from: `focus` and `value` are
    /// the states of the focus node and of the value nodes.
    pub(crate) fn origins(&self, focus: u32, value: u32) -> (&Prebound, Vec<(Arc<str>, Origin)>) {
        let mut origins = vec![(Arc::from("this"), Origin::State(focus))];
        if self.kind == Kind::Ask {
            origins.push((Arc::from("value"), Origin::State(value)));
        }
        let parameters = self.parameters.iter();
        origins.extend(parameters.map(|(p, v)| (p.clone(), Origin::Term(v.clone()))));
        (&self.query, origins)
    }

    /// Adds what can make the query fail.
    pub(crate) fn add_hazards(&self, all: &mut Hazards) {
        all.add(&self.query, self.terms());
    }

    /// The terms of the shapes graph that the query gets.
    pub(crate) fn terms(&self) -> impl Iterator<Item = &Arc<str>> {
        self.parameters.iter().map(|(_, v)| v)
    }
}

fn invalid(what: &str, node: &str, why: impl std::fmt::Display) -> Error {
    Error::InvalidArgument(format!(
        "the shapes graph is not well-formed: {what} {node}: {why}"
    ))
}

/// Why a node is not what it should be.
type Checked<T> = std::result::Result<T, String>;

fn at_most_one(g: &Triples, node: &str, p: &str) -> Checked<Option<Arc<str>>> {
    let mut values = g.objects(node, p);
    if values.len() > 1 {
        return Err(format!("{node} has several values for <{p}>"));
    }
    Ok(values.pop())
}

fn exactly_one(g: &Triples, node: &str, p: &str) -> Checked<Arc<str>> {
    at_most_one(g, node, p)?.ok_or_else(|| format!("{node} has no <{p}>"))
}

/// The lexical form of a literal that has one of these datatypes.
fn typed(value: &str, p: &str, datatypes: &[&str]) -> Checked<String> {
    match literal_parts(value) {
        Some((lexical, datatype)) if datatypes.contains(&&*datatype) => Ok(lexical),
        _ => Err(format!(
            "the value {value} of <{p}> is not a literal of <{}>",
            datatypes[0]
        )),
    }
}

/// The value of `sh:deactivated` at a constraint.
fn deactivated(g: &Triples, node: &str) -> Checked<bool> {
    match at_most_one(g, node, DEACTIVATED)?.as_deref() {
        None | Some(FALSE) => Ok(false),
        Some(TRUE) => Ok(true),
        Some(v) => Err(format!("its sh:deactivated {v} is neither true nor false")),
    }
}

fn messages(g: &Triples, node: &str) -> Checked<Arc<[Arc<str>]>> {
    let messages = g.objects(node, MESSAGE);
    match messages.iter().find(|m| !text(m)) {
        Some(m) => Err(format!(
            "its sh:message {m} is neither a string nor a language-tagged string"
        )),
        None => Ok(messages.into()),
    }
}

/// The prefixes of a query: "the union of all individual prefix mappings that are values of the
/// SPARQL property path `sh:prefixes/owl:imports*/sh:declare`" of its node (section 5.2.1).
fn prefixes(g: &Triples, node: &str) -> Checked<BTreeMap<String, String>> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut nodes = g.objects(node, PREFIXES);
    if let Some(v) = nodes.iter().find(|v| !is_resource(v)) {
        return Err(format!("its sh:prefixes {v} is no IRI and no blank node"));
    }
    let mut seen: HashSet<Arc<str>> = HashSet::new();
    while let Some(n) = nodes.pop() {
        if !seen.insert(n.clone()) {
            continue;
        }
        nodes.extend(g.objects(&n, OWL_IMPORTS));
        for d in g.objects(&n, DECLARE) {
            if !is_resource(&d) {
                return Err(format!(
                    "the sh:declare {d} of {n} is no IRI and no blank node"
                ));
            }
            let prefix = typed(&exactly_one(g, &d, PREFIX)?, PREFIX, &[xsd::STRING])?;
            // A string is a mistake that the W3C's own vocabulary and shapes for shapes had.
            let types = [ANY_URI, xsd::STRING];
            let namespace = typed(&exactly_one(g, &d, NAMESPACE)?, NAMESPACE, &types)?;
            if !(prefix.is_empty() || is_prefix_name(&prefix)) {
                return Err(format!("{prefix:?} in <{PREFIX}> cannot be a prefix"));
            }
            check_absolute(&namespace)
                .map_err(|_| format!("{namespace:?} in <{NAMESPACE}> is not an IRI"))?;
            if let Some(other) = out.insert(prefix.clone(), namespace.clone())
                && other != namespace
            {
                return Err(format!(
                    "the prefix {prefix:?} stands for <{other}> and <{namespace}>"
                ));
            }
        }
    }
    Ok(out)
}

const ANY_URI: &str = "http://www.w3.org/2001/XMLSchema#anyURI";

/// The query at `node`: the value of `sh:select` or `sh:ask` with its prefixes.
fn query(
    g: &Triples,
    node: &str,
    kind: Kind,
    given: Vec<Arc<str>>,
    path: Option<&Path>,
) -> Checked<Prebound> {
    let p = match kind {
        Kind::Select => SELECT,
        Kind::Ask => ASK,
    };
    let text = typed(&exactly_one(g, node, p)?, p, &[xsd::STRING])?;
    Prebound::parse(&text, &prefixes(g, node)?, kind, given, path)
        .map_err(|why| format!("its <{p}> cannot be used: {why}"))
}

/// The value `node` of `sh:sparql` at the shape `shape`, whose path is `path`; `None` if it is
/// deactivated.
pub(crate) fn constraint(
    g: &Triples,
    shape: &str,
    node: &Arc<str>,
    path: Option<&Path>,
) -> Result<Option<SparqlConstraint>> {
    let compile = || -> Checked<Option<SparqlConstraint>> {
        if !is_resource(node) {
            return Err("it is no IRI and no blank node".into());
        }
        let constraint = SparqlConstraint {
            component: Cow::Borrowed(SPARQL_COMPONENT),
            source: Some(node.clone()),
            kind: Kind::Select,
            query: query(g, node, Kind::Select, vec![Arc::from("this")], path)?,
            parameters: Vec::new(),
            messages: messages(g, node)?,
        };
        Ok((!deactivated(g, node)?).then_some(constraint))
    };
    compile().map_err(|why| invalid("shape", shape, format!("its sh:sparql {node}: {why}")))
}

/// A parameter of a constraint component.
pub(crate) struct Parameter {
    /// The declaration, which has the constraints of a property shape for the values.
    pub(crate) node: Arc<str>,
    /// The predicate that gives a shape a value.
    pub(crate) path: Arc<str>,
    name: Arc<str>,
    optional: bool,
}

/// A SPARQL-based constraint component.
pub(crate) struct Component {
    pub(crate) node: Arc<str>,
    pub(crate) parameters: Vec<Parameter>,
    /// The validators to use, chosen by the kind of shape (section 6.2.3).
    node_validator: Option<Arc<str>>,
    property_validator: Option<Arc<str>>,
    validator: Option<Arc<str>>,
    messages: Arc<[Arc<str>]>,
}

/// The longest `NCNAME` at the end of an IRI that is "not immediately preceded by the first colon
/// in the IRI" (section 6.2.1).
fn local_name(iri: &str) -> &str {
    let colon = iri.find(':');
    let mut start = iri.len();
    for (i, c) in iri.char_indices().rev() {
        if !(is_pn_chars(c) || c == '.') {
            break;
        }
        if is_pn_chars_u(c) && !(i > 0 && colon == Some(i - 1)) {
            start = i;
        }
    }
    &iri[start..]
}

/// Whether `name` is a `VARNAME` of SPARQL.
fn is_variable_name(name: &str) -> bool {
    name.starts_with(|c: char| is_pn_chars_u(c) || c.is_ascii_digit())
        && name.chars().all(|c| is_pn_chars(c) && c != '-')
}

fn parameter(g: &Triples, node: &Arc<str>) -> Checked<Parameter> {
    if !is_resource(node) {
        return Err(format!(
            "its sh:parameter {node} is no IRI and no blank node"
        ));
    }
    let path = exactly_one(g, node, PATH)?;
    if path.starts_with("_:") || !is_resource(&path) {
        return Err(format!("the path {path} of the parameter {node} is no IRI"));
    }
    let name = local_name(&path);
    if !is_variable_name(name) {
        return Err(format!(
            "the parameter <{path}> has the name {name:?}, which no variable of SPARQL can have"
        ));
    }
    let reserved = [
        "this",
        "shapesGraph",
        "currentShape",
        "path",
        "PATH",
        "value",
    ];
    if reserved.contains(&name) {
        return Err(format!(
            "the parameter <{path}> has the name {name:?}, which is a variable of SHACL"
        ));
    }
    let optional = match at_most_one(g, node, OPTIONAL)? {
        None => false,
        Some(v) => {
            let lexical = typed(&v, OPTIONAL, &[xsd::BOOLEAN])?;
            match xsd::parse(&lexical, xsd::BOOLEAN) {
                Some(Ok(xsd::Value::Boolean(b))) => b,
                _ => return Err(format!("the sh:optional {v} of {node} is not a boolean")),
            }
        }
    };
    Ok(Parameter {
        node: node.clone(),
        name: name.into(),
        path,
        optional,
    })
}

/// The SHACL instances of the classes of validators.
struct Validators {
    select: BTreeSet<Arc<str>>,
    ask: BTreeSet<Arc<str>>,
    /// Those of SHACL JavaScript Extensions, which this library does not run.
    js: BTreeSet<Arc<str>>,
}

impl Component {
    /// The names of the variables that validators of this kind have values for.
    fn given(&self, kind: Kind) -> Vec<Arc<str>> {
        let mut given: Vec<Arc<str>> = vec![Arc::from("this")];
        if kind == Kind::Ask {
            given.push(Arc::from("value"));
        }
        given.extend(self.parameters.iter().map(|p| p.name.clone()));
        given
    }

    /// Checks the validators that are values of `p` and returns the one to use: the first of them
    /// by node ID that is a query.
    fn choose(&self, g: &Triples, all: &Validators, p: &str) -> Checked<Option<Arc<str>>> {
        let (kind, of_kind, class) = match p {
            VALIDATOR => (Kind::Ask, &all.ask, ASK_VALIDATOR),
            _ => (Kind::Select, &all.select, SELECT_VALIDATOR),
        };
        let mut chosen = None;
        for v in g.objects(&self.node, p) {
            if all.js.contains(&v) {
                continue;
            }
            if !of_kind.contains(&v) {
                return Err(format!("the value {v} of <{p}> is not of type <{class}>"));
            }
            let wrong = |why: String| format!("the validator {v}: {why}");
            query(g, &v, kind, self.given(kind), None).map_err(wrong)?;
            messages(g, &v).map_err(wrong)?;
            chosen = chosen.or(Some(v));
        }
        Ok(chosen)
    }

    fn compile(g: &Triples, node: &Arc<str>, all: &Validators) -> Checked<Component> {
        if node.starts_with("_:") {
            return Err("it is not an IRI".into());
        }
        let mut parameters = Vec::new();
        let mut names = HashSet::new();
        for p in g.objects(node, PARAMETER) {
            let p = parameter(g, &p)?;
            if !names.insert(p.name.clone()) {
                return Err(format!("two of its parameters have the name {:?}", p.name));
            }
            parameters.push(p);
        }
        if parameters.iter().all(|p| p.optional) {
            return Err("it has no parameter that is not optional".into());
        }
        if let Some(l) = g.objects(node, LABEL_TEMPLATE).iter().find(|l| !text(l)) {
            return Err(format!("its sh:labelTemplate {l} is not a text"));
        }
        let mut c = Component {
            node: node.clone(),
            parameters,
            node_validator: None,
            property_validator: None,
            validator: None,
            messages: messages(g, node)?,
        };
        c.node_validator = c.choose(g, all, NODE_VALIDATOR)?;
        c.property_validator = c.choose(g, all, PROPERTY_VALIDATOR)?;
        c.validator = c.choose(g, all, VALIDATOR)?;
        Ok(c)
    }

    /// Whether `shape` has a value for every parameter that is not optional, which declares a
    /// constraint.
    pub(crate) fn applies(&self, g: &Triples, shape: &str) -> bool {
        let mut mandatory = self.parameters.iter().filter(|p| !p.optional);
        mandatory.all(|p| !g.objects(shape, &p.path).is_empty())
    }

    /// The constraints of this kind that `shape` declares, whose path is `path`.
    pub(crate) fn constraints(
        &self,
        g: &Triples,
        shape: &str,
        path: Option<&Path>,
    ) -> Result<Vec<SparqlConstraint>> {
        if !self.applies(g, shape) {
            return Ok(Vec::new());
        }
        // One constraint for each value of a single parameter, and one for the values of several.
        let mut declared: Vec<Vec<(Arc<str>, Arc<str>)>> = vec![Vec::new()];
        for p in &self.parameters {
            let values = g.objects(shape, &p.path);
            if self.parameters.len() == 1 {
                declared = values
                    .into_iter()
                    .map(|v| vec![(p.name.clone(), v)])
                    .collect();
                continue;
            }
            if values.len() > 1 {
                let why = format!(
                    "it has several values for <{}>, but <{}> has several parameters",
                    p.path, self.node
                );
                return Err(invalid("shape", shape, why));
            }
            let value = values.into_iter().map(|v| (p.name.clone(), v));
            declared[0].extend(value);
        }
        let special = match path {
            Some(_) => &self.property_validator,
            None => &self.node_validator,
        };
        let (kind, node) = match (special, &self.validator) {
            (Some(v), _) => (Kind::Select, v),
            (None, Some(v)) => (Kind::Ask, v),
            // "If no suitable validator can be found, a SHACL-SPARQL processor ignores the
            // constraint."
            (None, None) => return Ok(Vec::new()),
        };
        let wrong = |why: String| invalid("constraint component", &self.node, why);
        let query = query(g, node, kind, self.given(kind), path).map_err(wrong)?;
        let mut messages = messages(g, node).map_err(wrong)?;
        if messages.is_empty() {
            messages = self.messages.clone();
        }
        let constraint = |parameters| SparqlConstraint {
            component: Cow::Owned(self.node.to_string()),
            source: None,
            kind,
            query: query.clone(),
            parameters,
            messages: messages.clone(),
        };
        Ok(declared.into_iter().map(constraint).collect())
    }
}

/// The constraint components that the shapes graph defines. Those of SHACL itself are built in,
/// whatever it says about them.
pub(crate) fn components(g: &Triples) -> Result<Vec<Component>> {
    let all = Validators {
        select: g.instances(SELECT_VALIDATOR),
        ask: g.instances(ASK_VALIDATOR),
        js: g.instances(JS_VALIDATOR),
    };
    let nodes = g.instances(CONSTRAINT_COMPONENT);
    let own = nodes.iter().filter(|node| !node.starts_with(super::SH));
    own.map(|node| {
        Component::compile(g, node, &all).map_err(|why| invalid("constraint component", node, why))
    })
    .collect()
}

// ----- validation -----

/// Begins the labels that blank nodes of the shapes graph have in queries if they are none of the data.
/// (An evaluation knows terms by their node IDs alone.) No label of RDF has this character, so the data
/// has no such node, inside a triple term either, and these are the last ones in every order.
pub(crate) const MARK: char = char::MAX;

/// The node ID for queries of the term `id` of the shapes graph; `None` if it is the same.
fn marked(id: &str, shared: &Shared) -> Option<Arc<str>> {
    let mut mark = |label: &str| (!shared.has(label)).then(|| format!("{MARK}{label}"));
    with_labels(id, &mut mark).map(Arc::from)
}

/// The inverse of [`marked`].
fn unmarked(id: &str) -> Option<Arc<str>> {
    let mut own = |label: &str| label.strip_prefix(MARK).map(str::to_string);
    with_labels(id, &mut own).map(Arc::from)
}

/// A named graph of the query dataset, separate from the data even when their names coincide.
pub(crate) struct ShapesGraph {
    pub(crate) name: Arc<str>,
    triples: super::shapes::GraphTriples,
    shared: Shared,
}

impl ShapesGraph {
    pub(crate) fn range(&self, subject: Option<&str>) -> std::ops::Range<usize> {
        let Some(id) = subject else {
            return 0..self.triples.len();
        };
        let plain = unmarked(id);
        let s = plain.as_deref().unwrap_or(id);
        self.triples.partition_point(|t| &*t[0] < s)..self.triples.partition_point(|t| &*t[0] <= s)
    }

    pub(crate) fn triple(&self, at: usize) -> [Arc<str>; 3] {
        self.triples[at]
            .each_ref()
            .map(|id| marked(id, &self.shared).unwrap_or_else(|| id.clone()))
    }
}

/// A solution, as the rules for results see it: the values by name.
struct Solution<'a> {
    names: &'a [Arc<str>],
    row: &'a [Option<Arc<str>>],
    parameters: &'a [(Arc<str>, Arc<str>)],
    /// See [`ValidationResult::marked`].
    marked: Option<Arc<str>>,
}

impl Solution<'_> {
    fn get(&self, name: &str) -> Option<&Arc<str>> {
        let at = self.names.iter().position(|n| &**n == name);
        at.and_then(|i| self.row[i].as_ref())
    }

    /// `text` with the names of variables in braces, `{?name}` or `{$name}`, replaced by their
    /// values. A name without a value stays as it is.
    fn fill(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let (before, block) = rest.split_at(start);
            out.push_str(before);
            let name = block[1..].strip_prefix(['?', '$']);
            let name = name.and_then(|n| n.split_once('}')).map(|(n, _)| n);
            let parameter = |n: &str| {
                let found = self.parameters.iter().find(|(p, _)| &**p == n);
                found.map(|(_, v)| v)
            };
            match name.and_then(|n| Some((n, self.get(n).or_else(|| parameter(n))?))) {
                Some((name, value)) => {
                    match literal(value) {
                        Some(l) => out.push_str(&l.lexical),
                        None => out.push_str(value),
                    }
                    rest = &block[name.len() + 3..];
                }
                None => {
                    out.push('{');
                    rest = &block[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    /// A message with the values of the solution in it.
    fn message(&self, m: &Arc<str>) -> Result<Arc<str>> {
        if !(m.contains("{?") || m.contains("{$")) {
            return Ok(m.clone());
        }
        let Term::Literal(l) = Term::from_node_id(m)? else {
            return Ok(m.clone());
        };
        let text = self.fill(l.lexical());
        let filled = match (l.language(), l.direction()) {
            (Some(tag), Some(direction)) => Literal::dir_lang(&text, tag, direction)?,
            (Some(tag), None) => Literal::lang(&text, tag)?,
            (None, _) => Literal::string(&text),
        };
        Ok(Term::Literal(filled).to_node_id().into())
    }
}

/// `?message` as a message: a text as it is and another term as a string.
fn bound_message(value: &Arc<str>) -> Result<Option<Arc<str>>> {
    if text(value) {
        return Ok(Some(value.clone()));
    }
    let string = match (kind(value), literal(value)) {
        (KIND_LITERAL, Some(l)) => l.lexical.into_owned(),
        (KIND_IRI, _) => value.to_string(),
        _ => return Ok(None),
    };
    Ok(Some(
        Term::Literal(Literal::string(&string)).to_node_id().into(),
    ))
}

impl Eval<'_, '_> {
    /// The results of a query for `focus`, whose value nodes are `values`. After an error, which
    /// [`Eval::error`] keeps, there are none.
    pub(crate) fn query(
        &mut self,
        c: &SparqlConstraint,
        shape: &Shape,
        focus: &Arc<str>,
        values: &[Arc<str>],
    ) -> Vec<ValidationResult> {
        if self.error.is_some() {
            return Vec::new();
        }
        let results = self.try_query(c, shape, focus, values);
        results.unwrap_or_else(|e| {
            self.error = Some(match e {
                Error::LimitExceeded(message) => {
                    Error::LimitExceeded(format!("at the shape {}: {message}", shape.node))
                }
                other => other,
            });
            Vec::new()
        })
    }

    fn try_query(
        &mut self,
        c: &SparqlConstraint,
        shape: &Shape,
        focus: &Arc<str>,
        values: &[Arc<str>],
    ) -> Result<Vec<ValidationResult>> {
        let runner = match &mut self.runner {
            Some(r) => r,
            none => {
                let mut runner = self.data.runner()?;
                runner.set_max_solutions(self.max_solutions);
                none.insert(runner)
            }
        };
        let before = runner.work();
        let this: Arc<str> = "this".into();
        let mut out = Vec::new();
        let mut given = c.parameters.clone();
        if c.reads_shapes() && !runner.has_shapes() {
            let name = given
                .iter()
                .find(|(v, _)| &**v == "shapesGraph")
                .unwrap()
                .1
                .clone();
            runner.set_shapes(ShapesGraph {
                name,
                triples: self.c.graph.clone().expect("a query reads the shapes"),
                shared: self.shared.clone(),
            });
        }
        let mut any_marked = c.reads_shapes();
        for (_, v) in &mut given {
            if let Some(new) = marked(v, self.shared) {
                *v = new;
                any_marked = true;
            }
        }
        given.push((this.clone(), focus.clone()));
        if c.kind == Kind::Ask {
            let names = [this, Arc::from("value")];
            for v in values {
                given.truncate(c.parameters.len() + 1);
                given.push((names[1].clone(), v.clone()));
                if runner.run(&c.query, &given)? == Answer::Boolean(false) {
                    let row = [Some(focus.clone()), Some(v.clone())];
                    let solution = Solution {
                        names: &names,
                        row: &row,
                        parameters: &c.parameters,
                        marked: None,
                    };
                    out.push(result(c, shape, focus, &solution)?);
                }
            }
        } else if let Answer::Solutions(names, mut rows) = runner.run(&c.query, &given)? {
            let value = names.iter().position(|n| &**n == "value");
            for row in &mut rows {
                poll();
                let mut marked = None;
                if any_marked {
                    for (i, v) in row.iter_mut().enumerate() {
                        let Some(own) = v.as_ref().and_then(|v| unmarked(v)) else {
                            continue;
                        };
                        let before = v.replace(own);
                        if Some(i) == value {
                            marked = before;
                        }
                    }
                }
                let solution = Solution {
                    names: &names,
                    row,
                    parameters: &c.parameters,
                    marked,
                };
                let failure = solution.get("failure").and_then(|v| literal(v));
                if failure.is_some_and(|l| {
                    let value = xsd::parse(&l.lexical, l.datatype);
                    matches!(value, Some(Ok(xsd::Value::Boolean(true))))
                }) {
                    return Err(Error::InvalidArgument(format!(
                        "the validation failed: for the focus node {focus} a solution of the query \
                         of {} at the shape {} has true as its ?failure",
                        c.source.as_deref().unwrap_or(&c.component),
                        shape.node
                    )));
                }
                out.push(result(c, shape, focus, &solution)?);
            }
        }
        self.work += runner.work() - before;
        Ok(out)
    }
}

/// The result of a solution, by the rules of section 5.3.2.
fn result(
    c: &SparqlConstraint,
    shape: &Shape,
    focus: &Arc<str>,
    solution: &Solution<'_>,
) -> Result<ValidationResult> {
    let path = match solution.get("path") {
        Some(p) if kind(p) == KIND_IRI => Some(Arc::new(Path::Predicate(p.clone()))),
        _ => shape.path.clone(),
    };
    // A node shape has the focus node as its value node.
    let value = solution
        .get("value")
        .or(shape.path.is_none().then_some(focus));
    let bound = match solution.get("message") {
        Some(m) => bound_message(m)?,
        None => None,
    };
    let messages = match &bound {
        Some(m) => std::slice::from_ref(m),
        None if !c.messages.is_empty() => &c.messages[..],
        None => &shape.messages[..],
    };
    let messages: Result<Vec<Arc<str>>> = messages.iter().map(|m| solution.message(m)).collect();
    Ok(ValidationResult {
        focus_node: focus.clone(),
        path,
        value: value.cloned(),
        marked: solution.marked.clone(),
        source_shape: shape.node.clone(),
        component: c.component.clone(),
        source_constraint: c.source.clone(),
        severity: shape.severity.clone(),
        messages: messages?.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_names_are_local_names_of_iris() {
        for (iri, name) in [
            ("http://ex/ns#lang", "lang"),
            ("http://ex/ns#2nd", "nd"),
            ("http://ex/a.b-c", "a.b-c"),
            ("http://ex/größe", "größe"),
            ("http://ex/", ""),
            ("http://ex/p%20q", "q"),
            // Not after the first colon.
            ("urn:lang", "ang"),
            ("urn:x:lang", "lang"),
            ("urn:x", ""),
        ] {
            assert_eq!(local_name(iri), name, "{iri}");
        }
        for (name, ok) in [
            ("lang", true),
            ("größe", true),
            ("_1", true),
            ("a.b", false),
            ("a-b", false),
            ("", false),
        ] {
            assert_eq!(is_variable_name(name), ok, "{name}");
        }
    }

    #[test]
    fn messages_hold_the_values_of_a_solution() {
        let names = ["this", "value", "none"].map(Arc::from);
        let row = [
            Some(Arc::from("http://ex/a")),
            Some(Arc::from("\"a \\\"b\\\"\"@en")),
            None,
        ];
        let parameters = [(Arc::from("max"), Arc::from("\"{?this}\""))];
        let solution = Solution {
            names: &names,
            row: &row,
            parameters: &parameters,
            marked: None,
        };
        for (template, filled) in [
            (
                "{?this}: {$value} > {?max}",
                "http://ex/a: a \"b\" > {?this}",
            ),
            // What is no name of a variable with a value stays.
            (
                "{?none} {?other} {this} {?this {{$this}} }{",
                "{?none} {?other} {this} {?this {http://ex/a} }{",
            ),
            ("{?}{$}{", "{?}{$}{"),
        ] {
            assert_eq!(solution.fill(template), filled);
        }
        let message = |m: &str| solution.message(&Arc::from(m)).unwrap().to_string();
        assert_eq!(message("\"{?value}!\"@de"), "\"a \\\"b\\\"!\"@de");
        assert_eq!(message("\"{?this}\"@ar--rtl"), "\"http://ex/a\"@ar--rtl");
        let bound = |v: &str| bound_message(&Arc::from(v)).unwrap();
        assert_eq!(bound("\"a\"@en").as_deref(), Some("\"a\"@en"));
        let number = "\"5\"^^<http://www.w3.org/2001/XMLSchema#integer>";
        assert_eq!(bound(number).as_deref(), Some("\"5\""));
        assert_eq!(bound("http://ex/a").as_deref(), Some("\"http://ex/a\""));
        assert_eq!(bound("_:b"), None);
    }
}
