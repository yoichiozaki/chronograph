//! Exact linear programming and multicommodity flows over the protocol. Rationals travel as
//! strings `"p/q"` (always with the denominator, `"5/1"` for an integer) so that no precision
//! is lost in JavaScript; inputs also accept JSON integers (`$int` tags of any size), finite
//! floats (their exact binary value; JSON numbers or `$float` tags) and `"p"` strings.

use std::sync::Arc;

use chronograph_core::algorithms::{
    Commodity, FlowObjective, FlowOptions, multicommodity_flow_with,
};
use chronograph_core::lp::{Goal, LinearProgram, LpBasis, LpOptions, Relation};
use chronograph_core::{BigInt, Rational, Snapshot};

use crate::args::Args;
use crate::convert::{ApiError, dict, int_tag, read_float, tag, type_name, uint};
use crate::json::{Json, obj};

/// A rational as `"p/q"`.
pub(crate) fn rational_json(r: &Rational) -> Json {
    Json::Str(format!("{}/{}", r.numer(), r.denom()))
}

fn rationals(values: &[Rational]) -> Json {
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

/// `{"commodities": [[source, sink, demand?], ...], "objective", "cost", "max_pivots"}` → the
/// flow, its certificate and its work counters.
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
    let r = multicommodity_flow_with(s, &list, objective, options)?;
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

/// The entries of an object whose keys are the positions of variables or constraints.
fn by_position<T>(
    a: &Args,
    key: &str,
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
    map.iter()
        .map(|(at, value)| {
            let i = position(at)
                .ok_or_else(|| ApiError::request(format!("{field}: {at:?} is not a position")))?;
            Ok((i, read(value, &format!("{field}.{at}"))?))
        })
        .collect()
}

type Constraint = (Vec<(usize, Rational)>, Relation, Rational);

/// A constraint of a program with `n` variables: `[coefficients, relation, rhs]` with a dense
/// coefficient array or an `{"index": value}` object.
fn read_constraint(row: &Json, what: &str, n: usize) -> Result<Constraint, ApiError> {
    let [coefs, relation, rhs] = array(row, what)? else {
        return Err(ApiError::request(format!(
            "{what} must be [coefficients, relation, rhs]"
        )));
    };
    let mut entries = Vec::new();
    match dict(coefs) {
        Some(map) => {
            for (key, value) in map {
                let j = position(key).ok_or_else(|| {
                    ApiError::request(format!("{what}: {key:?} is not a variable index"))
                })?;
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

/// The program of `linear_program` and `lp_create`: `objective`, `constraints`, `bounds` and
/// `maximize`, as in Python.
pub(crate) fn read_program(a: &Args) -> Result<LinearProgram, ApiError> {
    let field = a.field("objective");
    let costs: Vec<Rational> = array(a.req("objective")?, &field)?
        .iter()
        .enumerate()
        .map(|(j, c)| read_rational(c, &format!("{field}[{j}]")))
        .collect::<Result<_, _>>()?;
    let n = costs.len();
    let field = a.field("bounds");
    let pairs = match a.opt("bounds") {
        None => vec![(Some(Rational::zero()), None); n],
        Some(b) => {
            let items = array(b, &field)?;
            let single = items.len() == 2 && !items.iter().any(|x| matches!(x, Json::Arr(_)));
            if single {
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
            }
        }
    };
    let goal = if a.bool_or("maximize", false)? {
        Goal::Maximize
    } else {
        Goal::Minimize
    };
    let mut lp = LinearProgram::new(goal);
    for (c, (l, u)) in costs.into_iter().zip(pairs) {
        lp.add_variable(c, l, u)?;
    }
    let field = a.field("constraints");
    let rows = match a.opt("constraints") {
        None => &[][..],
        Some(c) => array(c, &field)?,
    };
    for (i, row) in rows.iter().enumerate() {
        let (entries, relation, rhs) = read_constraint(row, &format!("{field}[{i}]"), n)?;
        lp.add_constraint(entries, relation, rhs)?;
    }
    Ok(lp)
}

/// The summary of a program held by the session.
pub(crate) fn program_json(handle: u64, lp: &LinearProgram) -> Json {
    obj([
        ("program", uint(u128::from(handle))),
        ("variables", uint(lp.variable_count() as u128)),
        ("constraints", uint(lp.constraint_count() as u128)),
    ])
}

/// `lp` with the changes of an `lp_update` request: `costs`, `bounds` and `rhs` by position, then
/// the new variables (`[cost, lower, upper]`) and constraints.
pub(crate) fn update_program(a: &Args, lp: &LinearProgram) -> Result<LinearProgram, ApiError> {
    let mut lp = lp.clone();
    for (j, c) in by_position(a, "costs", read_rational)? {
        lp.set_cost(j, c)?;
    }
    for (j, (l, u)) in by_position(a, "bounds", bound_pair)? {
        lp.set_bounds(j, l, u)?;
    }
    for (i, b) in by_position(a, "rhs", read_rational)? {
        lp.set_rhs(i, b)?;
    }
    if let Some(variables) = a.opt("add_variables") {
        let field = a.field("add_variables");
        for (k, item) in array(variables, &field)?.iter().enumerate() {
            let what = format!("{field}[{k}]");
            let [cost, lower, upper] = array(item, &what)? else {
                return Err(ApiError::request(format!(
                    "{what} must be [cost, lower, upper]"
                )));
            };
            lp.add_variable(
                read_rational(cost, &format!("{what}[0]"))?,
                optional_rational(lower, &format!("{what}[1]"))?,
                optional_rational(upper, &format!("{what}[2]"))?,
            )?;
        }
    }
    if let Some(constraints) = a.opt("add_constraints") {
        let field = a.field("add_constraints");
        let n = lp.variable_count();
        for (k, row) in array(constraints, &field)?.iter().enumerate() {
            let (entries, relation, rhs) = read_constraint(row, &format!("{field}[{k}]"), n)?;
            lp.add_constraint(entries, relation, rhs)?;
        }
    }
    Ok(lp)
}

/// Solves `lp` with the request's `float_guidance` and `max_pivots`, from its `basis` if it has
/// one.
pub(crate) fn solve_program(a: &Args, lp: &LinearProgram) -> Result<Json, ApiError> {
    let options = LpOptions::new()
        .with_float_guidance(a.bool_or("float_guidance", true)?)
        .with_max_pivots(a.opt_u32("max_pivots")?);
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
    Ok(obj([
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
            ]),
        ),
    ]))
}
