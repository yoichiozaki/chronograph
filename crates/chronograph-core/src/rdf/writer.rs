//! Serializers: canonical N-Triples and N-Quads (one statement per line, lines sorted, so equal
//! datasets give equal bytes) and readable Turtle and TriG (prefixed names, subjects grouped
//! with `;` and `,`, `a`, inline blank nodes `[ ... ]`, collections `( ... )` and annotation
//! blocks `{| ... |}`).

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use super::dataset::Dataset;
use super::iri::Prefixes;
use super::layout::{Layout, Rules, Shape, blank};
use super::term::{
    BaseDirection, Literal, MAX_NESTING, Quad, RDF_REIFIES, RDF_TYPE, Term, write_escaped,
};
use super::xsd;
use crate::cancel;
use crate::error::{Error, Result};

/// Canonical N-Triples: `InvalidArgument` if the dataset has named graphs.
pub(crate) fn ntriples(dataset: &Dataset) -> Result<String> {
    if let Some(g) = dataset.graph_names().first() {
        return Err(Error::InvalidArgument(format!(
            "the dataset has named graphs (such as {g}); write it as N-Quads or TriG"
        )));
    }
    Ok(dataset.to_nquads())
}

/// What Turtle writes in place. Its readers count brackets and triple terms together.
const RULES: Rules = Rules {
    annotations_in_place: true,
    any_items: true,
    max_levels: Some(MAX_NESTING),
};

/// The datatype of a number that Turtle writes bare, if this is one.
pub(crate) fn turtle_number(lexical: &str) -> Option<&'static str> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let unsigned = lexical.strip_prefix(['+', '-']).unwrap_or(lexical);
    if digits(unsigned) {
        return Some(xsd::INTEGER);
    }
    if let Some((mantissa, exponent)) = unsigned.split_once(['e', 'E']) {
        let double = digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent))
            && match mantissa.split_once('.') {
                None => digits(mantissa),
                Some(("", part)) => digits(part),
                Some((whole, part)) => digits(whole) && (part.is_empty() || digits(part)),
            };
        return double.then_some(xsd::DOUBLE);
    }
    let (whole, part) = unsigned.split_once('.')?;
    ((whole.is_empty() || digits(whole)) && digits(part)).then_some(xsd::DECIMAL)
}

struct Writer<'d> {
    quads: &'d [Quad],
    prefixes: &'d Prefixes,
    used_prefixes: HashSet<String>,
    rdf12: bool,
    layout: Layout<'d>,
    out: String,
}

impl<'d> Writer<'d> {
    fn iri(&mut self, iri: &str) -> String {
        match self.prefixes.compact_with(iri) {
            Some((p, local)) => {
                self.used_prefixes.insert(p.to_string());
                format!("{p}:{local}")
            }
            None => format!("<{iri}>"),
        }
    }

    fn literal(&mut self, l: &Literal) -> String {
        let lex = l.lexical();
        if l.language().is_none() {
            // Shorthand only for canonical forms: some readers normalize the lexical form of a
            // numeric token, and a quoted literal keeps it exact for them.
            let canonical = |dt: &str| xsd::canonical_lexical(lex, dt).as_deref() == Some(lex);
            let bare = match l.datatype() {
                xsd::BOOLEAN => lex == "true" || lex == "false",
                dt => turtle_number(lex) == Some(dt) && canonical(dt),
            };
            if bare {
                return lex.to_string();
            }
        }
        let mut s = String::with_capacity(lex.len() + 2);
        s.push('"');
        write_escaped(&mut s, lex);
        s.push('"');
        if let Some(lang) = l.language() {
            s.push('@');
            s.push_str(lang);
            if let Some(d) = l.direction() {
                self.rdf12 = true;
                s.push_str("--");
                s.push_str(match d {
                    BaseDirection::Ltr => "ltr",
                    BaseDirection::Rtl => "rtl",
                });
            }
        } else if l.datatype() != xsd::STRING {
            s.push_str("^^");
            let dt = self.iri(l.datatype());
            s.push_str(&dt);
        }
        s
    }

    /// A term written as itself (no inlining).
    fn plain(&mut self, t: &Term) -> String {
        match t {
            Term::Iri(i) => self.iri(i.as_str()),
            Term::BlankNode(b) => format!("_:{}", b.label()),
            Term::Literal(l) => self.literal(l),
            Term::Triple(tr) => {
                self.rdf12 = true;
                let s = self.plain(tr.subject());
                let p = self.predicate(tr.predicate().as_str());
                let o = self.plain(tr.object());
                format!("<<( {s} {p} {o} )>>")
            }
        }
    }

    fn predicate(&mut self, p: &str) -> String {
        if p == RDF_TYPE {
            "a".into()
        } else {
            self.iri(p)
        }
    }

    /// The quads of `subject` to write in its predicate-object list, grouped by predicate
    /// (`rdf:type` first).
    fn properties(&self, rows: &[usize]) -> Vec<(&'d str, Vec<usize>)> {
        let mut by_predicate: BTreeMap<(bool, &str), Vec<usize>> = BTreeMap::new();
        for &i in rows {
            let p = self.quads[i].predicate.as_str();
            by_predicate.entry((p != RDF_TYPE, p)).or_default().push(i);
        }
        by_predicate.into_iter().map(|((_, p), v)| (p, v)).collect()
    }

    fn indent(&mut self, level: usize) {
        for _ in 0..level {
            self.out.push_str("    ");
        }
    }

    /// A predicate-object list at indentation `level` (continuation lines one level deeper).
    fn predicate_objects(&mut self, rows: &[usize], level: usize) {
        let groups = self.properties(rows);
        for (k, (p, objects)) in groups.iter().enumerate() {
            if k > 0 {
                self.out.push_str(" ;\n");
                self.indent(level + 1);
            }
            let p = self.predicate(p);
            self.out.push_str(&p);
            self.out.push(' ');
            for (j, &qi) in objects.iter().enumerate() {
                if j > 0 {
                    self.out.push_str(", ");
                }
                self.object(qi, level + 1);
            }
        }
    }

    /// The object of quad `qi` with its annotations.
    fn object(&mut self, qi: usize, level: usize) {
        cancel::poll();
        let o = &self.quads[qi].object;
        self.term_at(o, level);
        if let Some(reifiers) = self.layout.annotations.get(&qi).cloned() {
            self.rdf12 = true;
            let mut bare = 0;
            for r in reifiers {
                if !self.layout.annotates(r) {
                    continue;
                }
                let rows = self.layout.usage[r]
                    .subject_of
                    .iter()
                    .copied()
                    .filter(|&i| self.quads[i].predicate.as_str() != RDF_REIFIES)
                    .collect::<Vec<_>>();
                if rows.is_empty() {
                    bare += 1;
                    continue;
                }
                self.out.push_str(" {| ");
                self.predicate_objects(&rows, level);
                self.out.push_str(" |}");
            }
            for _ in 0..bare {
                self.out.push_str(" ~");
            }
        }
    }

    /// A term in object position: inline blank nodes and collections are expanded.
    fn term_at(&mut self, t: &Term, level: usize) {
        match self.layout.shape(t) {
            Shape::Inline => {
                let b = blank(t).expect("blank node");
                let rows = self.layout.usage[b].subject_of.clone();
                if rows.is_empty() {
                    self.out.push_str("[]");
                } else {
                    self.out.push_str("[\n");
                    self.indent(level + 1);
                    self.predicate_objects(&rows, level);
                    self.out.push('\n');
                    self.indent(level);
                    self.out.push(']');
                }
            }
            Shape::ListHead => {
                let b = blank(t).expect("blank node");
                let items = self.layout.lists[b].clone();
                self.out.push('(');
                for item in items {
                    cancel::poll();
                    self.out.push(' ');
                    self.term_at(item, level + 1);
                }
                self.out.push_str(" )");
            }
            _ => {
                let s = self.plain(t);
                self.out.push_str(&s);
            }
        }
    }

    /// Every subject written at the top level of a graph, at indentation `level`. `rows` are in
    /// quad order, so the quads of a subject are adjacent.
    fn graph_body(&mut self, rows: &[usize], level: usize) {
        let quads = self.quads;
        let mut first = true;
        for group in rows.chunk_by(|&a, &b| quads[a].subject == quads[b].subject) {
            let s = &quads[group[0]].subject;
            let rows = group;
            let shape = self.layout.shape(s);
            if !matches!(shape, Shape::Labelled | Shape::Free) {
                continue;
            }
            if !first {
                self.out.push('\n');
            }
            first = false;
            self.indent(level);
            if shape == Shape::Free {
                self.out.push_str("[\n");
                self.indent(level + 1);
                self.predicate_objects(rows, level);
                self.out.push('\n');
                self.indent(level);
                self.out.push_str("] .\n");
            } else {
                let subject = self.plain(s);
                self.out.push_str(&subject);
                self.out.push(' ');
                self.predicate_objects(rows, level);
                self.out.push_str(" .\n");
            }
        }
    }
}

/// Readable Turtle (`trig == false`; `InvalidArgument` if the dataset has named graphs) or
/// TriG.
pub(crate) fn turtle(dataset: &Dataset, prefixes: &Prefixes, trig: bool) -> Result<String> {
    if !trig && let Some(g) = dataset.graph_names().first() {
        return Err(Error::InvalidArgument(format!(
            "the dataset has named graphs (such as {g}); write it as N-Quads or TriG"
        )));
    }
    let quads = dataset.quads();
    let mut w = Writer {
        quads,
        prefixes,
        used_prefixes: HashSet::new(),
        rdf12: false,
        layout: Layout::new(quads, RULES),
        out: String::new(),
    };
    let mut graphs: BTreeMap<Option<&Term>, Vec<usize>> = BTreeMap::new();
    for (i, q) in quads.iter().enumerate() {
        graphs.entry(q.graph.as_ref()).or_default().push(i);
    }
    let mut first = true;
    for (g, rows) in graphs {
        if !first {
            w.out.push('\n');
        }
        first = false;
        match g {
            None => w.graph_body(&rows, 0),
            Some(g) => {
                let name = w.plain(g);
                w.out.push_str(&name);
                w.out.push_str(" {\n");
                w.graph_body(&rows, 1);
                w.out.push_str("}\n");
            }
        }
    }
    let mut head = String::new();
    if w.rdf12 {
        head.push_str("VERSION \"1.2\"\n");
    }
    let mut used: Vec<&String> = w.used_prefixes.iter().collect();
    used.sort();
    for p in &used {
        let ns = prefixes.get(p).expect("declared prefix");
        let _ = writeln!(head, "@prefix {p}: <{ns}> .");
    }
    if !head.is_empty() && !w.out.is_empty() {
        head.push('\n');
    }
    head.push_str(&w.out);
    Ok(head)
}
