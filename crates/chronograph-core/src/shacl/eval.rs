//! Validation of focus nodes against compiled shapes on one version of the data graph.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::ValidationResult;
use super::data::Data;
use super::path::Path;
use super::shapes::{
    Bound, Compiled, Constraint, KIND_BLANK, KIND_IRI, KIND_LITERAL, Shape, ShapeId,
};
use super::vocab::*;
use crate::error::Error;
use crate::rdf::blank::Shared;
use crate::rdf::{RDF_DIR_LANG_STRING, RDF_LANG_STRING, RDF_TYPE, TermRef, xsd};
use crate::sparql::prebound::Runner;

/// The parts of a literal node ID.
pub(crate) struct Lit<'a> {
    pub(crate) lexical: Cow<'a, str>,
    pub(crate) datatype: &'a str,
    pub(crate) language: Option<&'a str>,
}

/// Splits the canonical form of a literal node ID (`None` for other terms).
pub(crate) fn literal(id: &str) -> Option<Lit<'_>> {
    if !id.starts_with('"') {
        return None;
    }
    if id.contains('\\') {
        return match TermRef::parse(id).ok()? {
            TermRef::Literal(l) => Some(Lit {
                lexical: l.lexical,
                datatype: l.datatype,
                language: l.language,
            }),
            _ => None,
        };
    }
    let end = id[1..].find('"')? + 1;
    let lexical = Cow::Borrowed(&id[1..end]);
    let rest = &id[end + 1..];
    if let Some(dt) = rest.strip_prefix("^^<") {
        return Some(Lit {
            lexical,
            datatype: dt.strip_suffix('>')?,
            language: None,
        });
    }
    if let Some(tag) = rest.strip_prefix('@') {
        return Some(match tag.split_once("--") {
            Some((lang, _)) => Lit {
                lexical,
                datatype: RDF_DIR_LANG_STRING,
                language: Some(lang),
            },
            None => Lit {
                lexical,
                datatype: RDF_LANG_STRING,
                language: Some(tag),
            },
        });
    }
    Some(Lit {
        lexical,
        datatype: xsd::STRING,
        language: None,
    })
}

/// The node kind bit of a node ID (0 for triple terms, which SHACL 1.0 does not know).
pub(crate) fn kind(id: &str) -> u8 {
    if id.starts_with("_:") {
        KIND_BLANK
    } else if id.starts_with('"') {
        KIND_LITERAL
    } else if id.starts_with("<<(") {
        0
    } else {
        KIND_IRI
    }
}

/// `str()` of a node: the IRI or the lexical form (`None` for blank nodes and triple terms).
fn string_of(id: &str) -> Option<Cow<'_, str>> {
    match kind(id) {
        KIND_IRI => Some(Cow::Borrowed(id)),
        KIND_LITERAL => literal(id).map(|l| l.lexical),
        _ => None,
    }
}

fn value_of(id: &str) -> Option<xsd::Value> {
    let l = literal(id)?;
    xsd::parse(&l.lexical, l.datatype)?.ok()
}

/// The SPARQL ordering of two nodes (`None` when they cannot be compared).
fn compare_nodes(a: &str, b: &str) -> Option<Ordering> {
    xsd::compare(&value_of(a)?, &value_of(b)?)
}

fn compare_bound(v: &str, bound: &Bound) -> Option<Ordering> {
    xsd::compare(&value_of(v)?, bound.value.as_ref()?)
}

/// `langMatches` (basic filtering, RFC 4647): both in lower case.
fn lang_matches(tag: &str, range: &str) -> bool {
    if range == "*" {
        return !tag.is_empty();
    }
    tag == range
        || (tag.len() > range.len()
            && tag.starts_with(range)
            && tag.as_bytes()[range.len()] == b'-')
}

/// Whether a literal is in the value space of its datatype, as far as it can be checked.
fn well_formed(lexical: &str, datatype: &str) -> bool {
    xsd::is_well_formed(lexical, datatype).unwrap_or(true)
}

/// A shape and a node.
type Pair = (ShapeId, Arc<str>);

/// The greatest solution of a cycle of shapes for the nodes that one node leads to (see
/// `shapes::check_cycle`). Every pair is assumed to conform until its evaluation says otherwise, and
/// then those that relied on it are evaluated again. References are not negative, so what a pair fails
/// under an assumption it fails without it.
struct Solver {
    cycle: u32,
    /// The pairs in the order in which they were first read, and whether they conform.
    pairs: Vec<(Pair, bool)>,
    numbers: HashMap<Pair, usize>,
    /// The pairs whose evaluation relied on a pair.
    readers: Vec<HashSet<usize>>,
    /// The pairs to evaluate, the last one first: a pair waits for those it leads to. Otherwise a node
    /// with many values would be evaluated again for each one of them that fails.
    queue: BTreeSet<usize>,
    current: usize,
}

impl Solver {
    fn new(cycle: u32, start: &Pair) -> Solver {
        let mut solver = Solver {
            cycle,
            pairs: Vec::new(),
            numbers: HashMap::new(),
            readers: Vec::new(),
            queue: BTreeSet::new(),
            current: 0,
        };
        solver.read(start);
        solver
    }

    /// Whether `pair` conforms as far as it is known, for the current pair.
    fn read(&mut self, pair: &Pair) -> bool {
        let n = *self.numbers.entry(pair.clone()).or_insert_with(|| {
            self.pairs.push((pair.clone(), true));
            self.readers.push(HashSet::new());
            self.queue.insert(self.pairs.len() - 1);
            self.pairs.len() - 1
        });
        let conforms = self.pairs[n].1;
        if conforms {
            self.readers[n].insert(self.current);
        }
        conforms
    }

    /// The next pair to evaluate.
    fn next(&mut self) -> Option<Pair> {
        self.current = self.queue.pop_last()?;
        Some(self.pairs[self.current].0.clone())
    }

    /// The current pair does not conform.
    fn reject(&mut self) {
        self.pairs[self.current].1 = false;
        for reader in std::mem::take(&mut self.readers[self.current]) {
            if self.pairs[reader].1 {
                self.queue.insert(reader);
            }
        }
    }
}

/// One validation run on one version: caches of class hierarchies and conformance checks.
pub(crate) struct Eval<'c, 'd> {
    pub(crate) c: &'c Compiled,
    pub(crate) data: Data<'d>,
    /// The blank nodes of the shapes graph that are blank nodes of the data. Others are none, whatever
    /// their labels are.
    pub(crate) shared: &'c Shared,
    pub(crate) work: u64,
    supers: HashMap<Arc<str>, Arc<HashSet<Arc<str>>>>,
    conformance: HashMap<Pair, bool>,
    /// The cycles of shapes that are being solved, each for a shape of the one before.
    solvers: Vec<Solver>,
    /// Recursive property shapes and the focus nodes that they still have to be reported for.
    pending: Vec<Pair>,
    /// Runs the SPARQL queries of constraints, from the first one on.
    pub(crate) runner: Option<Runner>,
    pub(crate) max_solutions: Option<u64>,
    /// The first error of a query. The results are not complete then.
    pub(crate) error: Option<Error>,
}

impl<'c, 'd> Eval<'c, 'd> {
    pub(crate) fn new(c: &'c Compiled, data: Data<'d>, shared: &'c Shared) -> Self {
        Eval {
            c,
            data,
            shared,
            work: 0,
            supers: HashMap::new(),
            conformance: HashMap::new(),
            solvers: Vec::new(),
            pending: Vec::new(),
            runner: None,
            max_solutions: None,
            error: None,
        }
    }

    /// The superclasses of `class` (`rdfs:subClassOf+`).
    fn supers(&mut self, class: &Arc<str>) -> Arc<HashSet<Arc<str>>> {
        if let Some(s) = self.supers.get(class) {
            return s.clone();
        }
        let out = Arc::new(self.above([class.clone()]));
        self.supers.insert(class.clone(), out.clone());
        out
    }

    /// The classes above some of `classes` (`rdfs:subClassOf+`).
    pub(crate) fn above(
        &mut self,
        classes: impl IntoIterator<Item = Arc<str>>,
    ) -> HashSet<Arc<str>> {
        let mut seen: HashSet<Arc<str>> = HashSet::new();
        let mut queue: VecDeque<Arc<str>> = classes.into_iter().collect();
        while let Some(c) = queue.pop_front() {
            for s in self.data.objects(&c, RDFS_SUB_CLASS_OF, &mut self.work) {
                if seen.insert(s.clone()) {
                    queue.push_back(s);
                }
            }
        }
        seen
    }

    /// Whether `v` is a SHACL instance of `class` (`rdf:type/rdfs:subClassOf*`).
    pub(crate) fn is_instance(&mut self, v: &Arc<str>, class: &str) -> bool {
        if kind(v) == KIND_LITERAL {
            return false;
        }
        if let Data::Entailed(d) = &self.data {
            return d.contains(v, RDF_TYPE, class, &mut self.work);
        }
        for t in self.data.objects(v, RDF_TYPE, &mut self.work) {
            if &*t == class || self.supers(&t).contains(class) {
                return true;
            }
        }
        false
    }

    /// The classes that the SHACL instances of `class` have as types: `class` and its subclasses
    /// (`^rdfs:subClassOf*`), or `class` alone where entailment gives it to the others.
    pub(crate) fn subclasses(&mut self, class: &str) -> BTreeSet<Arc<str>> {
        if let Data::Entailed(_) = &self.data {
            return BTreeSet::from([Arc::from(class)]);
        }
        let mut seen: BTreeSet<Arc<str>> = BTreeSet::new();
        let mut queue: VecDeque<Arc<str>> = VecDeque::from([Arc::from(class)]);
        while let Some(c) = queue.pop_front() {
            if seen.insert(c.clone()) {
                queue.extend(self.data.subjects(&c, RDFS_SUB_CLASS_OF, &mut self.work));
            }
        }
        seen
    }

    /// Every focus node of a root shape, sorted.
    pub(crate) fn focus_nodes(&mut self, root: ShapeId) -> BTreeSet<Arc<str>> {
        let t = &self.c.shapes[root as usize].targets;
        let mut out: BTreeSet<Arc<str>> = t.nodes.iter().cloned().collect();
        for class in &t.classes {
            for c in self.subclasses(class) {
                out.extend(self.data.subjects(&c, RDF_TYPE, &mut self.work));
            }
        }
        for p in &t.subjects_of {
            out.extend(
                self.data
                    .with_predicate(p, &mut self.work)
                    .into_iter()
                    .inspect(|_| crate::cancel::poll())
                    .map(|(s, _)| s),
            );
        }
        for p in &t.objects_of {
            out.extend(
                self.data
                    .with_predicate(p, &mut self.work)
                    .into_iter()
                    .inspect(|_| crate::cancel::poll())
                    .map(|(_, o)| o),
            );
        }
        out
    }

    /// Whether `f` is a focus node of a root shape.
    pub(crate) fn is_focus(&mut self, root: ShapeId, f: &Arc<str>) -> bool {
        let t = &self.c.shapes[root as usize].targets;
        if t.nodes.iter().any(|n| n == f) {
            return true;
        }
        for class in &t.classes {
            if self.is_instance(f, class) {
                return true;
            }
        }
        for p in &t.subjects_of {
            if self.data.has_object(f, p, &mut self.work) {
                return true;
            }
        }
        for p in &t.objects_of {
            if self.data.has_subject(f, p, &mut self.work) {
                return true;
            }
        }
        false
    }

    /// The results of validating `focus` against shape `s`.
    pub(crate) fn validate(&mut self, s: ShapeId, focus: &Arc<str>) -> Vec<ValidationResult> {
        let mut out = Vec::new();
        self.run(s, focus, &mut out, false);
        // Recursive property shapes can lead back to a node, so each is reported once for it.
        let mut seen: HashSet<Pair> = HashSet::from([(s, focus.clone())]);
        while let Some(pair) = self.pending.pop() {
            crate::cancel::poll();
            if seen.insert(pair.clone()) {
                self.run(pair.0, &pair.1, &mut out, false);
            }
        }
        out
    }

    /// Whether `v` conforms to shape `s` (no result at all, whatever the severity).
    pub(crate) fn conforms(&mut self, s: ShapeId, v: &Arc<str>) -> bool {
        if let Some(&c) = self.conformance.get(&(s, v.clone())) {
            return c;
        }
        if let Some(cycle) = self.c.shapes[s as usize].cycle {
            return self.conforms_in_cycle(cycle, (s, v.clone()));
        }
        let mut scratch = Vec::new();
        let ok = !self.run(s, v, &mut scratch, true);
        self.conformance.insert((s, v.clone()), ok);
        ok
    }

    fn conforms_in_cycle(&mut self, cycle: u32, pair: Pair) -> bool {
        if let Some(solver) = self.solvers.last_mut()
            && solver.cycle == cycle
        {
            return solver.read(&pair);
        }
        self.solvers.push(Solver::new(cycle, &pair));
        while let Some((s, v)) = self.solvers.last_mut().and_then(Solver::next) {
            if self.run(s, &v, &mut Vec::new(), true) {
                self.solvers.last_mut().expect("this solver").reject();
            }
        }
        let solver = self.solvers.pop().expect("this solver");
        self.conformance.extend(solver.pairs);
        self.conformance[&pair]
    }

    fn value_nodes(&mut self, shape: &Shape, focus: &Arc<str>) -> Vec<Arc<str>> {
        match &shape.path {
            Some(_) => {
                self.c
                    .access
                    .values(shape.start, shape.value, focus, &self.data, &mut self.work)
            }
            None => vec![focus.clone()],
        }
    }

    /// Validates `focus` against shape `s`, appending results to `out`. Returns whether there was a
    /// result. With `first` nobody needs the others, so it stops at the first one, unless a query can
    /// still signal a failure: that is an error whatever the results are.
    ///
    /// Shapes nest, and so do these calls. What does not lead to other shapes is done elsewhere
    /// ([`Eval::check`], [`fail`]), so that a level takes little of the stack.
    fn run(
        &mut self,
        s: ShapeId,
        focus: &Arc<str>,
        out: &mut Vec<ValidationResult>,
        first: bool,
    ) -> bool {
        let c = self.c;
        let shape = &c.shapes[s as usize];
        if shape.deactivated {
            return false;
        }
        let values = self.value_nodes(shape, focus);
        crate::cancel::poll_by(1 + values.len() * shape.constraints.len());
        let start = out.len();
        let stop = first && !shape.can_fail;
        let mut failed = false;
        for constraint in &shape.constraints {
            match constraint {
                Constraint::Property(t) => {
                    let recursive = c.shapes[*t as usize].cycle.is_some();
                    for v in &values {
                        if recursive && !first {
                            self.pending.push((*t, v.clone()));
                            continue;
                        }
                        failed |= if recursive {
                            !self.conforms(*t, v)
                        } else {
                            self.run(*t, v, out, first)
                        };
                        if failed && stop {
                            return true;
                        }
                    }
                }
                Constraint::Not(_)
                | Constraint::And(_)
                | Constraint::Or(_)
                | Constraint::Xone(_)
                | Constraint::Node(_) => {
                    for v in &values {
                        if let Some(component) = self.fails(constraint, v) {
                            fail(shape, focus, Some(v), component, out);
                            if stop {
                                return true;
                            }
                        }
                    }
                }
                Constraint::QualifiedMin {
                    shape: t,
                    count,
                    siblings,
                }
                | Constraint::QualifiedMax {
                    shape: t,
                    count,
                    siblings,
                } => {
                    let mut n = 0u64;
                    for v in &values {
                        let mut counts = self.conforms(*t, v);
                        for s in siblings {
                            if !counts && !shape.can_fail {
                                break;
                            }
                            counts &= !self.conforms(*s, v);
                        }
                        n += u64::from(counts);
                    }
                    let (ok, component) = match constraint {
                        Constraint::QualifiedMin { .. } => {
                            (n >= *count, QUALIFIED_MIN_COUNT_COMPONENT)
                        }
                        _ => (n <= *count, QUALIFIED_MAX_COUNT_COMPONENT),
                    };
                    if !ok {
                        fail(shape, focus, None, component, out);
                    }
                }
                _ => self.check(constraint, shape, focus, &values, out, stop),
            }
            if stop && out.len() > start {
                return true;
            }
        }
        failed || out.len() > start
    }

    /// The component that `v` fails if `constraint` combines other shapes and `v` does not conform.
    fn fails(&mut self, constraint: &Constraint, v: &Arc<str>) -> Option<&'static str> {
        let (ok, component) = match constraint {
            Constraint::Not(t) => (!self.conforms(*t, v), NOT_COMPONENT),
            Constraint::Node(t) => (self.conforms(*t, v), NODE_COMPONENT),
            Constraint::And(ts) | Constraint::Or(ts) | Constraint::Xone(ts) => {
                let mut n = 0;
                for t in ts {
                    n += usize::from(self.conforms(*t, v));
                }
                match constraint {
                    Constraint::And(_) => (n == ts.len(), AND_COMPONENT),
                    Constraint::Or(_) => (n > 0, OR_COMPONENT),
                    _ => (n == 1, XONE_COMPONENT),
                }
            }
            _ => unreachable!("`run` asks for those above"),
        };
        (!ok).then_some(component)
    }

    /// Why `focus`, or its value node `value`, fails `component` of shape `s`: the results of the shapes
    /// inside for the nodes that should conform to them, sorted and each once. Nothing if nodes conform
    /// that should not, or if the component does not fail (see [`super::Validator::explain`]).
    pub(crate) fn reasons(
        &mut self,
        s: ShapeId,
        component: &str,
        focus: &Arc<str>,
        value: Option<&Arc<str>>,
    ) -> Vec<ValidationResult> {
        let c = self.c;
        let shape = &c.shapes[s as usize];
        let mut out = Vec::new();
        for constraint in shape.constraints.iter().filter(|_| !shape.deactivated) {
            let (shapes, any): (&[ShapeId], _) = match constraint {
                Constraint::Node(t) if component == NODE_COMPONENT => {
                    (std::slice::from_ref(t), false)
                }
                Constraint::And(ts) if component == AND_COMPONENT => (ts, false),
                Constraint::Or(ts) if component == OR_COMPONENT => (ts, true),
                Constraint::Xone(ts) if component == XONE_COMPONENT => (ts, true),
                Constraint::QualifiedMin {
                    shape: t,
                    count,
                    siblings,
                } if component == QUALIFIED_MIN_COUNT_COMPONENT && value.is_none() => {
                    let values = self.value_nodes(shape, focus);
                    let mut n = 0u64;
                    for v in &values {
                        let counts =
                            self.conforms(*t, v) && !siblings.iter().any(|s| self.conforms(*s, v));
                        n += u64::from(counts);
                    }
                    for v in values.iter().filter(|_| n < *count) {
                        if !self.conforms(*t, v) {
                            out.extend(self.validate(*t, v));
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            let Some(v) = value else { continue };
            // With `any` one shape to which the value conforms is enough, or one of too many.
            if any && shapes.iter().any(|t| self.conforms(*t, v)) {
                continue;
            }
            for t in shapes {
                if !self.conforms(*t, v) {
                    out.extend(self.validate(*t, v));
                }
            }
        }
        crate::cancel::stable_sort_by(&mut out, Ord::cmp);
        out.dedup();
        out
    }

    /// The part of [`Eval::run`] for a constraint that refers to no other shape.
    #[inline(never)]
    fn check(
        &mut self,
        constraint: &Constraint,
        shape: &Shape,
        focus: &Arc<str>,
        values: &[Arc<str>],
        out: &mut Vec<ValidationResult>,
        first: bool,
    ) {
        macro_rules! emit {
            ($value:expr, $component:expr) => {{
                fail(shape, focus, $value, $component, out);
                if first {
                    return;
                }
            }};
        }
        match constraint {
            Constraint::Class(class) => {
                for v in values {
                    if !self.is_instance(v, class) {
                        emit!(Some(v), CLASS_COMPONENT);
                    }
                }
            }
            Constraint::Datatype(d) => {
                for v in values {
                    let ok = literal(v).is_some_and(|l| {
                        l.datatype == &**d && (l.language.is_some() || well_formed(&l.lexical, d))
                    });
                    if !ok {
                        emit!(Some(v), DATATYPE_COMPONENT);
                    }
                }
            }
            Constraint::NodeKind(bits) => {
                for v in values {
                    if kind(v) & bits == 0 {
                        emit!(Some(v), NODE_KIND_COMPONENT);
                    }
                }
            }
            Constraint::MinCount(n) => {
                if (values.len() as u64) < *n {
                    emit!(None, MIN_COUNT_COMPONENT);
                }
            }
            Constraint::MaxCount(n) => {
                if (values.len() as u64) > *n {
                    emit!(None, MAX_COUNT_COMPONENT);
                }
            }
            Constraint::MinExclusive(b)
            | Constraint::MinInclusive(b)
            | Constraint::MaxExclusive(b)
            | Constraint::MaxInclusive(b) => {
                let (accept, component): (&[Ordering], _) = match constraint {
                    Constraint::MinExclusive(_) => (&[Ordering::Greater], MIN_EXCLUSIVE_COMPONENT),
                    Constraint::MinInclusive(_) => (
                        &[Ordering::Greater, Ordering::Equal],
                        MIN_INCLUSIVE_COMPONENT,
                    ),
                    Constraint::MaxExclusive(_) => (&[Ordering::Less], MAX_EXCLUSIVE_COMPONENT),
                    _ => (&[Ordering::Less, Ordering::Equal], MAX_INCLUSIVE_COMPONENT),
                };
                for v in values {
                    if !compare_bound(v, b).is_some_and(|o| accept.contains(&o)) {
                        emit!(Some(v), component);
                    }
                }
            }
            Constraint::MinLength(n) | Constraint::MaxLength(n) => {
                let min = matches!(constraint, Constraint::MinLength(_));
                for v in values {
                    let ok = string_of(v).is_some_and(|s| {
                        let len = s.chars().count() as u64;
                        if min { len >= *n } else { len <= *n }
                    });
                    if !ok {
                        let component = if min {
                            MIN_LENGTH_COMPONENT
                        } else {
                            MAX_LENGTH_COMPONENT
                        };
                        emit!(Some(v), component);
                    }
                }
            }
            Constraint::Pattern(re) => {
                for v in values {
                    if !string_of(v).is_some_and(|s| re.is_match(&s)) {
                        emit!(Some(v), PATTERN_COMPONENT);
                    }
                }
            }
            Constraint::LanguageIn(ranges) => {
                for v in values {
                    let ok = literal(v)
                        .and_then(|l| l.language)
                        .is_some_and(|tag| ranges.iter().any(|r| lang_matches(tag, r)));
                    if !ok {
                        emit!(Some(v), LANGUAGE_IN_COMPONENT);
                    }
                }
            }
            Constraint::UniqueLang => {
                let mut tags: BTreeMap<&str, usize> = BTreeMap::new();
                for v in values {
                    if let Some(tag) = literal(v).and_then(|l| l.language)
                        && !tag.is_empty()
                    {
                        *tags.entry(tag).or_default() += 1;
                    }
                }
                for (_, n) in tags {
                    if n > 1 {
                        emit!(None, UNIQUE_LANG_COMPONENT);
                    }
                }
            }
            Constraint::Equals(p) | Constraint::Disjoint(p) => {
                let others = self.data.objects(focus, p, &mut self.work);
                if let Constraint::Equals(_) = constraint {
                    for v in values {
                        if others.binary_search(v).is_err() {
                            emit!(Some(v), EQUALS_COMPONENT);
                        }
                    }
                    for o in &others {
                        if values.binary_search(o).is_err() {
                            emit!(Some(o), EQUALS_COMPONENT);
                        }
                    }
                } else {
                    for v in values {
                        if others.binary_search(v).is_ok() {
                            emit!(Some(v), DISJOINT_COMPONENT);
                        }
                    }
                }
            }
            Constraint::LessThan(p) | Constraint::LessThanOrEquals(p) => {
                let (accept, component): (&[Ordering], _) = match constraint {
                    Constraint::LessThan(_) => (&[Ordering::Less], LESS_THAN_COMPONENT),
                    _ => (
                        &[Ordering::Less, Ordering::Equal],
                        LESS_THAN_OR_EQUALS_COMPONENT,
                    ),
                };
                let others = self.data.objects(focus, p, &mut self.work);
                for v in values {
                    for o in &others {
                        crate::cancel::poll();
                        if !compare_nodes(v, o).is_some_and(|ord| accept.contains(&ord)) {
                            emit!(Some(v), component);
                        }
                    }
                }
            }
            Constraint::Closed(allowed) => {
                for v in values {
                    for (p, o) in self.data.out_triples(v, &mut self.work) {
                        if !allowed.contains(&p) {
                            fail(shape, focus, Some(&o), CLOSED_COMPONENT, out);
                            if let Some(r) = out.last_mut() {
                                r.path = Some(Arc::new(Path::Predicate(p)));
                            }
                            if first {
                                return;
                            }
                        }
                    }
                }
            }
            Constraint::HasValue(t) => {
                if !(values.contains(t) && self.shared.has_term(t)) {
                    emit!(None, HAS_VALUE_COMPONENT);
                }
            }
            Constraint::In(list) => {
                for v in values {
                    if !(list.contains(v) && self.shared.has_term(v)) {
                        emit!(Some(v), IN_COMPONENT);
                    }
                }
            }
            Constraint::Sparql(c) => out.extend(self.query(c, shape, focus, values)),
            Constraint::Not(_)
            | Constraint::And(_)
            | Constraint::Or(_)
            | Constraint::Xone(_)
            | Constraint::Node(_)
            | Constraint::Property(_)
            | Constraint::QualifiedMin { .. }
            | Constraint::QualifiedMax { .. } => unreachable!("`run` follows these"),
        }
    }
}

/// Adds the result that `focus`, or its value node `value`, fails `component` of `shape`.
#[inline(never)]
fn fail(
    shape: &Shape,
    focus: &Arc<str>,
    value: Option<&Arc<str>>,
    component: &'static str,
    out: &mut Vec<ValidationResult>,
) {
    out.push(ValidationResult {
        focus_node: focus.clone(),
        path: shape.path.clone(),
        value: value.cloned(),
        marked: None,
        source_shape: shape.node.clone(),
        component: Cow::Borrowed(component),
        source_constraint: None,
        severity: shape.severity.clone(),
        messages: shape.messages.clone(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_node_ids_split_into_parts() {
        let l = literal("\"a b\"@en-gb").unwrap();
        assert_eq!(
            (l.lexical.as_ref(), l.datatype, l.language),
            ("a b", RDF_LANG_STRING, Some("en-gb"))
        );
        let l = literal("\"x\"@ar--rtl").unwrap();
        assert_eq!((l.datatype, l.language), (RDF_DIR_LANG_STRING, Some("ar")));
        let l = literal("\"1\"^^<http://www.w3.org/2001/XMLSchema#integer>").unwrap();
        assert_eq!((l.lexical.as_ref(), l.datatype), ("1", xsd::INTEGER));
        let l = literal("\"a\\nb\\\"\"").unwrap();
        assert_eq!((l.lexical.as_ref(), l.datatype), ("a\nb\"", xsd::STRING));
        assert!(literal("http://ex/a").is_none());
        assert!(lang_matches("en-us", "en") && lang_matches("en", "*"));
        assert!(!lang_matches("eng", "en") && !lang_matches("", "*"));
    }
}
