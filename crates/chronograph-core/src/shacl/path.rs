//! SHACL property paths: their syntax in the shapes graph, the automata that evaluate them, and
//! their SPARQL notation.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use super::data::Data;
use super::shapes::Triples;
use super::vocab::{
    ALTERNATIVE_PATH, INVERSE_PATH, ONE_OR_MORE_PATH, ZERO_OR_MORE_PATH, ZERO_OR_ONE_PATH,
};
use crate::rdf::{RDF_FIRST, RDF_NIL, RDF_REST};

/// A SHACL property path (section 2.3.1 of the Recommendation).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Path {
    /// A predicate IRI.
    Predicate(Arc<str>),
    /// `sh:inversePath`: the path followed backwards.
    Inverse(Box<Path>),
    /// An RDF list of at least two paths, followed one after the other.
    Sequence(Vec<Path>),
    /// `sh:alternativePath`: the union of the paths of a list of at least two.
    Alternative(Vec<Path>),
    /// `sh:zeroOrMorePath`.
    ZeroOrMore(Box<Path>),
    /// `sh:oneOrMorePath`.
    OneOrMore(Box<Path>),
    /// `sh:zeroOrOnePath`.
    ZeroOrOne(Box<Path>),
}

impl Path {
    /// The predicate of a predicate path.
    pub fn as_predicate(&self) -> Option<&str> {
        match self {
            Path::Predicate(p) => Some(p),
            _ => None,
        }
    }

    fn write(&self, f: &mut fmt::Formatter<'_>, nested: bool) -> fmt::Result {
        let group = |f: &mut fmt::Formatter<'_>, p: &Path| match p {
            Path::Predicate(_) => p.write(f, true),
            _ => {
                f.write_str("(")?;
                p.write(f, false)?;
                f.write_str(")")
            }
        };
        match self {
            Path::Predicate(p) => write!(f, "<{p}>"),
            Path::Inverse(p) => {
                f.write_str("^")?;
                group(f, p)
            }
            Path::ZeroOrMore(p) | Path::OneOrMore(p) | Path::ZeroOrOne(p) => {
                group(f, p)?;
                f.write_str(match self {
                    Path::ZeroOrMore(_) => "*",
                    Path::OneOrMore(_) => "+",
                    _ => "?",
                })
            }
            Path::Sequence(items) | Path::Alternative(items) => {
                let sep = if matches!(self, Path::Sequence(_)) {
                    "/"
                } else {
                    "|"
                };
                if nested {
                    f.write_str("(")?;
                }
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(sep)?;
                    }
                    match item {
                        Path::Sequence(_) | Path::Alternative(_) => group(f, item)?,
                        _ => item.write(f, true)?,
                    }
                }
                if nested {
                    f.write_str(")")?;
                }
                Ok(())
            }
        }
    }
}

impl fmt::Display for Path {
    /// SPARQL 1.1 property path syntax with full IRIs: `<http://ex/p>/^<http://ex/q>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write(f, false)
    }
}

/// The members of the well-formed RDF list starting at `head` (a SHACL list, section 1.1 of the
/// Recommendation).
pub(crate) fn read_list(
    g: &Triples,
    head: &Arc<str>,
) -> std::result::Result<Vec<Arc<str>>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = head.clone();
    while &*cur != RDF_NIL {
        if !seen.insert(cur.clone()) {
            return Err(format!("the RDF list at {head} has a cycle"));
        }
        let first = g.objects(&cur, RDF_FIRST);
        let rest = g.objects(&cur, RDF_REST);
        if first.len() != 1 || rest.len() != 1 {
            return Err(format!(
                "{cur} is not a node of a well-formed RDF list (it needs exactly one rdf:first and \
                 one rdf:rest)"
            ));
        }
        out.push(first[0].clone());
        cur = rest[0].clone();
    }
    if !g.objects(&cur, RDF_FIRST).is_empty() || !g.objects(&cur, RDF_REST).is_empty() {
        return Err("rdf:nil has an rdf:first or rdf:rest, so no RDF list is well-formed".into());
    }
    Ok(out)
}

/// Deepest nesting of a path (a path that refers to itself is deeper than any limit).
const MAX_DEPTH: usize = 64;
/// Most steps of a path: nodes that several steps share are expanded once per step, so a few
/// triples can describe a path of astronomical size.
const MAX_STEPS: usize = 10_000;

/// The path at `node` of the shapes graph, or why it is not a well-formed SHACL property path
/// (section 2.3.1 of the Recommendation).
pub(crate) fn parse(g: &Triples, node: &Arc<str>) -> std::result::Result<Path, String> {
    parse_at(g, node, 0, &mut 0)
}

fn parse_at(
    g: &Triples,
    node: &Arc<str>,
    depth: usize,
    steps: &mut usize,
) -> std::result::Result<Path, String> {
    let ill_formed = |why: &str| format!("{node} is not a SHACL property path: {why}");
    if depth > MAX_DEPTH {
        return Err(ill_formed(&format!(
            "it nests more than {MAX_DEPTH} levels (or refers to itself)"
        )));
    }
    *steps += 1;
    if *steps > MAX_STEPS {
        return Err(ill_formed(&format!("it has more than {MAX_STEPS} steps")));
    }
    if !node.starts_with("_:") {
        if node.starts_with('"') || node.starts_with("<<(") {
            return Err(ill_formed("a literal or triple term"));
        }
        return Ok(Path::Predicate(node.clone()));
    }
    let mut members = |list: &Arc<str>, what: &str| {
        let items = read_list(g, list).map_err(|e| ill_formed(&e))?;
        if items.len() < 2 {
            return Err(ill_formed(&format!(
                "{what} needs at least two members, not {}",
                items.len()
            )));
        }
        items
            .iter()
            .map(|i| parse_at(g, i, depth + 1, steps))
            .collect::<std::result::Result<Vec<Path>, String>>()
    };
    // A list is a sequence path, whatever else the node has (W3C tests path-strange-001/002).
    if !g.objects(node, RDF_FIRST).is_empty() {
        return Ok(Path::Sequence(members(node, "a sequence")?));
    }
    // Every other path is a blank node with a single triple, whose predicate is the operator.
    let triples = g.triples_of(node);
    let operator = |p: &str| {
        [
            ALTERNATIVE_PATH,
            INVERSE_PATH,
            ZERO_OR_MORE_PATH,
            ONE_OR_MORE_PATH,
            ZERO_OR_ONE_PATH,
        ]
        .contains(&p)
    };
    if !triples.iter().any(|(p, _)| operator(p)) {
        return Err(ill_formed(
            "a blank node that is neither a list nor has sh:alternativePath, sh:inversePath, \
             sh:zeroOrMorePath, sh:oneOrMorePath or sh:zeroOrOnePath",
        ));
    }
    let [(p, inner)] = triples else {
        let predicates: Vec<String> = triples.iter().map(|(p, _)| format!("<{p}>")).collect();
        return Err(ill_formed(&format!(
            "the triple with the path operator must be the only one of its blank node, which has \
             {} ({})",
            triples.len(),
            predicates.join(", ")
        )));
    };
    if &**p == ALTERNATIVE_PATH {
        return Ok(Path::Alternative(members(inner, "sh:alternativePath")?));
    }
    let inner = Box::new(parse_at(g, inner, depth + 1, steps)?);
    Ok(match &**p {
        INVERSE_PATH => Path::Inverse(inner),
        ZERO_OR_MORE_PATH => Path::ZeroOrMore(inner),
        ONE_OR_MORE_PATH => Path::OneOrMore(inner),
        _ => Path::ZeroOrOne(inner),
    })
}

/// A transition of an automaton over the data graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// No move.
    Eps,
    /// From a subject to the objects of its triples with this predicate.
    Fwd(Arc<str>),
    /// From an object to the subjects of its triples with this predicate.
    Inv(Arc<str>),
}

/// A nondeterministic automaton whose transitions are path steps.
#[derive(Clone, Debug, Default)]
pub(crate) struct Automaton {
    pub(crate) out: Vec<Vec<(Step, u32)>>,
}

impl Automaton {
    pub(crate) fn state(&mut self) -> u32 {
        self.out.push(Vec::new());
        (self.out.len() - 1) as u32
    }

    pub(crate) fn edge(&mut self, from: u32, step: Step, to: u32) {
        self.out[from as usize].push((step, to));
    }

    /// Adds transitions from `from` to `to` that follow `path` (backwards if `inverse`).
    pub(crate) fn path(&mut self, path: &Path, inverse: bool, from: u32, to: u32) {
        match path {
            Path::Predicate(p) => {
                let step = if inverse {
                    Step::Inv(p.clone())
                } else {
                    Step::Fwd(p.clone())
                };
                self.edge(from, step, to);
            }
            Path::Inverse(inner) => self.path(inner, !inverse, from, to),
            Path::Sequence(items) => {
                let mut cur = from;
                let n = items.len();
                for k in 0..n {
                    let item = if inverse {
                        &items[n - 1 - k]
                    } else {
                        &items[k]
                    };
                    let next = if k + 1 == n { to } else { self.state() };
                    self.path(item, inverse, cur, next);
                    cur = next;
                }
            }
            Path::Alternative(items) => {
                for item in items {
                    self.path(item, inverse, from, to);
                }
            }
            Path::ZeroOrMore(inner) | Path::OneOrMore(inner) => {
                let (a, b) = (self.state(), self.state());
                self.edge(from, Step::Eps, a);
                self.path(inner, inverse, a, b);
                self.edge(b, Step::Eps, a);
                let exit = if matches!(path, Path::ZeroOrMore(_)) {
                    a
                } else {
                    b
                };
                self.edge(exit, Step::Eps, to);
            }
            Path::ZeroOrOne(inner) => {
                self.edge(from, Step::Eps, to);
                self.path(inner, inverse, from, to);
            }
        }
    }

    /// The nodes reached in state `accept` from `focus` in state `start` (the value nodes of a
    /// path), sorted.
    pub(crate) fn values(
        &self,
        start: u32,
        accept: u32,
        focus: &Arc<str>,
        data: &Data<'_>,
        work: &mut u64,
    ) -> Vec<Arc<str>> {
        let mut seen: HashSet<(Arc<str>, u32)> = HashSet::new();
        let mut queue = VecDeque::new();
        let mut out = Vec::new();
        seen.insert((focus.clone(), start));
        queue.push_back((focus.clone(), start));
        while let Some((node, q)) = queue.pop_front() {
            crate::cancel::poll();
            if q == accept {
                // The value state of a path has no transitions of the path; in the access
                // automaton it leads on to the shapes the value nodes are checked against.
                out.push(node);
                continue;
            }
            for (step, r) in &self.out[q as usize] {
                let next = match step {
                    Step::Eps => vec![node.clone()],
                    Step::Fwd(p) => data.objects(&node, p, work),
                    Step::Inv(p) => data.subjects(&node, p, work),
                };
                for n in next {
                    if seen.insert((n.clone(), *r)) {
                        queue.push_back((n, *r));
                    }
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_print_in_sparql_syntax() {
        let p = |s: &str| Path::Predicate(Arc::from(s));
        let seq = Path::Sequence(vec![p("a"), Path::Inverse(Box::new(p("b")))]);
        assert_eq!(seq.to_string(), "<a>/^<b>");
        let alt = Path::Alternative(vec![seq.clone(), p("c")]);
        assert_eq!(alt.to_string(), "(<a>/^<b>)|<c>");
        assert_eq!(
            Path::ZeroOrMore(Box::new(alt.clone())).to_string(),
            "((<a>/^<b>)|<c>)*"
        );
        assert_eq!(Path::Inverse(Box::new(seq)).to_string(), "^(<a>/^<b>)");
        assert_eq!(Path::OneOrMore(Box::new(p("d"))).to_string(), "<d>+");
        assert_eq!(p("x").as_predicate(), Some("x"));
    }
}
