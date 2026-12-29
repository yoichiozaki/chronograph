//! Compiles SPARQL constraints, records their reads and checks component parameters.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::recursion::in_order;
use super::{Compiled, Compiler, Constraint, Kinds, Shape, Triples, invalid};
use crate::error::Result;
use crate::rdf::Graphs;
use crate::rdf::blank::Shared;
use crate::shacl::data::{Asserted, Data};
use crate::shacl::eval::Eval;
use crate::shacl::path::{Path, Step};
use crate::shacl::sparql::{self, Component};
use crate::shacl::vocab::SPARQL;
use crate::sparql::prebound;

impl Compiler<'_> {
    /// Whether queries check the shape `node`.
    pub(super) fn has_queries(&self, node: &str) -> bool {
        !self.g.objects(node, SPARQL).is_empty()
            || self.components.iter().any(|c| c.applies(self.g, node))
    }

    /// The constraints of `sh:sparql` and of the components that the shapes graph defines.
    pub(super) fn queries(&mut self, shape: &mut Shape) -> Result<()> {
        let mut found = Vec::new();
        let path = shape.path.as_deref();
        for node in self.g.objects(&shape.node, SPARQL) {
            found.extend(sparql::constraint(self.g, &shape.node, &node, path)?);
        }
        for c in self.components {
            found.extend(c.constraints(self.g, &shape.node, path)?);
        }
        for mut c in found {
            c.bind_shape(&shape.node, &self.g.name);
            let (query, origins) = c.origins(shape.entry, shape.value);
            let mut reads = QueryReads {
                compiler: self,
                state: shape.entry,
            };
            query.reads(origins, &mut reads);
            shape.constraints.push(Constraint::Sparql(Arc::new(c)));
        }
        Ok(())
    }
}

/// Puts what a query reads into the access automaton.
struct QueryReads<'c, 'g> {
    compiler: &'c mut Compiler<'g>,
    /// The state of the focus nodes that the query is for.
    state: u32,
}

impl prebound::Reads for QueryReads<'_, '_> {
    fn follow(&mut self, from: u32, path: &Path, inverse: bool) -> u32 {
        let to = self.compiler.state();
        self.compiler.access.path(path, inverse, from, to);
        to
    }

    fn merge(&mut self, states: &[u32]) -> u32 {
        let to = self.compiler.state();
        for &from in states {
            self.compiler.access.edge(from, Step::Eps, to);
        }
        to
    }

    fn around(&mut self, state: u32) {
        self.compiler.closed = true;
        let reads = self.compiler.reads_at(state);
        reads.all_out = true;
        reads.all_in = true;
    }

    fn anywhere(&mut self, s: Option<&str>, p: Option<&str>, o: Option<&str>) {
        self.compiler.closed |= p.is_none();
        let pattern = [s, p, o].map(|t| t.map(Arc::from));
        self.compiler.reads_at(self.state).anywhere.push(pattern);
    }
}

/// Checks the values that the shapes `shapes` give the parameters of components: "shapes that do not
/// conform with the constraints declared for the parameters are ill-formed" (section 6.2.1). A
/// declaration is a property shape, which the shapes graph is validated against.
pub(super) fn check_parameters(
    g: &Triples,
    kinds: &Kinds,
    components: &[Component],
    shapes: &BTreeSet<Arc<str>>,
) -> Result<()> {
    let declared = components.iter().flat_map(|c| &c.parameters);
    let nodes: BTreeSet<Arc<str>> = declared.map(|p| p.node.clone()).collect();
    let c = Compiler::run(g, kinds, components, &in_order(g, &nodes)?, false)?;
    if c.shapes.iter().all(|s| s.constraints.is_empty()) {
        return Ok(());
    }
    let ids = c.ids;
    let compiled = Compiled {
        graph: g.for_queries(&c.shapes),
        shapes: c.shapes,
        roots: Vec::new(),
        access: c.access,
        reads: c.reads,
        classes: Vec::new(),
        closed: c.closed,
        predicates: BTreeSet::new(),
        hazards: None,
        entailments: BTreeSet::new(),
    };
    let snapshot = g.snapshot()?;
    let graphs = Graphs::default();
    let data = Data::Asserted(Asserted::new(&snapshot, &graphs));
    let mut ev = Eval::new(&compiled, data, &Shared::All);
    for shape in shapes {
        for component in components.iter().filter(|c| c.applies(g, shape)) {
            for p in &component.parameters {
                let results = ev.validate(ids[&p.node], shape);
                if let Some(e) = ev.error.take() {
                    return Err(e);
                }
                if let Some(r) = results.first() {
                    let value = r.value().unwrap_or("(its values)");
                    return Err(invalid(
                        shape,
                        format!(
                            "the value {value} of <{}> breaks a constraint of the parameter ({})",
                            p.path,
                            r.constraint_component()
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}
