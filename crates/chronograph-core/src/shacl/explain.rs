//! Checks of one node on request, and why a node does not conform to a nested shape (`sh:detail`).

use std::collections::HashMap;
use std::sync::Arc;

use super::eval::Eval;
use super::shapes::{self, Compiled, ShapeId};
use super::{Shapes, ValidationReport, ValidationResult, Validator, report};
use crate::error::{Error, Result};
use crate::rdf::Term;
use crate::rdf::blank::Labels;

/// Every shape of a shapes graph, whether or not a target leads to it. They are compiled apart from
/// those of a validation, whose updates would have to follow their predicates and classes as well.
pub(super) struct Definitions {
    compiled: Compiled,
    ids: HashMap<Arc<str>, ShapeId>,
    /// As `ShapesInner::compared`.
    compared: Labels,
}

/// The results that explain those of a report, each once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Details {
    pub(crate) results: Vec<ValidationResult>,
    /// The indexes of those that explain each result of the report.
    pub(crate) of_results: Vec<Vec<usize>>,
    /// The same for each of `results`.
    pub(crate) of_details: Vec<Vec<usize>>,
}

/// A result whose reasons are being described.
struct Open {
    /// Its index in [`Details::results`], `None` for a result of the report.
    index: Option<usize>,
    reasons: std::vec::IntoIter<ValidationResult>,
    kept: Vec<usize>,
}

impl Shapes {
    /// Every shape, compiled when somebody asks for the first time.
    fn definitions(&self) -> Result<&Definitions> {
        let inner = &self.inner;
        let done = inner.definitions.get_or_init(|| {
            let compiled = shapes::compile_all(&inner.graph.join()?.triples)?;
            let nodes = compiled.shapes.iter().map(|s| s.node.clone());
            Ok(Definitions {
                ids: nodes.zip(0..).collect(),
                compared: compiled.compared(),
                compiled,
            })
        });
        done.as_ref().map_err(Error::clone)
    }
}

impl Validator {
    /// Runs `f` with an evaluation of every shape on this version.
    fn evaluate<T>(
        &self,
        f: impl FnOnce(&Definitions, &mut Eval<'_, '_>) -> Result<T>,
    ) -> Result<T> {
        let inner = &self.inner;
        let d = inner.shapes.definitions()?;
        let shared = inner
            .shared_by_all
            .get_or_init(|| inner.shapes.shared(&d.compared, self.snapshot()));
        let mut ev = Eval::new(&d.compiled, inner.source.data(), shared);
        ev.max_solutions = inner.max_solutions;
        let done = f(d, &mut ev)?;
        ev.data.check()?;
        Ok(done)
    }

    /// The results of the node with the ID `node` for the shape with the ID `shape` on this version,
    /// sorted: those of a validation in which the shape has this node as its target. None if the node
    /// conforms or if the shape is deactivated. The shape needs no target, and the data need not have
    /// the node.
    ///
    /// `InvalidArgument` if the shapes graph has no such shape or if `node` is not the ID of an RDF
    /// term. Queries fail as in a validation, with the same limit. The first call compiles the shapes
    /// that no target leads to.
    pub fn check(&self, node: &str, shape: &str) -> Result<Vec<ValidationResult>> {
        Term::from_node_id(node)?;
        self.evaluate(|d, ev| {
            let mut results = ev.validate(shape_id(d, shape)?, &node.into());
            if let Some(e) = ev.error.take() {
                return Err(e);
            }
            crate::cancel::stable_sort_by(&mut results, Ord::cmp);
            Ok(results)
        })
    }

    /// Why a value does not conform to the shapes inside a constraint: their results on this version,
    /// sorted and each once. They can be explained in turn.
    ///
    /// * `sh:node`, `sh:and` and `sh:or`: the results of the shapes to which the value does not conform.
    /// * `sh:xone`: the same if it conforms to none of them, nothing if it conforms to several.
    /// * `sh:qualifiedMinCount`: the results of the value nodes that do not conform to the qualified
    ///   shape. (Those that do not count because they conform to a sibling shape have none.)
    /// * `sh:not` and `sh:qualifiedMaxCount`: nothing, because there nodes conform that should not.
    /// * Any other component: nothing, because there are no shapes inside.
    ///
    /// A result does not say which constraint it is of if its shape has several of one component, so
    /// the answer is that for all of them that fail. A result of another version is explained by what
    /// holds in this one. `InvalidArgument` if the shapes graph has no such shape.
    pub fn explain(&self, result: &ValidationResult) -> Result<Vec<ValidationResult>> {
        self.explain_failure(
            result.focus_node(),
            result.source_shape(),
            result.constraint_component(),
            result.value(),
        )
    }

    /// [`Validator::explain`] for a result with these node IDs.
    pub fn explain_failure(
        &self,
        focus: &str,
        shape: &str,
        component: &str,
        value: Option<&str>,
    ) -> Result<Vec<ValidationResult>> {
        for node in [Some(focus), value].into_iter().flatten() {
            Term::from_node_id(node)?;
        }
        self.evaluate(|d, ev| reasons(d, ev, focus, shape, component, value))
    }

    /// [`Validator::report`] with the answers of [`Validator::explain`] for its results, and for these
    /// in turn, which its graph has as `sh:detail`. Results that are equal are described once, however
    /// many they explain. In a recursive shape a reason can lead back to a result that it explains; such
    /// a link is left out, so the details end.
    pub fn report_with_details(&self) -> Result<ValidationReport> {
        let mut report = self.report();
        let details = self.evaluate(|d, ev| details(d, ev, &report.results))?;
        let all = report.results.iter().chain(&details.results);
        report.apart = Arc::new(self.apart(report::in_both(all)));
        report.details = Some(Arc::new(details));
        Ok(report)
    }
}

fn shape_id(d: &Definitions, shape: &str) -> Result<ShapeId> {
    d.ids.get(shape).copied().ok_or_else(|| {
        Error::InvalidArgument(format!("{shape:?} is not a shape of the shapes graph"))
    })
}

fn reasons(
    d: &Definitions,
    ev: &mut Eval<'_, '_>,
    focus: &str,
    shape: &str,
    component: &str,
    value: Option<&str>,
) -> Result<Vec<ValidationResult>> {
    let (s, value) = (shape_id(d, shape)?, value.map(Arc::from));
    let found = ev.reasons(s, component, &focus.into(), value.as_ref());
    match ev.error.take() {
        Some(e) => Err(e),
        None => Ok(found),
    }
}

fn details(
    d: &Definitions,
    ev: &mut Eval<'_, '_>,
    results: &[ValidationResult],
) -> Result<Details> {
    let mut explain = |r: &ValidationResult, index| -> Result<Open> {
        crate::cancel::poll();
        let (shape, component) = (r.source_shape(), r.constraint_component());
        let reasons = reasons(d, ev, r.focus_node(), shape, component, r.value())?;
        Ok(Open {
            index,
            reasons: reasons.into_iter(),
            kept: Vec::new(),
        })
    };
    let mut out = Details {
        results: Vec::new(),
        of_results: Vec::with_capacity(results.len()),
        of_details: Vec::new(),
    };
    let mut numbers: HashMap<ValidationResult, usize> = HashMap::new();
    // Whether each detail is one of those that lead to the current one.
    let mut open: Vec<bool> = Vec::new();
    for result in results {
        let mut way = vec![explain(result, None)?];
        while let Some(top) = way.last_mut() {
            if let Some(reason) = top.reasons.next() {
                if let Some(&n) = numbers.get(&reason) {
                    if !open[n] {
                        top.kept.push(n);
                    }
                } else if reason != *result {
                    let n = out.results.len();
                    top.kept.push(n);
                    way.push(explain(&reason, Some(n))?);
                    numbers.insert(reason.clone(), n);
                    out.results.push(reason);
                    out.of_details.push(Vec::new());
                    open.push(true);
                }
                continue;
            }
            let done = way.pop().expect("the result just explained");
            match done.index {
                Some(n) => {
                    out.of_details[n] = done.kept;
                    open[n] = false;
                }
                None => out.of_results.push(done.kept),
            }
        }
    }
    Ok(out)
}
