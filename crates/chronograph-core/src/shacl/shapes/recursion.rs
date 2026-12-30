//! Orders shapes by their references and checks cycles for negation.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::{Constraint, Shape, Triples, invalid, is_resource};
use crate::error::{Error, Result};
use crate::shacl::path::read_list;
use crate::shacl::vocab::*;

/// Deepest nesting of shapes that refer to each other.
const MAX_LEVELS: usize = 256;

/// A shape that another one refers to.
struct Reference {
    shape: Arc<str>,
    parameter: &'static str,
    /// Whether a node can fail the other shape because it conforms to this one.
    negative: bool,
}

/// The shapes that validating a shape leads to: those its parameters refer to and, for
/// `sh:qualifiedValueShapesDisjoint`, their siblings. A deactivated shape leads to none, because
/// every node conforms to it. (Values that are no shapes are left to `Compiler::refer`.)
fn references(g: &Triples, Ordered { node, siblings, .. }: &Ordered) -> Result<Vec<Reference>> {
    if g.objects(node, DEACTIVATED).iter().any(|v| &**v == TRUE) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut add = |shapes: Vec<Arc<str>>, parameter: &'static str, negative: bool| {
        let shapes = shapes.into_iter().filter(|s| is_resource(s));
        out.extend(shapes.map(|shape| Reference {
            shape,
            parameter,
            negative,
        }));
    };
    for p in [NODE, PROPERTY, NOT] {
        add(g.objects(node, p), p, p == NOT);
    }
    for p in [AND, OR, XONE] {
        for list in g.objects(node, p) {
            let members = read_list(g, &list).map_err(|e| invalid(node, e))?;
            add(members, p, p == XONE);
        }
    }
    let counted = !g.objects(node, QUALIFIED_MAX_COUNT).is_empty();
    let parameter = if counted {
        QUALIFIED_MAX_COUNT
    } else {
        QUALIFIED_VALUE_SHAPE
    };
    add(g.objects(node, QUALIFIED_VALUE_SHAPE), parameter, counted);
    add(siblings.clone(), QUALIFIED_VALUE_SHAPES_DISJOINT, true);
    Ok(out)
}

/// The sibling shapes of `node` (section 4.7.3 of the Recommendation) if its qualified value
/// shape is disjoint with them: the qualified value shapes of the other property shapes of the
/// shapes that have `node` as a property.
fn siblings(g: &Triples, node: &Arc<str>) -> Vec<Arc<str>> {
    let mut out: BTreeSet<Arc<str>> = BTreeSet::new();
    let disjoint = g.objects(node, QUALIFIED_VALUE_SHAPES_DISJOINT);
    if disjoint.iter().any(|v| &**v == TRUE) {
        for parent in g.subjects(PROPERTY, node) {
            for p in g.objects(&parent, PROPERTY) {
                out.extend(g.objects(&p, QUALIFIED_VALUE_SHAPE));
            }
        }
        for own in g.objects(node, QUALIFIED_VALUE_SHAPE) {
            out.remove(&own);
        }
    }
    out.into_iter().collect()
}

/// A shape in the order of references.
pub(super) struct Ordered {
    pub(super) node: Arc<str>,
    /// What [`siblings`] finds, also what is no shape.
    pub(super) siblings: Vec<Arc<str>>,
    /// The number of its cycle if it refers to itself: the shapes that refer to each other share one.
    pub(super) cycle: Option<u32>,
}

/// The shapes that validating `roots` leads to, each after the shapes it refers to, except those of
/// its own cycle. Fails if a cycle has a negative reference or if shapes nest too deep.
pub(super) fn in_order(g: &Triples, roots: &BTreeSet<Arc<str>>) -> Result<Vec<Ordered>> {
    // The strongly connected components, by Tarjan's algorithm.
    struct Visit {
        node: Arc<str>,
        references: std::vec::IntoIter<Reference>,
        index: usize,
        /// The first shape on the way here that it leads back to.
        low: usize,
        /// Levels of the cycles that it refers to, as far as they are known.
        below: usize,
    }
    let mut out: Vec<Ordered> = Vec::new();
    let mut cycles = 0;
    let mut levels: HashMap<Arc<str>, usize> = HashMap::new();
    let mut indexes: HashMap<Arc<str>, usize> = HashMap::new();
    // The shapes that are not in a finished component yet, in the order of their visits.
    let mut open: Vec<Ordered> = Vec::new();
    let visit = |node: &Arc<str>, open: &mut Vec<Ordered>| -> Result<Visit> {
        let index = open.len();
        let shape = Ordered {
            node: node.clone(),
            siblings: siblings(g, node),
            cycle: None,
        };
        let references = references(g, &shape)?.into_iter();
        open.push(shape);
        Ok(Visit {
            node: node.clone(),
            references,
            index,
            low: index,
            below: 0,
        })
    };
    for root in roots {
        if levels.contains_key(root) {
            continue;
        }
        indexes.insert(root.clone(), open.len());
        let mut stack = vec![visit(root, &mut open)?];
        while let Some(top) = stack.last_mut() {
            if let Some(next) = top.references.next() {
                if let Some(&level) = levels.get(&next.shape) {
                    top.below = top.below.max(level);
                } else if let Some(&index) = indexes.get(&next.shape) {
                    top.low = top.low.min(index);
                } else {
                    indexes.insert(next.shape.clone(), open.len());
                    stack.push(visit(&next.shape, &mut open)?);
                }
                continue;
            }
            let done = stack.pop().expect("the shape just visited");
            let mut below = done.below;
            if done.low == done.index {
                let members = open.split_off(done.index);
                below += 1;
                if below > MAX_LEVELS {
                    return Err(invalid(
                        &done.node,
                        format!("shapes nest more than {MAX_LEVELS} levels deep"),
                    ));
                }
                let recursive = check_cycle(g, &members)?;
                let cycle = recursive.then_some(cycles);
                cycles += u32::from(recursive);
                for shape in members {
                    levels.insert(shape.node.clone(), below);
                    out.push(Ordered { cycle, ..shape });
                }
            }
            if let Some(parent) = stack.last_mut() {
                if done.low < done.index {
                    parent.low = parent.low.min(done.low);
                }
                parent.below = parent.below.max(below);
            }
        }
    }
    Ok(out)
}

/// Whether the shapes `members`, which lead to each other, refer to themselves; an error if one of
/// these references is negative.
///
/// SHACL leaves the validation of recursive shapes undefined. A cycle without a negative reference
/// has a greatest solution: the largest set of nodes for each shape such that each of them meets the
/// constraints, given that these nodes conform. So a node fails for a reason that can be shown, and
/// not because its failure is assumed (ShEx defines the same). With a negative reference, that a
/// node conforms can follow from its not conforming, and proposals differ in what that means.
fn check_cycle(g: &Triples, members: &[Ordered]) -> Result<bool> {
    let inside: HashMap<&Arc<str>, &Ordered> = members.iter().map(|m| (&m.node, m)).collect();
    let mut recursive = false;
    for from in members {
        for r in references(g, from)? {
            if !inside.contains_key(&r.shape) {
                continue;
            }
            recursive = true;
            if r.negative {
                let mut cycle = vec![&*from.node];
                let back = way(g, &inside, &r.shape, &from.node)?;
                cycle.extend(back.iter().map(|n| &**n));
                return Err(Error::InvalidArgument(format!(
                    "the shapes graph is recursive through <{}> ({}): whether a node conforms would \
                     depend on nodes that do not. SHACL leaves the validation of recursive shapes \
                     undefined, and Chronograph supports it without sh:not, sh:xone, \
                     sh:qualifiedMaxCount and sh:qualifiedValueShapesDisjoint on the cycle",
                    r.parameter,
                    cycle.join(" -> ")
                )));
            }
        }
    }
    Ok(recursive)
}

/// The shortest way of references from `from` to `to`, both included, among the shapes `inside`.
fn way(
    g: &Triples,
    inside: &HashMap<&Arc<str>, &Ordered>,
    from: &Arc<str>,
    to: &Arc<str>,
) -> Result<Vec<Arc<str>>> {
    let mut before: HashMap<Arc<str>, Arc<str>> = HashMap::new();
    let mut queue = VecDeque::from([from.clone()]);
    let mut seen = HashSet::from([from.clone()]);
    while let Some(node) = queue.pop_front() {
        if node == *to {
            break;
        }
        for r in references(g, inside[&node])? {
            if inside.contains_key(&r.shape) && seen.insert(r.shape.clone()) {
                before.insert(r.shape.clone(), node.clone());
                queue.push_back(r.shape);
            }
        }
    }
    let mut out = vec![to.clone()];
    while let Some(node) = before.get(out.last().expect("the end")) {
        out.push(node.clone());
    }
    out.reverse();
    Ok(out)
}

/// Finds the shapes with [`Shape::can_fail`]. As they are [`in_order`], those of a cycle, which lead to
/// each other, come one after the other.
pub(super) fn find_failures(shapes: &mut [Shape]) {
    let mut start = 0;
    while let Some(first) = shapes.get(start) {
        let cycle = |s: &&Shape| first.cycle.is_some() && s.cycle == first.cycle;
        let end = start + shapes[start..].iter().take_while(cycle).count().max(1);
        let mut constraints = shapes[start..end].iter().flat_map(|s| &s.constraints);
        let any = constraints.any(|c| {
            matches!(c, Constraint::Sparql(_))
                || c.references().any(|t| shapes[t as usize].can_fail)
        });
        shapes[start..end].iter_mut().for_each(|s| s.can_fail = any);
        start = end;
    }
}
