//! JSON-LD 1.1, [to RDF and from RDF](https://www.w3.org/TR/json-ld11-api/#rdf-serialization-deserialization-algorithms).
//!
//! [`super::Format::JsonLd`] uses the defaults. Use [`Options`] to supply remote
//! contexts or select a direction mapping. No operation dereferences an IRI.
//! The writer produces deterministic, flattened JSON-LD, optionally compacted
//! with a context. Triple terms and RDF 1.2 directional literals have no
//! mapping in JSON-LD 1.1 and are rejected.
//!
//! ```
//! use chronograph_core::rdf::{jsonld, ParseOptions};
//!
//! let mut ld = jsonld::Options::default();
//! ld.contexts.insert("https://ex/context".into(), r#"{"@context":{"name":"urn:name"}}"#.into());
//! let doc = r#"{"@context":"context","@id":"alice","name":"Alice"}"#;
//! let opts = ParseOptions { base: Some("https://ex/".into()), ..ParseOptions::default() };
//! let s = ld.parse(doc, &opts, "first")?;
//! assert!(ld.serialize(&s)?.contains("https://ex/alice"));
//! # Ok::<(), chronograph_core::Error>(())
//! ```

mod compact;
mod context;
mod expand;
mod from_rdf;
mod inverse;
pub(crate) mod json;
mod to_rdf;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use super::{Dataset, DropReason, Dropped, ParseOptions, Prefixes, iri, lex, mapping};
use crate::{Error, Graph, Result, Snapshot, cancel};
use json::Json;

const RDF_JSON: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON";
const RDF_VALUE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#value";
const RDF_LANGUAGE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#language";
const RDF_DIRECTION: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#direction";
const I18N: &str = "https://www.w3.org/ns/i18n#";

// One stack holds an expanded property, its scoped context, any remote
// contexts and a term's dependencies. Separate maxima would add up.
const MAX_STEPS: usize = 32;

/// The two experimental mappings of JSON-LD 1.1 `@direction` to RDF.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RdfDirection {
    /// Use the `https://www.w3.org/ns/i18n#` datatype namespace.
    I18nDatatype,
    /// Write `rdf:value`, `rdf:direction` and optional `rdf:language` on a blank node.
    CompoundLiteral,
}

impl RdfDirection {
    /// Parses the spelling of the JSON-LD `rdfDirection` option.
    pub fn parse(mode: &str) -> Result<Self> {
        match mode {
            "i18n-datatype" => Ok(Self::I18nDatatype),
            "compound-literal" => Ok(Self::CompoundLiteral),
            _ => Err(Error::InvalidArgument(format!(
                "rdf_direction must be 'i18n-datatype' or 'compound-literal', not {mode:?}"
            ))),
        }
    }
}

/// Options specific to JSON-LD. The base and blank node work limit are in
/// [`ParseOptions`], as for the other RDF formats.
#[derive(Clone, Default, Debug, Eq, PartialEq)]
pub struct Options {
    /// Collect or reject omissions. Takes precedence over [`ParseOptions::dropped`].
    pub dropped: Option<Dropped>,
    /// Absolute URL to JSON document with a top-level `@context`. This is the
    /// only loader, also for nested contexts and `@import`.
    pub contexts: BTreeMap<String, String>,
    /// Initial context: a URL or JSON text (an object with or without
    /// `@context`, or an array of contexts).
    pub expand_context: Option<String>,
    /// Output context: a URL in `contexts` or JSON text, as for `expand_context`.
    pub context: Option<String>,
    /// Collapse singleton arrays where allowed (default true).
    pub compact_arrays: Option<bool>,
    /// Use relative identifiers when compacting against a base (default true).
    pub compact_to_relative: Option<bool>,
    /// Mapping for `@direction` in either direction. The JSON-LD 1.1 default
    /// (`None`) drops direction on input and does not interpret it on output.
    pub rdf_direction: Option<RdfDirection>,
    /// Write native JSON numbers and booleans where possible. Opt-in as this
    /// can change lexical forms and datatypes.
    pub use_native_types: bool,
    /// Write `rdf:type` as an ordinary property instead of `@type`.
    pub use_rdf_type: bool,
}

impl Options {
    /// Expands a JSON-LD document and converts it to a set of quads.
    pub fn parse_dataset(&self, text: &str, base: Option<&str>) -> Result<Dataset> {
        self.read_dataset(text, base, None, None)
    }

    pub(super) fn read_dataset(
        &self,
        text: &str,
        base: Option<&str>,
        dropped: Option<&Dropped>,
        declared: Option<&mut Prefixes>,
    ) -> Result<Dataset> {
        let mut processor = self.processor(text, base, dropped)?;
        processor.declared = declared.is_some().then(RefCell::default);
        let doc = json::parse(text)?;
        let nodes = processor.expand(&doc)?;
        if let (Some(declared), Some(found)) = (declared, processor.declared.take()) {
            *declared = found.into_inner();
        }
        to_rdf::convert(&processor, nodes)
    }

    /// The prefixes that a document declares, as in [`declared_prefixes`](super::declared_prefixes), with those of
    /// the contexts that these options supply.
    pub fn declared_prefixes(&self, text: &str, base: Option<&str>) -> Result<Prefixes> {
        let mut found = Prefixes::new();
        self.read_dataset(text, base, None, Some(&mut found))?;
        Ok(found)
    }

    fn processor<'a>(
        &'a self,
        text: &'a str,
        base: Option<&str>,
        dropped: Option<&'a Dropped>,
    ) -> Result<Processor<'a>> {
        if let Some(iri) = base {
            iri::check_absolute(iri)?;
        }
        Ok(Processor {
            options: self,
            dropped: self.dropped.as_ref().or(dropped),
            text,
            supplied: false,
            original: base.map(Rc::from),
            loaded: BTreeMap::new(),
            remote: Vec::new(),
            budget: Cell::new(4_000_000usize.saturating_add(text.len().saturating_mul(64))),
            declared: None,
        })
    }

    /// Parses JSON-LD as a new root snapshot, with stable blank labels.
    pub fn parse(&self, text: &str, options: &ParseOptions, message: &str) -> Result<Snapshot> {
        let data = self.read_dataset(
            text,
            options.base.as_deref(),
            options.dropped.as_ref(),
            None,
        )?;
        super::from_dataset(&data, options.work_limit, message)
    }

    /// Replaces the workspace's RDF with the document, like [`super::load_into`].
    pub fn load_into(&self, graph: &mut Graph, text: &str, options: &ParseOptions) -> Result<()> {
        mapping::require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
        let data = self.read_dataset(
            text,
            options.base.as_deref(),
            options.dropped.as_ref(),
            None,
        )?;
        super::replace_dataset(graph, data, options.work_limit)
    }

    /// Merges the document into the workspace, like [`super::append_into`].
    pub fn append_into(&self, graph: &mut Graph, text: &str, options: &ParseOptions) -> Result<()> {
        mapping::require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
        let data = self.read_dataset(
            text,
            options.base.as_deref(),
            options.dropped.as_ref(),
            None,
        )?;
        super::append_dataset(graph, data, options.work_limit)
    }

    fn expanded<'a>(
        &'a self,
        text: &'a str,
        base: Option<&str>,
    ) -> Result<(Processor<'a>, Vec<Json>)> {
        let mut processor = self.processor(text, base, None)?;
        let mut nodes = processor.expand(&json::parse(text)?)?;
        nodes.retain(|item| matches!(item, expand::Item::Node(n) if !n.properties.is_empty() || !n.types.is_empty() || n.graph.is_some() || !n.included.is_empty() || n.index.is_some()));
        Ok((processor, compact::expanded(nodes)))
    }

    /// Expands a JSON-LD document to a JSON array without passing through RDF.
    pub fn expand(&self, text: &str, base: Option<&str>) -> Result<String> {
        let (_, nodes) = self.expanded(text, base)?;
        compact::write_expanded(nodes)
    }

    /// Expands and compacts a JSON-LD document without passing through RDF.
    pub fn compact(&self, text: &str, base: Option<&str>) -> Result<String> {
        let (mut processor, nodes) = self.expanded(text, base)?;
        processor.compact(nodes, false)
    }

    /// Writes expanded JSON-LD unless an output context is supplied.
    pub fn write(&self, dataset: &Dataset) -> Result<String> {
        let expanded = from_rdf::write(dataset, self)?;
        if self.context.is_none() {
            return Ok(expanded);
        }
        let mut processor = self.processor(&expanded, None, None)?;
        processor.compact(json::parse(&expanded)?.items().to_vec(), true)
    }

    /// Writes JSON-LD for the RDF of a snapshot, as in [`Self::write`].
    pub fn serialize(&self, snapshot: &Snapshot) -> Result<String> {
        self.write(&super::to_dataset(snapshot)?)
    }
}

struct Processor<'a> {
    options: &'a Options,
    dropped: Option<&'a Dropped>,
    /// What the positions of the JSON at hand refer to: the document, or `expand_context`.
    text: &'a str,
    /// Whether `text` is `expand_context`.
    supplied: bool,
    original: Option<Rc<str>>,
    loaded: BTreeMap<String, Json>,
    remote: Vec<Rc<str>>,
    budget: Cell<usize>,
    /// The terms that are prefixes, if somebody asks for them.
    declared: Option<RefCell<Prefixes>>,
}

impl Processor<'_> {
    fn drop_statement(&self, at: usize, reason: DropReason, value: &str) -> Result<()> {
        if let Some(dropped) = self.dropped {
            dropped.record(self.text, at, reason, value)?;
        }
        Ok(())
    }

    fn error(&self, value: &Json, message: impl Into<String>) -> Error {
        lex::syntax_error(self.text, value.at, message)
    }

    /// Lets `read` work on JSON of `expand_context`. A mistake there is reported at the offset `at` of
    /// the document, as one of a remote context is, and its message says where it is.
    fn in_expand_context<T>(
        &mut self,
        at: usize,
        read: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let document = self.text;
        self.text = self.options.expand_context.as_deref().unwrap_or(document);
        self.supplied = true;
        let result = read(self);
        self.text = document;
        self.supplied = false;
        result.map_err(|error| match error {
            Error::RdfSyntax {
                message,
                line,
                column,
                ..
            } => lex::syntax_error(
                document,
                at,
                format!("{message}: in expand_context at line {line}, column {column}"),
            ),
            other => other,
        })
    }

    // Charge *before* expanding a prefix, copying a term table or visiting a
    // context again. A small source DAG must not produce an unbounded tree.
    fn spend(&self, amount: usize) -> Result<()> {
        cancel::poll();
        let Some(left) = self.budget.get().checked_sub(amount) else {
            return Err(Error::LimitExceeded(
                "JSON-LD expansion work limit exceeded".into(),
            ));
        };
        self.budget.set(left);
        Ok(())
    }
}
