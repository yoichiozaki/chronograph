//! Checks of one node on request, and why a node does not conform to a nested shape (`sh:detail`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::eval::Eval;
use super::shapes::{self, Compiled, ShapeId};
use super::{Shapes, ValidationReport, ValidationResult, Validator, report};
use crate::algorithms::ordered::{NeighborLists, strongly_connected_components};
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

/// A result whose reasons are being explained.
struct Open {
    result: ValidationResult,
    reasons: Vec<ValidationResult>,
    /// Those of `reasons` that are still to be looked at.
    left: std::vec::IntoIter<ValidationResult>,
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
    /// holds in this one: nothing if its value is no value node of the shape here. `InvalidArgument` if the shapes graph has no such shape.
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
        self.evaluate(|d, ev| {
            // (The value of a result of another version can be none here.)
            if let Some(value) = value
                && !ev.has_value(shape_id(d, shape)?, &focus.into(), value)
            {
                return Ok(Vec::new());
            }
            reasons(d, ev, focus, shape, component, value)
        })
    }

    /// [`Validator::report`] with the answers of [`Validator::explain`] for its results, and for these
    /// in turn, which its graph has as `sh:detail`. Results that are equal are described once, however
    /// many they explain.
    ///
    /// In a recursive shape results can explain each other. Of the links between such results only those
    /// are there that lead to one that is nearer to a result without reasons, or as near and, to break
    /// ties, earlier in the order of the search. So no result is a detail of itself, and all of them
    /// still lead to what is wrong in the end.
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
    let (nodes, of_nodes, tops) = reasons_of_all(d, ev, results)?;
    let of_nodes = without_cycles(of_nodes)?;
    // What the results of the report lead to, numbered in the order in which it is found.
    let mut numbers: Vec<Option<usize>> = vec![None; nodes.len()];
    let mut found: Vec<usize> = Vec::new();
    let mut number = |of: &[u32], found: &mut Vec<usize>| -> Vec<usize> {
        let of = of.iter().map(|&n| {
            crate::cancel::poll();
            *numbers[n as usize].get_or_insert_with(|| {
                found.push(n as usize);
                found.len() - 1
            })
        });
        of.collect()
    };
    let of_results = tops.iter();
    let of_results = of_results.map(|&n| number(&of_nodes[n], &mut found));
    let of_results = of_results.collect();
    let mut of_details = Vec::new();
    while let Some(&n) = found.get(of_details.len()) {
        of_details.push(number(&of_nodes[n], &mut found));
    }
    Ok(Details {
        results: found.iter().map(|&n| nodes[n].clone()).collect(),
        of_results,
        of_details,
    })
}

/// `results` and all that explains them, each once; the numbers of those that explain each of them; and
/// the numbers of `results`. A result comes after what it leads to, except for what leads back to it.
#[expect(clippy::type_complexity)]
fn reasons_of_all(
    d: &Definitions,
    ev: &mut Eval<'_, '_>,
    results: &[ValidationResult],
) -> Result<(Vec<ValidationResult>, Vec<Vec<u32>>, Vec<usize>)> {
    let mut explain = |r: &ValidationResult| -> Result<Open> {
        crate::cancel::poll();
        let (shape, component) = (r.source_shape(), r.constraint_component());
        let reasons = reasons(d, ev, r.focus_node(), shape, component, r.value())?;
        Ok(Open {
            result: r.clone(),
            left: reasons.clone().into_iter(),
            reasons,
        })
    };
    let mut seen: HashSet<ValidationResult> = HashSet::new();
    let mut done: Vec<Open> = Vec::new();
    for result in results {
        if !seen.insert(result.clone()) {
            continue;
        }
        let mut way = vec![explain(result)?];
        while let Some(top) = way.last_mut() {
            if let Some(reason) = top.left.next() {
                if !seen.contains(&reason) {
                    way.push(explain(&reason)?);
                    seen.insert(reason);
                }
            } else {
                done.extend(way.pop());
            }
        }
    }
    drop(seen);
    let numbers: HashMap<&ValidationResult, u32> =
        done.iter().map(|o| &o.result).zip(0..).collect();
    let of_nodes = done.iter();
    let of_nodes = of_nodes.map(|o| o.reasons.iter().map(|r| numbers[r]).collect());
    let of_nodes = of_nodes.collect();
    let tops = results.iter().map(|r| numbers[r] as usize).collect();
    let nodes = done.into_iter().map(|o| o.result).collect();
    Ok((nodes, of_nodes, tops))
}

/// The links of `reasons` without some of those between results that lead back to each other, so that
/// none leads back to itself, and each still leads to one without reasons if it did. For that the links
/// that stay go to results that are nearer to such a one, or as near and earlier. This does not
/// depend on where somebody begins to read.
fn without_cycles(mut reasons: Vec<Vec<u32>>) -> Result<Vec<Vec<u32>>> {
    let mut offsets = vec![0];
    let mut of: Vec<Vec<u32>> = vec![Vec::new(); reasons.len()];
    for (n, list) in (0..).zip(&reasons) {
        crate::cancel::poll_by(1 + list.len());
        offsets.push(offsets[n as usize] + list.len());
        list.iter().for_each(|&r| of[r as usize].push(n));
    }
    let lists = NeighborLists::new(offsets, reasons.concat())?;
    let mut cycle = vec![0; reasons.len()];
    for (i, nodes) in strongly_connected_components(lists.view())
        .iter()
        .enumerate()
    {
        nodes.iter().for_each(|&n| cycle[n as usize] = i);
    }
    // How many links lead from each to the nearest one without reasons.
    let mut distance = vec![usize::MAX; reasons.len()];
    let ends = (0..).zip(&reasons).filter(|(_, list)| list.is_empty());
    let mut queue: VecDeque<u32> = ends.map(|(n, _)| n).collect();
    queue.iter().for_each(|&n| distance[n as usize] = 0);
    while let Some(n) = queue.pop_front() {
        let next = distance[n as usize] + 1;
        crate::cancel::poll_by(1 + of[n as usize].len());
        for &m in &of[n as usize] {
            if distance[m as usize] == usize::MAX {
                distance[m as usize] = next;
                queue.push_back(m);
            }
        }
    }
    for (n, list) in reasons.iter_mut().enumerate() {
        crate::cancel::poll_by(1 + list.len());
        let place = |n: usize| (distance[n], n);
        list.retain(|&r| cycle[r as usize] != cycle[n] || place(r as usize) < place(n));
    }
    Ok(reasons)
}
