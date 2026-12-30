//! Exact linear programming and multicommodity flows over the protocol. Rationals travel as
//! strings `"p/q"` (always with the denominator, `"5/1"` for an integer) so that no precision
//! is lost in JavaScript; inputs also accept JSON integers (`$int` tags of any size), finite
//! floats (their exact binary value; JSON numbers or `$float` tags) and `"p"` strings.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chronograph_core::algorithms::{
    Commodity, FlowObjective, FlowOptions, FlowParts, MulticommodityFlow, MulticommodityStats,
    RationalEdge, multicommodity_flow_from, multicommodity_flow_with,
};
use chronograph_core::lp::{
    Goal, LinearProgram, LpBasis, LpNode, LpOptions, LpSolution, LpStatus, Relation,
};
use chronograph_core::{BigInt, Error, Rational, Snapshot};

use crate::args::Args;
use crate::convert::{
    ApiError, dict, escaped, int_tag, read_float, read_int, tag, type_name, uint,
};
use crate::json::{Json, obj};

/// A rational as `"p/q"`.
pub(crate) fn rational_json(r: &Rational) -> Json {
    Json::Str(format!("{}/{}", r.numer(), r.denom()))
}

pub(crate) fn rationals(values: &[Rational]) -> Json {
    Json::Arr(values.iter().map(rational_json).collect())
}

fn edges(values: &[(Arc<str>, Arc<str>, Rational)]) -> Json {
    Json::Arr(
        values
            .iter()
            .map(|(u, v, x)| {
                Json::Arr(vec![
                    Json::Str(u.to_string()),
                    Json::Str(v.to_string()),
                    rational_json(x),
                ])
            })
            .collect(),
    )
}

/// Reads an exact number (see the module documentation).
pub(crate) fn read_rational(j: &Json, what: &str) -> Result<Rational, ApiError> {
    let invalid = || ApiError::request(format!("{what} must be a number or a \"p/q\" string"));
    let float = |x: f64| {
        Rational::from_f64(x).ok_or_else(|| ApiError::request(format!("{what} must be finite")))
    };
    match j {
        Json::Int(i) => Ok(Rational::from(*i)),
        Json::Float(x) => float(*x),
        Json::Str(s) => s.parse::<Rational>().map_err(|_| invalid()),
        Json::Obj(entries) => match (int_tag(j, what)?, tag(entries)) {
            (Some(digits), _) => digits
                .parse::<BigInt>()
                .map(Rational::from_integer)
                .map_err(|_| ApiError::request(format!("{what}: invalid $int {digits:?}"))),
            // How JavaScript sends -0, a number wrapped as a float, NaN and the infinities.
            (None, Some(("$float", _))) => float(read_float(j, what)?),
            _ => Err(invalid()),
        },
        _ => Err(invalid()),
    }
}

fn optional_rational(j: &Json, what: &str) -> Result<Option<Rational>, ApiError> {
    match j {
        Json::Null => Ok(None),
        other => read_rational(other, what).map(Some),
    }
}

fn array<'a>(j: &'a Json, what: &str) -> Result<&'a [Json], ApiError> {
    match j {
        Json::Arr(items) => Ok(items),
        other => Err(ApiError::request(format!(
            "{what} must be an array, not {}",
            type_name(other)
        ))),
    }
}

fn read_edges(j: &Json, field: &str) -> Result<Vec<RationalEdge>, ApiError> {
    let edge = |(i, item): (usize, &Json)| {
        let what = format!("{field}[{i}]");
        match array(item, &what)? {
            [Json::Str(u), Json::Str(v), x] => {
                let x = read_rational(x, &format!("{what}[2]"))?;
                Ok((u.as_str().into(), v.as_str().into(), x))
            }
            _ => Err(ApiError::request(format!(
                "{what} must be [source, target, number]"
            ))),
        }
    };
    array(j, field)?.iter().enumerate().map(edge).collect()
}

/// The names of the counters in the `stats` of a [`multicommodity_flow`].
const FLOW_STATS: [&str; 9] = [
    "rounds",
    "exact_rounds",
    "columns",
    "start_columns",
    "rows",
    "float_pivots",
    "exact_pivots",
    "refinements",
    "exact_solves",
];

/// The earlier flow that a request has as `start`: an answer of [`multicommodity_flow`], of which only
/// the `flows` count. The other fields can be missing, but not be something else.
fn read_start(j: &Json, field: String) -> Result<MulticommodityFlow, ApiError> {
    let start = Args::new(j, field)?;
    let field = start.field("flows");
    let flows = array(start.req("flows")?, &field)?.iter().enumerate();
    let flows = flows.map(|(k, flow)| read_edges(flow, &format!("{field}[{k}]")));
    let flows = flows.collect::<Result<_, _>>()?;
    start.opt_str("objective")?;
    start.opt_str("status")?;
    for key in ["value", "bound"] {
        if let Some(x) = start.opt(key) {
            read_rational(x, &start.field(key))?;
        }
    }
    for key in ["routed", "potentials"] {
        if let Some(list) = start.opt(key) {
            let field = start.field(key);
            for (i, x) in array(list, &field)?.iter().enumerate() {
                read_rational(x, &format!("{field}[{i}]"))?;
            }
        }
    }
    if let Some(lengths) = start.opt("lengths") {
        read_edges(lengths, &start.field("lengths"))?;
    }
    if let Some(stats) = start.opt("stats") {
        let stats = Args::new(stats, start.field("stats"))?;
        for key in FLOW_STATS {
            stats.opt_u64(key)?;
        }
        stats.finish()?;
    }
    start.finish()?;
    Ok(MulticommodityFlow::from_parts(FlowParts {
        objective: FlowObjective::MaxTotal,
        status: LpStatus::Optimal,
        value: None,
        routed: Vec::new(),
        flows,
        lengths: Vec::new(),
        potentials: Vec::new(),
        bound: Rational::zero(),
        stats: MulticommodityStats::default(),
    }))
}

/// `{"commodities": [[source, sink, demand?], ...], "objective", "cost", "max_pivots", "start"}` →
/// the flow, its certificate and its work counters.
pub(crate) fn multicommodity_flow(s: &Snapshot, a: &Args) -> Result<Json, ApiError> {
    let field = a.field("commodities");
    let mut list = Vec::new();
    for (k, item) in array(a.req("commodities")?, &field)?.iter().enumerate() {
        let what = format!("{field}[{k}]");
        let parts = array(item, &what)?;
        let id = |i: usize| match parts.get(i) {
            Some(Json::Str(id)) => Ok(id.clone()),
            _ => Err(ApiError::request(format!("{what}[{i}] must be a node ID"))),
        };
        let demand = match parts.len() {
            2 => None,
            3 => optional_rational(&parts[2], &format!("{what}[2]"))?,
            _ => {
                return Err(ApiError::request(format!(
                    "{what} must be [source, sink] or [source, sink, demand]"
                )));
            }
        };
        list.push(Commodity::new(id(0)?, id(1)?, demand));
    }
    let cost = a.str_or("cost", "cost")?;
    let objective = match a.str_or("objective", "max_total")? {
        "max_total" => FlowObjective::MaxTotal,
        "max_concurrent" => FlowObjective::MaxConcurrent,
        "min_cost" => FlowObjective::MinCost(cost.to_owned()),
        other => {
            return Err(ApiError::request(format!(
                "{} must be \"max_total\", \"max_concurrent\" or \"min_cost\", not {other:?}",
                a.field("objective")
            )));
        }
    };
    let options = FlowOptions::new().with_max_pivots(a.opt_u32("max_pivots")?);
    let r = match a.opt("start") {
        None => multicommodity_flow_with(s, &list, objective, options)?,
        Some(start) => {
            let earlier = read_start(start, a.field("start"))?;
            multicommodity_flow_from(s, &list, objective, &earlier, options)?
        }
    };
    let stats = r.stats();
    Ok(obj([
        ("objective", Json::Str(r.objective().as_str().into())),
        ("status", Json::Str(r.status().as_str().into())),
        ("value", r.value().map_or(Json::Null, rational_json)),
        ("routed", rationals(r.routed())),
        (
            "flows",
            Json::Arr(r.flows().iter().map(|f| edges(f)).collect()),
        ),
        ("lengths", edges(r.lengths())),
        ("potentials", rationals(r.potentials())),
        ("bound", rational_json(r.bound())),
        (
            "stats",
            obj([
                ("rounds", uint(u128::from(stats.rounds))),
                ("exact_rounds", uint(u128::from(stats.exact_rounds))),
                ("columns", uint(u128::from(stats.columns))),
                ("start_columns", uint(u128::from(stats.start_columns))),
                ("rows", uint(u128::from(stats.rows))),
                ("float_pivots", uint(u128::from(stats.float_pivots))),
                ("exact_pivots", uint(u128::from(stats.exact_pivots))),
                ("refinements", uint(u128::from(stats.refinements))),
                ("exact_solves", uint(u128::from(stats.exact_solves))),
            ]),
        ),
    ]))
}

/// The bounds `[lower, upper]` of a variable, `null` for no bound.
fn bound_pair(j: &Json, what: &str) -> Result<(Option<Rational>, Option<Rational>), ApiError> {
    match array(j, what)? {
        [lo, hi] => Ok((
            optional_rational(lo, &format!("{what}[0]"))?,
            optional_rational(hi, &format!("{what}[1]"))?,
        )),
        _ => Err(ApiError::request(format!(
            "{what} must be a [lower, upper] pair"
        ))),
    }
}

/// The position of a variable or constraint that an object has as a key. There is one way to write it, or
/// two keys of an object could name the same position.
fn position(key: &str) -> Option<usize> {
    key.parse()
        .ok()
        .filter(|position: &usize| position.to_string() == key)
}

/// The variable or constraint that a key stands for, by position or by name.
fn find(key: &str, named: &dyn Fn(&str) -> Option<usize>, what: &str) -> Result<usize, ApiError> {
    position(key).or_else(|| named(key)).ok_or_else(|| {
        ApiError::request(format!("{what}: {key:?} is not a position and not a name"))
    })
}

/// The items of a list, or of an object whose keys are their names, each with its name and its field. A
/// name that looks like a position is refused: as a key it would be the position, and JavaScript would
/// put it before the others.
type Item<'a> = (Option<&'a str>, String, &'a Json);

fn items<'a>(j: &'a Json, field: &str) -> Result<Vec<Item<'a>>, ApiError> {
    if let Some(map) = dict(j) {
        return map
            .iter()
            .map(|(name, item)| match position(name) {
                None => Ok((Some(name.as_str()), format!("{field}.{name}"), item)),
                Some(_) => Err(ApiError::request(format!(
                    "{field}: {name:?} is a position and cannot be a name"
                ))),
            })
            .collect();
    }
    let Json::Arr(list) = j else {
        return Err(ApiError::request(format!(
            "{field} must be an array or an object, not {}",
            type_name(j)
        )));
    };
    let list = list.iter().enumerate();
    Ok(list
        .map(|(k, item)| (None, format!("{field}[{k}]"), item))
        .collect())
}

/// The entries of an object whose keys are variables or constraints, by position or by name.
fn by_key<T>(
    a: &Args,
    key: &str,
    named: &dyn Fn(&str) -> Option<usize>,
    read: impl Fn(&Json, &str) -> Result<T, ApiError>,
) -> Result<Vec<(usize, T)>, ApiError> {
    let field = a.field(key);
    let Some(given) = a.opt(key) else {
        return Ok(Vec::new());
    };
    let Some(map) = dict(given) else {
        return Err(ApiError::request(format!(
            "{field} must be an object, not {}",
            type_name(given)
        )));
    };
    let mut seen = HashSet::new();
    map.iter()
        .map(|(at, value)| {
            let i = find(at, named, &field)?;
            if !seen.insert(i) {
                return Err(ApiError::request(format!(
                    "{field}: {at:?} is there twice, by position and by name"
                )));
            }
            Ok((i, read(value, &format!("{field}.{at}"))?))
        })
        .collect()
}

type Constraint = (Vec<(usize, Rational)>, Relation, Rational);

/// A constraint of `lp`: `[coefficients, relation, rhs]` with a dense coefficient array or an object
/// with positions or names as keys.
fn read_constraint(row: &Json, what: &str, lp: &LinearProgram) -> Result<Constraint, ApiError> {
    let n = lp.variable_count();
    let [coefs, relation, rhs] = array(row, what)? else {
        return Err(ApiError::request(format!(
            "{what} must be [coefficients, relation, rhs]"
        )));
    };
    let mut entries = Vec::new();
    match dict(coefs) {
        Some(map) => {
            for (key, value) in map {
                let j = find(key, &|name| lp.variable_named(name), what)?;
                entries.push((j, read_rational(value, &format!("{what}[0].{key}"))?));
            }
        }
        None => {
            let dense = array(coefs, &format!("{what}[0]"))?;
            if dense.len() != n {
                return Err(ApiError::request(format!(
                    "{what}: {} coefficients for {n} variables",
                    dense.len()
                )));
            }
            for (j, v) in dense.iter().enumerate() {
                let x = read_rational(v, &format!("{what}[0][{j}]"))?;
                if !x.is_zero() {
                    entries.push((j, x));
                }
            }
        }
    }
    let relation = match relation {
        Json::Str(r) if r == "<=" => Relation::LessEqual,
        Json::Str(r) if r == "==" => Relation::Equal,
        Json::Str(r) if r == ">=" => Relation::GreaterEqual,
        _ => {
            return Err(ApiError::request(format!(
                "{what}[1] must be \"<=\", \"==\" or \">=\""
            )));
        }
    };
    Ok((
        entries,
        relation,
        read_rational(rhs, &format!("{what}[2]"))?,
    ))
}

fn add_variable(
    lp: &mut LinearProgram,
    name: Option<&str>,
    cost: Rational,
    (lower, upper): (Option<Rational>, Option<Rational>),
) -> Result<(), ApiError> {
    match name {
        Some(name) => lp.add_named_variable(name, cost, lower, upper)?,
        None => lp.add_variable(cost, lower, upper)?,
    };
    Ok(())
}

/// Adds the constraints of the field `key`, a list or an object with their names.
fn add_constraints(a: &Args, key: &str, lp: &mut LinearProgram) -> Result<(), ApiError> {
    let Some(given) = a.opt(key) else {
        return Ok(());
    };
    for (name, what, row) in items(given, &a.field(key))? {
        let (entries, relation, rhs) = read_constraint(row, &what, lp)?;
        match name {
            Some(name) => lp.add_named_constraint(name, entries, relation, rhs)?,
            None => lp.add_constraint(entries, relation, rhs)?,
        };
    }
    Ok(())
}

/// The program of `linear_program` and `lp_create`: `objective`, `constraints`, `bounds`, `integers`
/// and `maximize`, as in Python.
pub(crate) fn read_program(a: &Args) -> Result<LinearProgram, ApiError> {
    let costs = items(a.req("objective")?, &a.field("objective"))?
        .into_iter()
        .map(|(name, what, c)| Ok((name, read_rational(c, &what)?)))
        .collect::<Result<Vec<_>, ApiError>>()?;
    let n = costs.len();
    let field = a.field("bounds");
    let mut pairs = vec![(Some(Rational::zero()), None); n];
    match a.opt("bounds") {
        None => {}
        Some(b) if dict(b).is_some() => {
            let names: HashMap<&str, usize> = costs
                .iter()
                .enumerate()
                .filter_map(|(j, (name, _))| Some(((*name)?, j)))
                .collect();
            for (j, pair) in by_key(a, "bounds", &|name| names.get(name).copied(), bound_pair)? {
                *pairs.get_mut(j).ok_or_else(|| unknown("variable", j, n))? = pair;
            }
        }
        Some(b) => {
            let items = array(b, &field)?;
            let single = items.len() == 2 && !items.iter().any(|x| matches!(x, Json::Arr(_)));
            pairs = if single {
                vec![bound_pair(b, &field)?; n]
            } else {
                if items.len() != n {
                    return Err(ApiError::request(format!(
                        "{field} must give one pair per variable ({n}), got {}",
                        items.len()
                    )));
                }
                items
                    .iter()
                    .enumerate()
                    .map(|(j, p)| bound_pair(p, &format!("{field}[{j}]")))
                    .collect::<Result<_, _>>()?
            };
        }
    }
    let goal = if a.bool_or("maximize", false)? {
        Goal::Maximize
    } else {
        Goal::Minimize
    };
    let mut lp = LinearProgram::new(goal);
    for ((name, cost), pair) in costs.into_iter().zip(pairs) {
        add_variable(&mut lp, name, cost, pair)?;
    }
    let integers = asked(a, "integers", ("variable", n), &|name| {
        lp.variable_named(name)
    })?;
    for j in integers.into_iter().flatten() {
        lp.set_integer(j, true)?;
    }
    add_constraints(a, "constraints", &mut lp)?;
    Ok(lp)
}

fn unknown(what: &str, position: usize, count: usize) -> Error {
    Error::InvalidArgument(format!("unknown {what} {position} (there are {count})"))
}

/// The summary of a program held by the session.
pub(crate) fn program_json(handle: u64, lp: &LinearProgram) -> Json {
    obj([
        ("program", uint(u128::from(handle))),
        ("variable_count", uint(lp.variable_count() as u128)),
        ("constraint_count", uint(lp.constraint_count() as u128)),
    ])
}

/// `old` with the changes of an `lp_update` request: `costs`, `bounds` and `rhs` by position or name,
/// then the new variables (`[cost, lower, upper]`) in a list or by name, `integers` (a bool for each
/// variable, also a new one) and the new constraints, in a list or by name.
pub(crate) fn update_program(a: &Args, old: &LinearProgram) -> Result<LinearProgram, ApiError> {
    let mut lp = old.clone();
    let variable = |name: &str| old.variable_named(name);
    let constraint = |name: &str| old.constraint_named(name);
    for (j, c) in by_key(a, "costs", &variable, read_rational)? {
        lp.set_cost(j, c)?;
    }
    for (j, (l, u)) in by_key(a, "bounds", &variable, bound_pair)? {
        lp.set_bounds(j, l, u)?;
    }
    for (i, b) in by_key(a, "rhs", &constraint, read_rational)? {
        lp.set_rhs(i, b)?;
    }
    if let Some(variables) = a.opt("add_variables") {
        for (name, what, item) in items(variables, &a.field("add_variables"))? {
            let [cost, lower, upper] = array(item, &what)? else {
                return Err(ApiError::request(format!(
                    "{what} must be [cost, lower, upper]"
                )));
            };
            let cost = read_rational(cost, &format!("{what}[0]"))?;
            let lower = optional_rational(lower, &format!("{what}[1]"))?;
            let upper = optional_rational(upper, &format!("{what}[2]"))?;
            add_variable(&mut lp, name, cost, (lower, upper))?;
        }
    }
    let named = |name: &str| lp.variable_named(name);
    let flag = |x: &Json, what: &str| match x {
        Json::Bool(b) => Ok(*b),
        other => Err(ApiError::request(format!(
            "{what} must be a boolean, not {}",
            type_name(other)
        ))),
    };
    for (j, integer) in by_key(a, "integers", &named, flag)? {
        lp.set_integer(j, integer)?;
    }
    add_constraints(a, "add_constraints", &mut lp)?;
    Ok(lp)
}

/// The variables or constraints (`what`) in the list `key`, by position or by name.
fn asked(
    a: &Args,
    key: &str,
    (what, count): (&str, usize),
    named: &dyn Fn(&str) -> Option<usize>,
) -> Result<Option<Vec<usize>>, ApiError> {
    let field = a.field(key);
    let Some(given) = a.opt(key) else {
        return Ok(None);
    };
    let read = |(k, item): (usize, &Json)| {
        let field = format!("{field}[{k}]");
        let i = match item {
            Json::Str(name) => find(name, named, &field)?,
            other => read_int(other, &field)
                .ok()
                .and_then(|i| usize::try_from(i).ok())
                .ok_or_else(|| {
                    ApiError::request(format!("{field} must be a position or a name"))
                })?,
        };
        if i < count {
            Ok(i)
        } else {
            Err(unknown(what, i, count).into())
        }
    };
    let list = array(given, &field)?.iter().enumerate();
    list.map(read).collect::<Result<_, _>>().map(Some)
}

type Range = (Option<Rational>, Option<Rational>);

/// The ranges asked for, `[lower, upper]` each, or `null` if there is no optimal solution.
fn ranges_json(
    s: &LpSolution,
    asked: &[usize],
    range: impl Fn(usize) -> Result<Range, Error>,
) -> Result<Json, ApiError> {
    if s.status() != LpStatus::Optimal {
        return Ok(Json::Null);
    }
    let end = |x: Option<Rational>| x.as_ref().map_or(Json::Null, rational_json);
    let pairs = asked.iter().map(|&i| {
        let (lower, upper) = range(i)?;
        Ok(Json::Arr(vec![end(lower), end(upper)]))
    });
    Ok(Json::Arr(pairs.collect::<Result<_, Error>>()?))
}

/// The numbers of a solution under the names of what they belong to.
fn named_json<'a>(values: &[Rational], name: impl Fn(usize) -> Option<&'a str>) -> Json {
    let values = values.iter().enumerate();
    escaped(
        values
            .filter_map(|(i, x)| Some((name(i)?.to_owned(), rational_json(x))))
            .collect(),
    )
}

/// The tree of an integer program ([`LpNode`]), with the constraints of `duals` by position.
fn tree_json(tree: &[LpNode]) -> Json {
    let sparse = |duals: &[(usize, Rational)]| {
        let entries = duals.iter().map(|(i, y)| (i.to_string(), rational_json(y)));
        Json::Obj(entries.collect())
    };
    let nodes = tree.iter().map(|node| match node {
        LpNode::Branch {
            variable,
            at,
            children,
        } => obj([
            ("kind", Json::Str("branch".into())),
            ("variable", uint(*variable as u128)),
            ("at", Json::Str(format!("{at}/1"))),
            (
                "children",
                Json::Arr(children.iter().map(|&i| uint(i as u128)).collect()),
            ),
        ]),
        LpNode::Bound { bound, duals } => obj([
            ("kind", Json::Str("bound".into())),
            ("bound", rational_json(bound)),
            ("duals", sparse(duals)),
        ]),
        LpNode::Infeasible { duals } => obj([
            ("kind", Json::Str("infeasible".into())),
            ("duals", sparse(duals)),
        ]),
    });
    Json::Arr(nodes.collect())
}

/// Solves `lp` with the request's `float_guidance`, `max_pivots` and `max_nodes`, from its `basis` if it has
/// one. The answer has the ranges that `rhs_ranges` and `cost_ranges` ask for, and `by_name` if the
/// program has names.
pub(crate) fn solve_program(a: &Args, lp: &LinearProgram) -> Result<Json, ApiError> {
    let variable = |j: usize| lp.variable_name(j);
    let constraint = |i: usize| lp.constraint_name(i);
    let (n, m) = (lp.variable_count(), lp.constraint_count());
    let rhs = asked(a, "rhs_ranges", ("constraint", m), &|name| {
        lp.constraint_named(name)
    })?;
    let costs = asked(a, "cost_ranges", ("variable", n), &|name| {
        lp.variable_named(name)
    })?;
    let options = LpOptions::new()
        .with_float_guidance(a.bool_or("float_guidance", true)?)
        .with_max_pivots(a.opt_u32("max_pivots")?)
        .with_max_nodes(a.opt_u32("max_nodes")?);
    let s = match a.opt("basis") {
        None => lp.solve_with(options)?,
        Some(basis) => {
            let basis = Args::new(basis, a.field("basis"))?;
            let states = LpBasis::from_codes(basis.str("variables")?, basis.str("constraints")?)?;
            basis.finish()?;
            lp.solve_from(&states, options)?
        }
    };
    let stats = s.stats();
    let (variables, constraints) = s.basis().codes();
    let mut answer = vec![
        ("status", Json::Str(s.status().as_str().into())),
        ("objective", s.objective().map_or(Json::Null, rational_json)),
        ("x", rationals(s.values())),
        ("duals", rationals(s.duals())),
        ("reduced_costs", rationals(s.reduced_costs())),
        ("ray", rationals(s.ray())),
        (
            "basis",
            obj([
                ("variables", Json::Str(variables)),
                ("constraints", Json::Str(constraints)),
            ]),
        ),
        (
            "stats",
            obj([
                ("float_pivots", uint(u128::from(stats.float_pivots))),
                ("exact_pivots", uint(u128::from(stats.exact_pivots))),
                ("bland_pivots", uint(u128::from(stats.bland_pivots))),
                ("factorizations", uint(u128::from(stats.factorizations))),
                ("basis_repairs", uint(u128::from(stats.basis_repairs))),
                ("refinements", uint(u128::from(stats.refinements))),
                ("exact_solves", uint(u128::from(stats.exact_solves))),
                ("nodes", uint(u128::from(stats.nodes))),
            ]),
        ),
        ("tree", s.tree().map_or(Json::Null, tree_json)),
    ];
    if let Some(rhs) = rhs {
        let ranges = ranges_json(&s, &rhs, |i| s.rhs_range(lp, i))?;
        answer.push(("rhs_ranges", ranges));
    }
    if let Some(costs) = costs {
        let ranges = ranges_json(&s, &costs, |j| s.cost_range(lp, j))?;
        answer.push(("cost_ranges", ranges));
    }
    if (0..n).any(|j| variable(j).is_some()) || (0..m).any(|i| constraint(i).is_some()) {
        let names = obj([
            ("x", named_json(s.values(), variable)),
            ("duals", named_json(s.duals(), constraint)),
            ("reduced_costs", named_json(s.reduced_costs(), variable)),
            ("ray", named_json(s.ray(), variable)),
        ]);
        answer.push(("by_name", names));
    }
    let answer = answer.into_iter().map(|(key, x)| (key.to_owned(), x));
    Ok(Json::Obj(answer.collect()))
}
