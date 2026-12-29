//! Typed access to the fields of a request object. Every field must be read: a field the
//! operation does not know (usually a typo) is an error rather than silently ignored.

use std::cell::Cell;
use std::fmt;

use chronograph_core::rdf::Graphs;

use crate::convert::{ApiError, dict, read_float, read_int, read_u128, type_name};
use crate::json::Json;

/// The name of an object in error messages, put into words only when one is reported (a stream
/// of commits holds many thousands of small objects).
pub(crate) enum What {
    /// The request itself or one of its fields.
    Text(String),
    /// Entry `.0` of `advance`'s `commits`.
    Commit(usize),
    /// Entry `.1` of the `edits` of the request, or of one of its `commits`.
    Edit(Option<usize>, usize),
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            What::Text(s) => f.write_str(s),
            What::Commit(i) => write!(f, "commits[{i}]"),
            What::Edit(None, i) => write!(f, "edits[{i}]"),
            What::Edit(Some(c), i) => write!(f, "commits[{c}].edits[{i}]"),
        }
    }
}

impl<S: Into<String>> From<S> for What {
    fn from(s: S) -> Self {
        What::Text(s.into())
    }
}

pub(crate) struct Args<'a> {
    what: What,
    entries: &'a [(String, Json)],
    /// Bit `i`: entry `i` was read. No operation knows as many fields as there are bits, so an
    /// object with more entries has an unknown one among those that have a bit.
    used: Cell<u128>,
}

fn mistyped(field: &str, expected: &str, got: &Json) -> ApiError {
    ApiError::request(format!(
        "{field} must be {expected}, not {}",
        type_name(got)
    ))
}

impl<'a> Args<'a> {
    /// The fields of `j`, which must be an object (or its `$map` escape, see [`dict`]); `what`
    /// names it in error messages.
    pub(crate) fn new(j: &'a Json, what: impl Into<What>) -> Result<Self, ApiError> {
        let what = what.into();
        match dict(j) {
            Some(entries) => Ok(Args {
                what,
                entries,
                used: Cell::new(0),
            }),
            None => Err(mistyped(&what.to_string(), "an object", j)),
        }
    }

    /// The name of the object in error messages.
    pub(crate) fn what(&self) -> &What {
        &self.what
    }

    /// The name of `key` in error messages.
    pub(crate) fn field(&self, key: &str) -> String {
        format!("{}.{key}", self.what)
    }

    /// The names of the fields.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        self.entries.iter().map(|(key, _)| key.as_str())
    }

    /// The value of `key` as it is, `None` if there is no such field.
    pub(crate) fn read(&self, key: &str) -> Option<&'a Json> {
        let i = self.entries.iter().position(|(k, _)| k == key)?;
        self.used
            .set(self.used.get() | 1u128.checked_shl(i as u32).unwrap_or(0));
        Some(&self.entries[i].1)
    }

    /// The value of `key`; an explicit `null` counts as absent.
    pub(crate) fn opt(&self, key: &str) -> Option<&'a Json> {
        self.read(key).filter(|value| !matches!(value, Json::Null))
    }

    pub(crate) fn req(&self, key: &str) -> Result<&'a Json, ApiError> {
        self.opt(key)
            .ok_or_else(|| ApiError::request(format!("missing field {}", self.field(key))))
    }

    pub(crate) fn str(&self, key: &str) -> Result<&'a str, ApiError> {
        match self.req(key)? {
            Json::Str(s) => Ok(s),
            other => Err(mistyped(&self.field(key), "a string", other)),
        }
    }

    pub(crate) fn opt_str(&self, key: &str) -> Result<Option<&'a str>, ApiError> {
        match self.opt(key) {
            None => Ok(None),
            Some(Json::Str(s)) => Ok(Some(s)),
            Some(other) => Err(mistyped(&self.field(key), "a string", other)),
        }
    }

    pub(crate) fn str_or(&self, key: &str, default: &'a str) -> Result<&'a str, ApiError> {
        Ok(self.opt_str(key)?.unwrap_or(default))
    }

    pub(crate) fn bool_or(&self, key: &str, default: bool) -> Result<bool, ApiError> {
        match self.opt(key) {
            None => Ok(default),
            Some(Json::Bool(b)) => Ok(*b),
            Some(other) => Err(mistyped(&self.field(key), "a boolean", other)),
        }
    }

    /// A Python `bool | None` argument whose default is not `None`: a missing field is
    /// `default`, while an explicit `null` is `None` (unlike every other field, where `null`
    /// counts as absent).
    pub(crate) fn nullable_bool(&self, key: &str, default: bool) -> Result<Option<bool>, ApiError> {
        match self.read(key) {
            None => Ok(Some(default)),
            Some(Json::Null) => Ok(None),
            Some(Json::Bool(b)) => Ok(Some(*b)),
            Some(other) => Err(mistyped(&self.field(key), "a boolean or null", other)),
        }
    }

    /// A string or `null`, `None` if there is no such field: for a name whose `null` means
    /// something else than its absence.
    pub(crate) fn nullable_str(&self, key: &str) -> Result<Option<Option<&'a str>>, ApiError> {
        match self.read(key) {
            None => Ok(None),
            Some(Json::Null) => Ok(Some(None)),
            Some(Json::Str(s)) => Ok(Some(Some(s))),
            Some(other) => Err(mistyped(&self.field(key), "a string or null", other)),
        }
    }

    /// A selection of the graphs of a dataset: the node ID of a named graph, `null` (or no such
    /// field) for the default graph, or an array of them for a union.
    pub(crate) fn graphs(&self, key: &str) -> Result<Graphs, ApiError> {
        Ok(self.opt_graphs(key)?.unwrap_or_default())
    }

    /// The same, `None` if there is no such field: where its absence means something else than
    /// `null`.
    pub(crate) fn opt_graphs(&self, key: &str) -> Result<Option<Graphs>, ApiError> {
        let name = |j: &'a Json| match j {
            Json::Null => Ok(None),
            Json::Str(s) => Ok(Some(s.as_str())),
            other => Err(mistyped(
                &self.field(key),
                "a string, null or an array of them",
                other,
            )),
        };
        let names = match self.read(key) {
            None => return Ok(None),
            Some(Json::Arr(items)) => items.iter().map(name).collect::<Result<_, _>>()?,
            Some(one) => vec![name(one)?],
        };
        Ok(Some(Graphs::union(names)?))
    }

    pub(crate) fn opt_f64(&self, key: &str) -> Result<Option<f64>, ApiError> {
        self.opt(key)
            .map(|j| read_float(j, &self.field(key)))
            .transpose()
    }

    pub(crate) fn f64_or(&self, key: &str, default: f64) -> Result<f64, ApiError> {
        Ok(self.opt_f64(key)?.unwrap_or(default))
    }

    pub(crate) fn f64(&self, key: &str) -> Result<f64, ApiError> {
        self.opt_f64(key)?
            .ok_or_else(|| ApiError::request(format!("missing field {}", self.field(key))))
    }

    fn opt_int<T: TryFrom<i128>>(&self, key: &str, range: &str) -> Result<Option<T>, ApiError> {
        let Some(j) = self.opt(key) else {
            return Ok(None);
        };
        let field = self.field(key);
        let i = read_int(j, &field)?;
        T::try_from(i)
            .map(Some)
            .map_err(|_| ApiError::request(format!("{field} must be {range}, not {i}")))
    }

    fn int<T: TryFrom<i128>>(&self, key: &str, range: &str) -> Result<T, ApiError> {
        self.opt_int(key, range)?
            .ok_or_else(|| ApiError::request(format!("missing field {}", self.field(key))))
    }

    pub(crate) fn u64(&self, key: &str) -> Result<u64, ApiError> {
        self.int(key, "an unsigned 64-bit integer")
    }

    pub(crate) fn opt_u64(&self, key: &str) -> Result<Option<u64>, ApiError> {
        self.opt_int(key, "an unsigned 64-bit integer")
    }

    pub(crate) fn i64(&self, key: &str) -> Result<i64, ApiError> {
        self.int(key, "a signed 64-bit integer")
    }

    pub(crate) fn opt_i64(&self, key: &str) -> Result<Option<i64>, ApiError> {
        self.opt_int(key, "a signed 64-bit integer")
    }

    pub(crate) fn usize(&self, key: &str) -> Result<usize, ApiError> {
        self.int(key, "a nonnegative integer")
    }

    pub(crate) fn opt_usize(&self, key: &str) -> Result<Option<usize>, ApiError> {
        self.opt_int(key, "a nonnegative integer")
    }

    pub(crate) fn usize_or(&self, key: &str, default: usize) -> Result<usize, ApiError> {
        Ok(self.opt_usize(key)?.unwrap_or(default))
    }

    pub(crate) fn u32_or(&self, key: &str, default: u32) -> Result<u32, ApiError> {
        Ok(self
            .opt_int(key, "a nonnegative 32-bit integer")?
            .unwrap_or(default))
    }

    pub(crate) fn opt_u32(&self, key: &str) -> Result<Option<u32>, ApiError> {
        self.opt_int(key, "a nonnegative 32-bit integer")
    }

    pub(crate) fn u64_or(&self, key: &str, default: u64) -> Result<u64, ApiError> {
        Ok(self.opt_u64(key)?.unwrap_or(default))
    }

    pub(crate) fn opt_u128(&self, key: &str) -> Result<Option<u128>, ApiError> {
        self.opt(key)
            .map(|j| read_u128(j, &self.field(key)))
            .transpose()
    }

    pub(crate) fn u128_or(&self, key: &str, default: u128) -> Result<u128, ApiError> {
        Ok(self.opt_u128(key)?.unwrap_or(default))
    }

    /// An array of strings (node IDs).
    pub(crate) fn opt_strings(&self, key: &str) -> Result<Option<Vec<&'a str>>, ApiError> {
        let Some(j) = self.opt(key) else {
            return Ok(None);
        };
        let field = self.field(key);
        match j {
            Json::Arr(items) => items
                .iter()
                .map(|x| match x {
                    Json::Str(s) => Ok(s.as_str()),
                    other => Err(mistyped(&format!("{field}[]"), "a string", other)),
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            other => Err(mistyped(&field, "an array of strings", other)),
        }
    }

    pub(crate) fn strings(&self, key: &str) -> Result<Vec<&'a str>, ApiError> {
        self.opt_strings(key)?
            .ok_or_else(|| ApiError::request(format!("missing field {}", self.field(key))))
    }

    /// An array of arrays of strings (groups of node IDs).
    pub(crate) fn opt_groups(&self, key: &str) -> Result<Option<Vec<Vec<&'a str>>>, ApiError> {
        let Some(j) = self.opt(key) else {
            return Ok(None);
        };
        let field = self.field(key);
        let bad = || ApiError::request(format!("{field} must be an array of arrays of strings"));
        let Json::Arr(groups) = j else {
            return Err(bad());
        };
        groups
            .iter()
            .map(|g| match g {
                Json::Arr(items) => items
                    .iter()
                    .map(|x| match x {
                        Json::Str(s) => Ok(s.as_str()),
                        _ => Err(bad()),
                    })
                    .collect::<Result<Vec<_>, _>>(),
                _ => Err(bad()),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// Node pairs: an array of two-string arrays.
    pub(crate) fn opt_pairs(&self, key: &str) -> Result<Option<Vec<(&'a str, &'a str)>>, ApiError> {
        let Some(groups) = self.opt_groups(key)? else {
            return Ok(None);
        };
        groups
            .into_iter()
            .map(|g| match g[..] {
                [u, v] => Ok((u, v)),
                _ => Err(ApiError::request(format!(
                    "{} must hold pairs of node IDs",
                    self.field(key)
                ))),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// An object mapping node IDs to numbers.
    pub(crate) fn opt_weights(&self, key: &str) -> Result<Option<Vec<(&'a str, f64)>>, ApiError> {
        let Some(j) = self.opt(key) else {
            return Ok(None);
        };
        let field = self.field(key);
        match dict(j) {
            Some(entries) => entries
                .iter()
                .map(|(k, v)| Ok((k.as_str(), read_float(v, &field)?)))
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            None => Err(mistyped(&field, "an object of numbers", j)),
        }
    }

    /// An object mapping node IDs to integers (required).
    pub(crate) fn integers(&self, key: &str) -> Result<Vec<(&'a str, i128)>, ApiError> {
        let j = self.req(key)?;
        let field = self.field(key);
        dict(j)
            .ok_or_else(|| mistyped(&field, "an object of integers", j))?
            .iter()
            .map(|(k, v)| Ok((k.as_str(), read_int(v, &format!("{field}.{k}"))?)))
            .collect()
    }

    /// Numbers of edges: an array of `[u, v, unsigned integer]`, empty if absent.
    pub(crate) fn edge_numbers(
        &self,
        key: &str,
    ) -> Result<Vec<(&'a str, &'a str, u128)>, ApiError> {
        let Some(j) = self.opt(key) else {
            return Ok(Vec::new());
        };
        let field = self.field(key);
        let bad = || ApiError::request(format!("{field} must be an array of [u, v, integer]"));
        let Json::Arr(items) = j else {
            return Err(bad());
        };
        items
            .iter()
            .enumerate()
            .map(|(i, item)| match item {
                Json::Arr(parts) => match &parts[..] {
                    [Json::Str(u), Json::Str(v), n] => Ok((
                        u.as_str(),
                        v.as_str(),
                        read_u128(n, &format!("{field}[{i}]"))?,
                    )),
                    _ => Err(bad()),
                },
                _ => Err(bad()),
            })
            .collect()
    }

    /// An object mapping node IDs to strings.
    pub(crate) fn opt_labels(
        &self,
        key: &str,
    ) -> Result<Option<Vec<(&'a str, &'a str)>>, ApiError> {
        let Some(j) = self.opt(key) else {
            return Ok(None);
        };
        let field = self.field(key);
        let Some(entries) = dict(j) else {
            return Err(mistyped(&field, "an object of strings", j));
        };
        entries
            .iter()
            .map(|(k, v)| match v {
                Json::Str(label) => Ok((k.as_str(), label.as_str())),
                other => Err(mistyped(&format!("{field}.{k}"), "a string", other)),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// An array of integers, each reduced to `0..n` (to 0 if `n` is 0).
    pub(crate) fn residues(&self, key: &str, n: usize) -> Result<Vec<usize>, ApiError> {
        let field = self.field(key);
        match self.req(key)? {
            Json::Arr(items) => items
                .iter()
                .map(|x| Ok(read_int(x, &field)?.rem_euclid(n.max(1) as i128) as usize))
                .collect(),
            other => Err(mistyped(&field, "an array of integers", other)),
        }
    }

    /// An array of nonnegative integers.
    pub(crate) fn usizes(&self, key: &str) -> Result<Vec<usize>, ApiError> {
        let field = self.field(key);
        match self.req(key)? {
            Json::Arr(items) => items
                .iter()
                .map(|x| {
                    let i = read_int(x, &field)?;
                    usize::try_from(i).map_err(|_| {
                        ApiError::request(format!("{field} must hold nonnegative integers"))
                    })
                })
                .collect(),
            other => Err(mistyped(&field, "an array of integers", other)),
        }
    }

    /// A matrix of numbers (an array of arrays).
    pub(crate) fn matrix(&self, key: &str) -> Result<Vec<Vec<f64>>, ApiError> {
        let field = self.field(key);
        let bad = || ApiError::request(format!("{field} must be an array of arrays of numbers"));
        let Json::Arr(rows) = self.req(key)? else {
            return Err(bad());
        };
        rows.iter()
            .map(|row| match row {
                Json::Arr(items) => items.iter().map(|x| read_float(x, &field)).collect(),
                _ => Err(bad()),
            })
            .collect()
    }

    /// A 2D point `[x, y]`.
    pub(crate) fn point_or(&self, key: &str, default: (f64, f64)) -> Result<(f64, f64), ApiError> {
        let Some(j) = self.opt(key) else {
            return Ok(default);
        };
        let field = self.field(key);
        match j {
            Json::Arr(items) if items.len() == 2 => Ok((
                read_float(&items[0], &field)?,
                read_float(&items[1], &field)?,
            )),
            other => Err(mistyped(&field, "an array [x, y]", other)),
        }
    }

    /// Fails on the first field nobody read.
    pub(crate) fn finish(&self) -> Result<(), ApiError> {
        match self.entries.get(self.used.get().trailing_ones() as usize) {
            Some((key, _)) => Err(ApiError::request(format!(
                "unknown field {}",
                self.field(key)
            ))),
            None => Ok(()),
        }
    }
}
