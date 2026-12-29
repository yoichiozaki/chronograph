//! How the writers of Turtle, TriG and RDF/XML write each blank node: with its label, or in place
//! where it is used.

use std::collections::{HashMap, HashSet};

use super::term::{Quad, RDF_FIRST, RDF_NIL, RDF_REIFIES, RDF_REST, Term};
use crate::cancel;

/// Deepest nesting of blank nodes, collections and annotations that a writer produces, for the sake
/// of its readers; deeper blank nodes are written with their labels.
const MAX_INLINE: usize = 32;

/// What a format can write in place.
pub(super) struct Rules {
    /// Any number of annotations stand inside the statement they annotate. Otherwise it only names
    /// one reifier, which has its other properties at the top level.
    pub(super) annotations_in_place: bool,
    /// Items of a collection may be literals, triple terms and collections, not only IRIs and other
    /// blank nodes.
    pub(super) any_items: bool,
    /// The most levels of brackets and of the triple terms inside them together, if both count. The
    /// brackets of a free blank node are a level then.
    pub(super) max_levels: Option<usize>,
}

/// Where a blank node occurs.
#[derive(Default)]
pub(super) struct Usage {
    /// Quads (indices) with the blank node as their top-level object.
    object_of: Vec<usize>,
    /// Quads with the blank node as subject.
    pub(super) subject_of: Vec<usize>,
    /// Inside a triple term or as a graph name.
    elsewhere: bool,
}

/// How a blank node is written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    /// With its label, as a subject at the top level of its graph.
    Labelled,
    /// In place at its only reference.
    Inline,
    /// Without a label at the top level (it is never an object).
    Free,
    /// As the head of a collection at its only reference.
    ListHead,
    /// A cell of a collection written with its head.
    ListCell,
    /// As an annotation of the triple it reifies.
    Annotation,
}

/// How every blank node of a dataset is written.
pub(super) struct Layout<'d> {
    quads: &'d [Quad],
    rules: Rules,
    /// All labels, sorted.
    pub(super) labels: Vec<&'d str>,
    shapes: HashMap<&'d str, Shape>,
    pub(super) usage: HashMap<&'d str, Usage>,
    /// Annotation reifiers of each quad, also those that have got their labels since.
    pub(super) annotations: HashMap<usize, Vec<&'d str>>,
    /// The elements of each collection, by head.
    pub(super) lists: HashMap<&'d str, Vec<&'d Term>>,
}

pub(super) fn blank(t: &Term) -> Option<&str> {
    match t {
        Term::BlankNode(b) => Some(b.label()),
        _ => None,
    }
}

impl<'d> Layout<'d> {
    /// Decides how every blank node of `quads`, which are sorted, is written.
    pub(super) fn new(quads: &'d [Quad], rules: Rules) -> Layout<'d> {
        let usage = usage(quads);
        let mut labels: Vec<&'d str> = usage.keys().copied().collect();
        cancel::sort(&mut labels);
        let mut layout = Layout {
            quads,
            rules,
            labels: Vec::new(),
            shapes: HashMap::new(),
            usage,
            annotations: HashMap::new(),
            lists: HashMap::new(),
        };
        layout.find_annotations(&labels);
        layout.find_collections(&labels);
        layout.find_single_uses(&labels);
        layout.bound_nesting(&labels);
        layout.labels = labels;
        layout
    }

    pub(super) fn shape(&self, t: &Term) -> Shape {
        blank(t).map_or(Shape::Labelled, |b| self.shape_of(b))
    }

    pub(super) fn shape_of(&self, label: &str) -> Shape {
        *self.shapes.get(label).unwrap_or(&Shape::Labelled)
    }

    fn same_graph(&self, rows: &[usize], g: &Option<Term>) -> bool {
        rows.iter().all(|&i| self.quads[i].graph == *g)
    }

    /// Annotation reifiers: only subjects, in one graph, one `rdf:reifies` of an asserted triple.
    fn find_annotations(&mut self, labels: &[&'d str]) {
        let quads = self.quads;
        for &b in labels {
            cancel::poll();
            let u = &self.usage[b];
            if u.elsewhere || !u.object_of.is_empty() || u.subject_of.is_empty() {
                continue;
            }
            let g = &quads[u.subject_of[0]].graph;
            if !self.same_graph(&u.subject_of, g) {
                continue;
            }
            let rows = u.subject_of.iter().map(|&i| &quads[i]);
            let mut reifies = rows.filter(|q| q.predicate.as_str() == RDF_REIFIES);
            let (Some(r), None) = (reifies.next(), reifies.next()) else {
                continue;
            };
            let Term::Triple(t) = &r.object else {
                continue;
            };
            let asserted = Quad {
                subject: t.subject().clone(),
                predicate: t.predicate().clone(),
                object: t.object().clone(),
                graph: g.clone(),
            };
            if let Ok(at) = quads.binary_search(&asserted) {
                let reifiers = self.annotations.entry(at).or_default();
                if self.rules.annotations_in_place || reifiers.is_empty() {
                    self.shapes.insert(b, Shape::Annotation);
                    reifiers.push(b);
                }
            }
        }
    }

    /// The item and the rest of a cell of a collection: exactly `rdf:first` and `rdf:rest`,
    /// referenced once in its graph, with triples that carry no annotation.
    fn cell(&self, b: &str) -> Option<(&'d Term, &'d Term)> {
        let quads = self.quads;
        let u = self.usage.get(b)?;
        if u.elsewhere
            || u.object_of.len() != 1
            || u.subject_of.len() != 2
            || self.shapes.contains_key(b)
            || !self.same_graph(&u.subject_of, &quads[u.object_of[0]].graph)
        {
            return None;
        }
        let (mut first, mut rest) = (None, None);
        for &i in &u.subject_of {
            if self.annotations.contains_key(&i) {
                return None;
            }
            match quads[i].predicate.as_str() {
                RDF_FIRST => first = Some(&quads[i].object),
                RDF_REST => rest = Some(&quads[i].object),
                _ => return None,
            }
        }
        let is_item =
            |t: &&Term| self.rules.any_items || matches!(t, Term::Iri(_) | Term::BlankNode(_));
        Some((first.filter(is_item)?, rest?))
    }

    fn find_collections(&mut self, labels: &[&'d str]) {
        let quads = self.quads;
        for &b in labels {
            cancel::poll();
            if self.cell(b).is_none() {
                continue;
            }
            // A head is a cell not referenced by the rdf:rest of another cell.
            let referer = &quads[self.usage[b].object_of[0]];
            if referer.predicate.as_str() == RDF_REST
                && blank(&referer.subject).is_some_and(|p| self.cell(p).is_some())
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
                let Some((first, rest)) = self.cell(cur) else {
                    break false;
                };
                items.push(first);
                if rest.as_iri() == Some(RDF_NIL) {
                    break true;
                }
                match blank(rest) {
                    Some(next)
                        if self.usage[next].object_of.len() == 1
                            && quads[self.usage[next].object_of[0]].predicate.as_str()
                                == RDF_REST =>
                    {
                        cells.push(next);
                        cur = next;
                    }
                    _ => break false,
                }
            };
            if valid {
                self.shapes.insert(b, Shape::ListHead);
                for &c in &cells[1..] {
                    self.shapes.insert(c, Shape::ListCell);
                }
                self.lists.insert(b, items);
            }
        }
        if self.rules.any_items {
            return;
        }
        // Collections that are items of another one are not written as such.
        let is_item = |head: &&str| {
            let referer = &quads[self.usage[*head].object_of[0]];
            referer.predicate.as_str() == RDF_FIRST
                && matches!(
                    self.shape(&referer.subject),
                    Shape::ListHead | Shape::ListCell
                )
        };
        let inner: Vec<&'d str> = self.lists.keys().copied().filter(is_item).collect();
        for head in inner {
            for cell in self.demote(head) {
                self.shapes.remove(cell);
            }
        }
    }

    /// Blank nodes referenced once (or never: free), in the graph of their triples.
    fn find_single_uses(&mut self, labels: &[&'d str]) {
        for &b in labels {
            cancel::poll();
            let u = &self.usage[b];
            if self.shapes.contains_key(b) || u.elsewhere || u.object_of.len() > 1 {
                continue;
            }
            let Some(&i) = u.object_of.first().or(u.subject_of.first()) else {
                continue;
            };
            if !self.same_graph(&u.subject_of, &self.quads[i].graph) {
                continue;
            }
            let free = u.object_of.is_empty();
            self.shapes
                .insert(b, if free { Shape::Free } else { Shape::Inline });
        }
    }

    /// Blank nodes written in place that would nest too deep, or that only nest in each other (a
    /// cycle), get their labels instead.
    fn bound_nesting(&mut self, labels: &[&'d str]) {
        let quads = self.quads;
        let all: Vec<usize> = (0..quads.len()).collect();
        let mut depth: HashMap<&'d str, usize> = HashMap::new();
        let mut stack: Vec<(&'d str, usize)> = Vec::new();
        for rows in all.chunk_by(|&a, &b| quads[a].subject == quads[b].subject) {
            cancel::poll_by(rows.len());
            let subject = &quads[rows[0]].subject;
            let level = match (self.shape(subject), blank(subject)) {
                (Shape::Labelled, _) => 0,
                (Shape::Free, Some(b)) if self.rules.max_levels.is_some() => {
                    if self.too_deep(b, 1) {
                        self.shapes.insert(b, Shape::Labelled);
                        0
                    } else {
                        1
                    }
                }
                (Shape::Free, _) => 0,
                (Shape::Annotation, _) if !self.rules.annotations_in_place => 0,
                _ => continue,
            };
            stack.extend(self.nested(rows).into_iter().map(|c| (c, level + 1)));
        }
        self.explore(&mut stack, &mut depth);
        // Nodes never reached nest only in each other: label the first of each such group.
        for &b in labels {
            let in_place = match self.shape_of(b) {
                Shape::Inline | Shape::ListHead => true,
                Shape::Annotation => self.rules.annotations_in_place,
                _ => false,
            };
            if in_place && !depth.contains_key(b) {
                self.label_at_top(b, &mut stack, &mut depth);
                self.explore(&mut stack, &mut depth);
            }
        }
    }

    /// Depth-first walk over the nodes written in place, from `stack`.
    fn explore(&mut self, stack: &mut Vec<(&'d str, usize)>, depth: &mut HashMap<&'d str, usize>) {
        while let Some((b, d)) = stack.pop() {
            cancel::poll();
            if depth.contains_key(b) {
                continue;
            }
            if self.too_deep(b, d) {
                self.label_at_top(b, stack, depth);
                continue;
            }
            depth.insert(b, d);
            let children = match self.lists.get(b) {
                Some(items) => {
                    let blanks = items.iter().filter_map(|t| blank(t));
                    blanks.filter(|x| self.is_nested_object(x)).collect()
                }
                None => self.nested(&self.usage[b].subject_of),
            };
            stack.extend(children.into_iter().map(|c| (c, d + 1)));
        }
    }

    /// Whether `b` cannot be written in place at level `d`.
    fn too_deep(&self, b: &str, d: usize) -> bool {
        let max = self.rules.max_levels;
        d > MAX_INLINE || max.is_some_and(|max| d + self.term_levels(b) > max)
    }

    /// Gives `b` its label, and goes on with what is nested in it then.
    fn label_at_top(
        &mut self,
        b: &'d str,
        stack: &mut Vec<(&'d str, usize)>,
        depth: &mut HashMap<&'d str, usize>,
    ) {
        for top in self.demote(b) {
            depth.insert(top, 0);
            let nested = self.nested(&self.usage[top].subject_of);
            stack.extend(nested.into_iter().map(|c| (c, 1)));
        }
    }

    fn is_nested_object(&self, b: &str) -> bool {
        matches!(self.shape_of(b), Shape::Inline | Shape::ListHead)
    }

    /// The blank nodes written in place inside the properties `rows`.
    fn nested(&self, rows: &[usize]) -> Vec<&'d str> {
        let mut out = Vec::new();
        for &i in rows {
            let q = &self.quads[i];
            if q.predicate.as_str() == RDF_REIFIES && self.shape(&q.subject) == Shape::Annotation {
                continue;
            }
            out.extend(blank(&q.object).filter(|b| self.is_nested_object(b)));
            if self.rules.annotations_in_place
                && let Some(reifiers) = self.annotations.get(&i)
            {
                out.extend(reifiers.iter().copied().filter(|r| self.annotates(r)));
            }
        }
        out
    }

    /// Whether the reifier `b` is written as an annotation, and has not got its label instead.
    pub(super) fn annotates(&self, b: &str) -> bool {
        self.shape_of(b) == Shape::Annotation
    }

    /// The levels of the deepest triple term written directly inside the brackets of `b`.
    fn term_levels(&self, b: &str) -> usize {
        if let Some(items) = self.lists.get(b) {
            return items.iter().map(|t| t.nesting()).max().unwrap_or(0);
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
        if self.lists.remove(b).is_some() {
            let mut cur = b;
            loop {
                let rest = self.usage[cur]
                    .subject_of
                    .iter()
                    .map(|&i| &self.quads[i])
                    .find(|q| q.predicate.as_str() == RDF_REST)
                    .and_then(|q| blank(&q.object));
                match rest {
                    Some(next) if self.shape_of(next) == Shape::ListCell => {
                        self.shapes.insert(next, Shape::Labelled);
                        top.push(next);
                        cur = next;
                    }
                    _ => break,
                }
            }
        }
        self.shapes.insert(b, Shape::Labelled);
        top
    }
}

/// Where the blank nodes of `quads` occur.
fn usage(quads: &[Quad]) -> HashMap<&str, Usage> {
    let mut usage: HashMap<&str, Usage> = HashMap::new();
    for (i, q) in quads.iter().enumerate() {
        cancel::poll();
        if let Some(b) = blank(&q.subject) {
            usage.entry(b).or_default().subject_of.push(i);
        }
        match &q.object {
            Term::BlankNode(b) => usage.entry(b.label()).or_default().object_of.push(i),
            t => t.for_each_blank(&mut |b| usage.entry(b).or_default().elsewhere = true),
        }
        if let Some(b) = q.graph.as_ref().and_then(blank) {
            usage.entry(b).or_default().elsewhere = true;
        }
    }
    usage
}
