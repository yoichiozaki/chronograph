//! Serialize RDF as expanded JSON-LD (§§8.4–8.5). Keep references into the
//! sorted dataset. There is no blank node relabelling or recursive embedding
//! of the graph, only the list and compound literal substitutions.

use std::collections::{BTreeMap, BTreeSet};

use super::super::{
    BaseDirection, Dataset, Literal, Quad, RDF_FIRST, RDF_NIL, RDF_REST, RDF_TYPE, Term,
    is_language_tag, xsd,
};
use super::json::{self, quote};
use super::{I18N, Options, RDF_DIRECTION, RDF_JSON, RDF_LANGUAGE, RDF_VALUE, RdfDirection};
use crate::{Error, Result, cancel};

const RDF_LIST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#List";
const MAX_INLINE: usize = 12;
type Fields<'a> = BTreeMap<&'a str, Vec<&'a Term>>;
type References<'a> = BTreeMap<&'a Term, Option<&'a Quad>>;

#[derive(Default)]
struct Graph<'a> {
    nodes: BTreeMap<&'a Term, Fields<'a>>,
    ends: Vec<&'a Quad>,
    lists: BTreeMap<&'a Term, Vec<&'a Term>>,
    compounds: BTreeMap<&'a Term, Compound<'a>>,
}

pub(super) fn write(data: &Dataset, options: &Options) -> Result<String> {
    let mut graphs = BTreeMap::<Option<&Term>, Graph>::new();
    let mut refs = References::new();
    let mut subjects = BTreeMap::new();
    for q in data.quads() {
        cancel::poll();
        let (s, p, o, name) = (q.subject(), q.predicate().as_str(), q.object(), q.graph());
        if matches!(o, Term::Triple(_)) {
            return Err(Error::InvalidArgument(
                "JSON-LD 1.1 cannot represent RDF triple terms".into(),
            ));
        }
        if let Some(name) = name {
            graphs
                .entry(None)
                .or_default()
                .nodes
                .entry(name)
                .or_default();
            if matches!(name, Term::BlankNode(_)) {
                refs.insert(name, None);
            }
        }
        let graph = graphs.entry(name).or_default();
        let ty = p == RDF_TYPE && !options.use_rdf_type && o.is_resource();
        let key = if ty { "@type" } else { p };
        graph
            .nodes
            .entry(s)
            .or_default()
            .entry(key)
            .or_default()
            .push(o);
        if matches!(s, Term::BlankNode(_))
            && subjects.insert(s, name).is_some_and(|prev| prev != name)
        {
            refs.insert(s, None);
        }
        if matches!(o, Term::BlankNode(_)) {
            refs.entry(o)
                .and_modify(|v| *v = None)
                .or_insert((!ty).then_some(q));
        } else if o.as_iri() == Some(RDF_NIL) && p == RDF_REST {
            graph.ends.push(q);
        }
    }
    for (name, graph) in &mut graphs {
        graph.fold(*name, &refs, options)?;
    }
    let mut out = String::new();
    let default = graphs.remove(&None).unwrap_or_default();
    default.write(&mut out, options, Some(&graphs))?;
    Ok(out)
}

struct Chain<'a> {
    owner: &'a Term,
    cells: Vec<&'a Term>,
    values: Vec<&'a Term>,
}

impl<'a> Graph<'a> {
    fn fold(
        &mut self,
        name: Option<&Term>,
        refs: &References<'a>,
        options: &Options,
    ) -> Result<()> {
        let incoming = |node: &Term| {
            refs.get(node)
                .copied()
                .flatten()
                .filter(|q| q.graph() == name)
        };
        if options.rdf_direction == Some(RdfDirection::CompoundLiteral) {
            // Equal values of one property merge on expansion. Inline at most one.
            let mut seen = BTreeSet::new();
            for (&id, fields) in &self.nodes {
                cancel::poll();
                if let Some(q) = incoming(id)
                    && let Some(value) = compound(fields)?
                    && seen.insert((
                        q.subject(),
                        q.predicate(),
                        value.value,
                        value.direction,
                        value.language.map(str::to_ascii_lowercase),
                    ))
                {
                    self.compounds.insert(id, value);
                }
            }
            for key in self.compounds.keys() {
                cancel::poll();
                self.nodes.remove(key);
            }
        }
        // Walk backwards only from rdf:nil. Each eligible cell has one
        // predecessor in the entire dataset and is visited at most once.
        let mut candidates = BTreeMap::new();
        let mut heads = BTreeMap::new();
        for mut edge in self.ends.drain(..) {
            let mut cells = Vec::new();
            let mut values = Vec::new();
            while edge.predicate().as_str() == RDF_REST {
                cancel::poll();
                let cell = edge.subject();
                let Some(previous) = incoming(cell) else {
                    break;
                };
                let Some(value) = self.nodes.get(cell).and_then(list_value) else {
                    break;
                };
                cells.push(cell);
                values.push(value);
                edge = previous;
            }
            if !cells.is_empty() {
                values.reverse();
                for &cell in &cells {
                    cancel::poll();
                    heads.insert(cell, edge.object());
                }
                candidates.insert(
                    edge.object(),
                    Chain {
                        owner: edge.subject(),
                        cells,
                        values,
                    },
                );
            }
        }
        // A list can be its own item. Keep unanchored cycles and deeply
        // nested collections explicit rather than losing nodes or recursing.
        for (&head, chain) in &candidates {
            cancel::poll();
            let mut parent = chain.owner;
            for _ in 0..MAX_INLINE {
                let Some(outer) = heads.get(parent).and_then(|h| candidates.get(h)) else {
                    for &cell in &chain.cells {
                        cancel::poll();
                        self.nodes.remove(cell);
                    }
                    self.lists.insert(head, chain.values.clone());
                    break;
                };
                parent = outer.owner;
            }
        }
        Ok(())
    }

    fn write(
        &self,
        out: &mut String,
        options: &Options,
        named: Option<&BTreeMap<Option<&'a Term>, Self>>,
    ) -> Result<()> {
        // Root array, node, property array and value object; two more for @graph.
        let depth = if named.is_some() { 4 } else { 6 };
        out.push('[');
        for (i, (&id, fields)) in self.nodes.iter().enumerate() {
            cancel::poll();
            if i != 0 {
                out.push(',');
            }
            out.push_str("{\"@id\":");
            quote(&id.to_node_id(), out);
            if let Some(graph) = named.and_then(|graphs| graphs.get(&Some(id))) {
                out.push_str(",\"@graph\":");
                graph.write(out, options, None)?;
            }
            for (&key, terms) in fields {
                out.push(',');
                quote(key, out);
                out.push_str(":[");
                let mut seen = BTreeSet::new();
                let mut comma = false;
                for &term in terms {
                    cancel::poll();
                    let start = out.len();
                    if comma {
                        out.push(',');
                    }
                    let value = out.len();
                    if key == "@type" {
                        quote(&term.to_node_id(), out);
                    } else {
                        self.object(term, out, options, depth)?;
                    }
                    if options.use_native_types
                        && matches!(term, Term::Literal(_))
                        && terms.len() > 1
                        && !seen.insert(out[value..].to_owned())
                    {
                        out.truncate(start);
                    } else {
                        comma = true;
                    }
                }
                out.push(']');
            }
            out.push('}');
        }
        out.push(']');
        Ok(())
    }

    fn object(&self, term: &Term, out: &mut String, options: &Options, depth: usize) -> Result<()> {
        cancel::poll();
        if let Term::Literal(value) = term {
            literal(value, out, options, depth)?;
        } else if term.as_iri() == Some(RDF_NIL) {
            out.push_str("{\"@list\":[]}");
        } else if let Some(items) = self.lists.get(term) {
            out.push_str("{\"@list\":[");
            for (i, item) in items.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                self.object(item, out, options, depth + 2)?;
            }
            out.push_str("]}");
        } else if let Some(value) = self.compounds.get(term) {
            value.write(out);
        } else {
            out.push_str("{\"@id\":");
            quote(&term.to_node_id(), out);
            out.push('}');
        }
        Ok(())
    }
}

fn one<'a>(fields: &Fields<'a>, name: &str) -> Option<&'a Term> {
    match fields.get(name)?.as_slice() {
        [term] => Some(*term),
        _ => None,
    }
}

fn list_value<'a>(fields: &Fields<'a>) -> Option<&'a Term> {
    if fields.len() != 2 && !(fields.len() == 3 && one(fields, "@type")?.as_iri() == Some(RDF_LIST))
    {
        return None;
    }
    one(fields, RDF_REST)?;
    one(fields, RDF_FIRST)
}

struct Compound<'a> {
    value: &'a str,
    language: Option<&'a str>,
    direction: &'a str,
}

impl Compound<'_> {
    fn write(&self, out: &mut String) {
        out.push_str("{\"@value\":");
        quote(self.value, out);
        if let Some(lang) = self.language {
            out.push_str(",\"@language\":");
            quote(lang, out);
        }
        out.push_str(",\"@direction\":");
        quote(self.direction, out);
        out.push('}');
    }
}

fn compound<'a>(fields: &Fields<'a>) -> Result<Option<Compound<'a>>> {
    let plain = |name| match one(fields, name) {
        Some(Term::Literal(l)) if l.datatype() == xsd::STRING => Some(l.lexical()),
        _ => None,
    };
    let (Some(value), Some(direction)) = (plain(RDF_VALUE), plain(RDF_DIRECTION)) else {
        return Ok(None);
    };
    let language = plain(RDF_LANGUAGE);
    if fields.len() != 2 + usize::from(language.is_some()) {
        return Ok(None);
    }
    if BaseDirection::parse(direction).is_none() {
        return Err(Error::InvalidArgument("invalid base direction".into()));
    }
    if language.is_some_and(|s| !is_language_tag(s)) {
        return Err(Error::InvalidArgument(
            "invalid language-tagged string".into(),
        ));
    }
    Ok(Some(Compound {
        value,
        language,
        direction,
    }))
}

fn native(value: &Literal) -> Option<String> {
    if !matches!(value.datatype(), xsd::BOOLEAN | xsd::INTEGER | xsd::DOUBLE) {
        return None;
    }
    match value.value()?.ok()? {
        xsd::Value::Boolean(b) => Some(b.to_string()),
        xsd::Value::Integer(d) => {
            let digits = d.canonical();
            json::finite(&digits).map(|_| digits)
        }
        xsd::Value::Double(d) if d.is_finite() => Some(json::number(d)),
        _ => None,
    }
}

fn literal(value: &Literal, out: &mut String, options: &Options, depth: usize) -> Result<()> {
    let ty = value.datatype();
    let text = value.lexical();
    if value.direction().is_some() {
        return Err(Error::InvalidArgument(
            "JSON-LD 1.1 cannot represent RDF 1.2 directional literals".into(),
        ));
    }
    if options.rdf_direction == Some(RdfDirection::I18nDatatype)
        && let Some((lang, dir)) = ty.strip_prefix(I18N).and_then(|s| s.split_once('_'))
        && (lang.is_empty() || is_language_tag(lang))
        && BaseDirection::parse(dir).is_some()
    {
        Compound {
            value: text,
            language: (!lang.is_empty()).then_some(lang),
            direction: dir,
        }
        .write(out);
        return Ok(());
    }
    out.push_str("{\"@value\":");
    if ty == RDF_JSON {
        let json = json::parse(text)
            .map_err(|e| Error::InvalidArgument(format!("invalid JSON literal: {e}")))?;
        let mut canonical = String::new();
        json.canonical(&mut canonical)?;
        if (canonical == text || options.use_native_types)
            && json.fits(json::MAX_DEPTH.saturating_sub(depth))
        {
            out.push_str(&canonical);
            out.push_str(",\"@type\":\"@json\"}");
            return Ok(());
        }
        // Keep the explicit datatype if @json would change the spelling on
        // re-import or nest too deeply inside the outer document.
    }
    if options.use_native_types
        && let Some(raw) = native(value)
    {
        out.push_str(&raw);
    } else {
        quote(text, out);
        if let Some(lang) = value.language() {
            out.push_str(",\"@language\":");
            quote(lang, out);
        } else if ty != xsd::STRING {
            out.push_str(",\"@type\":");
            quote(ty, out);
        }
    }
    out.push('}');
    Ok(())
}
