//! Node map generation and deserialization (§§7.2, 8.1–8.3). There is no
//! need to materialize the flattened document: quads for a given (graph,
//! subject) merge as a set. Only @index can conflict across descriptions.

use std::collections::{BTreeMap, BTreeSet};

use super::super::{
    BaseDirection, Dataset, Iri, Literal, Quad, RDF_FIRST, RDF_NIL, RDF_REST, RDF_TYPE, Term, iri,
    is_blank_node_label, is_language_tag, lex, xsd,
};
use super::expand::{Item, Node, ValueObject};
use super::json::{self, Value};
use super::{
    DropReason, I18N, Processor, RDF_DIRECTION, RDF_JSON, RDF_LANGUAGE, RDF_VALUE, RdfDirection,
};
use crate::{Result, cancel};

pub(super) fn convert(processor: &Processor<'_>, nodes: Vec<Item>) -> Result<Dataset> {
    let mut builder = Builder {
        processor,
        labels: BTreeSet::new(),
        counter: 0,
        renamed: BTreeMap::new(),
        indexes: BTreeMap::new(),
        compounds: BTreeSet::new(),
        iris: lex::Interner::default(),
        is_left_out: false,
        quads: Vec::new(),
    };
    collect_labels(&nodes, &mut builder.labels);
    builder.nodes(&nodes, None)?;
    Ok(Dataset::from_quads(builder.quads))
}

fn collect_labels<'a>(items: &'a [Item], labels: &mut BTreeSet<&'a str>) {
    for item in items {
        cancel::poll();
        match item {
            Item::Node(node) => {
                for (id, _) in node.id.iter().chain(&node.types) {
                    cancel::poll();
                    if let Some(label) = id.strip_prefix("_:") {
                        labels.insert(label);
                    }
                }
                if let Some(graph) = &node.graph {
                    collect_labels(graph, labels);
                }
                collect_labels(&node.included, labels);
                for property in &node.properties {
                    collect_labels(&property.values, labels);
                }
            }
            Item::List(items, _) => collect_labels(items, labels),
            Item::Value(_) => {}
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Compound<'a> {
    graph: Option<Term>,
    subject: Term,
    predicate: Iri,
    text: &'a str,
    index: Option<&'a str>,
    language: Option<&'a str>,
    direction: BaseDirection,
}

struct Builder<'a, 'b> {
    processor: &'a Processor<'b>,
    labels: BTreeSet<&'a str>,
    counter: usize,
    renamed: BTreeMap<&'a str, Term>,
    indexes: BTreeMap<(Option<Term>, Term), &'a str>,
    compounds: BTreeSet<Compound<'a>>,
    iris: lex::Interner,
    /// Whether RDF cannot have the name of the graph that is being read. Its statements are left out then, but not
    /// the named graphs in it.
    is_left_out: bool,
    quads: Vec<Quad>,
}

fn key_size(graph: Option<&Term>, subject: &Term) -> usize {
    let length = |term: &Term| match term {
        Term::Iri(i) => i.as_str().len(),
        Term::BlankNode(b) => b.label().len(),
        _ => 0,
    };
    graph.map_or(0, length).saturating_add(length(subject))
}

impl<'a> Builder<'a, '_> {
    fn blank(&mut self) -> Term {
        loop {
            cancel::poll();
            let name = format!("g{}", self.counter);
            self.counter += 1;
            if !self.labels.contains(name.as_str()) {
                return Term::blank_unchecked(name.into());
            }
        }
    }

    fn iri(&mut self, value: &str) -> Option<Iri> {
        if let Some(iri) = self.iris.get(value) {
            return Some(Iri::unchecked(iri));
        }
        iri::is_absolute(value).then(|| Iri::unchecked(self.iris.intern(value)))
    }

    fn rejected_iri(&self, at: usize, name: &str) -> Result<()> {
        let reason = if name.starts_with("_:") {
            DropReason::BlankPredicate
        } else if iri::is_reference(name) {
            DropReason::RelativeIri
        } else {
            DropReason::InvalidIri
        };
        self.processor.drop_statement(at, reason, name)
    }

    fn resource(&mut self, name: &'a str, at: usize) -> Result<Option<Term>> {
        let Some(label) = name.strip_prefix("_:") else {
            let term = self.iri(name).map(Term::Iri);
            if term.is_none() {
                self.rejected_iri(at, name)?;
            }
            return Ok(term);
        };
        if is_blank_node_label(label) {
            return Ok(Some(Term::blank_unchecked(label.into())));
        }
        if let Some(term) = self.renamed.get(label) {
            return Ok(Some(term.clone()));
        }
        let term = self.blank();
        self.renamed.insert(label, term.clone());
        Ok(Some(term))
    }

    fn emit(
        &mut self,
        graph: Option<&Term>,
        subject: &Term,
        predicate: Iri,
        object: Term,
    ) -> Result<()> {
        if self.is_left_out {
            return Ok(());
        }
        self.processor
            .spend(key_size(graph, subject).saturating_add(predicate.as_str().len()))?;
        self.quads.push(Quad {
            graph: graph.cloned(),
            subject: subject.clone(),
            predicate,
            object,
        });
        Ok(())
    }

    /// The nodes of a graph. A list that belongs to nothing goes with everything in it.
    fn nodes(&mut self, items: &'a [Item], graph: Option<&Term>) -> Result<()> {
        for item in items {
            match item {
                Item::Node(node) => drop(self.node(node, graph)?),
                Item::Value(value) => self.processor.free_floating(&value.value)?,
                Item::List(..) => {}
            }
        }
        Ok(())
    }

    /// The nodes in the values of a property of which nothing can be said in RDF. The node map has them, whatever
    /// they stand in.
    fn embedded(&mut self, values: &'a [Item], graph: Option<&Term>) -> Result<()> {
        for item in values {
            match item {
                Item::Node(node) => drop(self.node(node, graph)?),
                Item::List(items, _) => self.embedded(items, graph)?,
                Item::Value(_) => {}
            }
        }
        Ok(())
    }

    fn node(&mut self, node: &'a Node, graph: Option<&Term>) -> Result<Option<Term>> {
        cancel::poll();
        let subject = match &node.id {
            None => Some(self.blank()),
            Some((id, at)) => self.resource(id, *at)?,
        };
        if let Some((s, index)) = subject.as_ref().zip(node.index.as_deref()) {
            self.processor.spend(key_size(graph, s))?;
            let of = (graph.cloned(), s.clone());
            if (self.indexes.insert(of, index)).is_some_and(|previous| previous != index) {
                return Err(lex::syntax_error(
                    self.processor.text,
                    node.at,
                    "conflicting indexes",
                ));
            }
        }
        if let Some(named) = &node.graph {
            let name = match (&subject, &node.id) {
                (None, Some((id, _))) => Some(Term::iri_unchecked(id.as_str().into())),
                _ => subject.clone(),
            };
            let outer = std::mem::replace(&mut self.is_left_out, subject.is_none());
            self.nodes(named, name.as_ref())?;
            self.is_left_out = outer;
        }
        for (ty, at) in &node.types {
            cancel::poll();
            if let Some((s, object)) = subject.as_ref().zip(self.resource(ty, *at)?) {
                let predicate = Iri::unchecked(self.iris.intern(RDF_TYPE));
                self.emit(graph, s, predicate, object)?;
            }
        }
        self.nodes(&node.included, graph)?;
        for property in &node.properties {
            cancel::poll();
            let Some((s, predicate)) = subject.as_ref().zip(self.iri(&property.name)) else {
                if subject.is_some() && !property.values.is_empty() {
                    self.rejected_iri(property.at, &property.name)?;
                }
                self.embedded(&property.values, graph)?;
                continue;
            };
            for item in &property.values {
                // Merge repeated values in the node map before allocating a
                // fresh compound blank. Items of an ordered list stay separate.
                if self.processor.options.rdf_direction == Some(RdfDirection::CompoundLiteral)
                    && let Item::Value(value) = item
                    && let (Some(text), Some(direction)) = (value.value.string(), value.direction)
                {
                    self.processor.spend(
                        key_size(graph, s)
                            .saturating_add(predicate.as_str().len())
                            .saturating_add(value.language.as_ref().map_or(0, |lang| lang.len())),
                    )?;
                    if !self.compounds.insert(Compound {
                        graph: graph.cloned(),
                        subject: s.clone(),
                        predicate: predicate.clone(),
                        text,
                        index: value.index.as_deref(),
                        language: value.language.as_deref(),
                        direction,
                    }) {
                        continue;
                    }
                }
                if let Some(object) = self.object(item, graph)? {
                    if property.reverse {
                        self.emit(graph, &object, predicate.clone(), s.clone())?;
                    } else {
                        self.emit(graph, s, predicate.clone(), object)?;
                    }
                }
            }
        }
        Ok(subject)
    }

    fn object(&mut self, item: &'a Item, graph: Option<&Term>) -> Result<Option<Term>> {
        match item {
            Item::Node(node) => self.node(node, graph),
            Item::Value(value) => self.value(value, graph),
            Item::List(items, _) => {
                let nil = Term::iri_unchecked(self.iris.intern(RDF_NIL));
                if items.is_empty() {
                    return Ok(Some(nil));
                }
                let first = Iri::unchecked(self.iris.intern(RDF_FIRST));
                let rest = Iri::unchecked(self.iris.intern(RDF_REST));
                let head = self.blank();
                let mut cell = head.clone();
                for (i, item) in items.iter().enumerate() {
                    if let Some(object) = self.object(item, graph)? {
                        self.emit(graph, &cell, first.clone(), object)?;
                    }
                    let next = if i + 1 < items.len() {
                        self.blank()
                    } else {
                        nil.clone()
                    };
                    self.emit(graph, &cell, rest.clone(), next.clone())?;
                    cell = next;
                }
                Ok(Some(head))
            }
        }
    }

    fn value(&mut self, v: &ValueObject, graph: Option<&Term>) -> Result<Option<Term>> {
        let ty = v.ty.as_deref();
        let language = v.language.as_deref();
        self.processor.spend(
            ty.map_or(0, str::len)
                .saturating_add(language.map_or(0, str::len))
                .saturating_add(v.value.size),
        )?;
        if let Some(lang) = language.filter(|lang| !is_language_tag(lang)) {
            self.processor
                .drop_statement(v.language_at, DropReason::InvalidLanguage, lang)?;
            return Ok(None);
        }
        let raw;
        let (text, default) = if ty == Some("@json") {
            let mut literal = String::new();
            v.value.canonical(&mut literal).map_err(|e| {
                self.processor
                    .error(&v.value, format!("invalid JSON literal: {e}"))
            })?;
            return Ok(Some(Literal::typed(&literal, RDF_JSON)?.into()));
        } else {
            match &v.value.value {
                Value::Bool(b) => (if *b { "true" } else { "false" }, xsd::BOOLEAN),
                Value::Number(s) => {
                    if ty != Some(xsd::DOUBLE)
                        && let Some(integer) = integer(s)
                    {
                        raw = integer;
                        (raw.as_str(), xsd::INTEGER)
                    } else {
                        let x = json::finite(s).ok_or_else(|| {
                            self.processor.error(
                                &v.value,
                                "invalid typed value: number outside the finite binary64 range",
                            )
                        })?;
                        raw = xsd::double_canonical(x);
                        (raw.as_str(), xsd::DOUBLE)
                    }
                }
                Value::Str(s) => (s.as_ref(), xsd::STRING),
                _ => return Ok(None),
            }
        };
        match (self.processor.options.rdf_direction, v.direction) {
            (Some(RdfDirection::I18nDatatype), Some(dir)) => {
                let datatype = format!("{I18N}{}_{}", language.unwrap_or(""), dir.as_str());
                Ok(Some(Literal::typed(text, &datatype)?.into()))
            }
            (Some(RdfDirection::CompoundLiteral), Some(dir)) => {
                let subject = self.blank();
                for (p, label) in [
                    (RDF_VALUE, Some(text)),
                    (RDF_DIRECTION, Some(dir.as_str())),
                    (RDF_LANGUAGE, language),
                ] {
                    if let Some(label) = label {
                        self.emit(
                            graph,
                            &subject,
                            Iri::unchecked(p.into()),
                            Literal::string(label).into(),
                        )?;
                    }
                }
                Ok(Some(subject))
            }
            _ if language.is_some() => Ok(Some(
                Literal::lang(text, language.unwrap_or_default())?.into(),
            )),
            _ => {
                let datatype = ty.unwrap_or(default);
                if !iri::is_absolute(datatype) {
                    self.rejected_iri(v.value.at, datatype)?;
                    return Ok(None);
                }
                Literal::typed(text, datatype)
                    .map(|l| Some(l.into()))
                    .map_err(|_| self.processor.error(&v.value, "invalid typed value"))
            }
        }
    }
}

/// An integral decimal with magnitude below 10^21. Check the token, not the
/// nearest binary64 (which would round 9007199254740993, for example).
fn integer(text: &str) -> Option<String> {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let fraction = mantissa.split_once('.').map_or(0, |(_, frac)| frac.len());
    let digits = mantissa.replace('.', "");
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some("0".into());
    }
    let significant = digits.trim_end_matches('0');
    let places = exponent
        .parse::<i64>()
        .ok()?
        .checked_sub(i64::try_from(fraction).ok()?)?
        .checked_add(i64::try_from(digits.len()).ok()?)?;
    let places = usize::try_from(places).ok()?;
    if places > 21 || places < significant.len() {
        return None;
    }
    let sign = if text.starts_with('-') { "-" } else { "" };
    Some(format!(
        "{sign}{significant}{}",
        "0".repeat(places - significant.len())
    ))
}
