//! Bindings of the ontology toolkit used by `chronograph.ontology`: the reasoner, alignment,
//! repair, integration and the synthetic generator. The documented API is the Python module;
//! these are its native half.

use chronograph_core as core;
use core::datalog::DatalogOptions;
use core::ontology::{
    AlignOptions, Correspondence, Entailments, EntityKind, Explanation, Inconsistency,
    IntegrateOptions, PairOptions, Profile, Reasoner, Relation, Repair, RepairMethod,
    RepairOptions, Vocabulary, align_on, evaluate, generate_pair, integrate, repair_on, rule_table,
};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use std::borrow::Cow;

use crate::cancel::{self, Compute, list};
use crate::datalog::{datalog_stats, program_err};
use crate::rdf::{GraphNames, graph_names, graphs_arg};
use crate::standing::{History, history, snapshots};
use crate::{IntoPyResult, PySnapshot, arg, cannot_pickle, exc, parse_policy, to_py_err};

fn profile_arg(name: &str) -> PyResult<Profile> {
    Profile::from_name(name).ok_or_else(|| {
        exc::InvalidValueError::new_err((format!(
            "profile must be 'rdfs' or 'owl-rl', not '{name}'"
        ),))
    })
}

type Triple = (String, String, String);
/// `(relation, fact, rule, kind, premises)`.
type StepTuple = (
    Cow<'static, str>,
    Vec<String>,
    Option<Cow<'static, str>>,
    &'static str,
    Vec<usize>,
);

/// `(triples, unsatisfiable classes, inconsistencies)`.
type EntailmentTuple = (Vec<Triple>, Vec<String>, Vec<(String, Vec<String>)>);
type Changes = (String, EntailmentTuple, EntailmentTuple);

fn changes_tuple(c: core::ontology::EntailmentChanges) -> Changes {
    (
        c.version_id.to_string(),
        entailment_tuple(c.added),
        entailment_tuple(c.removed),
    )
}

fn inconsistency_tuples(found: Vec<Inconsistency>) -> Vec<(String, Vec<String>)> {
    found.into_iter().map(|i| (i.rule, i.terms)).collect()
}

fn entailment_tuple(e: Entailments) -> EntailmentTuple {
    let inconsistencies = inconsistency_tuples(e.inconsistencies);
    (e.triples, e.unsatisfiable_classes, inconsistencies)
}

fn steps(e: Option<Explanation>) -> Option<Vec<StepTuple>> {
    e.map(|steps| {
        steps
            .into_iter()
            .map(|s| (s.relation, s.fact, s.rule, s.kind.as_str(), s.premises))
            .collect()
    })
}

/// The native reasoner (see ``chronograph.ontology.Reasoner``).
#[pyclass(name = "_Reasoner", module = "chronograph._native", frozen, weakref)]
pub(crate) struct PyReasoner {
    pub(crate) inner: Reasoner,
}

#[pymethods]
impl PyReasoner {
    #[getter]
    fn profile(&self) -> &'static str {
        self.inner.profile().as_str()
    }

    #[getter]
    fn own_rules(&self) -> Option<&str> {
        self.inner.own_rules()
    }

    #[getter]
    fn snapshot(&self) -> PySnapshot {
        PySnapshot::from(self.inner.snapshot().clone())
    }

    #[getter]
    fn graphs(&self) -> GraphNames {
        graph_names(self.inner.graphs())
    }

    #[getter]
    fn version_id(&self) -> String {
        self.inner.version_id().to_string()
    }

    #[getter]
    fn mode(&self) -> &'static str {
        self.inner.mode().as_str()
    }

    #[getter]
    fn policy(&self) -> &'static str {
        self.inner.policy().as_str()
    }

    #[getter]
    fn fact_count(&self) -> u64 {
        self.inner.fact_count()
    }

    #[getter]
    fn stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        datalog_stats(py, self.inner.stats())
    }

    fn triples<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        list(py, py.compute(move || me.triples())?)
    }

    fn inferred<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        list(py, py.compute(move || me.inferred())?)
    }

    fn contains(&self, s: &str, p: &str, o: &str) -> bool {
        self.inner.contains(s, p, o)
    }

    fn classes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        list(py, py.compute(move || me.classes())?)
    }

    fn is_subclass(&self, a: &str, b: &str) -> bool {
        self.inner.is_subclass(a, b)
    }

    fn superclasses(&self, py: Python<'_>, c: &str) -> PyResult<Vec<String>> {
        let (me, c) = (self.inner.clone(), c.to_owned());
        py.compute(move || me.superclasses(&c))
    }

    /// The named subclasses of a named class, itself included, sorted.
    fn subclasses(&self, py: Python<'_>, c: &str) -> PyResult<Vec<String>> {
        let (me, c) = (self.inner.clone(), c.to_owned());
        py.compute(move || me.subclasses(&c))
    }

    fn subsumptions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        list(py, py.compute(move || me.subsumptions())?)
    }

    fn equivalent_classes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        list(py, py.compute(move || me.equivalent_classes())?)
    }

    fn unsatisfiable_classes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        list(py, py.compute(move || me.unsatisfiable_classes())?)
    }

    fn is_unsatisfiable(&self, c: &str) -> bool {
        self.inner.is_unsatisfiable(c)
    }

    fn inconsistencies<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let me = self.inner.clone();
        list(
            py,
            py.compute(move || inconsistency_tuples(me.inconsistencies()))?,
        )
    }

    /// ``(version_id, added, removed)`` from this version to ``other``.
    fn changes(&self, py: Python<'_>, other: PyRef<'_, PyReasoner>) -> PyResult<Changes> {
        let (a, b) = (self.inner.clone(), other.inner.clone());
        let c = py.compute(move || a.changes(&b)).py()?;
        Ok(changes_tuple(c))
    }

    /// The changes at each snapshot in order.
    fn timeline(&self, py: Python<'_>, versions: &Bound<'_, PyAny>) -> PyResult<Vec<Changes>> {
        let (me, versions) = (self.inner.clone(), snapshots(versions)?);
        let line = py.compute(move || me.timeline(&versions)).py()?;
        Ok(line.into_iter().map(changes_tuple).collect())
    }

    fn explain(
        &self,
        py: Python<'_>,
        s: &str,
        p: &str,
        o: &str,
    ) -> PyResult<Option<Vec<StepTuple>>> {
        let (me, s, p, o) = (self.inner.clone(), s.to_owned(), p.to_owned(), o.to_owned());
        py.compute(move || me.explain(&s, &p, &o)).py().map(steps)
    }

    fn explain_unsatisfiable(&self, py: Python<'_>, c: &str) -> PyResult<Option<Vec<StepTuple>>> {
        let (me, c) = (self.inner.clone(), c.to_owned());
        py.compute(move || me.explain_unsatisfiable(&c))
            .py()
            .map(steps)
    }

    fn explain_inconsistency(
        &self,
        py: Python<'_>,
        rule: &str,
        terms: Vec<String>,
    ) -> PyResult<Option<Vec<StepTuple>>> {
        let me = self.inner.clone();
        let i = Inconsistency::new(rule, terms);
        py.compute(move || me.explain_inconsistency(&i))
            .py()
            .map(steps)
    }

    #[pyo3(signature = (message = ""))]
    fn materialize(&self, py: Python<'_>, message: &str) -> PyResult<PySnapshot> {
        let (me, message) = (self.inner.clone(), message.to_owned());
        let inner = py.compute(move || me.materialize(&message)).py()?;
        Ok(PySnapshot::from(inner))
    }

    fn materialize_into(
        &self,
        py: Python<'_>,
        graph: Option<String>,
        message: &str,
    ) -> PyResult<PySnapshot> {
        let (me, message) = (self.inner.clone(), message.to_owned());
        let inner = py
            .compute(move || me.materialize_into(graph.as_deref(), &message))
            .py()?;
        Ok(PySnapshot::from(inner))
    }

    fn at(&self, py: Python<'_>, target: PyRef<'_, PySnapshot>) -> PyResult<PyReasoner> {
        let (me, snap) = (self.inner.clone(), target.inner.clone());
        let inner = py.compute(move || me.at(&snap)).py()?;
        Ok(PyReasoner { inner })
    }

    fn with_policy(&self, policy: &str) -> PyResult<PyReasoner> {
        Ok(PyReasoner {
            inner: self.inner.with_policy(parse_policy(policy)?),
        })
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }
}

#[pyfunction]
#[pyo3(signature = (snapshot, profile, policy, max_facts, max_work, graphs, rules))]
#[allow(clippy::too_many_arguments)]
fn _ontology_reasoner(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    profile: &str,
    policy: &str,
    #[pyo3(from_py_with = arg::max_facts)] max_facts: u64,
    #[pyo3(from_py_with = arg::max_work)] max_work: u64,
    graphs: GraphNames,
    rules: Option<String>,
) -> PyResult<PyReasoner> {
    let profile = profile_arg(profile)?;
    let graphs = graphs_arg(&graphs)?;
    let options = DatalogOptions::new()
        .with_policy(parse_policy(policy)?)
        .with_max_facts(max_facts)
        .with_max_work(max_work);
    let snap = snapshot.inner.clone();
    let inner = match rules {
        None => py
            .compute(move || Reasoner::build_on(&snap, &graphs, profile, options))?
            .map_err(to_py_err)?,
        Some(text) => {
            let own = text.clone();
            py.compute(move || Reasoner::build_with_rules(&snap, &graphs, profile, &own, options))?
                .map_err(|e| program_err(&text, e))?
        }
    };
    Ok(PyReasoner { inner })
}

/// The versions in which a triple matching ``pattern`` was entailed.
#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (snapshot, profile, policy, max_facts, max_work, graphs, rules, pattern, since))]
fn _ontology_history<'py>(
    py: Python<'py>,
    snapshot: PyRef<'_, PySnapshot>,
    profile: &str,
    policy: &str,
    #[pyo3(from_py_with = arg::max_facts)] max_facts: u64,
    #[pyo3(from_py_with = arg::max_work)] max_work: u64,
    graphs: GraphNames,
    rules: Option<String>,
    pattern: (Option<String>, Option<String>, Option<String>),
    since: Option<&str>,
) -> PyResult<History<'py>> {
    let profile = profile_arg(profile)?;
    let graphs = graphs_arg(&graphs)?;
    let options = DatalogOptions::new()
        .with_policy(parse_policy(policy)?)
        .with_max_facts(max_facts)
        .with_max_work(max_work);
    let since = since.map(str::parse::<core::VersionId>).transpose().py()?;
    let (snap, own) = (snapshot.inner.clone(), rules.clone());
    let found = py
        .compute(move || {
            let (s, p, o) = pattern;
            let pattern = (s.as_deref(), p.as_deref(), o.as_deref());
            let own = own.as_deref();
            core::ontology::history(&snap, &graphs, profile, own, options, pattern, since)
        })?
        .map_err(|e| program_err(rules.as_deref().unwrap_or_default(), e))?;
    history(py, found, |rows| list(py, rows.iter().cloned()))
}

/// `(name, table, covered, note)` for every rule of a profile.
#[pyfunction]
fn _ontology_rules(
    profile: &str,
) -> PyResult<Vec<(&'static str, &'static str, bool, &'static str)>> {
    Ok(rule_table(profile_arg(profile)?)
        .into_iter()
        .map(|r| (r.name, r.table.as_str(), r.covered, r.note))
        .collect())
}

/// `(source, target, relation, confidence, kind, matcher)`.
type CorrespondenceTuple = (String, String, &'static str, f64, &'static str, String);
/// A correspondence given from Python, its fields' types checked by the Python module.
type CorrespondenceArg = (String, String, String, f64, String, String);

fn correspondence_tuple(c: &Correspondence) -> CorrespondenceTuple {
    (
        c.source.clone(),
        c.target.clone(),
        c.relation.as_str(),
        c.confidence,
        c.kind.as_str(),
        c.matcher.clone(),
    )
}

fn invalid(message: String) -> PyErr {
    exc::InvalidValueError::new_err((message,))
}

fn alignment_arg(items: &Bound<'_, PyAny>) -> PyResult<Vec<Correspondence>> {
    cancel::items(items)?
        .map(|item| {
            let (source, target, relation, confidence, kind, matcher): CorrespondenceArg =
                item?.extract()?;
            let relation = Relation::from_name(&relation).ok_or_else(|| {
                invalid(format!("a relation is '=', '<' or '>', not '{relation}'"))
            })?;
            let kind = EntityKind::from_name(&kind)
                .ok_or_else(|| invalid(format!("a kind is 'class' or 'property', not '{kind}'")))?;
            Ok(Correspondence::new(
                source, target, relation, kind, confidence, matcher,
            ))
        })
        .collect()
}

#[pyfunction]
#[pyo3(signature = (a, b, threshold, structural, properties, subsumptions, left_graphs, right_graphs))]
#[allow(clippy::too_many_arguments)]
fn _ontology_align(
    py: Python<'_>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
    #[pyo3(from_py_with = arg::threshold)] threshold: f64,
    structural: bool,
    properties: bool,
    subsumptions: bool,
    left_graphs: GraphNames,
    right_graphs: GraphNames,
) -> PyResult<Vec<CorrespondenceTuple>> {
    let (left, right) = (graphs_arg(&left_graphs)?, graphs_arg(&right_graphs)?);
    let (a, b) = (a.inner.clone(), b.inner.clone());
    let options = AlignOptions::new()
        .with_threshold(threshold)
        .with_structural(structural)
        .with_properties(properties)
        .with_subsumptions(subsumptions);
    let found = py
        .compute(move || align_on((&a, &left), (&b, &right), &options))
        .py()?;
    Ok(found.iter().map(correspondence_tuple).collect())
}

/// `(precision, recall, f1, true positives, false positives, false negatives)`.
#[pyfunction]
fn _ontology_evaluate(
    py: Python<'_>,
    found: &Bound<'_, PyAny>,
    reference: &Bound<'_, PyAny>,
) -> PyResult<(f64, f64, f64, usize, usize, usize)> {
    let (found, reference) = (alignment_arg(found)?, alignment_arg(reference)?);
    let e = py.compute(move || evaluate(&found, &reference))?;
    Ok((
        e.precision,
        e.recall,
        e.f1,
        e.true_positives,
        e.false_positives,
        e.false_negatives,
    ))
}

/// `(class, correspondence indexes, explanation)`.
type ConflictTuple = (String, Vec<usize>, Vec<StepTuple>);
/// `(alignment, kept, removed [(index, conflicts)], conflicts, method, optimal, loss,
/// unsatisfiable, preexisting, reason, updates)`.
type RepairTuple = (
    Vec<CorrespondenceTuple>,
    Vec<usize>,
    Vec<(usize, Vec<usize>)>,
    Vec<ConflictTuple>,
    &'static str,
    bool,
    u64,
    Vec<String>,
    Vec<String>,
    Option<String>,
    u64,
);

fn repair_tuple(r: Repair) -> RepairTuple {
    (
        r.alignment.iter().map(correspondence_tuple).collect(),
        r.kept,
        r.removed
            .into_iter()
            .map(|x| (x.index, x.conflicts))
            .collect(),
        r.conflicts
            .into_iter()
            .map(|c| {
                let steps = steps(Some(c.explanation)).unwrap_or_default();
                (c.class, c.correspondences, steps)
            })
            .collect(),
        r.method.as_str(),
        r.optimal,
        r.loss,
        r.unsatisfiable,
        r.preexisting,
        r.reason,
        r.updates,
    )
}

fn repair_options(
    method: &str,
    profile: &str,
    exact_limit: usize,
    max_nodes: u64,
    (max_updates, max_facts, max_work): (u64, u64, u64),
) -> PyResult<RepairOptions> {
    let method = RepairMethod::from_name(method).ok_or_else(|| {
        invalid(format!(
            "method must be 'auto', 'greedy' or 'exact', not '{method}'"
        ))
    })?;
    Ok(RepairOptions::new()
        .with_method(method)
        .with_profile(profile_arg(profile)?)
        .with_exact_limit(exact_limit)
        .with_max_nodes(max_nodes)
        .with_max_updates(max_updates)
        .with_max_facts(max_facts)
        .with_max_work(max_work))
}

#[pyfunction]
#[pyo3(signature = (a, b, alignment, method, profile, exact_limit, max_nodes, max_updates, max_facts, max_work, left_graphs, right_graphs))]
#[allow(clippy::too_many_arguments)]
fn _ontology_repair(
    py: Python<'_>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
    alignment: &Bound<'_, PyAny>,
    method: &str,
    profile: &str,
    #[pyo3(from_py_with = arg::exact_limit)] exact_limit: usize,
    #[pyo3(from_py_with = arg::max_nodes)] max_nodes: u64,
    #[pyo3(from_py_with = arg::max_updates)] max_updates: u64,
    #[pyo3(from_py_with = arg::max_facts)] max_facts: u64,
    #[pyo3(from_py_with = arg::max_work)] max_work: u64,
    left_graphs: GraphNames,
    right_graphs: GraphNames,
) -> PyResult<RepairTuple> {
    let (left, right) = (graphs_arg(&left_graphs)?, graphs_arg(&right_graphs)?);
    let (a, b) = (a.inner.clone(), b.inner.clone());
    let alignment = alignment_arg(alignment)?;
    let options = repair_options(
        method,
        profile,
        exact_limit,
        max_nodes,
        (max_updates, max_facts, max_work),
    )?;
    let r = py
        .compute(move || repair_on((&a, &left), (&b, &right), &alignment, &options))
        .py()?;
    Ok(repair_tuple(r))
}

/// `(snapshot, taxonomy, correspondences, repair, report)`.
type IntegrationTuple<'py> = (
    PySnapshot,
    PySnapshot,
    Vec<CorrespondenceTuple>,
    Option<RepairTuple>,
    Bound<'py, PyDict>,
);

/// `right_graphs` is `None` for the default graph with the named graphs beside it, and `graph` holds one
/// name, or none for the graph of `a` that is read.
#[pyfunction]
#[pyo3(signature = (a, b, alignment, repair, method, profile, exact_limit, max_nodes, max_updates, max_facts, max_work, vocabulary, provenance, message, left_graphs, right_graphs, graph))]
#[allow(clippy::too_many_arguments)]
fn _ontology_integrate<'py>(
    py: Python<'py>,
    a: PyRef<'_, PySnapshot>,
    b: PyRef<'_, PySnapshot>,
    alignment: &Bound<'_, PyAny>,
    repair: bool,
    method: &str,
    profile: &str,
    #[pyo3(from_py_with = arg::exact_limit)] exact_limit: usize,
    #[pyo3(from_py_with = arg::max_nodes)] max_nodes: u64,
    #[pyo3(from_py_with = arg::max_updates)] max_updates: u64,
    #[pyo3(from_py_with = arg::max_facts)] max_facts: u64,
    #[pyo3(from_py_with = arg::max_work)] max_work: u64,
    vocabulary: &str,
    provenance: String,
    message: String,
    left_graphs: GraphNames,
    right_graphs: Option<GraphNames>,
    graph: GraphNames,
) -> PyResult<IntegrationTuple<'py>> {
    let (a, b) = (a.inner.clone(), b.inner.clone());
    let alignment = alignment_arg(alignment)?;
    let vocabulary = Vocabulary::from_name(vocabulary).ok_or_else(|| {
        invalid(format!(
            "vocabulary must be 'owl' or 'skos', not '{vocabulary}'"
        ))
    })?;
    let mut options = IntegrateOptions::new()
        .with_repair(repair)
        .with_repair_options(repair_options(
            method,
            profile,
            exact_limit,
            max_nodes,
            (max_updates, max_facts, max_work),
        )?)
        .with_vocabulary(vocabulary)
        .with_provenance(provenance)
        .with_message(message)
        .with_left_graphs(graphs_arg(&left_graphs)?);
    if let Some(right) = &right_graphs {
        options = options.with_right_graphs(graphs_arg(right)?);
    }
    if let Some(graph) = graph.first() {
        options = options.with_graph(graph.as_deref());
    }
    let out = py
        .compute(move || integrate(&a, &b, &alignment, &options))
        .py()?;
    let r = &out.report;
    let report = PyDict::new(py);
    report.set_item("triples", r.triples)?;
    report.set_item("classes", r.classes)?;
    report.set_item("groups", r.groups)?;
    report.set_item("merged_groups", r.merged_groups)?;
    report.set_item("taxonomy_edges", r.taxonomy_edges)?;
    report.set_item("correspondences", r.correspondences)?;
    report.set_item("removed", r.removed)?;
    report.set_item("written", r.written)?;
    report.set_item("already_asserted", r.already_asserted)?;
    report.set_item("cross_subsumptions", r.cross_subsumptions)?;
    report.set_item("unsatisfiable", r.unsatisfiable.clone())?;
    report.set_item("inconsistencies", r.inconsistencies)?;
    Ok((
        PySnapshot::from(out.snapshot),
        PySnapshot::from(out.taxonomy),
        out.correspondences
            .iter()
            .map(correspondence_tuple)
            .collect(),
        out.repair.map(repair_tuple),
        report,
    ))
}

#[pyfunction]
#[pyo3(signature = (seed, classes, properties, synonyms, label_noise, structure_noise, drop, extra, disjointness))]
#[allow(clippy::too_many_arguments)]
fn _ontology_generate(
    py: Python<'_>,
    #[pyo3(from_py_with = arg::seed)] seed: u64,
    #[pyo3(from_py_with = arg::classes)] classes: usize,
    #[pyo3(from_py_with = arg::properties)] properties: usize,
    #[pyo3(from_py_with = arg::synonyms)] synonyms: f64,
    #[pyo3(from_py_with = arg::label_noise)] label_noise: f64,
    #[pyo3(from_py_with = arg::structure_noise)] structure_noise: f64,
    #[pyo3(from_py_with = arg::drop)] drop: f64,
    #[pyo3(from_py_with = arg::extra)] extra: f64,
    #[pyo3(from_py_with = arg::disjointness)] disjointness: f64,
) -> PyResult<(PySnapshot, PySnapshot, Vec<CorrespondenceTuple>)> {
    let options = PairOptions::new()
        .with_classes(classes)
        .with_properties(properties)
        .with_synonyms(synonyms)
        .with_label_noise(label_noise)
        .with_structure_noise(structure_noise)
        .with_drop(drop, extra)
        .with_disjointness(disjointness);
    let pair = py.compute(move || generate_pair(seed, &options)).py()?;
    Ok((
        PySnapshot::from(pair.a),
        PySnapshot::from(pair.b),
        pair.reference.iter().map(correspondence_tuple).collect(),
    ))
}

/// Adds the ontology functions to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyReasoner>()?;
    m.add_function(wrap_pyfunction!(_ontology_reasoner, m)?)?;
    m.add_function(wrap_pyfunction!(_ontology_history, m)?)?;
    m.add_function(wrap_pyfunction!(_ontology_rules, m)?)?;
    m.add_function(wrap_pyfunction!(_ontology_align, m)?)?;
    m.add_function(wrap_pyfunction!(_ontology_evaluate, m)?)?;
    m.add_function(wrap_pyfunction!(_ontology_repair, m)?)?;
    m.add_function(wrap_pyfunction!(_ontology_integrate, m)?)?;
    m.add_function(wrap_pyfunction!(_ontology_generate, m)?)?;
    Ok(())
}
