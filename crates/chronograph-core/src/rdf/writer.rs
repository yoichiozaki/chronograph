//! Serializers: canonical N-Triples and N-Quads (one statement per line, lines sorted, so equal
//! datasets give equal bytes) and readable Turtle and TriG (prefixed names, subjects grouped
//! with `;` and `,`, `a`, inline blank nodes `[ ... ]`, collections `( ... )` and annotation
//! blocks `{| ... |}`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use super::dataset::Dataset;
use super::iri::Prefixes;
use super::term::{
    BaseDirection, Literal, MAX_NESTING, Quad, RDF_FIRST, RDF_NIL, RDF_REIFIES, RDF_REST, RDF_TYPE,
    Term, write_escaped,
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

/// Deepest nesting of `[ ... ]`, `( ... )` and `{| ... |}` the Turtle writer produces, for the
/// sake of its readers; deeper blank nodes are written with their labels. So are those whose
/// brackets would take the triple terms inside them beyond [`MAX_NESTING`], which counts both.
const MAX_INLINE: usize = 32;

fn integer_syntax(s: &str) -> bool {
    let d = s.strip_prefix(['+', '-']).unwrap_or(s);
    !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())
}

fn decimal_syntax(s: &str) -> bool {
    let d = s.strip_prefix(['+', '-']).unwrap_or(s);
    match d.split_once('.') {
        Some((i, f)) => {
            i.bytes().all(|b| b.is_ascii_digit())
                && !f.is_empty()
                && f.bytes().all(|b| b.is_ascii_digit())
        }
        None => false,
    }
}

fn double_syntax(s: &str) -> bool {
    let d = s.strip_prefix(['+', '-']).unwrap_or(s);
    let Some(e) = d.find(['e', 'E']) else {
        return false;
    };
    let (mantissa, exponent) = (&d[..e], &d[e + 1..]);
    let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
    let (i, f) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = |x: &str| x.bytes().all(|b| b.is_ascii_digit());
    digits(i)
        && digits(f)
        && (!i.is_empty() || !f.is_empty())
        && !exponent.is_empty()
        && digits(exponent)
}

/// Where a blank node occurs, for the decisions of the Turtle writer.
#[derive(Default)]
struct Usage {
    /// Quads (indices) with the blank node as their top-level object.
    object_of: Vec<usize>,
    /// Quads with the blank node as subject.
    subject_of: Vec<usize>,
    /// Inside a triple term or as a graph name.
    elsewhere: bool,
}

/// How a blank node is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// With its label, as a subject at the top level of its graph.
    Labelled,
    /// As `[ ... ]` at its only reference.
    Inline,
    /// As `[ ... ] .` at the top level (it is never an object).
    Free,
    /// As the head of `( ... )` at its only reference.
    ListHead,
    /// A cell of a collection written with its head.
    ListCell,
    /// As an annotation `{| ... |}` (or `~`) of the triple it reifies.
    Annotation,
}

struct Writer<'d> {
    quads: &'d [Quad],
    prefixes: &'d Prefixes,
    used_prefixes: HashSet<String>,
    rdf12: bool,
    shapes: HashMap<&'d str, Shape>,
    usage: HashMap<&'d str, Usage>,
    /// Annotation reifiers of each quad.
    annotations: HashMap<usize, Vec<&'d str>>,
    /// The elements of each collection, by head.
    lists: HashMap<&'d str, Vec<&'d Term>>,
    out: String,
}

fn blank(t: &Term) -> Option<&str> {
    match t {
        Term::BlankNode(b) => Some(b.label()),
        _ => None,
    }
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
                xsd::INTEGER => integer_syntax(lex) && canonical(xsd::INTEGER),
                xsd::DECIMAL => decimal_syntax(lex) && canonical(xsd::DECIMAL),
                xsd::DOUBLE => double_syntax(lex) && canonical(xsd::DOUBLE),
                xsd::BOOLEAN => lex == "true" || lex == "false",
                _ => false,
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

    fn shape(&self, t: &Term) -> Shape {
        blank(t)
            .and_then(|b| self.shapes.get(b).copied())
            .unwrap_or(Shape::Labelled)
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
        if let Some(reifiers) = self.annotations.get(&qi).cloned() {
            self.rdf12 = true;
            let mut bare = 0;
            for r in reifiers {
                if !self.annotates(r) {
                    continue;
                }
                let rows = self.usage[r]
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
        match self.shape(t) {
            Shape::Inline => {
                let b = blank(t).expect("blank node");
                let rows = self.usage[b].subject_of.clone();
                if rows.is_empty() {
                    self.out.push_str("[]");
                } else {
                    self.out.push_str("[\n");
                    self.indent(level + 1);
                    self.predicate_objects(&rows, level + 1);
                    self.out.push('\n');
                    self.indent(level);
                    self.out.push(']');
                }
            }
            Shape::ListHead => {
                let b = blank(t).expect("blank node");
                let items = self.lists[b].clone();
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
            let shape = self.shape(s);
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
                self.predicate_objects(rows, level + 1);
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

/// Decides how every blank node of `quads` is written.
fn analyse<'d>(writer: &mut Writer<'d>) {
    let quads = writer.quads;
    let mut usage: HashMap<&'d str, Usage> = HashMap::new();
    fn nested<'d>(t: &'d Term, usage: &mut HashMap<&'d str, Usage>) {
        match t {
            Term::BlankNode(b) => usage.entry(b.label()).or_default().elsewhere = true,
            Term::Triple(tr) => {
                nested(tr.subject(), usage);
                nested(tr.object(), usage);
            }
            _ => {}
        }
    }
    for (i, q) in quads.iter().enumerate() {
        cancel::poll();
        if let Some(b) = blank(&q.subject) {
            usage.entry(b).or_default().subject_of.push(i);
        }
        match &q.object {
            Term::BlankNode(b) => usage.entry(b.label()).or_default().object_of.push(i),
            Term::Triple(tr) => {
                nested(tr.subject(), &mut usage);
                nested(tr.object(), &mut usage);
            }
            _ => {}
        }
        if let Some(g) = &q.graph {
            nested(g, &mut usage);
        }
    }
    let same_graph = |rows: &[usize], g: &Option<Term>| rows.iter().all(|&i| quads[i].graph == *g);
    // Annotation reifiers: only subjects, in one graph, one rdf:reifies of an asserted triple.
    let mut shapes: HashMap<&'d str, Shape> = HashMap::new();
    let mut annotations: HashMap<usize, Vec<&'d str>> = HashMap::new();
    let mut labels: Vec<&'d str> = usage.keys().copied().collect();
    cancel::sort(&mut labels);
    for &b in &labels {
        cancel::poll();
        let u = &usage[b];
        if u.elsewhere || !u.object_of.is_empty() || u.subject_of.is_empty() {
            continue;
        }
        let g = &quads[u.subject_of[0]].graph;
        if !same_graph(&u.subject_of, g) {
            continue;
        }
        let reifies: Vec<usize> = u
            .subject_of
            .iter()
            .copied()
            .filter(|&i| quads[i].predicate.as_str() == RDF_REIFIES)
            .collect();
        let [r] = reifies[..] else { continue };
        let Term::Triple(t) = &quads[r].object else {
            continue;
        };
        let asserted = Quad {
            subject: t.subject().clone(),
            predicate: t.predicate().clone(),
            object: t.object().clone(),
            graph: g.clone(),
        };
        if let Ok(at) = quads.binary_search(&asserted) {
            shapes.insert(b, Shape::Annotation);
            annotations.entry(at).or_default().push(b);
        }
    }
    // Collections: cells with exactly rdf:first and rdf:rest, referenced once in their graph,
    // whose triples carry no annotation.
    let is_cell = |b: &str, shapes: &HashMap<&str, Shape>| -> Option<(&'d Term, &'d Term)> {
        let u = usage.get(b)?;
        if u.elsewhere
            || u.object_of.len() != 1
            || u.subject_of.len() != 2
            || shapes.contains_key(b)
        {
            return None;
        }
        let g = &quads[u.object_of[0]].graph;
        if !same_graph(&u.subject_of, g) {
            return None;
        }
        let (mut first, mut rest) = (None, None);
        for &i in &u.subject_of {
            if annotations.contains_key(&i) {
                return None;
            }
            match quads[i].predicate.as_str() {
                RDF_FIRST => first = Some(&quads[i].object),
                RDF_REST => rest = Some(&quads[i].object),
                _ => return None,
            }
        }
        Some((first?, rest?))
    };
    let mut lists: HashMap<&'d str, Vec<&'d Term>> = HashMap::new();
    for &b in &labels {
        cancel::poll();
        let Some(_) = is_cell(b, &shapes) else {
            continue;
        };
        // A head is a cell not referenced by the rdf:rest of another cell.
        let referer = &quads[usage[b].object_of[0]];
        if referer.predicate.as_str() == RDF_REST
            && blank(&referer.subject).is_some_and(|p| is_cell(p, &shapes).is_some())
        {
            continue;
        }
        let mut items = Vec::new();
        let mut cells = vec![b];
        let mut cur = b;
        let mut seen: HashSet<&str> = HashSet::new();
        let valid = loop {
            cancel::poll();
            if !seen.insert(cur) {
                break false;
            }
            let Some((first, rest)) = is_cell(cur, &shapes) else {
                break false;
            };
            items.push(first);
            if rest.as_iri() == Some(RDF_NIL) {
                break true;
            }
            match blank(rest) {
                Some(next)
                    if usage[next].object_of.len() == 1
                        && quads[usage[next].object_of[0]].predicate.as_str() == RDF_REST =>
                {
                    cells.push(next);
                    cur = next;
                }
                _ => break false,
            }
        };
        if valid {
            shapes.insert(b, Shape::ListHead);
            for &c in &cells[1..] {
                shapes.insert(c, Shape::ListCell);
            }
            lists.insert(b, items);
        }
    }
    // Inline blank nodes: referenced once (or never: free), in the graph of their triples.
    for &b in &labels {
        cancel::poll();
        if shapes.contains_key(b) {
            continue;
        }
        let u = &usage[b];
        if u.elsewhere || u.object_of.len() > 1 {
            continue;
        }
        let g = match u.object_of.first() {
            Some(&i) => &quads[i].graph,
            None => match u.subject_of.first() {
                Some(&i) => &quads[i].graph,
                None => continue,
            },
        };
        if !same_graph(&u.subject_of, g) {
            continue;
        }
        shapes.insert(
            b,
            if u.object_of.is_empty() {
                Shape::Free
            } else {
                Shape::Inline
            },
        );
    }
    writer.shapes = shapes;
    writer.annotations = annotations;
    writer.lists = lists;
    writer.usage = usage;
    bound_nesting(writer, &labels);
}

/// Blank nodes written in place (inline, collections, annotations) that would nest too deep (see
/// [`MAX_INLINE`]), or that only nest in each other (a cycle), get their labels instead.
fn bound_nesting<'d>(w: &mut Writer<'d>, labels: &[&'d str]) {
    let quads = w.quads;
    let all: Vec<usize> = (0..quads.len()).collect();
    let mut depth: HashMap<&'d str, usize> = HashMap::new();
    let mut stack: Vec<(&'d str, usize)> = Vec::new();
    for rows in all.chunk_by(|&a, &b| quads[a].subject == quads[b].subject) {
        cancel::poll_by(rows.len());
        let subject = &quads[rows[0]].subject;
        // The brackets of a free blank node are a level of their own.
        let level = match (w.shape(subject), blank(subject)) {
            (Shape::Labelled, _) => 0,
            (Shape::Free, Some(b)) if w.term_levels(b) < MAX_NESTING => 1,
            (Shape::Free, Some(b)) => {
                w.shapes.insert(b, Shape::Labelled);
                0
            }
            _ => continue,
        };
        stack.extend(w.nested(rows).into_iter().map(|c| (c, level + 1)));
    }
    explore(w, &mut stack, &mut depth);
    // Nodes never reached nest only in each other: label the first of each such group.
    for &b in labels {
        let in_place = matches!(
            w.shapes.get(b),
            Some(Shape::Inline | Shape::ListHead | Shape::Annotation)
        );
        if in_place && !depth.contains_key(b) {
            for top in w.demote(b) {
                depth.insert(top, 0);
                let rows = w.usage[top].subject_of.clone();
                stack.extend(w.nested(&rows).into_iter().map(|c| (c, 1)));
            }
            explore(w, &mut stack, &mut depth);
        }
    }
}

/// Depth-first walk over the nodes written in place, from `stack`.
fn explore<'d>(
    w: &mut Writer<'d>,
    stack: &mut Vec<(&'d str, usize)>,
    depth: &mut HashMap<&'d str, usize>,
) {
    while let Some((b, d)) = stack.pop() {
        cancel::poll();
        if depth.contains_key(b) {
            continue;
        }
        if d > MAX_INLINE || d + w.term_levels(b) > MAX_NESTING {
            // Too deep: written with its label at the top level instead.
            for top in w.demote(b) {
                depth.insert(top, 0);
                let rows = w.usage[top].subject_of.clone();
                stack.extend(w.nested(&rows).into_iter().map(|c| (c, 1)));
            }
            continue;
        }
        depth.insert(b, d);
        let children = if w.shapes.get(b) == Some(&Shape::ListHead) {
            w.lists[b]
                .iter()
                .filter_map(|t| blank(t))
                .filter(|x| matches!(w.shapes.get(*x), Some(Shape::Inline | Shape::ListHead)))
                .collect()
        } else {
            let rows = w.usage[b].subject_of.clone();
            w.nested(&rows)
        };
        stack.extend(children.into_iter().map(|c| (c, d + 1)));
    }
}

impl<'d> Writer<'d> {
    /// The blank nodes written in place inside the predicate-object list of `rows`: inline
    /// objects, collections and annotations.
    fn nested(&self, rows: &[usize]) -> Vec<&'d str> {
        let mut out = Vec::new();
        for &i in rows {
            let q = &self.quads[i];
            if self.shapes.get(blank(&q.subject).unwrap_or("")) == Some(&Shape::Annotation)
                && q.predicate.as_str() == RDF_REIFIES
            {
                continue;
            }
            if let Some(b) = blank(&q.object)
                && matches!(self.shapes.get(b), Some(Shape::Inline | Shape::ListHead))
            {
                out.push(b);
            }
            if let Some(rs) = self.annotations.get(&i) {
                out.extend(rs.iter().copied().filter(|r| self.annotates(r)));
            }
        }
        out
    }

    /// Whether the reifier `b` is written as an annotation, and has not got its label instead.
    fn annotates(&self, b: &str) -> bool {
        self.shapes.get(b) == Some(&Shape::Annotation)
    }

    /// The levels of the deepest triple term written directly inside the brackets of `b`.
    fn term_levels(&self, b: &'d str) -> usize {
        if self.shapes.get(b) == Some(&Shape::ListHead) {
            let items = self.lists[b].iter();
            return items.map(|t| t.nesting()).max().unwrap_or(0);
        }
        let annotates = self.annotates(b);
        let rows = self.usage[b].subject_of.iter().map(|&i| &self.quads[i]);
        rows.filter(|q| !(annotates && q.predicate.as_str() == RDF_REIFIES))
            .map(|q| q.object.nesting())
            .max()
            .unwrap_or(0)
    }

    /// Writes `b` with its label at the top level from now on, with the cells of the
    /// collection it headed, if any; returns the nodes that are now top-level subjects.
    fn demote(&mut self, b: &'d str) -> Vec<&'d str> {
        let mut top = vec![b];
        if self.shapes.get(b) == Some(&Shape::ListHead) {
            let mut cur = b;
            loop {
                let rest = self.usage[cur]
                    .subject_of
                    .iter()
                    .map(|&i| &self.quads[i])
                    .find(|q| q.predicate.as_str() == RDF_REST)
                    .and_then(|q| blank(&q.object));
                match rest {
                    Some(next) if self.shapes.get(next) == Some(&Shape::ListCell) => {
                        self.shapes.insert(next, Shape::Labelled);
                        top.push(next);
                        cur = next;
                    }
                    _ => break,
                }
            }
            self.lists.remove(b);
        }
        self.shapes.insert(b, Shape::Labelled);
        top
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
        shapes: HashMap::new(),
        usage: HashMap::new(),
        annotations: HashMap::new(),
        lists: HashMap::new(),
        out: String::new(),
    };
    analyse(&mut w);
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
