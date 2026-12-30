//! Conversions between the JSON protocol and core types: exact integers, attribute values,
//! change sets, errors and merge conflicts, and base64 for binary snapshots.
//!
//! JSON numbers lose precision in JavaScript beyond `±(2^53 - 1)`, and JSON has no NaN or
//! infinities, so the protocol adds three tagged forms, each an object with exactly one key:
//!
//! * `{"$int": "<decimal>"}`: an integer outside the safe range (always accepted on input);
//! * `{"$float": "NaN" | "inf" | "-inf" | "0x<16 hex digits>"}`: a non-finite float; the hex
//!   form carries exact IEEE 754 bits (output: NaNs with a nonstandard sign or payload, and the
//!   integral floats of change sets, conflicts, Datalog facts and standing queries, which
//!   JavaScript would otherwise read as integers; input: any float, which is how JavaScript sends
//!   `-0` or an integral value as a float);
//! * `{"$map": {...}}`: an attribute map whose only key is itself one of the three tag names.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::Arc;

use chronograph_core::{
    AttrTarget, Attrs, Conflict, Error, ErrorKind, GraphDiff, Resolution, Value,
};

use crate::args::Args;
use crate::exact::{rational_json, rationals};
use crate::json::{Json, obj};

/// Largest integer JavaScript represents exactly (`Number.MAX_SAFE_INTEGER`).
pub(crate) const MAX_SAFE: i128 = (1 << 53) - 1;

const TAGS: [&str; 3] = ["$int", "$float", "$map"];

/// An error reported to the caller: a class name (the Python exception names), the broad kind,
/// the message and structured details.
#[derive(Debug)]
pub(crate) struct ApiError {
    pub(crate) name: &'static str,
    pub(crate) kind: &'static str,
    pub(crate) message: String,
    pub(crate) details: Vec<(&'static str, Json)>,
}

impl ApiError {
    /// A malformed request: invalid JSON, a missing or mistyped field, an unknown operation.
    pub(crate) fn request(message: impl Into<String>) -> Self {
        ApiError {
            name: "RequestError",
            kind: "InvalidValue",
            message: message.into(),
            details: Vec::new(),
        }
    }

    pub(crate) fn with(mut self, key: &'static str, value: Json) -> Self {
        self.details.push((key, value));
        self
    }

    pub(crate) fn to_json(&self) -> Json {
        let mut entries = vec![
            ("name".to_string(), Json::Str(self.name.into())),
            ("kind".to_string(), Json::Str(self.kind.into())),
            ("message".to_string(), Json::Str(self.message.clone())),
        ];
        entries.extend(self.details.iter().map(|(k, v)| (k.to_string(), v.clone())));
        Json::Obj(entries)
    }
}

fn kind_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::NotFound => "NotFound",
        ErrorKind::Overflow => "Overflow",
        ErrorKind::Io => "Io",
        _ => "InvalidValue",
    }
}

fn pair(u: &str, v: &str) -> Json {
    Json::Arr(vec![Json::Str(u.into()), Json::Str(v.into())])
}

fn strings<S: AsRef<str>>(items: &[S]) -> Json {
    Json::Arr(items.iter().map(|s| Json::Str(s.as_ref().into())).collect())
}

fn target(t: &AttrTarget) -> (&'static str, Json) {
    match t {
        AttrTarget::Node(n) => ("node", Json::Str(n.clone())),
        AttrTarget::Edge(u, v) => ("edge", pair(u, v)),
        _ => ("target", Json::Str(format!("{t}"))),
    }
}

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        let message = e.to_string();
        let kind = kind_name(e.kind());
        let e = match e {
            Error::AtVersion { source, .. } => *source,
            e => e,
        };
        let (name, details): (&'static str, Vec<(&'static str, Json)>) = match &e {
            Error::NodeNotFound(n) => ("NodeNotFoundError", vec![("node", Json::Str(n.clone()))]),
            Error::EdgeNotFound(u, v) => ("EdgeNotFoundError", vec![("edge", pair(u, v))]),
            Error::EmptyNodeId => ("InvalidNodeIdError", vec![]),
            Error::NodeExists(n) => ("NodeExistsError", vec![("node", Json::Str(n.clone()))]),
            Error::EdgeExists(u, v) => ("EdgeExistsError", vec![("edge", pair(u, v))]),
            Error::DuplicateNode(n) => ("DuplicateNodeError", vec![("node", Json::Str(n.clone()))]),
            Error::DuplicateEdge(u, v) => ("DuplicateEdgeError", vec![("edge", pair(u, v))]),
            Error::UnrelatedLineage | Error::NotDescendant { .. } | Error::NotInHistory { .. } => {
                ("LineageError", vec![])
            }
            Error::SourceMissing(n) => ("SourceMissingError", vec![("node", Json::Str(n.clone()))]),
            Error::SinkMissing(n) => ("SinkMissingError", vec![("node", Json::Str(n.clone()))]),
            Error::SourceMismatch { .. } | Error::DirectionMismatch | Error::IndexMismatch(_) => {
                ("IndexMismatchError", vec![])
            }
            Error::ParallelEdgeExists { u, v, key } => (
                "ParallelEdgeExistsError",
                vec![("edge", pair(u, v)), ("key", Json::Str(key.clone()))],
            ),
            Error::ParallelEdgeNotFound { u, v, key } => (
                "ParallelEdgeNotFoundError",
                vec![("edge", pair(u, v)), ("key", Json::Str(key.clone()))],
            ),
            // The query operation replaces the byte offset with a UTF-16 offset.
            Error::QuerySyntax { position, .. } => (
                "QuerySyntaxError",
                vec![("position", Json::Int(*position as i128))],
            ),
            Error::RequiresUndirected
            | Error::RequiresDirected
            | Error::DirectednessMismatch
            | Error::RequiresSimpleGraph
            | Error::RequiresMultigraph => ("GraphKindError", vec![]),
            Error::NotAcyclic { cycle } => ("NotAcyclicError", vec![("cycle", strings(cycle))]),
            Error::NegativeCycle(cycle) => ("NegativeCycleError", vec![("cycle", strings(cycle))]),
            Error::InvalidFormat(_) => ("SnapshotFormatError", vec![]),
            Error::Overflow(_) | Error::CapacityExceeded => ("LimitExceededError", vec![]),
            Error::NotConnected(_) => ("NotConnectedError", vec![]),
            Error::NoConvergence(n) => (
                "ConvergenceError",
                vec![("iterations", Json::Int(i128::from(*n)))],
            ),
            Error::IntegerProgramUnfinished(so_far) => {
                let (best, x) = match &so_far.best {
                    Some((objective, x)) => (rational_json(objective), rationals(x)),
                    None => (Json::Null, Json::Null),
                };
                let bound = so_far.bound.as_ref().map_or(Json::Null, rational_json);
                (
                    "ConvergenceError",
                    vec![
                        ("iterations", uint(u128::from(so_far.limit))),
                        ("best_objective", best),
                        ("best_x", x),
                        ("bound", bound),
                    ],
                )
            }
            Error::AttributeNotFound { target: t, key } => (
                "AttributeNotFoundError",
                vec![target(t), ("key", Json::Str(key.clone()))],
            ),
            Error::DuplicateAttribute { target: t, key } => (
                "DuplicateAttributeError",
                vec![target(t), ("key", Json::Str(key.clone()))],
            ),
            Error::MergeConflict(conflicts) => (
                "MergeConflictError",
                vec![("conflicts", conflicts_json(conflicts))],
            ),
            Error::ReplayConflict { version, conflicts } => (
                "ReplayConflictError",
                vec![
                    ("version", Json::Str(version.clone())),
                    ("conflicts", conflicts_json(conflicts)),
                ],
            ),
            Error::TimeOrder {
                version,
                timestamp,
                parent,
            } => (
                "TimeOrderError",
                vec![
                    ("version", version.clone().map_or(Json::Null, Json::Str)),
                    ("timestamp", Json::Int(i128::from(*timestamp))),
                    ("parent_time", Json::Int(i128::from(*parent))),
                ],
            ),
            other => (
                match other.kind() {
                    ErrorKind::NotFound => "NotFoundError",
                    ErrorKind::Overflow => "LimitExceededError",
                    ErrorKind::Io => "RepositoryError",
                    _ => "InvalidValueError",
                },
                vec![],
            ),
        };
        ApiError {
            name,
            kind,
            message,
            details,
        }
    }
}

fn opt_weight(w: Option<u64>) -> Json {
    w.map_or(Json::Null, |w| uint(u128::from(w)))
}

fn opt_value(v: &Option<Value>) -> Json {
    v.as_ref().map_or(Json::Null, typed_value_json)
}

fn element(u: &str, v: &Option<String>) -> (&'static str, Json) {
    match v {
        Some(v) => ("edge", pair(u, v)),
        None => ("node", Json::Str(u.into())),
    }
}

fn conflicts_json(conflicts: &[Conflict]) -> Json {
    Json::Arr(conflicts.iter().map(conflict_json).collect())
}

/// One merge conflict, with the same kind names as the Python bindings.
fn conflict_json(c: &Conflict) -> Json {
    let message = ("message", Json::Str(c.to_string()));
    match c {
        Conflict::Edge {
            u,
            v,
            base,
            ours,
            theirs,
        } => obj([
            ("kind", Json::Str("edge".into())),
            ("edge", pair(u, v)),
            ("base", opt_weight(*base)),
            ("ours", opt_weight(*ours)),
            ("theirs", opt_weight(*theirs)),
            message,
        ]),
        Conflict::NodeInUse { node, edges } => obj([
            ("kind", Json::Str("node_in_use".into())),
            ("node", Json::Str(node.clone())),
            (
                "edges",
                Json::Arr(edges.iter().map(|(u, v)| pair(u, v)).collect()),
            ),
            message,
        ]),
        Conflict::MissingEndpoint { u, v, node } => obj([
            ("kind", Json::Str("missing_endpoint".into())),
            ("edge", pair(u, v)),
            ("node", Json::Str(node.clone())),
            message,
        ]),
        Conflict::Attribute {
            u,
            v,
            key,
            base,
            ours,
            theirs,
        } => obj([
            ("kind", Json::Str("attribute".into())),
            element(u, v),
            ("key", Json::Str(key.clone())),
            ("base", opt_value(base)),
            ("ours", opt_value(ours)),
            ("theirs", opt_value(theirs)),
            message,
        ]),
        Conflict::MissingAttributeTarget { u, v, key } => obj([
            ("kind", Json::Str("missing_attribute_target".into())),
            element(u, v),
            ("key", Json::Str(key.clone())),
            message,
        ]),
        Conflict::AttributesInUse { u, v, keys } => obj([
            ("kind", Json::Str("attributes_in_use".into())),
            element(u, v),
            ("keys", strings(keys)),
            message,
        ]),
        _ => obj([("kind", Json::Str("other".into())), message]),
    }
}

/// What tells a conflict from the others: these fields of [`conflict_json`], as text.
fn conflict_name(of: &Json) -> String {
    let entries = dict(of).expect("a conflict is an object");
    let fields = ["kind", "edge", "node", "key"].map(|key| {
        let found = entries.iter().find(|(k, _)| k == key);
        found.map_or(Json::Null, |(_, value)| value.clone())
    });
    Json::Arr(fields.into()).to_text()
}

/// Decisions about conflicts, by what each conflict is about.
pub(crate) struct Decisions(HashMap<String, Resolution>);

impl Decisions {
    /// Reads a list of conflicts as an error has listed them, each one with `take` (`"ours"` or
    /// `"theirs"`) or `value` (a weight or the value of an attribute; `null` removes it).
    pub(crate) fn read(items: &[Json]) -> Result<Decisions, ApiError> {
        let mut out = HashMap::new();
        for (i, item) in items.iter().enumerate() {
            let what = format!("resolve[{i}]");
            let a = Args::new(item, &what)?;
            let kind = a.str("kind")?;
            let edge = || {
                if a.strings("edge")?.len() != 2 {
                    return Err(ApiError::request(format!(
                        "{what}.edge must hold two node IDs"
                    )));
                }
                Ok(())
            };
            match kind {
                "edge" => edge()?,
                "node_in_use" => {
                    a.str("node")?;
                    a.opt_pairs("edges")?;
                }
                "missing_endpoint" => {
                    a.str("node")?;
                    edge()?;
                }
                "attribute" | "missing_attribute_target" | "attributes_in_use" => {
                    if a.read("node").is_some() {
                        a.str("node")?;
                    } else {
                        edge()?;
                    }
                    if kind == "attributes_in_use" {
                        a.opt_strings("keys")?;
                    } else {
                        a.str("key")?;
                    }
                }
                _ => {
                    return Err(ApiError::request(format!(
                        "{what}: unknown conflict kind {kind:?}"
                    )));
                }
            }
            a.opt_str("message")?;
            let settle = |value: &Json, field: &str| match kind {
                "edge" => Ok(Resolution::Weight(match value {
                    Json::Null => None,
                    _ => Some(weight(value, field)?),
                })),
                "attribute" => Ok(Resolution::Value(opt_value_in(value, field)?)),
                _ => Err(ApiError::request(format!("{field} cannot settle {kind}"))),
            };
            if matches!(kind, "edge" | "attribute") {
                for field in ["base", "ours", "theirs"] {
                    if let Some(value) = a.opt(field) {
                        settle(value, &a.field(field))?;
                    }
                }
            }
            let resolution = match (a.read("take"), a.read("value")) {
                (Some(Json::Str(side)), None) if side == "ours" => Resolution::Ours,
                (Some(Json::Str(side)), None) if side == "theirs" => Resolution::Theirs,
                (None, Some(value)) => settle(value, &a.field("value"))?,
                _ => {
                    return Err(ApiError::request(format!(
                        "{what} needs \"take\" (\"ours\" or \"theirs\") or \"value\""
                    )));
                }
            };
            a.finish()?;
            if out.insert(conflict_name(item), resolution).is_some() {
                return Err(ApiError::request(format!(
                    "{what} decides about a conflict of an earlier entry"
                )));
            }
        }
        Ok(Decisions(out))
    }

    pub(crate) fn about(&self, conflict: &Conflict) -> Resolution {
        let found = self.0.get(&conflict_name(&conflict_json(conflict)));
        found.cloned().unwrap_or(Resolution::Unresolved)
    }
}

/// An integer: a JSON number inside the safe range, `{"$int": "<decimal>"}` outside it.
pub(crate) fn int(x: i128) -> Json {
    if (-MAX_SAFE..=MAX_SAFE).contains(&x) {
        Json::Int(x)
    } else {
        obj([("$int", Json::Str(x.to_string()))])
    }
}

/// An unsigned integer (counts, weights and `u128` distances), tagged outside the safe range.
pub(crate) fn uint(x: u128) -> Json {
    match i128::try_from(x) {
        Ok(i) => int(i),
        Err(_) => obj([("$int", Json::Str(x.to_string()))]),
    }
}

/// A float: a JSON number if finite, the `$float` tag otherwise.
pub(crate) fn float(x: f64) -> Json {
    if x.is_finite() {
        return Json::Float(x);
    }
    let tag = if x == f64::INFINITY {
        "inf".to_string()
    } else if x == f64::NEG_INFINITY {
        "-inf".to_string()
    } else if x.to_bits() == f64::NAN.to_bits() {
        "NaN".to_string()
    } else {
        format!("0x{:016x}", x.to_bits())
    };
    obj([("$float", Json::Str(tag))])
}

/// The single tag key of a one-entry object, if any.
pub(crate) fn tag(entries: &[(String, Json)]) -> Option<(&str, &Json)> {
    match entries {
        [(key, value)] if TAGS.contains(&key.as_str()) => Some((key.as_str(), value)),
        _ => None,
    }
}

/// What `j` is, for error messages: the tagged numbers are the numbers that they stand for.
pub(crate) fn type_name(j: &Json) -> &'static str {
    let Json::Obj(entries) = j else {
        return j.type_name();
    };
    match tag(entries) {
        Some(("$int", _)) => "an integer",
        Some(("$float", _)) => "a number",
        Some((_, held)) if !matches!(held, Json::Obj(_)) => "a $map without an object",
        _ => "an object",
    }
}

/// The digits of the `$int` tag, a canonical decimal integer of any size; `None` when `j` is
/// something else.
pub(crate) fn int_tag<'a>(j: &'a Json, what: &str) -> Result<Option<&'a str>, ApiError> {
    let Json::Obj(entries) = j else {
        return Ok(None);
    };
    match tag(entries) {
        Some(("$int", Json::Str(digits))) if is_decimal(digits) => Ok(Some(digits)),
        Some(("$int", Json::Str(digits))) => Err(ApiError::request(format!(
            "{what}: invalid $int {digits:?}"
        ))),
        Some(("$int", held)) => Err(ApiError::request(format!(
            "{what}: $int must hold a string, not {}",
            type_name(held)
        ))),
        _ => Ok(None),
    }
}

/// Reads an integer: a JSON integer or the `$int` tag. Floats, even integral ones, and other
/// types are rejected so that `3.5` or `true` never becomes a weight.
pub(crate) fn read_int(j: &Json, what: &str) -> Result<i128, ApiError> {
    match j {
        Json::Int(i) => Ok(*i),
        other => match int_tag(other, what)? {
            Some(digits) => digits.parse().map_err(|_| {
                ApiError::request(format!("{what}: integer {digits} is out of range"))
            }),
            None => Err(ApiError::request(format!(
                "{what} must be an integer, not {}",
                type_name(other)
            ))),
        },
    }
}

/// Whether `s` is a canonical decimal integer: optional `-`, no leading zeros, no `-0`.
fn is_decimal(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'))
        && s != "-0"
}

/// Reads an unsigned 128-bit integer (a distance bound): a JSON integer or the `$int` tag. Tags
/// are parsed directly as `u128`, so values above `i128::MAX` are accepted too.
pub(crate) fn read_u128(j: &Json, what: &str) -> Result<u128, ApiError> {
    let out_of_range = |value: &dyn std::fmt::Display| {
        ApiError::request(format!(
            "{what} must be an unsigned 128-bit integer, not {value}"
        ))
    };
    if let Some(digits) = int_tag(j, what)? {
        return digits.parse::<u128>().map_err(|_| out_of_range(&digits));
    }
    let i = read_int(j, what)?;
    u128::try_from(i).map_err(|_| out_of_range(&i))
}

/// Reads a float: any JSON number or the `$float` tag (integers, including `$int` tags of any
/// size, convert to the nearest float).
pub(crate) fn read_float(j: &Json, what: &str) -> Result<f64, ApiError> {
    // JavaScript sends integral numbers beyond 2^53 as their exact integers, which can exceed the
    // i128 range of integer fields (1e300 is an integral double).
    if let Some(digits) = int_tag(j, what)? {
        return digits
            .parse::<f64>()
            .ok()
            .filter(|x| x.is_finite())
            .ok_or_else(|| ApiError::request(format!("{what}: integer {digits} is out of range")));
    }
    match j {
        Json::Float(x) => Ok(*x),
        Json::Int(i) => Ok(*i as f64),
        Json::Obj(entries) => match tag(entries) {
            Some(("$float", Json::Str(s))) => parse_special_float(s)
                .ok_or_else(|| ApiError::request(format!("{what}: invalid $float {s:?}"))),
            _ => Err(ApiError::request(format!(
                "{what} must be a number, not an object"
            ))),
        },
        other => Err(ApiError::request(format!(
            "{what} must be a number, not {}",
            other.type_name()
        ))),
    }
}

fn parse_special_float(s: &str) -> Option<f64> {
    match s {
        "NaN" => Some(f64::NAN),
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        _ => {
            // Exact IEEE 754 bits: needed for NaN payloads, and lets JavaScript send `-0` or
            // an integral value as a float (its numbers would otherwise arrive as integers).
            let hex = s.strip_prefix("0x")?;
            if hex.len() != 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            Some(f64::from_bits(u64::from_str_radix(hex, 16).ok()?))
        }
    }
}

/// An attribute value as JSON (see the module documentation for the tagged forms).
pub(crate) fn value_json(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(i) => int(i128::from(*i)),
        Value::Float(x) => float(*x),
        Value::Str(s) => Json::Str(s.to_string()),
        Value::List(items) => Json::Arr(items.iter().map(value_json).collect()),
        Value::Map(map) => map_json(map, value_json),
    }
}

/// An attribute value as JSON that keeps its type through JavaScript: like [`value_json`], but
/// integral floats, which `JSON.parse` would turn into integers, are `$float` tags. Change sets,
/// conflicts, Datalog facts and the rows of standing queries use it, so that their values can be
/// sent back (replayed, looked up, explained) unchanged and `1` and `1.0` stay apart.
pub(crate) fn typed_value_json(v: &Value) -> Json {
    match v {
        Value::Float(x) if x.is_finite() && x.fract() == 0.0 => {
            obj([("$float", Json::Str(format!("0x{:016x}", x.to_bits())))])
        }
        Value::List(items) => Json::Arr(items.iter().map(typed_value_json).collect()),
        Value::Map(map) => map_json(map, typed_value_json),
        other => value_json(other),
    }
}

/// How values are written: [`value_json`] or [`typed_value_json`].
pub(crate) type WriteValue = fn(&Value) -> Json;

/// An attribute map as a JSON object, escaped with `$map` when its only key is a tag name.
pub(crate) fn map_json(map: &Attrs, write: WriteValue) -> Json {
    escaped(map.iter().map(|(k, v)| (k.to_string(), write(v))).collect())
}

/// An object whose keys are the caller's, escaped with `$map` when its only key is a tag name.
pub(crate) fn escaped(entries: Vec<(String, Json)>) -> Json {
    if tag(&entries).is_some() {
        obj([("$map", Json::Obj(entries))])
    } else {
        Json::Obj(entries)
    }
}

/// Reads an attribute value. JSON `null` is `Value::Null`, which the core accepts only inside
/// lists and maps; integers must fit an `i64`.
pub(crate) fn read_value(j: &Json, what: &str) -> Result<Value, ApiError> {
    Ok(match j {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Int(_) => Value::Int(read_i64(j, what)?),
        Json::Float(x) => Value::Float(*x),
        Json::Str(s) => Value::from(s.as_str()),
        Json::Arr(items) => Value::List(
            items
                .iter()
                .map(|x| read_value(x, what))
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        ),
        Json::Obj(entries) => match tag(entries) {
            Some(("$int", _)) => Value::Int(read_i64(j, what)?),
            Some(("$float", _)) => Value::Float(read_float(j, what)?),
            Some((_, Json::Obj(inner))) => Value::Map(Arc::new(read_map(inner, what)?)),
            Some(_) => {
                return Err(ApiError::request(format!(
                    "{what}: $map must hold an object"
                )));
            }
            None => Value::Map(Arc::new(read_map(entries, what)?)),
        },
        Json::Written(_) => unreachable!("only a response has one"),
    })
}

fn read_i64(j: &Json, what: &str) -> Result<i64, ApiError> {
    let i = read_int(j, what)?;
    i64::try_from(i).map_err(|_| {
        ApiError::request(format!(
            "{what}: integer {i} is outside the 64-bit attribute range"
        ))
    })
}

fn read_map(entries: &[(String, Json)], what: &str) -> Result<Attrs, ApiError> {
    entries
        .iter()
        .map(|(k, v)| Ok((Arc::from(k.as_str()), read_value(v, what)?)))
        .collect()
}

/// Reads an attribute object (`{"key": value, ...}`, tags allowed in the values) as pairs.
pub(crate) fn read_attrs(j: &Json, what: &str) -> Result<Vec<(String, Value)>, ApiError> {
    match dict(j) {
        Some(entries) => entries
            .iter()
            .map(|(k, v)| Ok((k.clone(), read_value(v, what)?)))
            .collect(),
        None => Err(ApiError::request(format!(
            "{what} must be an object, not {}",
            type_name(j)
        ))),
    }
}

/// The entries of an object in a dictionary position (attributes, query parameters, maps keyed
/// by node IDs, argument objects, a request and its edits): the object itself, or the object
/// inside its `{"$map": {...}}` escape. `None` for everything else, also for a tagged number: `3n`
/// is no more a dictionary than `3`. Senders escape a dictionary whose only key is a tag name (the
/// JavaScript wrapper escapes every such object), exactly as for nested maps.
pub(crate) fn dict(j: &Json) -> Option<&[(String, Json)]> {
    let Json::Obj(entries) = j else {
        return None;
    };
    match tag(entries) {
        None => Some(entries),
        Some(("$map", Json::Obj(inner))) => Some(inner),
        Some(_) => None,
    }
}

/// The JSON that `j` stands for, without the tags, to be written into a document that others read (a
/// context of JSON-LD). Integers keep all their digits; JSON has nothing for NaN and the infinities.
pub(crate) fn plain_json(j: &Json, what: &str) -> Result<Json, ApiError> {
    if let Some(entries) = dict(j) {
        let plain = entries
            .iter()
            .map(|(k, v)| Ok((k.clone(), plain_json(v, what)?)))
            .collect::<Result<_, ApiError>>()?;
        return Ok(Json::Obj(plain));
    }
    match j {
        Json::Arr(items) => items
            .iter()
            .map(|x| plain_json(x, what))
            .collect::<Result<_, _>>()
            .map(Json::Arr),
        Json::Obj(entries) => match tag(entries) {
            Some(("$int", Json::Str(digits))) if is_decimal(digits) => {
                Ok(Json::Written(digits.clone()))
            }
            Some(("$int", _)) => read_int(j, what).map(Json::Int),
            Some(("$float", _)) => match read_float(j, what)? {
                x if x.is_finite() => Ok(Json::Float(x)),
                x => Err(ApiError::request(format!(
                    "{what}: {x} is no number of JSON"
                ))),
            },
            _ => Err(ApiError::request(format!(
                "{what}: $map must hold an object"
            ))),
        },
        other => Ok(other.clone()),
    }
}

fn opt_value_in(j: &Json, what: &str) -> Result<Option<Value>, ApiError> {
    match j {
        Json::Null => Ok(None),
        other => read_value(other, what).map(Some),
    }
}

/// A change set as JSON: arrays of tuples, `null` for "absent" or "not set".
pub(crate) fn diff_json(d: &GraphDiff) -> Json {
    let nodes = |xs: &[Arc<str>]| strings(xs);
    let edges = |xs: &[(Arc<str>, Arc<str>, u64)]| {
        Json::Arr(
            xs.iter()
                .map(|(u, v, w)| {
                    Json::Arr(vec![
                        Json::Str(u.to_string()),
                        Json::Str(v.to_string()),
                        uint(u128::from(*w)),
                    ])
                })
                .collect(),
        )
    };
    obj([
        ("added_nodes", nodes(&d.added_nodes)),
        ("removed_nodes", nodes(&d.removed_nodes)),
        ("added_edges", edges(&d.added_edges)),
        ("removed_edges", edges(&d.removed_edges)),
        (
            "weight_changes",
            Json::Arr(
                d.weight_changes
                    .iter()
                    .map(|(u, v, a, b)| {
                        Json::Arr(vec![
                            Json::Str(u.to_string()),
                            Json::Str(v.to_string()),
                            uint(u128::from(*a)),
                            uint(u128::from(*b)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "node_attr_changes",
            Json::Arr(
                d.node_attr_changes
                    .iter()
                    .map(|(n, k, a, b)| {
                        Json::Arr(vec![
                            Json::Str(n.to_string()),
                            Json::Str(k.to_string()),
                            opt_value(a),
                            opt_value(b),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "edge_attr_changes",
            Json::Arr(
                d.edge_attr_changes
                    .iter()
                    .map(|(u, v, k, a, b)| {
                        Json::Arr(vec![
                            Json::Str(u.to_string()),
                            Json::Str(v.to_string()),
                            Json::Str(k.to_string()),
                            opt_value(a),
                            opt_value(b),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

fn tuple<'a>(j: &'a Json, len: usize, what: &str) -> Result<&'a [Json], ApiError> {
    match j {
        Json::Arr(items) if items.len() == len => Ok(items),
        _ => Err(ApiError::request(format!(
            "{what}: every entry must be an array of {len} items"
        ))),
    }
}

fn id(j: &Json, what: &str) -> Result<Arc<str>, ApiError> {
    match j {
        Json::Str(s) => Ok(Arc::from(s.as_str())),
        other => Err(ApiError::request(format!(
            "{what}: node IDs must be strings, not {}",
            type_name(other)
        ))),
    }
}

fn weight(j: &Json, what: &str) -> Result<u64, ApiError> {
    let w = read_int(j, what)?;
    u64::try_from(w).map_err(|_| {
        ApiError::request(format!(
            "{what}: weight {w} is not an unsigned 64-bit integer"
        ))
    })
}

/// Reads a change set written by [`diff_json`]. Missing lists are empty; unknown keys are
/// rejected.
pub(crate) fn read_diff(j: &Json) -> Result<GraphDiff, ApiError> {
    let Some(entries) = dict(j) else {
        return Err(ApiError::request(format!(
            "diff must be an object, not {}",
            type_name(j)
        )));
    };
    let mut d = GraphDiff::default();
    let list = |key: &str, items: &Json| -> Result<Vec<Json>, ApiError> {
        match items {
            Json::Arr(xs) => Ok(xs.clone()),
            _ => Err(ApiError::request(format!("diff.{key} must be an array"))),
        }
    };
    for (key, items) in entries {
        let what = format!("diff.{key}");
        let items = list(key, items)?;
        match key.as_str() {
            "added_nodes" | "removed_nodes" => {
                let ids = items
                    .iter()
                    .map(|x| id(x, &what))
                    .collect::<Result<Vec<_>, _>>()?;
                if key == "added_nodes" {
                    d.added_nodes = ids;
                } else {
                    d.removed_nodes = ids;
                }
            }
            "added_edges" | "removed_edges" => {
                let edges = items
                    .iter()
                    .map(|x| {
                        let t = tuple(x, 3, &what)?;
                        Ok((id(&t[0], &what)?, id(&t[1], &what)?, weight(&t[2], &what)?))
                    })
                    .collect::<Result<Vec<_>, ApiError>>()?;
                if key == "added_edges" {
                    d.added_edges = edges;
                } else {
                    d.removed_edges = edges;
                }
            }
            "weight_changes" => {
                d.weight_changes = items
                    .iter()
                    .map(|x| {
                        let t = tuple(x, 4, &what)?;
                        Ok((
                            id(&t[0], &what)?,
                            id(&t[1], &what)?,
                            weight(&t[2], &what)?,
                            weight(&t[3], &what)?,
                        ))
                    })
                    .collect::<Result<Vec<_>, ApiError>>()?;
            }
            "node_attr_changes" => {
                d.node_attr_changes = items
                    .iter()
                    .map(|x| {
                        let t = tuple(x, 4, &what)?;
                        Ok((
                            id(&t[0], &what)?,
                            id(&t[1], &what)?,
                            opt_value_in(&t[2], &what)?,
                            opt_value_in(&t[3], &what)?,
                        ))
                    })
                    .collect::<Result<Vec<_>, ApiError>>()?;
            }
            "edge_attr_changes" => {
                d.edge_attr_changes = items
                    .iter()
                    .map(|x| {
                        let t = tuple(x, 5, &what)?;
                        Ok((
                            id(&t[0], &what)?,
                            id(&t[1], &what)?,
                            id(&t[2], &what)?,
                            opt_value_in(&t[3], &what)?,
                            opt_value_in(&t[4], &what)?,
                        ))
                    })
                    .collect::<Result<Vec<_>, ApiError>>()?;
            }
            other => {
                return Err(ApiError::request(format!("diff: unknown key {other:?}")));
            }
        }
    }
    Ok(d)
}

/// Query parameters: an object of attribute values.
pub(crate) fn read_params(j: &Json) -> Result<BTreeMap<String, Value>, ApiError> {
    Ok(read_attrs(j, "params")?.into_iter().collect())
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (RFC 4648).
pub(crate) fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(B64[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Strict base64 decoding: standard alphabet, padding required, no whitespace, and unused
/// trailing bits must be zero (so every byte string has exactly one encoding).
pub(crate) fn base64_decode(text: &str) -> Result<Vec<u8>, ApiError> {
    let bad = || ApiError::request("invalid base64 data");
    let s = text.as_bytes();
    if !s.len().is_multiple_of(4) {
        return Err(bad());
    }
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    for (index, quad) in s.chunks(4).enumerate() {
        let last = index + 1 == s.len() / 4;
        let pad = quad.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return Err(bad());
        }
        let mut n = 0u32;
        for &c in &quad[..4 - pad] {
            let v = B64.iter().position(|&x| x == c).ok_or_else(bad)?;
            n = (n << 6) | v as u32;
        }
        n <<= 6 * pad as u32;
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        let keep = 3 - pad;
        if bytes[keep..].iter().any(|&b| b != 0) {
            return Err(bad());
        }
        out.extend_from_slice(&bytes[..keep]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    fn round_trip(v: Value) {
        let text = value_json(&v).to_text();
        let back = read_value(&parse(&text).unwrap(), "v").unwrap();
        assert_eq!(back, v, "{text}");
    }

    #[test]
    fn values_round_trip_exactly() {
        round_trip(Value::Int(i64::MAX));
        round_trip(Value::Int(i64::MIN));
        round_trip(Value::Int(9007199254740991));
        round_trip(Value::Int(-9007199254740992));
        round_trip(Value::Float(1.0));
        round_trip(Value::Float(-0.0));
        round_trip(Value::Float(f64::NAN));
        round_trip(Value::Float(f64::from_bits(0x7ff8_0000_0000_0001)));
        round_trip(Value::Float(-f64::NAN));
        round_trip(Value::Float(f64::INFINITY));
        round_trip(Value::Float(f64::NEG_INFINITY));
        round_trip(Value::from("$int"));
        let mut tagged = Attrs::new();
        tagged.insert("$map".into(), Value::Int(1));
        let mut nested = Attrs::new();
        nested.insert("$int".into(), Value::Map(Arc::new(tagged)));
        round_trip(Value::Map(Arc::new(nested.clone())));
        nested.insert("other".into(), Value::Null);
        round_trip(Value::List(
            vec![Value::Map(Arc::new(nested)), Value::Null].into(),
        ));
    }

    #[test]
    fn integers_are_tagged_outside_the_safe_range() {
        assert_eq!(int(MAX_SAFE).to_text(), "9007199254740991");
        assert_eq!(
            int(MAX_SAFE + 1).to_text(),
            r#"{"$int":"9007199254740992"}"#
        );
        assert_eq!(
            int(-MAX_SAFE - 1).to_text(),
            r#"{"$int":"-9007199254740992"}"#
        );
        assert_eq!(
            uint(u128::MAX).to_text(),
            format!(r#"{{"$int":"{}"}}"#, u128::MAX)
        );
        let j = parse(r#"{"$int":"18446744073709551615"}"#).unwrap();
        assert_eq!(read_int(&j, "w").unwrap(), i128::from(u64::MAX));
        for bad in [
            r#"{"$int":"01"}"#,
            r#"{"$int":"-0"}"#,
            r#"{"$int":"1.5"}"#,
            r#"{"$int":1}"#,
            "1.0",
            "true",
            r#""5""#,
        ] {
            assert!(read_int(&parse(bad).unwrap(), "w").is_err(), "{bad}");
        }
        assert!(read_value(&parse("9223372036854775808").unwrap(), "v").is_err());
        let negative_zero =
            read_value(&parse(r#"{"$float":"0x8000000000000000"}"#).unwrap(), "x").unwrap();
        assert_eq!(negative_zero, Value::Float(-0.0));
        assert_eq!(
            read_value(&parse(r#"{"$float":"0x3ff0000000000000"}"#).unwrap(), "x").unwrap(),
            Value::Float(1.0)
        );
        for bad in [
            r#"{"$float":"0x1"}"#,
            r#"{"$float":"1.5"}"#,
            r#"{"$float":1}"#,
            r#"{"$float":"nan"}"#,
        ] {
            assert!(read_float(&parse(bad).unwrap(), "x").is_err(), "{bad}");
        }
    }

    #[test]
    fn float_fields_accept_integers_of_any_size() {
        // JavaScript sends the integral double 1e300 as the exact integer it holds.
        let digits = format!("{:.0}", 1e300_f64);
        let j = parse(&format!(r#"{{"$int":"{digits}"}}"#)).unwrap();
        assert_eq!(read_float(&j, "x").unwrap(), 1e300);
        let negative = parse(&format!(r#"{{"$int":"-{digits}"}}"#)).unwrap();
        assert_eq!(read_float(&negative, "x").unwrap(), -1e300);
        let e = read_int(&j, "w").unwrap_err();
        assert!(e.message.contains("out of range"), "{}", e.message);
        let huge = parse(&format!(r#"{{"$int":"1{}"}}"#, "0".repeat(400))).unwrap();
        assert!(read_float(&huge, "x").is_err(), "beyond the float range");
        assert!(read_float(&parse(r#"{"$int":"01"}"#).unwrap(), "x").is_err());
    }

    #[test]
    fn base64_matches_rfc_4648_and_is_strict() {
        for (raw, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(raw.as_bytes()), enc);
            assert_eq!(base64_decode(enc).unwrap(), raw.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(base64_decode(&base64_encode(&all)).unwrap(), all);
        for bad in [
            "Zg=", "Zh==", "Zm9=", "Z===", "Zg==Zg==", "Zm9v\n", "Zm-v", "====",
        ] {
            assert!(base64_decode(bad).is_err(), "{bad:?}");
        }
    }
}
