//! Compiles SHACL Core constraints and records the data that they read.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::{
    Bound, Compiler, Constraint, KIND_BLANK, KIND_IRI, KIND_LITERAL, ShapeId, invalid, iri,
    is_resource, literal_parts,
};
use crate::error::{Error, Result};
use crate::rdf::xsd;
use crate::regex::Regex;
use crate::shacl::path::{Step, read_list};
use crate::shacl::vocab::*;

/// A non-negative `xsd:integer` parameter (values beyond `u64` saturate: no count reaches them).
fn count(node: &str, param: &str, value: &str) -> Result<u64> {
    let bad = || {
        invalid(
            node,
            format!("the value {value} of <{param}> is not a non-negative integer (xsd:integer)"),
        )
    };
    let (lexical, datatype) = literal_parts(value).ok_or_else(bad)?;
    match xsd::parse(&lexical, &datatype) {
        Some(Ok(xsd::Value::Integer(d))) if !d.is_negative() && datatype == xsd::INTEGER => {
            Ok(d.canonical().parse::<u64>().unwrap_or(u64::MAX))
        }
        _ => Err(bad()),
    }
}

/// A boolean parameter: SHACL activates `sh:uniqueLang`, `sh:closed` and
/// `sh:qualifiedValueShapesDisjoint` only with the term `true`, so `"1"^^xsd:boolean` is
/// false (W3C test uniqueLang-002); a value that is no boolean is an error.
fn boolean(node: &str, param: &str, value: &str) -> Result<bool> {
    let bad = || {
        invalid(
            node,
            format!("the value {value} of <{param}> is not a boolean"),
        )
    };
    let (lexical, datatype) = literal_parts(value).ok_or_else(bad)?;
    match xsd::parse(&lexical, &datatype) {
        Some(Ok(xsd::Value::Boolean(_))) => Ok(lexical == "true"),
        _ => Err(bad()),
    }
}

fn string(node: &str, param: &str, value: &str) -> Result<String> {
    match literal_parts(value) {
        Some((lexical, datatype)) if datatype == xsd::STRING => Ok(lexical),
        _ => Err(invalid(
            node,
            format!("the value {value} of <{param}> is not a string"),
        )),
    }
}

impl Compiler<'_> {
    fn list(&self, node: &str, head: &Arc<str>) -> Result<Vec<Arc<str>>> {
        read_list(self.g, head).map_err(|e| invalid(node, e))
    }

    /// The shape `value` that `node` refers to with `param`; nodes in state `from` are checked
    /// against it.
    fn refer(
        &mut self,
        node: &Arc<str>,
        param: &str,
        value: &Arc<str>,
        from: u32,
    ) -> Result<ShapeId> {
        if !is_resource(value) {
            return Err(invalid(
                node,
                format!("{value} in <{param}> is not a shape (an IRI or a blank node)"),
            ));
        }
        let property_shape = !self.g.objects(value, PATH).is_empty();
        if param == NODE && property_shape {
            return Err(invalid(
                node,
                format!("its sh:node {value} is not a node shape (it has an sh:path)"),
            ));
        }
        if param == PROPERTY && !property_shape {
            return Err(invalid(
                node,
                format!("its sh:property {value} is not a property shape (it has no sh:path)"),
            ));
        }
        if self.checking {
            return Ok(ShapeId::MAX);
        }
        let id = self.ids[value];
        self.access.edge(from, Step::Eps, self.entries[id as usize]);
        Ok(id)
    }

    pub(super) fn constraints(
        &mut self,
        node: &Arc<str>,
        siblings: &[Arc<str>],
        entry: u32,
        value: u32,
    ) -> Result<Vec<Constraint>> {
        let g = self.g;
        let mut out = Vec::new();
        for c in g.objects(node, CLASS) {
            let c = iri(node, CLASS, &c)?;
            self.classes.insert(c.clone());
            self.reads_at(value).types = true;
            out.push(Constraint::Class(c));
        }
        let datatypes = g.objects(node, DATATYPE);
        for d in datatypes {
            out.push(Constraint::Datatype(iri(node, DATATYPE, &d)?));
        }
        for k in g.objects(node, NODE_KIND) {
            let bits = match &*k {
                IRI => KIND_IRI,
                BLANK_NODE => KIND_BLANK,
                LITERAL => KIND_LITERAL,
                BLANK_NODE_OR_IRI => KIND_BLANK | KIND_IRI,
                BLANK_NODE_OR_LITERAL => KIND_BLANK | KIND_LITERAL,
                IRI_OR_LITERAL => KIND_IRI | KIND_LITERAL,
                _ => return Err(invalid(node, format!("{k} is not a node kind"))),
            };
            out.push(Constraint::NodeKind(bits));
        }
        for (param, make) in [
            (MIN_COUNT, Constraint::MinCount as fn(u64) -> Constraint),
            (MAX_COUNT, Constraint::MaxCount),
            (MIN_LENGTH, Constraint::MinLength),
            (MAX_LENGTH, Constraint::MaxLength),
        ] {
            for v in g.objects(node, param) {
                out.push(make(count(node, param, &v)?));
            }
        }
        for (param, make) in [
            (
                MIN_EXCLUSIVE,
                Constraint::MinExclusive as fn(Bound) -> Constraint,
            ),
            (MIN_INCLUSIVE, Constraint::MinInclusive),
            (MAX_EXCLUSIVE, Constraint::MaxExclusive),
            (MAX_INCLUSIVE, Constraint::MaxInclusive),
        ] {
            for v in g.objects(node, param) {
                let Some((lexical, datatype)) = literal_parts(&v) else {
                    return Err(invalid(
                        node,
                        format!("the value {v} of <{param}> is not a literal"),
                    ));
                };
                let value = xsd::parse(&lexical, &datatype).and_then(|r| r.ok());
                out.push(make(Bound { literal: v, value }));
            }
        }
        let flags = match self.one(node, FLAGS)? {
            Some(f) => string(node, FLAGS, &f)?,
            None => String::new(),
        };
        let compile = |pattern: &str| {
            Regex::new(pattern, &flags).map_err(|e| match e {
                Error::InvalidArgument(why) => invalid(node, why),
                other => other,
            })
        };
        let patterns = g.objects(node, PATTERN);
        if patterns.is_empty() && !flags.is_empty() {
            compile("")?;
        }
        for p in patterns {
            let re = compile(&string(node, PATTERN, &p)?)?;
            out.push(Constraint::Pattern(Arc::new(re)));
        }
        for list in g.objects(node, LANGUAGE_IN) {
            let mut ranges = Vec::new();
            for item in self.list(node, &list)? {
                ranges.push(string(node, LANGUAGE_IN, &item)?.to_ascii_lowercase());
            }
            out.push(Constraint::LanguageIn(ranges));
        }
        for v in g.objects(node, UNIQUE_LANG) {
            if boolean(node, UNIQUE_LANG, &v)? {
                out.push(Constraint::UniqueLang);
            }
        }
        for (param, make) in [
            (EQUALS, Constraint::Equals as fn(Arc<str>) -> Constraint),
            (DISJOINT, Constraint::Disjoint),
            (LESS_THAN, Constraint::LessThan),
            (LESS_THAN_OR_EQUALS, Constraint::LessThanOrEquals),
        ] {
            for p in g.objects(node, param) {
                let p = iri(node, param, &p)?;
                self.reads_at(entry).out.push(p.clone());
                out.push(make(p));
            }
        }
        for s in g.objects(node, NOT) {
            out.push(Constraint::Not(self.refer(node, NOT, &s, value)?));
        }
        for (param, make) in [
            (AND, Constraint::And as fn(Vec<ShapeId>) -> Constraint),
            (OR, Constraint::Or),
            (XONE, Constraint::Xone),
        ] {
            for list in g.objects(node, param) {
                let mut ids = Vec::new();
                for member in self.list(node, &list)? {
                    ids.push(self.refer(node, param, &member, value)?);
                }
                out.push(make(ids));
            }
        }
        for s in g.objects(node, NODE) {
            out.push(Constraint::Node(self.refer(node, NODE, &s, value)?));
        }
        for s in g.objects(node, PROPERTY) {
            out.push(Constraint::Property(self.refer(node, PROPERTY, &s, value)?));
        }
        self.qualified(node, siblings, value, &mut out)?;
        let mut ignored = Vec::new();
        if let Some(list) = self.one(node, IGNORED_PROPERTIES)? {
            for p in self.list(node, &list)? {
                ignored.push(iri(node, IGNORED_PROPERTIES, &p)?);
            }
        }
        if let Some(c) = self.one(node, CLOSED)?
            && boolean(node, CLOSED, &c)?
        {
            let mut allowed = BTreeSet::from_iter(ignored);
            for p in g.objects(node, PROPERTY) {
                for path in g.objects(&p, PATH) {
                    if is_resource(&path) && !path.starts_with("_:") {
                        allowed.insert(path);
                    }
                }
            }
            self.closed = true;
            self.reads_at(value).all_out = true;
            out.push(Constraint::Closed(allowed));
        }
        for v in g.objects(node, HAS_VALUE) {
            out.push(Constraint::HasValue(v));
        }
        for list in g.objects(node, IN) {
            let list = self.list(node, &list)?;
            out.push(Constraint::In(list.into_iter().collect()));
        }
        Ok(out)
    }

    /// `sh:qualifiedValueShape` with `sh:qualifiedMinCount` and/or `sh:qualifiedMaxCount`.
    fn qualified(
        &mut self,
        node: &Arc<str>,
        siblings: &[Arc<str>],
        value: u32,
        out: &mut Vec<Constraint>,
    ) -> Result<()> {
        let min = match self.one(node, QUALIFIED_MIN_COUNT)? {
            Some(v) => Some(count(node, QUALIFIED_MIN_COUNT, &v)?),
            None => None,
        };
        let max = match self.one(node, QUALIFIED_MAX_COUNT)? {
            Some(v) => Some(count(node, QUALIFIED_MAX_COUNT, &v)?),
            None => None,
        };
        if let Some(v) = self.one(node, QUALIFIED_VALUE_SHAPES_DISJOINT)? {
            boolean(node, QUALIFIED_VALUE_SHAPES_DISJOINT, &v)?;
        }
        let Some(shape) = self.one(node, QUALIFIED_VALUE_SHAPE)? else {
            return Ok(());
        };
        let mut sibling_ids = Vec::new();
        for s in &self.g.sorted(siblings.iter().cloned()) {
            sibling_ids.push(self.refer(node, QUALIFIED_VALUE_SHAPE, s, value)?);
        }
        let shape = self.refer(node, QUALIFIED_VALUE_SHAPE, &shape, value)?;
        if let Some(count) = min {
            out.push(Constraint::QualifiedMin {
                shape,
                count,
                siblings: sibling_ids.clone(),
            });
        }
        if let Some(count) = max {
            out.push(Constraint::QualifiedMax {
                shape,
                count,
                siblings: sibling_ids,
            });
        }
        Ok(())
    }
}
