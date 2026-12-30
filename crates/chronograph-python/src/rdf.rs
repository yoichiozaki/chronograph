//! Bindings of the RDF interchange used by `chronograph.rdf`: parsing, imports, serialization,
//! canonicalization, quads, the terms of rdflib and term helpers. The documented API is the Python
//! module; these functions are its native half.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use chronograph_core as core;
use core::rdf::jsonld::{Options as JsonLd, RdfDirection};
use core::rdf::{
    self, BaseDirection, CanonicalOptions, Dataset, Dropped, Format, Graphs, HashAlgorithm, Iri,
    Literal, ParseOptions, Prefixes, Quad, RdfQuad, RdfView, Term, TermRef, Triple,
};
use core::sparql::ResultsFormat;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};

use crate::cancel::{Compute, items, list};
use crate::snapshot::buffer_bytes;
use crate::{PyGraph, PySnapshot, arg, to_py_err};

fn invalid(message: String) -> PyErr {
    to_py_err(core::Error::InvalidArgument(message))
}

fn format_arg(name: &str) -> PyResult<Format> {
    Format::from_name(name).ok_or_else(|| {
        invalid(format!(
            "unknown RDF format {name:?} (expected \"ntriples\", \"nquads\", \"turtle\", \"trig\", \"rdfxml\" or \"jsonld\")"
        ))
    })
}

/// The node IDs of the graphs that are read as one, with `None` for the default graph.
pub(crate) type GraphNames = Vec<Option<String>>;

pub(crate) fn graphs_arg(names: &GraphNames) -> PyResult<Graphs> {
    Graphs::union(names.iter().map(Option::as_deref)).map_err(to_py_err)
}

pub(crate) fn graph_names(graphs: &Graphs) -> GraphNames {
    graphs.iter().map(|g| g.map(str::to_owned)).collect()
}

enum RawText {
    Str(String),
    Bytes(Vec<u8>),
}

fn raw_arg(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<RawText> {
    if let Ok(s) = data.cast::<PyString>() {
        return Ok(RawText::Str(s.to_str()?.to_owned()));
    }
    Ok(RawText::Bytes(buffer_bytes(py, data)?))
}

impl RawText {
    /// The text, from bytes in UTF-8 (or, for XML, in UTF-16 with a byte order mark), and whether it was
    /// UTF-16.
    fn decoded(self, xml: bool) -> core::Result<(String, bool)> {
        Ok(match self {
            RawText::Str(s) => (s, false),
            RawText::Bytes(bytes) if xml => match rdf::decode_xml(&bytes)? {
                Cow::Borrowed(s) => (s.to_owned(), false),
                Cow::Owned(s) => (s, true),
            },
            RawText::Bytes(bytes) => (
                String::from_utf8(bytes)
                    .map_err(|e| rdf::decode(e.as_bytes()).expect_err("invalid UTF-8"))?,
                false,
            ),
        })
    }
}

/// Reads a document in a SPARQL results format.
pub(crate) fn read_results(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    format: &str,
) -> PyResult<core::sparql::QueryResult> {
    let raw = raw_arg(py, data)?;
    let format = ResultsFormat::from_name(format).map_err(to_py_err)?;
    let (text, utf16) = raw
        .decoded(format == ResultsFormat::Xml)
        .map_err(to_py_err)?;
    py.compute(move || {
        core::sparql::read_results(&text, format).map_err(|e| match utf16 {
            true => rdf::utf16_error(e, &text),
            false => e,
        })
    })?
    .map_err(to_py_err)
}

/// A document of the program: its text, and what an error in it needs.
pub(crate) struct Document {
    text: String,
    format: Format,
    utf16: bool,
}

/// The data of a document, of which nothing but the types has been checked.
pub(crate) struct RawDocument {
    data: RawText,
    format: Format,
}

impl RawDocument {
    pub(crate) fn new(py: Python<'_>, data: &Bound<'_, PyAny>, format: &str) -> PyResult<Self> {
        // (What is wrong with the data comes before a wrong format.)
        let data = raw_arg(py, data)?;
        let format = format_arg(format)?;
        Ok(RawDocument { data, format })
    }

    pub(crate) fn decoded(self) -> core::Result<Document> {
        let RawDocument { data, format } = self;
        let (text, utf16) = data.decoded(format == Format::RdfXml)?;
        Ok(Document {
            text,
            format,
            utf16,
        })
    }
}

impl Document {
    /// A `str`, or bytes-like data decoded as UTF-8 (or UTF-16 with BOM for RDF/XML).
    pub(crate) fn new(py: Python<'_>, data: &Bound<'_, PyAny>, format: &str) -> PyResult<Self> {
        let raw = RawDocument::new(py, data, format)?;
        raw.decoded().map_err(to_py_err)
    }

    /// The result of `read` for the text and the format. A syntax error has its offset in the bytes of the input.
    pub(crate) fn read<T>(
        &self,
        read: impl FnOnce(&str, Format) -> core::Result<T>,
    ) -> core::Result<T> {
        read(&self.text, self.format).map_err(|e| {
            if self.utf16 {
                rdf::utf16_error(e, &self.text)
            } else {
                e
            }
        })
    }

    pub(crate) fn dataset(
        &self,
        options: &ParseOptions,
        ld: Option<JsonLdRead>,
    ) -> core::Result<Dataset> {
        self.read(|text, format| match jsonld(format, ld)? {
            Some(mut ld) => {
                ld.dropped = options.dropped.clone();
                ld.parse_dataset(text, options.base.as_deref())
            }
            None => options.parse_dataset(text, format),
        })
    }

    fn report(&self, options: &ParseOptions, callback: &Bound<'_, PyAny>) -> PyResult<()> {
        let Some(dropped) = &options.dropped else {
            return Ok(());
        };
        let count = dropped.count();
        for entry in dropped.entries() {
            let offset = if self.utf16 {
                2 + 2 * self.text[..entry.offset].encode_utf16().count()
            } else {
                entry.offset
            };
            let item = PyDict::new(callback.py());
            item.set_item("reason", entry.reason.as_str())?;
            item.set_item("value", entry.value)?;
            item.set_item("line", entry.line)?;
            item.set_item("column", entry.column)?;
            item.set_item("offset", offset)?;
            item.set_item("count", count)?;
            callback.call1((item,))?;
        }
        Ok(())
    }
}

fn options(
    base: Option<String>,
    work_limit: Option<u64>,
    dropped: &Bound<'_, PyAny>,
) -> PyResult<ParseOptions> {
    const EXPECTED: &str = "dropped must be 'ignore', 'error' or a callable";
    let dropped = if let Ok(mode) = dropped.cast::<PyString>() {
        match mode.to_str()? {
            "ignore" => None,
            "error" => Some(Dropped::error()),
            _ => return Err(invalid(EXPECTED.into())),
        }
    } else if dropped.is_callable() {
        Some(Dropped::default())
    } else {
        return Err(pyo3::exceptions::PyTypeError::new_err(EXPECTED));
    };
    Ok(ParseOptions {
        base,
        work_limit,
        dropped,
    })
}

/// The contexts, the initial context and the mode of `@direction` of `rdf._jsonld_read`.
pub(crate) type JsonLdRead = (Vec<(String, String)>, Option<String>, Option<String>);
type JsonLdWrite = (
    bool,
    bool,
    Option<String>,
    Option<String>,
    Vec<(String, String)>,
    bool,
);

fn jsonld(format: Format, ld: Option<JsonLdRead>) -> core::Result<Option<JsonLd>> {
    let Some((contexts, expand_context, mode)) = ld else {
        return Ok(None);
    };
    Ok(Some(JsonLd {
        expand_context,
        ..jsonld_options(format, mode.as_deref(), contexts)?
    }))
}

fn jsonld_options(
    format: Format,
    mode: Option<&str>,
    contexts: Vec<(String, String)>,
) -> core::Result<JsonLd> {
    if format != Format::JsonLd {
        return Err(core::Error::InvalidArgument(
            "JSON-LD options require the jsonld format".into(),
        ));
    }
    let mut options = JsonLd {
        rdf_direction: mode.map(RdfDirection::parse).transpose()?,
        ..JsonLd::default()
    };
    for (url, text) in contexts {
        core::cancel::poll();
        if options.contexts.insert(url, text).is_some() {
            return Err(core::Error::InvalidArgument(
                "duplicate JSON-LD context URL".into(),
            ));
        }
    }
    Ok(options)
}

/// Expands JSON-LD and optionally compacts it without converting it to RDF.
#[pyfunction]
#[pyo3(signature = (data, base, ld, context=None, compact_arrays=true, compact_to_relative=true))]
fn _rdf_jsonld(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    base: Option<String>,
    ld: Option<JsonLdRead>,
    context: Option<String>,
    compact_arrays: bool,
    compact_to_relative: bool,
) -> PyResult<String> {
    let document = Document::new(py, data, "jsonld")?;
    py.compute(move || {
        let mut options = jsonld(Format::JsonLd, ld)?.unwrap_or_default();
        if context.is_some() {
            options.context = context;
            options.compact_arrays = Some(compact_arrays);
            options.compact_to_relative = Some(compact_to_relative);
            options.compact(&document.text, base.as_deref())
        } else {
            options.expand(&document.text, base.as_deref())
        }
    })?
    .map_err(to_py_err)
}

fn prefixes_arg(prefixes: Vec<(String, String)>) -> PyResult<Prefixes> {
    let mut p = Prefixes::new();
    for (prefix, namespace) in prefixes {
        if p.get(&prefix).is_some() {
            return Err(crate::exc::InvalidValueError::new_err(format!(
                "prefix {prefix:?} is bound twice"
            )));
        }
        p.insert(&prefix, &namespace).map_err(to_py_err)?;
    }
    Ok(p)
}

/// Parses a snapshot, optionally reporting omitted statements or rejecting the first.
#[pyfunction]
#[pyo3(signature = (data, format, base=None, message="", work_limit=None, ld=None, *, dropped))]
fn _rdf_parse(
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
    message: &str,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
    ld: Option<JsonLdRead>,
    dropped: &Bound<'_, PyAny>,
) -> PyResult<PySnapshot> {
    let py = data.py();
    let document = Document::new(py, data, format)?;
    let options = options(base, work_limit, dropped)?;
    let inner = py
        .compute(|| {
            let dataset = document.dataset(&options, ld)?;
            rdf::from_dataset(&dataset, work_limit, message)
        })?
        .map_err(to_py_err)?;
    document.report(&options, dropped)?;
    Ok(PySnapshot::from(inner))
}

/// Reads a document into a workspace with `import` ([`rdf::load_into`] or
/// [`rdf::append_into`]).
fn import_into(
    graph: PyRef<'_, PyGraph>,
    data: &Bound<'_, PyAny>,
    format: &str,
    options: ParseOptions,
    ld: Option<JsonLdRead>,
    dropped: &Bound<'_, PyAny>,
    append: bool,
) -> PyResult<()> {
    let py = data.py();
    let document = Document::new(py, data, format)?;
    if dropped.is_callable() && matches!(document.format, Format::JsonLd | Format::RdfXml) {
        // Deliver the report before editing, so a callback can abort the import.
        let dataset = py
            .compute(|| document.dataset(&options, ld))?
            .map_err(to_py_err)?;
        document.report(&options, dropped)?;
        return graph
            .taken(py, |g| {
                py.compute(move || {
                    if append {
                        rdf::append_dataset(g, dataset, options.work_limit)
                    } else {
                        rdf::replace_dataset(g, dataset, options.work_limit)
                    }
                })
            })?
            .map_err(to_py_err);
    }
    graph
        .taken(py, |g| {
            py.compute(move || {
                document.read(|text, format| match (jsonld(format, ld)?, append) {
                    (Some(ld), true) => ld.append_into(g, text, &options),
                    (Some(ld), false) => ld.load_into(g, text, &options),
                    (None, true) => rdf::append_into(g, text, format, &options),
                    (None, false) => rdf::load_into(g, text, format, &options),
                })
            })
        })?
        .map_err(to_py_err)
}

/// Replaces a workspace after reporting any omissions.
#[pyfunction]
#[pyo3(signature = (graph, data, format, base=None, work_limit=None, ld=None, *, dropped))]
fn _rdf_load_into(
    graph: PyRef<'_, PyGraph>,
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
    ld: Option<JsonLdRead>,
    dropped: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let options = options(base, work_limit, dropped)?;
    import_into(graph, data, format, options, ld, dropped, false)
}

/// Appends a document after reporting any omissions.
#[pyfunction]
#[pyo3(signature = (graph, data, format, base=None, work_limit=None, ld=None, *, dropped))]
fn _rdf_append_into(
    graph: PyRef<'_, PyGraph>,
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
    ld: Option<JsonLdRead>,
    dropped: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let options = options(base, work_limit, dropped)?;
    import_into(graph, data, format, options, ld, dropped, true)
}

fn output_graph(graph: Option<&Bound<'_, PyAny>>) -> PyResult<rdf::GraphSelection> {
    let Some(graph) = graph else {
        return Ok(rdf::GraphSelection::Dataset);
    };
    let graphs = if let Ok(name) = graph.cast::<PyString>() {
        match name.to_str()? {
            "union" => return Ok(rdf::GraphSelection::Union),
            id => Graphs::named(id).map_err(to_py_err)?,
        }
    } else {
        graphs_arg(&graph.extract()?)?
    };
    Ok(rdf::GraphSelection::Selected(graphs))
}

/// Serializes RDF, optionally selecting graphs and compacting JSON-LD with a caller-supplied context.
#[pyfunction]
#[pyo3(signature = (snapshot, format, prefixes, ld=None, graph=None))]
fn _rdf_serialize(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    format: &str,
    prefixes: Vec<(String, String)>,
    ld: Option<JsonLdWrite>,
    graph: Option<&Bound<'_, PyAny>>,
) -> PyResult<String> {
    let (s, format, prefixes) = (
        snapshot.inner.clone(),
        format_arg(format)?,
        prefixes_arg(prefixes)?,
    );
    let graph = output_graph(graph)?;
    py.compute(move || {
        if let Some((use_native_types, use_rdf_type, mode, context, contexts, compact)) = ld {
            JsonLd {
                use_native_types,
                use_rdf_type,
                context,
                compact_arrays: Some(compact),
                ..jsonld_options(format, mode.as_deref(), contexts)?
            }
            .write(&rdf::to_dataset_graph(&s, graph)?)
        } else {
            rdf::serialize_graph(&s, format, &prefixes, graph)
        }
    })?
    .map_err(to_py_err)
}

/// Raises what serializing a snapshot as N-Quads would raise, without writing anything. ``since`` is an
/// earlier version for which nothing was raised: then this looks only at what has changed.
#[pyfunction]
#[pyo3(signature = (snapshot, since=None))]
fn _rdf_check(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    since: Option<PyRef<'_, PySnapshot>>,
) -> PyResult<()> {
    let (s, since) = (snapshot.inner.clone(), since.map(|s| s.inner.clone()));
    py.compute(move || rdf::check_snapshot(&s, since.as_ref()))?
        .map_err(to_py_err)
}

/// Canonicalizes a snapshot or document, reporting omissions for documents only.
#[allow(clippy::too_many_arguments)]
#[pyfunction]
#[pyo3(signature = (source, format=None, base=None, hash="sha256", work_limit=None, ld=None, *, graph=None, dropped))]
fn _rdf_canonicalize(
    source: &Bound<'_, PyAny>,
    format: Option<&str>,
    base: Option<String>,
    hash: &str,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
    ld: Option<JsonLdRead>,
    graph: Option<&Bound<'_, PyAny>>,
    dropped: &Bound<'_, PyAny>,
) -> PyResult<String> {
    let py = source.py();
    let parse = options(base, work_limit, dropped)?;
    let graph = output_graph(graph)?;
    let hash = HashAlgorithm::from_name(hash).ok_or_else(|| {
        invalid(format!(
            "unknown hash algorithm {hash:?} (expected \"sha256\" or \"sha384\")"
        ))
    })?;
    let options = CanonicalOptions { hash, work_limit };
    if let Ok(s) = source.cast::<PySnapshot>() {
        if parse.dropped.is_some() {
            return Err(invalid(
                "dropped is for documents, and a snapshot is given".into(),
            ));
        }
        let s = s.get().inner.clone();
        return py
            .compute(move || {
                rdf::canonicalize_graph(&s, &options, graph).map(|c| c.nquads().to_owned())
            })?
            .map_err(to_py_err);
    }
    let format_str = format.ok_or_else(|| invalid("format is required for RDF text".into()))?;
    let document = Document::new(py, source, format_str)?;
    let result = py
        .compute(|| {
            document
                .dataset(&parse, ld)?
                .canonicalize_graph(&options, graph)
                .map(|c| c.nquads().to_owned())
        })?
        .map_err(to_py_err)?;
    document.report(&parse, dropped)?;
    Ok(result)
}

type QuadTuple = (String, String, String, Option<String>);

/// The quads of a document in document order, with the document's blank node labels.
#[pyfunction]
#[pyo3(signature = (data, format, base=None, ld=None, *, dropped))]
fn _rdf_parse_quads<'py>(
    py: Python<'py>,
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
    ld: Option<JsonLdRead>,
    dropped: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let document = Document::new(py, data, format)?;
    let options = options(base, None, dropped)?;
    let quads = py
        .compute(|| {
            let mut out = Vec::new();
            let mut push = |q: &Quad| {
                core::cancel::poll();
                out.push((
                    q.subject().to_node_id(),
                    q.predicate().as_str().to_owned(),
                    q.object().to_node_id(),
                    q.graph().map(Term::to_node_id),
                ));
            };
            if ld.is_some() {
                for q in document.dataset(&options, ld)?.quads() {
                    push(q);
                }
            } else {
                document.read(|text, format| {
                    options.parse_quads(text, format, |q| {
                        push(&q);
                        Ok(())
                    })
                })?;
            }
            Ok(out)
        })?
        .map_err(to_py_err)?;
    document.report(&options, dropped)?;
    list(py, quads)
}

/// The prefixes that a document declares, with their namespaces resolved, by name. The first declaration of a
/// name counts, and what Turtle does not allow is left out.
#[pyfunction]
#[pyo3(signature = (data, format, base=None, ld=None))]
fn _rdf_prefixes(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
    ld: Option<JsonLdRead>,
) -> PyResult<Vec<(String, String)>> {
    let document = Document::new(py, data, format)?;
    let found = py
        .compute(|| {
            document.read(|text, format| match jsonld(format, ld)? {
                Some(ld) => ld.declared_prefixes(text, base.as_deref()),
                None => rdf::declared_prefixes(text, format, base.as_deref()),
            })
        })?
        .map_err(to_py_err)?;
    let owned = |(prefix, namespace): (&str, &str)| (prefix.to_owned(), namespace.to_owned());
    Ok(found.iter().map(owned).collect())
}

/// The short name of a format that is given by any of its names.
#[pyfunction]
fn _rdf_format(name: &str) -> PyResult<&'static str> {
    Ok(format_arg(name)?.name())
}

/// The quads of the graphs in `graphs`, or of all.
#[pyfunction]
#[pyo3(signature = (snapshot, graphs=None))]
fn _rdf_quads<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    graphs: Option<GraphNames>,
) -> PyResult<Bound<'py, PyList>> {
    let s = snapshot.inner.clone();
    let graphs = graphs.as_ref().map(graphs_arg).transpose()?;
    let quads = py.compute(move || -> core::Result<Vec<QuadTuple>> {
        let mut quads = RdfView::new(&s)?.quads();
        quads.retain(|q| graphs.as_ref().is_none_or(|g| g.contains(q.graph())));
        let tuple = |q: &RdfQuad| {
            core::cancel::poll();
            q.check()?;
            Ok((
                q.subject().to_owned(),
                q.predicate().to_owned(),
                q.object().to_owned(),
                q.graph().map(str::to_owned),
            ))
        };
        quads.iter().map(tuple).collect()
    })?;
    list(py, quads.map_err(to_py_err)?)
}

/// The names of the graphs, sorted.
#[pyfunction]
fn _rdf_graphs(py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<Vec<String>> {
    let s = snapshot.inner.clone();
    py.compute(move || {
        let mut quads = RdfView::new(&s)?.quads();
        quads.retain(|q| q.graph().is_some());
        let mut each = quads.iter().inspect(|_| core::cancel::poll());
        each.try_for_each(RdfQuad::check)?;
        let names: BTreeSet<&str> = quads.iter().filter_map(RdfQuad::graph).collect();
        Ok(names.into_iter().map(str::to_owned).collect())
    })?
    .map_err(to_py_err)
}

/// Reads the terms of an rdflib graph: strings of the three classes `(URIRef, BNode, Literal)`.
struct TermReader<'py> {
    classes: (Bound<'py, PyAny>, Bound<'py, PyAny>, Bound<'py, PyAny>),
    /// The IRIs read so far, which are checked once and share their text.
    iris: HashMap<String, Iri>,
    /// The blank nodes read so far. Any string is a label in rdflib, so they get new ones, which are
    /// not seen outside: a snapshot labels its blank nodes by their content.
    blanks: HashMap<String, Term>,
}

/// Why something in an rdflib graph is not RDF, or an exception from reading it.
enum Unread {
    NotRdf(String),
    Raised(PyErr),
}

impl From<PyErr> for Unread {
    fn from(e: PyErr) -> Unread {
        Unread::Raised(e)
    }
}

impl From<core::Error> for Unread {
    fn from(e: core::Error) -> Unread {
        Unread::NotRdf(match e {
            core::Error::InvalidArgument(why) => why,
            other => other.to_string(),
        })
    }
}

/// The characters of a string of any class.
fn chars<'a>(text: &'a Bound<'_, PyAny>) -> Result<&'a str, Unread> {
    let text = text.cast::<PyString>().map_err(PyErr::from)?;
    text.to_str()
        .map_err(|_| Unread::NotRdf("a string has an unpaired surrogate".into()))
}

impl TermReader<'_> {
    fn iri(&mut self, text: &str) -> Result<Iri, Unread> {
        if let Some(iri) = self.iris.get(text) {
            return Ok(iri.clone());
        }
        let iri = Iri::new(text)?;
        self.iris.insert(text.to_owned(), iri.clone());
        Ok(iri)
    }

    fn term(&mut self, term: &Bound<'_, PyAny>) -> Result<Term, Unread> {
        if term.is_instance(&self.classes.0)? {
            return Ok(Term::Iri(self.iri(chars(term)?)?));
        }
        if term.is_instance(&self.classes.1)? {
            let label = chars(term)?;
            if let Some(blank) = self.blanks.get(label) {
                return Ok(blank.clone());
            }
            let blank = Term::blank(&format!("b{}", self.blanks.len()))?;
            self.blanks.insert(label.to_owned(), blank.clone());
            return Ok(blank);
        }
        if !term.is_instance(&self.classes.2)? {
            let why = format!(
                "{} is neither an IRI nor a blank node nor a literal",
                crate::repr_of(term)?
            );
            return Err(Unread::NotRdf(why));
        }
        let (language, datatype) = (term.getattr("language")?, term.getattr("datatype")?);
        let text = chars(term)?;
        Ok(Term::Literal(if !language.is_none() {
            Literal::lang(text, chars(&language)?)?
        } else if !datatype.is_none() {
            Literal::typed(text, chars(&datatype)?)?
        } else {
            Literal::string(text)
        }))
    }

    /// The quad of a tuple `(subject, predicate, object, graph)`, whose last item is `None` or
    /// missing for the default graph.
    fn quad(&mut self, quad: &Bound<'_, PyTuple>) -> Result<Quad, Unread> {
        let subject = self.term(&quad.get_item(0)?)?;
        let Term::Iri(predicate) = self.term(&quad.get_item(1)?)? else {
            return Err(Unread::NotRdf("the predicate is not an IRI".into()));
        };
        let object = self.term(&quad.get_item(2)?)?;
        let name = quad.iter().nth(3).filter(|name| !name.is_none());
        let graph = name.map(|name| self.term(&name)).transpose()?;
        Ok(Quad::new(subject, predicate, object, graph)?)
    }
}

/// The snapshot of the RDF that rdflib holds. `quads` yields tuples of terms (see
/// [`TermReader::quad`]), whose classes are `classes`.
#[pyfunction]
#[pyo3(signature = (quads, classes, message="", work_limit=None))]
fn _rdf_from_terms(
    py: Python<'_>,
    quads: &Bound<'_, PyAny>,
    classes: (Bound<'_, PyAny>, Bound<'_, PyAny>, Bound<'_, PyAny>),
    message: &str,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
) -> PyResult<PySnapshot> {
    let mut reader = TermReader {
        classes,
        iris: HashMap::new(),
        blanks: HashMap::new(),
    };
    let mut read: Vec<Quad> = Vec::new();
    for quad in items(quads)? {
        let quad = quad?.cast_into::<PyTuple>()?;
        read.push(match reader.quad(&quad) {
            Ok(quad) => quad,
            Err(Unread::Raised(e)) => return Err(e),
            Err(Unread::NotRdf(why)) => {
                let quad = crate::repr_of(&quad)?;
                return Err(invalid(format!("{quad} is not RDF: {why}")));
            }
        });
    }
    let message = message.to_owned();
    let inner = py
        .compute(move || rdf::from_dataset(&Dataset::from_quads(read), work_limit, &message))?
        .map_err(to_py_err)?;
    Ok(PySnapshot::from(inner))
}

/// A term for rdflib: `(kind, text, language tag, datatype)`, the last `None` for a plain string.
type PlainTerm = (&'static str, String, Option<String>, Option<String>);
/// The positions of the subject, the predicate, the object and the graph in a list of terms.
type PlainQuad = (usize, usize, usize, Option<usize>);

/// The RDF that a snapshot holds, sorted, for rdflib: every term once, and the quads. A
/// `InvalidArgument` error for what RDF 1.1, and so rdflib, does not have.
fn plain_terms(s: &core::Snapshot) -> core::Result<(Vec<PlainTerm>, Vec<PlainQuad>)> {
    let refused = |what: &str, term: &Term| {
        let term = term.to_ntriples();
        core::Error::InvalidArgument(format!("rdflib holds RDF 1.1, which has no {what} {term}"))
    };
    let dataset = rdf::to_dataset(s)?;
    let mut terms: Vec<PlainTerm> = Vec::new();
    let mut known: HashMap<Term, usize> = HashMap::new();
    let mut number = |term: &Term| -> core::Result<usize> {
        if let Some(&at) = known.get(term) {
            return Ok(at);
        }
        terms.push(match term {
            Term::Iri(iri) => ("iri", iri.as_str().to_owned(), None, None),
            Term::BlankNode(b) => ("blank", b.label().to_owned(), None, None),
            Term::Literal(l) => {
                if l.direction().is_some() {
                    return Err(refused("string with a base direction, such as", term));
                }
                let language = l.language().map(str::to_owned);
                let plain = language.is_some() || l.datatype() == rdf::xsd::STRING;
                let datatype = (!plain).then(|| l.datatype().to_owned());
                ("literal", l.lexical().to_owned(), language, datatype)
            }
            Term::Triple(_) => {
                let what =
                    "triple terms (the annotations of triples are written with them), such as";
                return Err(refused(what, term));
            }
        });
        known.insert(term.clone(), terms.len() - 1);
        Ok(terms.len() - 1)
    };
    let mut quads = Vec::with_capacity(dataset.len());
    for q in dataset.quads() {
        let predicate = Term::Iri(q.predicate().clone());
        let graph = q.graph().map(&mut number).transpose()?;
        quads.push((
            number(q.subject())?,
            number(&predicate)?,
            number(q.object())?,
            graph,
        ));
    }
    Ok((terms, quads))
}

/// See [`plain_terms`].
#[pyfunction]
fn _rdf_to_terms<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
) -> PyResult<(Bound<'py, PyList>, Bound<'py, PyList>)> {
    let s = snapshot.inner.clone();
    let (terms, quads) = py.compute(move || plain_terms(&s))?.map_err(to_py_err)?;
    Ok((list(py, terms)?, list(py, quads)?))
}

/// `(kind, value, datatype, language, direction, subject, predicate, object)`.
type TermTuple = (
    &'static str,
    String,
    Option<String>,
    Option<String>,
    Option<&'static str>,
    Option<String>,
    Option<String>,
    Option<String>,
);

#[pyfunction]
fn _rdf_term(node_id: &str) -> PyResult<TermTuple> {
    Ok(match TermRef::parse(node_id).map_err(to_py_err)? {
        TermRef::Iri(i) => ("iri", i.to_owned(), None, None, None, None, None, None),
        TermRef::BlankNode(b) => ("blank", b.to_owned(), None, None, None, None, None, None),
        TermRef::Literal(l) => (
            "literal",
            l.lexical.into_owned(),
            Some(l.datatype.to_owned()),
            l.language.map(str::to_owned),
            l.direction.map(BaseDirection::as_str),
            None,
            None,
            None,
        ),
        TermRef::Triple(id) => {
            let Term::Triple(t) = Term::from_node_id(id).map_err(to_py_err)? else {
                unreachable!("a triple term");
            };
            (
                "triple",
                id.to_owned(),
                None,
                None,
                None,
                Some(t.subject().to_node_id()),
                Some(t.predicate().as_str().to_owned()),
                Some(t.object().to_node_id()),
            )
        }
    })
}

#[pyfunction]
fn _rdf_iri(value: &str) -> PyResult<String> {
    Ok(Term::iri(value).map_err(to_py_err)?.to_node_id())
}

#[pyfunction]
fn _rdf_blank(label: &str) -> PyResult<String> {
    Ok(Term::blank(label).map_err(to_py_err)?.to_node_id())
}

#[pyfunction]
#[pyo3(signature = (lexical, datatype=None, language=None, direction=None))]
fn _rdf_literal(
    lexical: &str,
    datatype: Option<&str>,
    language: Option<&str>,
    direction: Option<&str>,
) -> PyResult<String> {
    let literal = match (datatype, language, direction) {
        (None, None, None) => Literal::string(lexical),
        (Some(dt), None, None) => Literal::typed(lexical, dt).map_err(to_py_err)?,
        (None, Some(tag), None) => Literal::lang(lexical, tag).map_err(to_py_err)?,
        (None, Some(tag), Some(d)) => {
            let d = BaseDirection::parse(d).ok_or_else(|| {
                invalid(format!("direction must be \"ltr\" or \"rtl\", not {d:?}"))
            })?;
            Literal::dir_lang(lexical, tag, d).map_err(to_py_err)?
        }
        (None, None, Some(_)) => {
            return Err(invalid("a direction needs a language tag".into()));
        }
        (Some(_), _, _) => {
            return Err(invalid(
                "a literal has a datatype or a language tag, not both".into(),
            ));
        }
    };
    Ok(Term::Literal(literal).to_node_id())
}

#[pyfunction]
fn _rdf_triple(subject: &str, predicate: &str, object: &str) -> PyResult<String> {
    let t = Triple::new(
        Term::from_node_id(subject).map_err(to_py_err)?,
        rdf::Iri::new(predicate).map_err(to_py_err)?,
        Term::from_node_id(object).map_err(to_py_err)?,
    )
    .map_err(to_py_err)?;
    Ok(Term::from(t).to_node_id())
}

/// `(primitive datatype, canonical lexical form, value of a float or double)` of a literal of
/// a supported datatype, `None` for other datatypes; `InvalidValueError` for an ill-typed
/// literal, `LimitExceededError` for a year that does not fit in 64 bits. The float is exact (an
/// `xsd:float` widened to a double).
#[pyfunction]
fn _rdf_xsd(lexical: &str, datatype: &str) -> PyResult<Option<(String, String, Option<f64>)>> {
    match rdf::xsd::parse(lexical, datatype) {
        None => Ok(None),
        Some(Err(e)) => Err(to_py_err(e)),
        Some(Ok(v)) => {
            let float = match v {
                rdf::xsd::Value::Float(x) => Some(f64::from(x)),
                rdf::xsd::Value::Double(x) => Some(x),
                _ => None,
            };
            Ok(Some((v.datatype().to_owned(), v.canonical(), float)))
        }
    }
}

fn xsd_value(node_id: &str) -> PyResult<Option<rdf::xsd::Value>> {
    match TermRef::parse(node_id).map_err(to_py_err)? {
        TermRef::Literal(l) if l.language.is_none() => {
            match rdf::xsd::parse(&l.lexical, l.datatype) {
                Some(Ok(v)) => Ok(Some(v)),
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

/// The XSD value order of two literals (-1, 0, 1), `None` when incomparable.
#[pyfunction]
fn _rdf_compare(a: &str, b: &str) -> PyResult<Option<i8>> {
    let (Some(x), Some(y)) = (xsd_value(a)?, xsd_value(b)?) else {
        return Ok(None);
    };
    Ok(rdf::xsd::compare(&x, &y).map(|o| o as i8))
}

#[pyfunction]
fn _rdf_double(x: f64) -> String {
    rdf::xsd::double_canonical(x)
}

/// The prefixes `known`, which those of the caller extend or replace.
fn extended(known: Vec<(String, String)>, prefixes: Vec<(String, String)>) -> PyResult<Prefixes> {
    let mut all = prefixes_arg(known)?;
    for (prefix, namespace) in prefixes_arg(prefixes)?.iter() {
        all.insert(prefix, namespace).map_err(to_py_err)?;
    }
    Ok(all)
}

#[pyfunction]
fn _rdf_expand(
    curie: &str,
    known: Vec<(String, String)>,
    prefixes: Vec<(String, String)>,
) -> PyResult<String> {
    extended(known, prefixes)?.expand(curie).map_err(to_py_err)
}

#[pyfunction]
fn _rdf_compact(
    iri: &str,
    known: Vec<(String, String)>,
    prefixes: Vec<(String, String)>,
) -> PyResult<Option<String>> {
    Ok(extended(known, prefixes)?.compact(iri))
}

/// Adds the RDF functions to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("_RDF_ATTRIBUTE_NAMESPACE", rdf::ATTRIBUTE_NAMESPACE)?;
    m.add_function(wrap_pyfunction!(_rdf_parse, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_load_into, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_append_into, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_serialize, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_check, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_jsonld, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_canonicalize, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_parse_quads, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_prefixes, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_format, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_quads, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_graphs, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_from_terms, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_to_terms, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_term, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_iri, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_blank, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_literal, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_triple, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_xsd, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_compare, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_double, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_expand, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_compact, m)?)?;
    Ok(())
}
