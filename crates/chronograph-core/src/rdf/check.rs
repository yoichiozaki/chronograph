//! Which parallel edges are triples.
//!
//! A snapshot that holds RDF can hold other data as well: edges whose keys are no predicates, or
//! whose ends are no terms. Whatever reads triples asks for some of them, by graph, subject,
//! predicate and object, and looks at the parallel edges that fit. An edge that fits and is no triple
//! is an error: nobody counts it as a triple, and nobody leaves it out without a word. An edge that
//! does not fit is not looked at.

use std::sync::Arc;

use super::graphs::Graphs;
use super::iri;
use super::mapping::{graph_name, split_key};
use super::term::{RDF, Term, is_blank_node_label};
use super::xsd;
use crate::cancel::Ticker;
use crate::error::{Error, Result};
use crate::graph::Snapshot;
use crate::symbols::{Handle, NamesView};
use crate::version::descendant_path;

/// What a node can be in a triple.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Nothing: its ID is no term.
    None,
    /// An object: it is a literal or a triple term.
    Object,
    /// A subject or an object: it is an IRI or a blank node.
    Resource,
}

impl Kind {
    pub(crate) fn of(id: &str) -> Kind {
        if !is_term(id) {
            Kind::None
        } else if id.starts_with(['"', '<']) {
            Kind::Object
        } else {
            Kind::Resource
        }
    }
}

/// Whether there is an RDF triple of these node IDs.
pub(crate) fn is_triple(s: &str, p: &str, o: &str) -> bool {
    Kind::of(s) == Kind::Resource && iri::is_absolute(p) && Kind::of(o) != Kind::None
}

/// Whether [`Term::from_node_id`] accepts `id`. Most IDs are decided without making the term.
pub(crate) fn is_term(id: &str) -> bool {
    if let Some(label) = id.strip_prefix("_:") {
        return is_blank_node_label(label);
    }
    if id.starts_with('"') {
        return is_simple_literal(id) || Term::from_node_id(id).is_ok();
    }
    if id.starts_with("<<(") {
        return Term::from_node_id(id).is_ok();
    }
    iri::is_absolute(id)
}

/// Whether `id` is a literal in canonical form that has no escape and, if any, a short language tag
/// or a datatype. (Others can be canonical too.)
fn is_simple_literal(id: &str) -> bool {
    // U+FFFE and U+FFFF, which are escaped, begin with the last of these bytes.
    let stops = |b: u8| b < 0x20 || matches!(b, b'"' | b'\\' | 0x7F | 0xEF);
    let text = &id[1..];
    let end = text.bytes().position(stops).unwrap_or(text.len());
    let Some(rest) = text[end..].strip_prefix('"') else {
        return false;
    };
    if let Some(tag) = rest.strip_prefix('@') {
        return matches!(tag.len(), 2 | 3) && tag.bytes().all(|b| b.is_ascii_lowercase());
    }
    let datatype = rest.strip_prefix("^^<").and_then(|d| d.strip_suffix('>'));
    rest.is_empty()
        || datatype.is_some_and(|d| d != xsd::STRING && !d.starts_with(RDF) && iri::is_absolute(d))
}

/// Says of edges whether they can be triples. Many edges share an end, so it keeps what it found out
/// about some nodes.
#[derive(Default)]
pub(crate) struct Ends {
    /// By their handles, modulo the length.
    known: Vec<(Handle, Kind)>,
}

impl Ends {
    /// Whether an edge from `s` to `o` is a triple if its key is that of one.
    #[inline]
    pub(crate) fn fit(&mut self, names: &NamesView, s: Handle, o: Handle) -> bool {
        self.kind(names, s) == Kind::Resource && self.kind(names, o) != Kind::None
    }

    #[inline]
    fn kind(&mut self, names: &NamesView, h: Handle) -> Kind {
        const PLACES: usize = 256;
        if self.known.is_empty() {
            self.known = vec![(Handle::MAX, Kind::None); PLACES];
        }
        let place = &mut self.known[h as usize % PLACES];
        if place.0 != h {
            *place = (h, Kind::of(names.get(h)));
        }
        place.1
    }
}

/// Why the parallel edge from `s` to `o` with this key is no triple, if it is none.
pub(crate) fn why_no_triple(s: &str, o: &str, key: &str) -> Option<String> {
    let (predicate, graph) = split_key(key);
    if is_triple(s, predicate, o) && graph.is_none_or(|g| Kind::of(g) == Kind::Resource) {
        return None;
    }
    if !iri::is_absolute(predicate) {
        return Some(NO_PREDICATE.into());
    }
    if let Some(Err(e)) = graph.map(graph_name) {
        return Some(plain(e));
    }
    match Term::from_node_id(s) {
        Err(e) => return Some(plain(e)),
        Ok(t) if !t.is_resource() => {
            return Some("its subject is neither an IRI nor a blank node".into());
        }
        Ok(_) => {}
    }
    Term::from_node_id(o).err().map(plain)
}

/// Why an edge is no triple whatever its ends are.
pub(crate) const NO_PREDICATE: &str =
    "its key is not a predicate IRI, alone or with a space and the name of a graph";

/// `InvalidArgument` unless the parallel edge from `s` to `o` with this key is a triple.
pub(crate) fn check_edge(s: &str, o: &str, key: &str) -> Result<()> {
    match why_no_triple(s, o, key) {
        None => Ok(()),
        Some(why) => Err(Error::InvalidArgument(format!(
            "the parallel edge ({s:?}, {o:?}, {key:?}) is read as a triple, but {why}"
        ))),
    }
}

/// The message of an error without its class.
fn plain(e: Error) -> String {
    match e {
        Error::InvalidArgument(why) => why,
        other => other.to_string(),
    }
}

/// Edges that are read as triples and are none, of which the first one by its node IDs and its key
/// becomes the error, whatever the order is in which they are read.
#[derive(Default)]
pub(crate) struct Refused(Option<[Arc<str>; 3]>);

impl Refused {
    pub(crate) fn add(&mut self, names: &NamesView, s: Handle, o: Handle, key: &str) {
        let edge = [names.get(s), names.get(o), key];
        if self
            .0
            .as_ref()
            .is_none_or(|e| edge < [&*e[0], &*e[1], &*e[2]])
        {
            self.0 = Some(edge.map(Arc::from));
        }
    }

    /// The error, if there is an edge.
    pub(crate) fn check(&self) -> Result<()> {
        match &self.0 {
            Some([s, o, key]) => check_edge(s, o, key),
            None => Ok(()),
        }
    }
}

/// `InvalidArgument` if one of the parallel edges of `graphs` is no triple. If `since` is an earlier
/// version for which there is no such edge, this looks at what has changed since then.
pub(crate) fn check_graphs(
    snapshot: &Snapshot,
    graphs: &Graphs,
    since: Option<&Snapshot>,
) -> Result<()> {
    let (state, names) = (snapshot.state(), snapshot.names());
    let (mut ends, mut refused) = (Ends::default(), Refused::default());
    let ticker = Ticker::new();
    let mut look = |s: Handle, o: Handle, key: &str| {
        ticker.tick();
        let predicate = graphs.predicate_of(key);
        if predicate.is_some_and(|p| !iri::is_absolute(p) || !ends.fit(&names, s, o)) {
            refused.add(&names, s, o, key);
        }
    };
    let path = since.and_then(|s| descendant_path(s.meta(), snapshot.meta()));
    if let Some(path) = path {
        for change in path.iter().flat_map(|meta| meta.delta.edge_attrs().iter()) {
            let records = state.contains(change.u) && state.contains(change.v);
            let records = records.then(|| state.edge_attr_map((change.u, change.v)));
            if records
                .flatten()
                .is_some_and(|r| r.contains_key(&change.key))
            {
                look(change.u, change.v, &change.key);
            }
        }
    } else {
        state.nodes.for_each(|h, _| {
            let h = h as Handle;
            for a in state.out(h) {
                ticker.tick();
                for key in state
                    .edge_attr_map((h, a.node))
                    .into_iter()
                    .flat_map(|r| r.keys())
                {
                    look(h, a.node, key);
                }
            }
        });
    }
    refused.check()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_ids_are_terms_as_decoding_them_says() {
        // Every ID that begins with one of these parts, goes on with a second one and ends with a third.
        let starts = [
            "", "\"", "\"a", "\"é b", "_:", "_:a", "urn:", "urn:a", "a", "<<( ",
        ];
        let middles = [
            "",
            "\\n",
            "\\t",
            "\\u000A",
            "\\u0001",
            "\\u007F",
            "\n",
            "\u{7f}",
            "\u{1}",
            "\\\"",
            "\\\\",
            "\\",
            "\u{fffe}",
            "\\uFFFE",
            "\u{ff01}",
            " ",
            ".",
            "é",
            "<urn:a> <urn:p> \"x\" )>>",
            "<urn:a> <urn:p> \"x\"@EN )>>",
            "\"x\" <urn:p> _:b )>>",
        ];
        let ends = [
            "",
            "\"",
            "\"@en",
            "\"@EN",
            "\"@eng",
            "\"@engl",
            "\"@en-us",
            "\"@en--ltr",
            "\"@en--up",
            "\"@e",
            "\"@e1",
            "\"^^<urn:d>",
            "\"^^<d>",
            "\"^^<urn:d",
            "\"^^urn:d",
            "\"^^<urn:a b>",
            "\"^^<http://www.w3.org/2001/XMLSchema#integer>",
            "\"^^<http://www.w3.org/2001/XMLSchema#string>",
            "\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#langString>",
            "\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#HTML>",
            "\"\"",
            "\" ",
        ];
        let mut found = [0; 3];
        for id in starts.iter().flat_map(|s| {
            middles
                .iter()
                .flat_map(move |m| ends.map(|e| format!("{s}{m}{e}")))
        }) {
            let kind = match Term::from_node_id(&id) {
                Err(_) => Kind::None,
                Ok(t) if t.is_resource() => Kind::Resource,
                Ok(_) => Kind::Object,
            };
            assert_eq!(Kind::of(&id), kind, "{id:?}");
            found[kind as usize] += 1;
        }
        assert!(found.iter().all(|&n| n > 10), "{found:?}");
    }
}
