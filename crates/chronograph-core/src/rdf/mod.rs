//! RDF interchange: N-Triples, N-Quads, Turtle, TriG, RDF/XML, JSON-LD 1.1, RDFC-1.0
//! canonicalization, and the mapping between RDF datasets and snapshots.
//!
//! # The mapping
//!
//! A snapshot holds RDF as a directed multigraph ([`Graph::new_multi`]):
//!
//! * every term that is a subject or an object is a node, identified by its node ID (an IRI as
//!   it is, `_:label` for a blank node, the canonical N-Triples form of a literal or a triple
//!   term; see [`Term::to_node_id`]);
//! * every triple is one parallel edge of weight 1 from the subject to the object, keyed by the
//!   predicate IRI; a triple of a named graph is keyed by the predicate IRI, a space and the
//!   graph name's node ID (`http://ex/p http://ex/g`), so a dataset is one snapshot and one
//!   commit;
//! * an annotation whose reifier is a blank node used for nothing else and whose objects are
//!   literals (`:s :p :o {| :source "A" ; :confidence 0.9 |}`) becomes the attributes of the
//!   triple's parallel edge, keyed by the property IRI, or by the local part for properties in
//!   [`ATTRIBUTE_NAMESPACE`]; attribute values are `str`, `bool`, `int` and `float` for strings,
//!   booleans, 64-bit integers and doubles in canonical form, and value objects
//!   `{"@value", "@type"}` / `{"@value", "@language"[, "@direction"]}` for every other literal.
//!
//! Blank nodes get stable labels derived from RDFC-1.0 hashes of their connected component, so
//! isomorphic inputs give equal snapshots (equal [`Snapshot::content_digest`]s) and re-importing
//! a changed document keeps the labels of every unchanged component. [`load_into`] replaces a
//! workspace's content with a document, changing only what differs, so the next commit's diff
//! is exactly the triple-level change between two releases. [`append_into`] adds a document
//! instead: the RDF merge, which keeps the blank nodes of the two apart.
//!
//! A term is there as long as a triple has it. A graph keeps a node until somebody removes it, so say
//! wherever changes come together that nodes are implied by their edges: pass
//! [`crate::Nodes::Implied`] to [`crate::merge_with`], [`crate::rebase_with`], [`crate::revert_with`]
//! and every other function that takes it.
//!
//! In the RDF 1.2 formats [`serialize`] is the inverse: `parse(serialize(s)) == s` for every
//! snapshot made by [`parse`] or [`load_into`]. Snapshots that RDF cannot represent are rejected with a clear
//! error, never written partially: node attributes, isolated nodes, weights other than 1, keys
//! that are not predicate IRIs, literals or triple terms as subjects, and attribute values
//! without a literal form (lists, maps other than value objects, NaN payloads).
//!
//! Whatever only reads triples ([`crate::sparql`], [`crate::shacl`], [`crate::ontology::Reasoner`])
//! looks at the parallel edges that it asks for, by graph, subject, predicate and object. One that fits
//! and is no triple ([`RdfQuad::check`]) is an `InvalidArgument` error, and nobody minds what else a
//! snapshot holds. A SPARQL pattern asks for annotations as well, so attributes that are none are an
//! error where they would fit.
//!
//! ```
//! use chronograph_core::rdf::{self, Format, ParseOptions, Prefixes};
//!
//! let doc = r#"
//!     PREFIX ex: <http://example.org/>
//!     ex:flu ex:label "Influenza"@en ;
//!            ex:causedBy ex:virus {| ex:source "ICD-11" ; ex:rank 1 |} .
//! "#;
//! let s = rdf::parse(doc, Format::Turtle, &ParseOptions::default(), "release 1")?;
//! assert_eq!(s.node_count(), 3);
//! let edge = s.parallel_edge("http://example.org/flu", "http://example.org/virus",
//!                            "http://example.org/causedBy")?;
//! assert_eq!(edge.attrs.get("http://example.org/rank"), Some(&1.into()));
//! let nq = rdf::serialize(&s, Format::NQuads, &Prefixes::new())?;
//! let back = rdf::parse(&nq, Format::NQuads, &ParseOptions::default(), "")?;
//! assert_eq!(back.content_digest(), s.content_digest());
//! # Ok::<(), chronograph_core::Error>(())
//! ```
//!
//! # Formats and limits
//!
//! The parsers are streaming and accept the RDF 1.2 grammars of N-Triples, N-Quads, Turtle, TriG
//! and RDF/XML: triple terms (`<<( s p o )>>` and `rdf:parseType="Triple"`), reified triples
//! (`<< s p o ~ r >>`), annotations (`~ r {| ... |}`, `rdf:annotation` and
//! `rdf:annotationNodeID`), directional language tags (`@en--ltr` and `its:dir`), and `VERSION` /
//! `rdf:version`. IRIs are checked against RFC 3987 and relative references resolved with RFC 3986
//! §5.2; language tags must be well-formed (BCP 47) and are stored in lower case. Errors carry the
//! line, column and byte offset ([`Error::RdfSyntax`]). Nesting of triple terms deeper than
//! [`MAX_NESTING`] levels is rejected. Empty named graphs are not represented (a dataset is a set
//! of quads). JSON-LD 1.1 reads a whole document and writes expanded form by default; see [`jsonld`]
//! for compaction, offline contexts and the limits of this syntax. Generalized RDF (literals as subjects)
//! is not supported.

pub(crate) mod annotations;
pub(crate) mod blank;
mod canon;
pub(crate) mod check;
pub(crate) mod dataset;
pub(crate) mod graphs;
pub mod iri;
pub mod jsonld;
mod layout;
pub(crate) mod lex;
pub(crate) mod mapping;
mod ntriples;
mod rdfxml;
pub(crate) mod term;
mod turtle;
mod view;
pub(crate) mod vocab;
pub(crate) mod writer;
pub(crate) mod xml;
pub mod xsd;

use std::sync::{Arc, Mutex};

use crate::bulk::Content;
use crate::error::{Error, Result};
use crate::graph::{Graph, Snapshot};

pub use canon::{
    DEFAULT_WORK_BASE, DEFAULT_WORK_PER_BLANK_NODE, HashAlgorithm, default_work_limit,
};
pub use dataset::{Canonical, CanonicalOptions, Dataset};
pub use graphs::{GraphSelection, Graphs};
pub use iri::Prefixes;
pub use term::{
    BaseDirection, BlankNode, Iri, Literal, LiteralRef, MAX_NESTING, Quad, RDF,
    RDF_DIR_LANG_STRING, RDF_FIRST, RDF_LANG_STRING, RDF_NIL, RDF_REIFIES, RDF_REST, RDF_TYPE,
    Term, TermRef, Triple, is_blank_node_label, is_language_tag,
};
pub use view::{RdfQuad, RdfView};
pub use xml::{decode_xml, utf16_error};

/// The namespace of annotation properties for attribute keys that are not IRIs: the key
/// `source` is the property `<https://yoichiozaki.github.io/chronograph/attr#source>` (other
/// characters than letters, digits, `-._~` and non-ASCII IRI characters percent-encoded). Keys
/// that are absolute IRIs are used as they are.
pub const ATTRIBUTE_NAMESPACE: &str = "https://yoichiozaki.github.io/chronograph/attr#";

/// An RDF syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// N-Triples (graphs).
    NTriples,
    /// N-Quads (datasets).
    NQuads,
    /// Turtle (graphs).
    Turtle,
    /// TriG (datasets).
    TriG,
    /// RDF/XML (graphs).
    RdfXml,
    /// JSON-LD 1.1 (datasets; see [`jsonld`] for options).
    JsonLd,
}

impl Format {
    /// Parses a format name: `nt`, `ntriples`, `n-triples`, `nq`, `nquads`, `n-quads`, `ttl`,
    /// `turtle`, `trig`, `rdfxml`, `rdf/xml`, `rdf-xml`, `xml`, `jsonld`, `json-ld`
    /// (case-insensitive) or a media type (`application/n-triples`, `application/n-quads`,
    /// `text/turtle`, `application/trig`, `application/rdf+xml`, `application/ld+json`).
    pub fn from_name(name: &str) -> Option<Format> {
        Some(match name.to_ascii_lowercase().as_str() {
            "nt" | "ntriples" | "n-triples" | "application/n-triples" => Format::NTriples,
            "nq" | "nquads" | "n-quads" | "application/n-quads" => Format::NQuads,
            "ttl" | "turtle" | "text/turtle" => Format::Turtle,
            "trig" | "application/trig" => Format::TriG,
            "rdfxml" | "rdf/xml" | "rdf-xml" | "xml" | "application/rdf+xml" => Format::RdfXml,
            "jsonld" | "json-ld" | "application/ld+json" => Format::JsonLd,
            _ => return None,
        })
    }

    /// The format of a file extension (`nt`, `nq`, `ttl`, `trig`, `rdf`, `owl`, `xml`, `jsonld`;
    /// case-insensitive).
    pub fn from_extension(ext: &str) -> Option<Format> {
        Some(match ext.to_ascii_lowercase().as_str() {
            "nt" => Format::NTriples,
            "nq" => Format::NQuads,
            "ttl" => Format::Turtle,
            "trig" => Format::TriG,
            "rdf" | "owl" | "xml" => Format::RdfXml,
            "jsonld" => Format::JsonLd,
            _ => return None,
        })
    }

    /// The short name: `"ntriples"`, `"nquads"`, `"turtle"`, `"trig"`, `"rdfxml"` or `"jsonld"`.
    pub fn name(self) -> &'static str {
        match self {
            Format::NTriples => "ntriples",
            Format::NQuads => "nquads",
            Format::Turtle => "turtle",
            Format::TriG => "trig",
            Format::RdfXml => "rdfxml",
            Format::JsonLd => "jsonld",
        }
    }

    /// Whether the format holds datasets (named graphs): N-Quads, TriG and JSON-LD.
    pub fn has_datasets(self) -> bool {
        matches!(self, Format::NQuads | Format::TriG | Format::JsonLd)
    }
}

/// Why a reader left out a statement instead of rejecting the document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DropReason {
    /// A JSON-LD property has no IRI mapping.
    UnmappedProperty,
    /// A JSON-LD value is null, other than an explicit JSON literal.
    NullValue,
    /// A JSON-LD value, list or node reference has no property to attach to.
    FreeFloating,
    /// A JSON-LD IRI remains relative after expansion.
    RelativeIri,
    /// A JSON-LD name is not a well-formed IRI.
    InvalidIri,
    /// RDF does not allow a blank node as a predicate.
    BlankPredicate,
    /// A language tag is ill-formed.
    InvalidLanguage,
    /// The RDF/XML version in scope does not recognize this `rdf:parseType`.
    UnknownParseType,
}

impl DropReason {
    /// Stable spelling used by the bindings.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnmappedProperty => "unmapped_property",
            Self::NullValue => "null_value",
            Self::FreeFloating => "free_floating",
            Self::RelativeIri => "relative_iri",
            Self::InvalidIri => "invalid_iri",
            Self::BlankPredicate => "blank_predicate",
            Self::InvalidLanguage => "invalid_language",
            Self::UnknownParseType => "unknown_parse_type",
        }
    }
}

/// A statement or input value omitted by a reader, at the same position as a syntax error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedStatement {
    /// Why the reader omitted it.
    pub reason: DropReason,
    /// The name or value concerned.
    pub value: String,
    /// One-based line.
    pub line: usize,
    /// One-based character column.
    pub column: usize,
    /// Zero-based byte offset.
    pub offset: usize,
}

#[derive(Debug, Default)]
struct Report {
    count: usize,
    entries: Vec<DroppedStatement>,
}

/// Collect omissions with `Dropped::default()` or reject the first with [`Dropped::error`].
/// Clones share one report. Use a fresh collector for each document.
#[derive(Clone, Debug, Default)]
pub struct Dropped {
    report: Arc<Mutex<Report>>,
    reject: bool,
}

impl PartialEq for Dropped {
    fn eq(&self, other: &Self) -> bool {
        self.reject == other.reject && Arc::ptr_eq(&self.report, &other.report)
    }
}

impl Eq for Dropped {}

impl Dropped {
    /// Return an RDF syntax error instead of silently omitting a statement.
    pub fn error() -> Self {
        Self {
            reject: true,
            ..Self::default()
        }
    }

    /// Total number of omissions, including those beyond the reporting limit.
    pub fn count(&self) -> usize {
        self.report.lock().unwrap().count
    }

    /// The first hundred omissions in processing order.
    pub fn entries(&self) -> Vec<DroppedStatement> {
        self.report.lock().unwrap().entries.clone()
    }

    fn record(&self, text: &str, offset: usize, reason: DropReason, value: &str) -> Result<()> {
        if self.reject {
            return Err(lex::syntax_error(
                text,
                offset,
                format!("dropped {}: {value:?}", reason.as_str()),
            ));
        }
        let mut report = self.report.lock().unwrap();
        report.count += 1;
        if report.count <= 100 {
            let (line, column) = lex::position(text, offset);
            report.entries.push(DroppedStatement {
                reason,
                value: value.to_owned(),
                line,
                column,
                offset,
            });
        }
        Ok(())
    }
}

/// Options of [`parse`], [`load_into`] and [`append_into`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParseOptions {
    /// The base IRI for relative references (Turtle, TriG, RDF/XML and JSON-LD); `None` for none.
    pub base: Option<String>,
    /// The work limit of the canonicalization that labels blank nodes (see
    /// [`default_work_limit`]; `None` for the default).
    pub work_limit: Option<u64>,
    /// Collect or reject omissions in JSON-LD and RDF/XML. `None` ignores them.
    pub dropped: Option<Dropped>,
}

impl ParseOptions {
    /// Like [`parse_quads`], with the base and omission policy of these options.
    pub fn parse_quads(
        &self,
        text: &str,
        format: Format,
        sink: impl FnMut(Quad) -> Result<()>,
    ) -> Result<()> {
        read_quads(
            text,
            format,
            self.base.as_deref(),
            self.dropped.as_ref(),
            None,
            sink,
        )
    }

    /// Like [`parse_dataset`], with the base and omission policy of these options.
    pub fn parse_dataset(&self, text: &str, format: Format) -> Result<Dataset> {
        read_dataset(text, format, self.base.as_deref(), self.dropped.as_ref())
    }
}

/// Checks that `bytes` are UTF-8 (an `RdfSyntax` error with the position of the first invalid
/// byte otherwise). The parsers skip a leading byte order mark; positions count it.
pub fn decode(bytes: &[u8]) -> Result<&str> {
    lex::decode(bytes)
}

/// Parses a document and calls `sink` with every quad, in document order, without building a
/// dataset. Blank nodes keep the labels of the document; Turtle, TriG and RDF/XML label the
/// others `g0`, `g1`, ..., leaving out the numbers of labels that occur anywhere in the document.
/// `base` resolves relative references in Turtle, TriG, RDF/XML and JSON-LD. JSON-LD is the
/// exception to streaming: it expands a whole document and delivers the dataset's distinct, sorted
/// quads.
pub fn parse_quads<F>(text: &str, format: Format, base: Option<&str>, sink: F) -> Result<()>
where
    F: FnMut(Quad) -> Result<()>,
{
    read_quads(text, format, base, None, None, sink)
}

/// The prefixes that a document declares, with their namespaces as the parser resolves them: the directives of
/// Turtle and TriG, the `xmlns` attributes of RDF/XML, and the terms of a JSON-LD context that are prefixes.
/// Of several declarations of a prefix the first one counts. What [`Prefixes`] cannot hold is left out, such as a
/// name that Turtle does not allow. The document is read to its end, and an error in it is one here.
pub fn declared_prefixes(text: &str, format: Format, base: Option<&str>) -> Result<Prefixes> {
    let mut found = Prefixes::new();
    read_quads(text, format, base, None, Some(&mut found), |_| Ok(()))?;
    Ok(found)
}

fn read_quads(
    text: &str,
    format: Format,
    base: Option<&str>,
    dropped: Option<&Dropped>,
    declared: Option<&mut Prefixes>,
    mut sink: impl FnMut(Quad) -> Result<()>,
) -> Result<()> {
    if let Some(b) = base {
        iri::check_absolute(b)?;
    }
    let mut iris = lex::Interner::default();
    match format {
        Format::NTriples => ntriples::parse(text, false, &mut iris, sink),
        Format::NQuads => ntriples::parse(text, true, &mut iris, sink),
        Format::Turtle => turtle::parse(text, false, base, declared, &mut iris, sink),
        Format::TriG => turtle::parse(text, true, base, declared, &mut iris, sink),
        Format::RdfXml => rdfxml::parse(text, base, dropped, declared, &mut iris, sink),
        Format::JsonLd => {
            for quad in jsonld::Options::default()
                .read_dataset(text, base, dropped, declared)?
                .quads()
            {
                crate::cancel::poll();
                sink(quad.clone())?;
            }
            Ok(())
        }
    }
}

/// Parses a document into a dataset, keeping the document's blank node labels (see
/// [`parse_quads`]).
pub fn parse_dataset(text: &str, format: Format, base: Option<&str>) -> Result<Dataset> {
    read_dataset(text, format, base, None)
}

fn read_dataset(
    text: &str,
    format: Format,
    base: Option<&str>,
    dropped: Option<&Dropped>,
) -> Result<Dataset> {
    if format == Format::JsonLd {
        return jsonld::Options::default().read_dataset(text, base, dropped, None);
    }
    let mut quads = Vec::new();
    read_quads(text, format, base, dropped, None, |q| {
        quads.push(q);
        Ok(())
    })?;
    Ok(Dataset::from_quads(quads))
}

/// The snapshot content of a dataset: stable blank node labels, annotations folded.
pub(crate) fn content_of(
    dataset: impl std::borrow::Borrow<Dataset>,
    work_limit: Option<u64>,
) -> Result<Content> {
    let quads = dataset::Labelled::new(dataset.borrow().quads(), work_limit)?;
    Ok(mapping::content(&quads))
}

/// Parses a document into the root snapshot of a new lineage (a directed multigraph; see the
/// [module documentation](self) for the mapping).
pub fn parse(
    text: &str,
    format: Format,
    options: &ParseOptions,
    message: &str,
) -> Result<Snapshot> {
    let mut g = Graph::new_multi(true);
    load_into(&mut g, text, format, options)?;
    Ok(g.commit(message))
}

/// The snapshot of a dataset (stable blank node labels, annotations folded), as the root of a
/// new lineage.
pub fn from_dataset(dataset: &Dataset, work_limit: Option<u64>, message: &str) -> Result<Snapshot> {
    let mut g = Graph::new_multi(true);
    replace_dataset(&mut g, dataset, work_limit)?;
    Ok(g.commit(message))
}

/// Like [`load_into`] after parsing, so the caller can inspect omissions before importing.
pub fn replace_dataset(
    graph: &mut Graph,
    dataset: impl std::borrow::Borrow<Dataset>,
    work_limit: Option<u64>,
) -> Result<()> {
    mapping::require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
    let content = content_of(dataset, work_limit)?;
    if graph.node_count() == 0 {
        return graph.fill(content);
    }
    // (What it has read is released before the changes count: until then they can be stopped.)
    graph.transaction(move |g| mapping::replace_content(g, &content))
}

/// Replaces the working state of `graph` (a directed multigraph) with the content of a
/// document, changing only what differs: nodes, triples and annotations that stay the same are
/// not touched, so committing a new release of a document yields exactly its triple-level
/// change. All or nothing: on error the workspace is unchanged.
pub fn load_into(
    graph: &mut Graph,
    text: &str,
    format: Format,
    options: &ParseOptions,
) -> Result<()> {
    mapping::require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
    let dataset = options.parse_dataset(text, format)?;
    replace_dataset(graph, dataset, options.work_limit)
}

/// Adds a document to the working state of `graph` (a directed multigraph). The result is the
/// RDF merge ([`Dataset::merge`]) of the dataset that the workspace holds and the document,
/// exactly as [`load_into`] of one document with the statements of both gives it:
///
/// * blank nodes, base IRI and prefixes are local to the document. Its blank nodes are new ones,
///   whatever their labels, also inside triple terms and as names of graphs;
/// * a triple that both have (in the same graph) stays one triple, and one that both annotate
///   keeps both annotations, as the triples of two reifiers instead of attributes;
/// * nodes, triples and annotations that the document does not concern are not touched, so
///   committing gives the triple-level change. That includes what RDF does not see, such as weights
///   and the attributes of nodes, as in an [update](crate::sparql::update).
///
/// The cost follows the document and the blank nodes connected to its own, not the workspace. (The
/// first append with a blank node to a workspace makes an index of the places of blank nodes, which
/// the workspace keeps.)
///
/// All or nothing: on error the workspace and its uncommitted changes are as before. Errors as for
/// [`load_into`]. `options.work_limit` bounds the labelling of the blank nodes that the document
/// brings or concerns.
///
/// ```
/// use chronograph_core::Graph;
/// use chronograph_core::rdf::{self, Format, ParseOptions};
///
/// let mut g = Graph::new_multi(true);
/// for person in ["_:person <http://ex/name> \"Ann\" .", "_:person <http://ex/name> \"Ben\" ."] {
///     rdf::append_into(&mut g, person, Format::NTriples, &ParseOptions::default())?;
/// }
/// // Two documents, two persons.
/// assert_eq!(g.commit("feeds").nodes().iter().filter(|n| n.starts_with("_:")).count(), 2);
/// # Ok::<(), chronograph_core::Error>(())
/// ```
pub fn append_into(
    graph: &mut Graph,
    text: &str,
    format: Format,
    options: &ParseOptions,
) -> Result<()> {
    mapping::require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
    let document = options.parse_dataset(text, format)?;
    append_dataset(graph, document, options.work_limit)
}

/// Like [`append_into`] after parsing, so the caller can inspect omissions before importing.
pub fn append_dataset(graph: &mut Graph, document: Dataset, work_limit: Option<u64>) -> Result<()> {
    mapping::require_rdf_graph(graph.is_directed(), graph.is_multigraph())?;
    if graph.node_count() == 0 {
        return replace_dataset(graph, document, work_limit);
    }
    graph.transaction(move |g| crate::sparql::append(g, &document, work_limit))
}

/// The dataset a snapshot holds (annotations unfolded into blank reifiers). See the
/// [module documentation](self) for what is rejected.
pub fn to_dataset(snapshot: &Snapshot) -> Result<Dataset> {
    to_dataset_graph(snapshot, GraphSelection::Dataset)
}

/// Like [`to_dataset`], optionally merging selected graphs into the default graph.
/// Each annotation unfolds into a reifier in its original graph before merging.
pub fn to_dataset_graph(snapshot: &Snapshot, graph: GraphSelection) -> Result<Dataset> {
    Ok(Dataset::from_quads(mapping::snapshot_quads(
        snapshot, graph,
    )?))
}

/// The error of [`to_dataset`] and [`serialize`] (as N-Quads) for a snapshot that holds something else than
/// RDF, without writing anything. If `since` is an earlier version for which this was `Ok`, only what has
/// changed since then is looked at. Cost then: `O(length of the path + changes)`, sorted.
pub fn check_snapshot(snapshot: &Snapshot, since: Option<&Snapshot>) -> Result<()> {
    mapping::check_snapshot(snapshot, since)
}

/// The prefixes [`serialize`] uses by default: `rdf`, `rdfs`, `xsd`, `owl` and `attr`
/// ([`ATTRIBUTE_NAMESPACE`]).
pub fn default_prefixes() -> Prefixes {
    let mut p = Prefixes::common();
    p.insert("attr", ATTRIBUTE_NAMESPACE)
        .expect("valid namespace");
    p
}

/// Writes a dataset: canonical N-Triples or N-Quads (sorted lines), or readable Turtle, TriG or
/// RDF/XML using `prefixes` (only the prefixes used are declared), or expanded JSON-LD. N-Triples,
/// Turtle and RDF/XML reject datasets with named graphs.
pub fn write(dataset: &Dataset, format: Format, prefixes: &Prefixes) -> Result<String> {
    match format {
        Format::NTriples => writer::ntriples(dataset),
        Format::NQuads => Ok(dataset.to_nquads()),
        Format::Turtle => writer::turtle(dataset, prefixes, false),
        Format::TriG => writer::turtle(dataset, prefixes, true),
        Format::RdfXml => rdfxml::write(dataset, prefixes),
        Format::JsonLd => jsonld::Options::default().write(dataset),
    }
}

/// Like [`write`](fn@write), optionally merging selected graphs into the default graph.
pub fn write_graph(
    dataset: &Dataset,
    format: Format,
    prefixes: &Prefixes,
    graph: GraphSelection,
) -> Result<String> {
    write(&dataset.select_graph(graph), format, prefixes)
}

/// Writes the RDF a snapshot holds ([`to_dataset`], then [`write`](fn@write)); `prefixes` extend
/// [`default_prefixes`].
pub fn serialize(snapshot: &Snapshot, format: Format, prefixes: &Prefixes) -> Result<String> {
    serialize_graph(snapshot, format, prefixes, GraphSelection::Dataset)
}

/// Like [`serialize`], with the graph selection of [`to_dataset_graph`].
pub fn serialize_graph(
    snapshot: &Snapshot,
    format: Format,
    prefixes: &Prefixes,
    graph: GraphSelection,
) -> Result<String> {
    if matches!(graph, GraphSelection::Dataset)
        && matches!(format, Format::NTriples | Format::NQuads)
    {
        // Canonical lines need one sort, of the lines themselves.
        let quads = mapping::snapshot_quads(snapshot, graph)?;
        if format == Format::NTriples
            && let Some(q) = quads.iter().find(|q| q.graph.is_some())
        {
            return Err(Error::InvalidArgument(format!(
                "the snapshot holds named graphs (such as {}); write it as N-Quads or TriG",
                q.graph.as_ref().expect("a graph name")
            )));
        }
        return Ok(dataset::sorted_lines(quads.iter().map(Quad::to_nquads)));
    }
    let dataset = to_dataset_graph(snapshot, graph)?;
    let mut all = default_prefixes();
    for (p, ns) in prefixes.iter() {
        all.insert(p, ns)?;
    }
    write(&dataset, format, &all)
}

/// RDFC-1.0 canonicalization of the dataset a snapshot holds.
pub fn canonicalize(snapshot: &Snapshot, options: &CanonicalOptions) -> Result<Canonical> {
    canonicalize_graph(snapshot, options, GraphSelection::Dataset)
}

/// RDFC-1.0 canonicalization after the graph selection of [`to_dataset_graph`].
pub fn canonicalize_graph(
    snapshot: &Snapshot,
    options: &CanonicalOptions,
    graph: GraphSelection,
) -> Result<Canonical> {
    to_dataset_graph(snapshot, graph)?.canonicalize(options)
}

impl Error {
    /// For an [`Error::RdfSyntax`]: `(line, column, byte offset)`.
    pub fn rdf_position(&self) -> Option<(usize, usize, usize)> {
        match self {
            Error::RdfSyntax {
                line,
                column,
                offset,
                ..
            } => Some((*line, *column, *offset)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
