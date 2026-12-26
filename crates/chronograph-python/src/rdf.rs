//! Bindings of the RDF interchange used by `chronograph.rdf`: parsing, imports, serialization,
//! canonicalization, quads and term helpers. The documented API is the Python module; these
//! functions are its native half.

use chronograph_core as core;
use core::rdf::{
    self, BaseDirection, CanonicalOptions, Format, Graphs, HashAlgorithm, Literal, ParseOptions,
    Prefixes, RdfView, Term, TermRef, Triple,
};
use pyo3::prelude::*;
use pyo3::types::PyString;

use crate::{PyGraph, PySnapshot, arg, buffer_bytes, to_py_err};

mod exc {
    pyo3::import_exception!(chronograph._errors, RdfSyntaxError);
}

/// Core errors as Python exceptions, with `RdfSyntaxError` for syntax errors.
fn rdf_err(e: core::Error) -> PyErr {
    let message = e.to_string();
    match e {
        core::Error::RdfSyntax {
            line,
            column,
            offset,
            ..
        } => exc::RdfSyntaxError::new_err((message, line, column, offset)),
        other => to_py_err(other),
    }
}

fn invalid(message: String) -> PyErr {
    to_py_err(core::Error::InvalidArgument(message))
}

fn format_arg(name: &str) -> PyResult<Format> {
    Format::from_name(name).ok_or_else(|| {
        invalid(format!(
            "unknown RDF format {name:?} (expected \"ntriples\", \"nquads\", \"turtle\" or \"trig\")"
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

/// The document: a `str`, or bytes-like data decoded as UTF-8.
fn text_arg(py: Python<'_>, data: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(s) = data.cast::<PyString>() {
        return Ok(s.to_str()?.to_owned());
    }
    String::from_utf8(buffer_bytes(py, data)?)
        .map_err(|e| rdf_err(rdf::decode(e.as_bytes()).expect_err("invalid UTF-8")))
}

fn options(base: Option<String>, work_limit: Option<u64>) -> ParseOptions {
    ParseOptions { base, work_limit }
}

fn prefixes_arg(prefixes: Vec<(String, String)>) -> PyResult<Prefixes> {
    let mut p = Prefixes::new();
    for (prefix, namespace) in prefixes {
        p.insert(&prefix, &namespace).map_err(rdf_err)?;
    }
    Ok(p)
}

#[pyfunction]
#[pyo3(signature = (data, format, base=None, message="", work_limit=None))]
fn _rdf_parse(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
    message: &str,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
) -> PyResult<PySnapshot> {
    let (text, format) = (text_arg(py, data)?, format_arg(format)?);
    let (options, message) = (options(base, work_limit), message.to_owned());
    let inner = py
        .detach(move || rdf::parse(&text, format, &options, &message))
        .map_err(rdf_err)?;
    Ok(PySnapshot { inner })
}

/// Reads a document into a workspace with `import` ([`rdf::load_into`] or
/// [`rdf::append_into`]).
fn import_into(
    graph: PyRef<'_, PyGraph>,
    data: &Bound<'_, PyAny>,
    format: &str,
    options: ParseOptions,
    import: fn(&mut core::Graph, &str, Format, &ParseOptions) -> core::Result<()>,
) -> PyResult<()> {
    let py = data.py();
    let (text, format) = (text_arg(py, data)?, format_arg(format)?);
    let mut guard = graph.lock(py)?;
    let g: &mut core::Graph = &mut guard;
    py.detach(move || import(g, &text, format, &options))
        .map_err(rdf_err)
}

#[pyfunction]
#[pyo3(signature = (graph, data, format, base=None, work_limit=None))]
fn _rdf_load_into(
    graph: PyRef<'_, PyGraph>,
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
) -> PyResult<()> {
    let options = options(base, work_limit);
    import_into(graph, data, format, options, rdf::load_into)
}

#[pyfunction]
#[pyo3(signature = (graph, data, format, base=None, work_limit=None))]
fn _rdf_append_into(
    graph: PyRef<'_, PyGraph>,
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
) -> PyResult<()> {
    let options = options(base, work_limit);
    import_into(graph, data, format, options, rdf::append_into)
}

#[pyfunction]
fn _rdf_serialize(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    format: &str,
    prefixes: Vec<(String, String)>,
) -> PyResult<String> {
    let (s, format, prefixes) = (
        snapshot.inner.clone(),
        format_arg(format)?,
        prefixes_arg(prefixes)?,
    );
    py.detach(move || rdf::serialize(&s, format, &prefixes))
        .map_err(rdf_err)
}

#[pyfunction]
#[pyo3(signature = (source, format=None, base=None, hash="sha256", work_limit=None))]
fn _rdf_canonicalize(
    py: Python<'_>,
    source: &Bound<'_, PyAny>,
    format: Option<&str>,
    base: Option<String>,
    hash: &str,
    #[pyo3(from_py_with = arg::work_limit)] work_limit: Option<u64>,
) -> PyResult<String> {
    let hash = HashAlgorithm::from_name(hash).ok_or_else(|| {
        invalid(format!(
            "unknown hash algorithm {hash:?} (expected \"sha256\" or \"sha384\")"
        ))
    })?;
    let options = CanonicalOptions { hash, work_limit };
    if let Ok(s) = source.cast::<PySnapshot>() {
        let s = s.get().inner.clone();
        return py
            .detach(move || rdf::canonicalize(&s, &options).map(|c| c.nquads().to_owned()))
            .map_err(rdf_err);
    }
    let format =
        format_arg(format.ok_or_else(|| invalid("format is required for RDF text".into()))?)?;
    let text = text_arg(py, source)?;
    py.detach(move || {
        rdf::parse_dataset(&text, format, base.as_deref())?
            .canonicalize(&options)
            .map(|c| c.nquads().to_owned())
    })
    .map_err(rdf_err)
}

type QuadTuple = (String, String, String, Option<String>);

/// The quads of a document in document order, with the document's blank node labels.
#[pyfunction]
#[pyo3(signature = (data, format, base=None))]
fn _rdf_parse_quads(
    py: Python<'_>,
    data: &Bound<'_, PyAny>,
    format: &str,
    base: Option<String>,
) -> PyResult<Vec<QuadTuple>> {
    let (text, format) = (text_arg(py, data)?, format_arg(format)?);
    py.detach(move || {
        let mut out = Vec::new();
        rdf::parse_quads(&text, format, base.as_deref(), |q| {
            out.push((
                q.subject().to_node_id(),
                q.predicate().as_str().to_owned(),
                q.object().to_node_id(),
                q.graph().map(Term::to_node_id),
            ));
            Ok(())
        })
        .map(|()| out)
    })
    .map_err(rdf_err)
}

#[pyfunction]
fn _rdf_quads(py: Python<'_>, snapshot: PyRef<'_, PySnapshot>) -> PyResult<Vec<QuadTuple>> {
    let s = snapshot.inner.clone();
    py.detach(move || {
        let view = RdfView::new(&s)?;
        Ok(view
            .quads()
            .iter()
            .map(|q| {
                (
                    q.subject().to_owned(),
                    q.predicate().to_owned(),
                    q.object().to_owned(),
                    q.graph().map(str::to_owned),
                )
            })
            .collect())
    })
    .map_err(rdf_err)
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
    Ok(match TermRef::parse(node_id).map_err(rdf_err)? {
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
            let Term::Triple(t) = Term::from_node_id(id).map_err(rdf_err)? else {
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
    Ok(Term::iri(value).map_err(rdf_err)?.to_node_id())
}

#[pyfunction]
fn _rdf_blank(label: &str) -> PyResult<String> {
    Ok(Term::blank(label).map_err(rdf_err)?.to_node_id())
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
        (Some(dt), None, None) => Literal::typed(lexical, dt).map_err(rdf_err)?,
        (None, Some(tag), None) => Literal::lang(lexical, tag).map_err(rdf_err)?,
        (None, Some(tag), Some(d)) => {
            let d = BaseDirection::parse(d).ok_or_else(|| {
                invalid(format!("direction must be \"ltr\" or \"rtl\", not {d:?}"))
            })?;
            Literal::dir_lang(lexical, tag, d).map_err(rdf_err)?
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
        Term::from_node_id(subject).map_err(rdf_err)?,
        rdf::Iri::new(predicate).map_err(rdf_err)?,
        Term::from_node_id(object).map_err(rdf_err)?,
    )
    .map_err(rdf_err)?;
    Ok(Term::from(t).to_node_id())
}

/// `(primitive datatype, canonical lexical form, value of a float or double)` of a literal of
/// a supported datatype, `None` for other datatypes; `InvalidValueError` for an ill-typed
/// literal. The float is exact (an `xsd:float` widened to a double).
#[pyfunction]
fn _rdf_xsd(lexical: &str, datatype: &str) -> PyResult<Option<(String, String, Option<f64>)>> {
    match rdf::xsd::parse(lexical, datatype) {
        None => Ok(None),
        Some(Err(e)) => Err(rdf_err(e)),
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
    match TermRef::parse(node_id).map_err(rdf_err)? {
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

#[pyfunction]
fn _rdf_expand(curie: &str, prefixes: Vec<(String, String)>) -> PyResult<String> {
    prefixes_arg(prefixes)?.expand(curie).map_err(rdf_err)
}

#[pyfunction]
fn _rdf_compact(iri: &str, prefixes: Vec<(String, String)>) -> PyResult<Option<String>> {
    Ok(prefixes_arg(prefixes)?.compact(iri))
}

/// Adds the RDF functions to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("_RDF_ATTRIBUTE_NAMESPACE", rdf::ATTRIBUTE_NAMESPACE)?;
    m.add_function(wrap_pyfunction!(_rdf_parse, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_load_into, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_append_into, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_serialize, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_canonicalize, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_parse_quads, m)?)?;
    m.add_function(wrap_pyfunction!(_rdf_quads, m)?)?;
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
