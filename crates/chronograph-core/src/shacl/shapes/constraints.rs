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

/// The node kind `value` as bits.
fn node_kind(node: &str, value: &str) -> Result<u8> {
    Ok(match value {
        IRI => KIND_IRI,
        BLANK_NODE => KIND_BLANK,
        LITERAL => KIND_LITERAL,
        BLANK_NODE_OR_IRI => KIND_BLANK | KIND_IRI,
        BLANK_NODE_OR_LITERAL => KIND_BLANK | KIND_LITERAL,
        IRI_OR_LITERAL => KIND_IRI | KIND_LITERAL,
        _ => return Err(invalid(node, format!("{value} is not a node kind"))),
    })
}

fn bound(node: &str, param: &str, literal: Arc<str>) -> Result<Bound> {
    let Some((lexical, datatype)) = literal_parts(&literal) else {
        return Err(invalid(
            node,
            format!("the value {literal} of <{param}> is not a literal"),
        ));
    };
    let value = xsd::parse(&lexical, &datatype).and_then(|r| r.ok());
    Ok(Bound { literal, value })
}

/// What the values of a parameter must be, and the constraint that each of them makes.
enum Values {
    Class,
    Iri(fn(Arc<str>) -> Constraint),
    NodeKind,
    Count(fn(u64) -> Constraint),
    Bound(fn(Bound) -> Constraint),
    /// A list of language ranges.
    Languages,
    /// A boolean, which makes a constraint only if it is true.
    UniqueLang,
    /// A property whose values are compared with the value nodes.
    Pair(fn(Arc<str>) -> Constraint),
    Shape(fn(ShapeId) -> Constraint),
    /// A list of shapes.
    Shapes(fn(Vec<ShapeId>) -> Constraint),
    Term,
    /// A list of terms.
    Terms,
}

enum Row {
    /// A parameter whose values are constraints of their own.
    Each(&'static str, Values),
    Patterns,
    Qualified,
    Closed,
}

/// The parameters of SHACL Core. Their order is that of the constraints, and it decides which of
/// several mistakes in a shape is reported.
const CORE: &[Row] = &[
    Row::Each(CLASS, Values::Class),
    Row::Each(DATATYPE, Values::Iri(Constraint::Datatype)),
    Row::Each(NODE_KIND, Values::NodeKind),
    Row::Each(MIN_COUNT, Values::Count(Constraint::MinCount)),
    Row::Each(MAX_COUNT, Values::Count(Constraint::MaxCount)),
    Row::Each(MIN_LENGTH, Values::Count(Constraint::MinLength)),
    Row::Each(MAX_LENGTH, Values::Count(Constraint::MaxLength)),
    Row::Each(MIN_EXCLUSIVE, Values::Bound(Constraint::MinExclusive)),
    Row::Each(MIN_INCLUSIVE, Values::Bound(Constraint::MinInclusive)),
    Row::Each(MAX_EXCLUSIVE, Values::Bound(Constraint::MaxExclusive)),
    Row::Each(MAX_INCLUSIVE, Values::Bound(Constraint::MaxInclusive)),
    Row::Patterns,
    Row::Each(LANGUAGE_IN, Values::Languages),
    Row::Each(UNIQUE_LANG, Values::UniqueLang),
    Row::Each(EQUALS, Values::Pair(Constraint::Equals)),
    Row::Each(DISJOINT, Values::Pair(Constraint::Disjoint)),
    Row::Each(LESS_THAN, Values::Pair(Constraint::LessThan)),
    Row::Each(
        LESS_THAN_OR_EQUALS,
        Values::Pair(Constraint::LessThanOrEquals),
    ),
    Row::Each(NOT, Values::Shape(Constraint::Not)),
    Row::Each(AND, Values::Shapes(Constraint::And)),
    Row::Each(OR, Values::Shapes(Constraint::Or)),
    Row::Each(XONE, Values::Shapes(Constraint::Xone)),
    Row::Each(NODE, Values::Shape(Constraint::Node)),
    Row::Each(PROPERTY, Values::Shape(Constraint::Property)),
    Row::Qualified,
    Row::Closed,
    Row::Each(HAS_VALUE, Values::Term),
    Row::Each(IN, Values::Terms),
];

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
        let mut out = Vec::new();
        for row in CORE {
            let (param, values) = match row {
                Row::Each(param, values) => (*param, values),
                Row::Patterns => {
                    self.patterns(node, &mut out)?;
                    continue;
                }
                Row::Qualified => {
                    self.qualified(node, siblings, value, &mut out)?;
                    continue;
                }
                Row::Closed => {
                    self.closed(node, value, &mut out)?;
                    continue;
                }
            };
            for v in self.g.objects(node, param) {
                out.push(match values {
                    Values::Class => {
                        let class = iri(node, param, &v)?;
                        self.classes.insert(class.clone());
                        self.reads_at(value).types = true;
                        Constraint::Class(class)
                    }
                    Values::Iri(make) => make(iri(node, param, &v)?),
                    Values::NodeKind => Constraint::NodeKind(node_kind(node, &v)?),
                    Values::Count(make) => make(count(node, param, &v)?),
                    Values::Bound(make) => make(bound(node, param, v)?),
                    Values::Languages => {
                        let mut ranges = Vec::new();
                        for item in self.list(node, &v)? {
                            ranges.push(string(node, param, &item)?.to_ascii_lowercase());
                        }
                        Constraint::LanguageIn(ranges)
                    }
                    Values::UniqueLang => {
                        if !boolean(node, param, &v)? {
                            continue;
                        }
                        Constraint::UniqueLang
                    }
                    Values::Pair(make) => {
                        let p = iri(node, param, &v)?;
                        self.reads_at(entry).out.push(p.clone());
                        make(p)
                    }
                    Values::Shape(make) => make(self.refer(node, param, &v, value)?),
                    Values::Shapes(make) => {
                        let mut ids = Vec::new();
                        for member in self.list(node, &v)? {
                            ids.push(self.refer(node, param, &member, value)?);
                        }
                        make(ids)
                    }
                    Values::Term => Constraint::HasValue(v),
                    Values::Terms => Constraint::In(self.list(node, &v)?.into_iter().collect()),
                });
            }
        }
        Ok(out)
    }

    /// `sh:pattern` with `sh:flags`, which are checked also without a pattern.
    fn patterns(&self, node: &Arc<str>, out: &mut Vec<Constraint>) -> Result<()> {
        let g = self.g;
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
        Ok(())
    }

    /// `sh:closed` with `sh:ignoredProperties`, which are checked also for an open shape.
    fn closed(&mut self, node: &Arc<str>, value: u32, out: &mut Vec<Constraint>) -> Result<()> {
        let g = self.g;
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
        Ok(())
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
