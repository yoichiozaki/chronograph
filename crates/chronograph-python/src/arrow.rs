//! Arrow tables, for `chronograph.from_arrow` and `chronograph.to_arrow`.
//!
//! `chronograph._arrow` takes the columns of a table apart with PyArrow and hands over the memory of
//! their buffers, which is copied here through the buffer protocol ([`Column`]). On the way back it
//! makes columns of the buffers that are built here ([`Array`]). No cell becomes a Python object, and
//! once the copies are made, the rest runs with the interpreter detached.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, OnceLock};

use chronograph_core as core;
use core::{Attrs, Value};
use pyo3::buffer::PyBuffer;
use pyo3::prelude::*;
use pyo3::types::PyBytes;

use crate::cancel::Compute;
use crate::{PyGraph, PySnapshot, Weight, cannot_pickle, exc, quoted, to_py_err};

fn malformed(what: &str) -> PyErr {
    exc::InvalidValueError::new_err((format!("malformed Arrow data: {what}"),))
}

// --- reading ----------------------------------------------------------------------------------

/// A bitmap that starts at bit `first` of `bytes`.
struct Bits {
    bytes: Vec<u8>,
    first: usize,
}

impl Bits {
    /// A bitmap of `len` bits.
    fn new(bytes: Vec<u8>, first: usize, len: usize) -> PyResult<Bits> {
        match first.checked_add(len) {
            Some(end) if end.div_ceil(8) <= bytes.len() => Ok(Bits { bytes, first }),
            _ => Err(malformed("a bitmap is too short")),
        }
    }

    fn get(&self, i: usize) -> bool {
        let at = self.first + i;
        (self.bytes[at / 8] >> (at % 8)) & 1 == 1
    }
}

/// The strings of a column, one after the other.
struct Strings {
    text: String,
    /// A 0 and then the end of every string.
    ends: Vec<usize>,
    /// The rows (ascending) whose bytes are not UTF-8.
    invalid: Vec<usize>,
}

impl Strings {
    /// The strings that `offsets`, one more than there are rows, cut out of `data`, which begins at
    /// the first of them. The bytes of a row without a value can be anything.
    fn new(data: Vec<u8>, offsets: Vec<usize>, valid: Option<&Bits>) -> PyResult<Strings> {
        let start = offsets[0];
        let ends: Vec<usize> = offsets.iter().map(|o| o.wrapping_sub(start)).collect();
        if ends.windows(2).any(|w| w[0] > w[1]) || ends[ends.len() - 1] > data.len() {
            return Err(malformed("the offsets of a string column"));
        }
        let data = match String::from_utf8(data) {
            Ok(text) if ends.iter().all(|&e| text.is_char_boundary(e)) => {
                return Ok(Strings {
                    text,
                    ends,
                    invalid: Vec::new(),
                });
            }
            Ok(text) => text.into_bytes(),
            Err(e) => e.into_bytes(),
        };
        let (mut text, mut invalid, mut clean) = (String::new(), Vec::new(), vec![0]);
        for (row, w) in ends.windows(2).enumerate() {
            if valid.is_none_or(|v| v.get(row)) {
                match std::str::from_utf8(&data[w[0]..w[1]]) {
                    Ok(s) => text.push_str(s),
                    Err(_) => invalid.push(row),
                }
            }
            clean.push(text.len());
        }
        Ok(Strings {
            text,
            ends: clean,
            invalid,
        })
    }

    fn get(&self, row: usize) -> Result<&str, Trouble> {
        if !self.invalid.is_empty() && self.invalid.binary_search(&row).is_ok() {
            return Err(Trouble::NotUtf8);
        }
        Ok(&self.text[self.ends[row]..self.ends[row + 1]])
    }
}

/// Where the items of a list, or the entries of a map, begin and end in the child column.
type Range = (usize, usize);

/// What the rows of a column hold. What stands in a row without a value means nothing.
enum Cells {
    Null,
    Bool(Bits),
    Int(Vec<i64>),
    UInt(Vec<u64>),
    Float(Vec<f64>),
    Str(Strings),
    /// The position of every row's value in a column that the rows share. Only the rows that are read
    /// need one: PyArrow gives a dictionary without entries to the fields of structs that are null.
    Dictionary(Vec<usize>, Arc<Column>),
    List(Vec<Range>, Arc<Column>),
    Struct(Vec<(Arc<str>, Arc<Column>)>),
    Map(Vec<Range>, Arc<Column>, Arc<Column>),
}

/// The rows of an Arrow array, copied out of its buffers.
struct Column {
    len: usize,
    valid: Option<Bits>,
    cells: Cells,
    /// The attribute values of all rows, for a dictionary: made on first use.
    entries: OnceLock<Vec<Result<Option<Value>, Trouble>>>,
}

/// Why the graph cannot hold a cell.
#[derive(Clone, Debug)]
enum Trouble {
    NullId,
    EmptyId,
    NegativeWeight(i64),
    IntegerTooLarge,
    NotUtf8,
    NullKey,
    RepeatedKey(String),
    /// The dictionary has no such entry.
    NoEntry,
}

impl Column {
    /// Whether `row` has a value.
    fn has(&self, row: usize) -> bool {
        self.valid.as_ref().is_none_or(|v| v.get(row))
    }

    /// The attribute value of `row`, if it has one. A field without a value is left out of its map;
    /// an item without one keeps its place in the list.
    fn value(&self, row: usize) -> Result<Option<Value>, Trouble> {
        if !self.has(row) {
            return Ok(None);
        }
        let item = |column: &Column, i| Ok(column.value(i)?.unwrap_or(Value::Null));
        Ok(Some(match &self.cells {
            Cells::Null => return Ok(None),
            Cells::Bool(bits) => Value::Bool(bits.get(row)),
            Cells::Int(x) => Value::Int(x[row]),
            Cells::UInt(x) => {
                Value::Int(i64::try_from(x[row]).map_err(|_| Trouble::IntegerTooLarge)?)
            }
            Cells::Float(x) => Value::Float(x[row]),
            Cells::Str(s) => Value::Str(s.get(row)?.into()),
            Cells::Dictionary(at, entries) => return entries.shared(entries.known(at[row])?),
            Cells::List(ranges, items) => {
                let (from, to) = ranges[row];
                let list: Result<Vec<Value>, Trouble> =
                    (from..to).map(|i| item(items, i)).collect();
                Value::List(list?.into())
            }
            Cells::Struct(fields) => {
                let mut map = Attrs::new();
                for (name, column) in fields {
                    if let Some(value) = column.value(row)? {
                        map.insert(name.clone(), value);
                    }
                }
                Value::Map(Arc::new(map))
            }
            Cells::Map(ranges, keys, items) => {
                let mut map = Attrs::new();
                let (from, to) = ranges[row];
                for i in from..to {
                    let key = keys.text(i)?.ok_or(Trouble::NullKey)?;
                    if map.insert(key.into(), item(items, i)?).is_some() {
                        return Err(Trouble::RepeatedKey(key.to_owned()));
                    }
                }
                Value::Map(Arc::new(map))
            }
        }))
    }

    /// Row `i`, if there is one.
    fn known(&self, i: usize) -> Result<usize, Trouble> {
        if i < self.len {
            Ok(i)
        } else {
            Err(Trouble::NoEntry)
        }
    }

    /// The attribute value of row `i` of a dictionary, shared by all who ask for it.
    fn shared(&self, i: usize) -> Result<Option<Value>, Trouble> {
        self.entries
            .get_or_init(|| (0..self.len).map(|i| self.value(i)).collect())[i]
            .clone()
    }

    /// The string in `row`, if it has a value.
    fn text(&self, row: usize) -> Result<Option<&str>, Trouble> {
        match &self.cells {
            _ if !self.has(row) => Ok(None),
            Cells::Str(s) => s.get(row).map(Some),
            Cells::Dictionary(at, entries) => entries.text(entries.known(at[row])?),
            _ => Ok(None),
        }
    }

    /// The node ID in `row`.
    fn id(&self, row: usize) -> Result<&str, Trouble> {
        match self.text(row)? {
            None => Err(Trouble::NullId),
            Some("") => Err(Trouble::EmptyId),
            Some(id) => Ok(id),
        }
    }

    /// The edge weight in `row`, if it has a value.
    fn weight(&self, row: usize) -> Result<Option<u64>, Trouble> {
        match &self.cells {
            _ if !self.has(row) => Ok(None),
            Cells::Int(x) => match u64::try_from(x[row]) {
                Ok(w) => Ok(Some(w)),
                Err(_) => Err(Trouble::NegativeWeight(x[row])),
            },
            Cells::UInt(x) => Ok(Some(x[row])),
            Cells::Dictionary(at, entries) => entries.weight(entries.known(at[row])?),
            _ => Ok(None),
        }
    }
}

/// The `len` numbers of `N` bytes each that a buffer holds.
fn numbers<const N: usize, T>(
    bytes: &[u8],
    len: usize,
    convert: impl Fn([u8; N]) -> T,
) -> PyResult<Vec<T>> {
    let (numbers, rest) = bytes.as_chunks::<N>();
    if numbers.len() != len || !rest.is_empty() {
        return Err(malformed("a buffer of the wrong size"));
    }
    Ok(numbers.iter().map(|&b| convert(b)).collect())
}

/// The `len` positions that a buffer holds, of 32 bits each, or of 64 if `large`.
fn positions(bytes: &[u8], len: usize, large: bool) -> PyResult<Vec<usize>> {
    let at: Vec<i64> = if large {
        numbers(bytes, len, i64::from_ne_bytes)?
    } else {
        numbers(bytes, len, |b| i32::from_ne_bytes(b).into())?
    };
    at.into_iter()
        .map(|x| usize::try_from(x).map_err(|_| malformed("a negative offset")))
        .collect()
}

/// The double that equals an IEEE 754 number with a sign and `exponent` and `fraction` bits. A NaN
/// keeps its sign and payload, so that the result has the same bits on every platform.
fn widened(bits: u32, exponent: u32, fraction: u32) -> f64 {
    let sign = u64::from(bits >> (exponent + fraction)) << 63;
    let e = (bits >> fraction) & ((1 << exponent) - 1);
    let f = u64::from(bits & ((1 << fraction) - 1));
    if e == (1 << exponent) - 1 {
        return f64::from_bits(sign | (0x7ff << 52) | (f << (52 - fraction)));
    }
    // A whole number times a power of two: a double holds both, and their product, exactly.
    let (whole, power) = match e {
        0 => (f, 1),
        _ => (f | (1 << fraction), e as i32),
    };
    let power = power - ((1 << (exponent - 1)) - 1) - fraction as i32;
    let magnitude = whole as f64 * f64::from_bits(((power + 1023) as u64) << 52);
    f64::from_bits(sign | magnitude.to_bits())
}

/// An Arrow array as `chronograph._arrow` hands it over. `kind` names its type and `length` counts its
/// rows. The first buffer is the bitmap of the rows that have a value, or None; `first` is the first
/// row's bit in the bitmaps. The other buffers and the children begin with what the first row needs.
/// `names` are those of the fields of a struct; `number` is the size of the lists of a fixed size, or
/// where in the child array the given part of it begins.
#[pyclass(name = "_ArrowColumn", module = "chronograph._native", frozen)]
pub(crate) struct PyColumn {
    inner: Arc<Column>,
}

#[pymethods]
impl PyColumn {
    #[new]
    #[pyo3(signature = (kind, length, first, buffers, children = Vec::new(), names = Vec::new(), number = 0))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        kind: &str,
        length: usize,
        first: usize,
        buffers: Vec<Option<PyBuffer<u8>>>,
        children: Vec<PyRef<'_, PyColumn>>,
        names: Vec<String>,
        number: usize,
    ) -> PyResult<PyColumn> {
        let mut buffers = buffers
            .into_iter()
            .map(|b| b.map(|b| b.to_vec(py)).transpose())
            .collect::<PyResult<Vec<Option<Vec<u8>>>>>()?
            .into_iter();
        let valid = match buffers.next().flatten() {
            Some(bytes) => Some(Bits::new(bytes, first, length)?),
            None => None,
        };
        let mut buffer = || buffers.next().flatten().unwrap_or_default();
        let children: Vec<Arc<Column>> = children.iter().map(|c| c.inner.clone()).collect();
        let child = |i: usize| -> PyResult<Arc<Column>> {
            let child = children.get(i).cloned();
            child.ok_or_else(|| malformed("a child array is missing"))
        };
        // The rows of a list or map with these positions in the child array; empty without a value.
        let ranges = |rows: Vec<Range>, items: &Column| -> PyResult<Vec<Range>> {
            let checked = rows.into_iter().enumerate().map(|(row, (from, to))| {
                let (from, to) = (from.wrapping_sub(number), to.wrapping_sub(number));
                if valid.as_ref().is_some_and(|v| !v.get(row)) {
                    Ok((0, 0))
                } else if from <= to && to <= items.len {
                    Ok((from, to))
                } else {
                    Err(malformed("the offsets of a list column"))
                }
            });
            checked.collect()
        };
        let between = |bytes: Vec<u8>, large: bool| -> PyResult<Vec<Range>> {
            let at = positions(&bytes, length.saturating_add(1), large)?;
            Ok(at.windows(2).map(|w| (w[0], w[1])).collect())
        };
        let cells = match kind {
            "null" => Cells::Null,
            "bool" => Cells::Bool(Bits::new(buffer(), first, length)?),
            "int8" => Cells::Int(numbers(&buffer(), length, |b| i8::from_ne_bytes(b).into())?),
            "int16" => Cells::Int(numbers(&buffer(), length, |b| {
                i16::from_ne_bytes(b).into()
            })?),
            "int32" => Cells::Int(numbers(&buffer(), length, |b| {
                i32::from_ne_bytes(b).into()
            })?),
            "int64" => Cells::Int(numbers(&buffer(), length, i64::from_ne_bytes)?),
            "uint8" => Cells::UInt(numbers(&buffer(), length, |b| u8::from_ne_bytes(b).into())?),
            "uint16" => Cells::UInt(numbers(&buffer(), length, |b| {
                u16::from_ne_bytes(b).into()
            })?),
            "uint32" => Cells::UInt(numbers(&buffer(), length, |b| {
                u32::from_ne_bytes(b).into()
            })?),
            "uint64" => Cells::UInt(numbers(&buffer(), length, u64::from_ne_bytes)?),
            "float16" => Cells::Float(numbers(&buffer(), length, |b| {
                widened(u16::from_ne_bytes(b).into(), 5, 10)
            })?),
            "float32" => Cells::Float(numbers(&buffer(), length, |b| {
                widened(u32::from_ne_bytes(b), 8, 23)
            })?),
            "float64" => Cells::Float(numbers(&buffer(), length, f64::from_ne_bytes)?),
            "string" | "large_string" => {
                let offsets =
                    positions(&buffer(), length.saturating_add(1), kind == "large_string")?;
                Cells::Str(Strings::new(buffer(), offsets, valid.as_ref())?)
            }
            "dictionary" => {
                let (index, entries) = (child(0)?, child(1)?);
                let at: Vec<usize> = match &index.cells {
                    Cells::Int(x) => x
                        .iter()
                        .map(|&i| i.try_into().unwrap_or(usize::MAX))
                        .collect(),
                    Cells::UInt(x) => x
                        .iter()
                        .map(|&i| i.try_into().unwrap_or(usize::MAX))
                        .collect(),
                    _ => Vec::new(),
                };
                if at.len() != length {
                    return Err(malformed("the indices of a dictionary column"));
                }
                Cells::Dictionary(at, entries)
            }
            "list" | "large_list" => {
                let items = child(0)?;
                let rows = between(buffer(), kind == "large_list")?;
                Cells::List(ranges(rows, &items)?, items)
            }
            "list_view" | "large_list_view" => {
                let (items, large) = (child(0)?, kind == "large_list_view");
                let from = positions(&buffer(), length, large)?;
                let sizes = positions(&buffer(), length, large)?;
                let rows = from
                    .iter()
                    .zip(sizes)
                    .map(|(&at, n)| (at, at.saturating_add(n)));
                Cells::List(ranges(rows.collect(), &items)?, items)
            }
            "fixed_size_list" => {
                let items = child(0)?;
                if length.checked_mul(number) != Some(items.len) {
                    return Err(malformed("the items of a column of lists of a fixed size"));
                }
                // Lists of size 0 take no memory: their number is not limited by that of the items.
                let mut rows: Vec<Range> = Vec::new();
                rows.try_reserve_exact(length)
                    .map_err(|_| malformed("too many rows"))?;
                rows.extend((0..length).map(|i| (i * number, (i + 1) * number)));
                Cells::List(rows, items)
            }
            "map" => {
                let (keys, items) = (child(0)?, child(1)?);
                if keys.len != items.len {
                    return Err(malformed("a map with fewer keys or items than entries"));
                }
                Cells::Map(ranges(between(buffer(), false)?, &items)?, keys, items)
            }
            "struct" => {
                if names.len() != children.len() || children.iter().any(|c| c.len != length) {
                    return Err(malformed("the fields of a struct column"));
                }
                let names = names.into_iter().map(Arc::from);
                Cells::Struct(names.zip(children).collect())
            }
            _ => return Err(malformed(&format!("a column of kind {}", quoted(kind)))),
        };
        Ok(PyColumn {
            inner: Arc::new(Column {
                len: length,
                valid,
                cells,
                entries: OnceLock::new(),
            }),
        })
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<()> {
        Err(cannot_pickle(slf))
    }
}

/// Consecutive rows of a table: their number and the columns, None for one that the table lacks.
type PyRows<'py> = (usize, Vec<Option<PyRef<'py, PyColumn>>>);

/// Consecutive rows of a table.
struct Rows {
    len: usize,
    columns: Vec<Option<Arc<Column>>>,
}

impl Rows {
    /// The parts of a batch of rows, each with `width` columns.
    fn read(parts: Vec<PyRows<'_>>, width: usize) -> PyResult<Vec<Rows>> {
        let read = |(len, columns): PyRows<'_>| {
            let columns: Vec<_> = columns
                .iter()
                .map(|c| c.as_ref().map(|c| c.inner.clone()))
                .collect();
            if columns.len() != width || columns.iter().flatten().any(|c| c.len != len) {
                return Err(malformed("columns of different lengths"));
            }
            Ok(Rows { len, columns })
        };
        parts.into_iter().map(read).collect()
    }

    /// What `read` finds in row `i` of the column at `at`; `None` if the table lacks the column.
    fn cell<'a, T>(
        &'a self,
        at: usize,
        i: usize,
        read: impl Fn(&'a Column, usize) -> Result<T, Trouble>,
    ) -> Result<Option<T>, Cause> {
        self.columns[at]
            .as_ref()
            .map(|c| read(c, i).map_err(|t| Cause::Cell(at, t)))
            .transpose()
    }

    /// The node ID in row `i` of the column at `at`.
    fn id(&self, at: usize, i: usize) -> Result<&str, Cause> {
        let id = self.cell(at, i, Column::id)?;
        id.ok_or(Cause::Cell(at, Trouble::NullId))
    }

    /// The attributes that the columns from `first` on have in row `i`.
    fn attributes<'a>(
        &self,
        first: usize,
        i: usize,
        names: &'a [Option<String>],
    ) -> Result<Vec<(&'a str, Value)>, Cause> {
        let mut out = Vec::new();
        for (at, name) in names.iter().enumerate().skip(first) {
            if let Some(value) = self.cell(at, i, Column::value)?.flatten() {
                out.push((name.as_deref().unwrap_or_default(), value));
            }
        }
        Ok(out)
    }
}

/// Why a row cannot become a part of the graph.
enum Cause {
    /// The cell in this column.
    Cell(usize, Trouble),
    /// The graph refuses the node or edge.
    Graph(core::Error),
}

/// The first row of a batch, counted from 0, that cannot become a part of the graph.
struct Refusal {
    row: usize,
    cause: Cause,
}

impl Refusal {
    /// The exception, which names the row of `table`, where the batch begins with row `first`, and
    /// the column. Nothing but the rows before it is in the graph, so whatever exists already is
    /// repeated in the table.
    fn error(self, table: &str, first: usize, names: &[Option<String>]) -> PyErr {
        let row = format!("row {} of the {table}", first + self.row);
        let (column, trouble) = match self.cause {
            Cause::Cell(column, trouble) => (column, trouble),
            Cause::Graph(core::Error::NodeExists(n) | core::Error::DuplicateNode(n)) => {
                let message = format!("{row}: node {n:?} appears more than once");
                return exc::DuplicateNodeError::new_err((message, n));
            }
            Cause::Graph(core::Error::EdgeExists(u, v) | core::Error::DuplicateEdge(u, v)) => {
                let message = format!("{row}: edge ({u:?}, {v:?}) appears more than once");
                return exc::DuplicateEdgeError::new_err((message, (u, v)));
            }
            Cause::Graph(core::Error::ParallelEdgeExists { u, v, key }) => {
                let message =
                    format!("{row}: parallel edge ({u:?}, {v:?}) with key {key:?} already exists");
                return exc::ParallelEdgeExistsError::new_err((message, (u, v), key));
            }
            Cause::Graph(other) => return to_py_err(other),
        };
        let name = names[column].as_deref().unwrap_or_default();
        let cell = format!("{row}, column {}", quoted(name));
        match trouble {
            Trouble::NullId => {
                exc::InvalidNodeIdError::new_err((format!("{cell}: null is no node identifier"),))
            }
            Trouble::EmptyId => {
                let message = format!("{cell}: {}", core::Error::EmptyNodeId);
                exc::InvalidNodeIdError::new_err((message,))
            }
            Trouble::NegativeWeight(w) => {
                let message = format!("{cell}: weight must be nonnegative, got {w}");
                exc::InvalidWeightError::new_err((message,))
            }
            Trouble::IntegerTooLarge => exc::LimitExceededError::new_err((format!(
                "{cell}: integer attribute values must be between -2**63 and 2**63 - 1"
            ),)),
            Trouble::NotUtf8 => {
                exc::InvalidValueError::new_err((format!("{cell}: the string is not UTF-8"),))
            }
            Trouble::NullKey => {
                let message = format!("{cell}: the map has an entry without a key");
                exc::InvalidValueError::new_err((message,))
            }
            Trouble::RepeatedKey(key) => {
                let message = format!("{cell}: the map has two entries {}", quoted(&key));
                exc::InvalidValueError::new_err((message,))
            }
            Trouble::NoEntry => {
                let message = format!("{cell}: the dictionary has no entry with this index");
                exc::InvalidValueError::new_err((message,))
            }
        }
    }
}

/// Every loop over rows calls it for each of them, so that it can be stopped.
fn tick(row: usize) {
    if row.is_multiple_of(64) {
        core::cancel::poll();
    }
}

/// Reads the rows of a batch in order, up to the first that cannot be read.
fn read_rows<'a, T>(
    parts: &'a [Rows],
    mut read: impl FnMut(&'a Rows, usize) -> Result<T, Cause>,
) -> (Vec<T>, Option<Refusal>) {
    let mut out = Vec::with_capacity(parts.iter().map(|p| p.len).sum());
    for part in parts {
        for i in 0..part.len {
            tick(i);
            match read(part, i) {
                Ok(row) => out.push(row),
                Err(cause) => {
                    let row = out.len();
                    return (out, Some(Refusal { row, cause }));
                }
            }
        }
    }
    (out, None)
}

/// Adds `rows` with `add`, which adds all the rows it is given or none. If it refuses them, this
/// finds the first row that it refuses once the rows before it are added.
fn add_rows<T>(
    g: &mut core::Graph,
    rows: &[T],
    add: impl Fn(&mut core::Graph, &[T]) -> core::Result<()>,
) -> Result<(), Refusal> {
    let Err(mut error) = add(g, rows) else {
        return Ok(());
    };
    // The rows before `row` are added; some row before `end` is refused.
    let (mut row, mut end) = (0, rows.len());
    while end - row > 1 {
        let middle = row + (end - row) / 2;
        match add(g, &rows[row..middle]) {
            Ok(()) => row = middle,
            Err(e) => (end, error) = (middle, e),
        }
    }
    if let Err(e) = add(g, &rows[row..end]) {
        error = e;
    }
    let cause = Cause::Graph(error);
    Err(Refusal { row, cause })
}

/// An error of the graph that no row explains.
fn whole(e: core::Error) -> Refusal {
    let cause = Cause::Graph(e);
    Refusal { row: 0, cause }
}

/// Adds the nodes of a batch: the first column holds their IDs, the others are attributes.
fn add_nodes(g: &mut core::Graph, parts: &[Rows], names: &[Option<String>]) -> Result<(), Refusal> {
    let (rows, unread) = read_rows(parts, |part, i| {
        Ok((part.id(0, i)?, part.attributes(1, i, names)?))
    });
    add_rows(g, &rows, |g, rows| g.add_nodes(rows.iter().map(|r| r.0)))?;
    if let Some(refusal) = unread {
        return Err(refusal);
    }
    let attrs = rows
        .into_iter()
        .flat_map(|(id, attrs)| attrs.into_iter().map(move |(k, x)| (id, k, x)));
    g.set_node_attrs(attrs).map_err(whole)
}

/// An edge of a table: source, target, key, weight and attributes.
type EdgeRow<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    u64,
    Vec<(&'a str, Value)>,
);

/// Adds the edges of a batch, and their ends as nodes. The first four columns hold the source, the
/// target, the weight and the key; the table may lack the last two. The others are attributes.
fn add_edges(
    g: &mut core::Graph,
    parts: &[Rows],
    names: &[Option<String>],
    default_weight: u64,
) -> Result<(), Refusal> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut nodes: Vec<&str> = Vec::new();
    let (rows, unread): (Vec<EdgeRow<'_>>, _) = read_rows(parts, |part, i| {
        let (u, v) = (part.id(0, i)?, part.id(1, i)?);
        let weight = part.cell(2, i, Column::weight)?.flatten();
        let key = part.cell(3, i, Column::text)?.flatten();
        let attrs = part.attributes(4, i, names)?;
        for id in [u, v] {
            if seen.insert(id) && !g.has_node(id) {
                nodes.push(id);
            }
        }
        Ok((u, v, key, weight.unwrap_or(default_weight), attrs))
    });
    g.add_nodes(nodes).map_err(whole)?;
    let multigraph = g.is_multigraph();
    if multigraph {
        add_rows(g, &rows, |g, rows| {
            let edges = rows.iter().map(|(u, v, key, w, attrs)| {
                let attrs = attrs.iter().map(|(k, x)| (*k, x.clone()));
                (*u, *v, *key, *w, attrs)
            });
            g.add_parallel_edges(edges).map(drop)
        })?;
    } else {
        add_rows(g, &rows, |g, rows| {
            g.add_edges(rows.iter().map(|&(u, v, _, w, _)| (u, v, w)))
        })?;
    }
    if let Some(refusal) = unread {
        return Err(refusal);
    }
    if multigraph {
        return Ok(());
    }
    let attrs = rows
        .into_iter()
        .flat_map(|(u, v, _, _, attrs)| attrs.into_iter().map(move |(k, x)| (u, v, k, x)));
    g.set_edge_attrs(attrs).map_err(whole)
}

/// The default weight and the timestamp of `from_arrow`, which converts them once, before it reads a
/// table: a stream, and an object that stands for an int, may not be there a second time.
#[pyfunction]
fn _arrow_arguments(
    default_weight: Weight,
    #[pyo3(from_py_with = crate::arg::timestamp)] timestamp: Option<i64>,
) -> (u64, Option<i64>) {
    (default_weight.0, timestamp)
}

/// Adds a batch of rows of the node table to the workspace that `from_arrow` fills (see
/// `add_nodes`). `first` is the number of its first row in the table.
#[pyfunction]
fn _arrow_add_nodes(
    py: Python<'_>,
    graph: PyRef<'_, PyGraph>,
    first: usize,
    names: Vec<Option<String>>,
    parts: Vec<PyRows<'_>>,
) -> PyResult<()> {
    let parts = Rows::read(parts, names.len())?;
    graph.taken(py, |g| {
        graph
            .edit(py, || add_nodes(g, &parts, &names))?
            .map_err(|r| r.error("nodes", first, &names))
    })
}

/// Adds a batch of rows of the edge table to the workspace that `from_arrow` fills (see
/// `add_edges`). `first` is the number of its first row in the table.
#[pyfunction]
fn _arrow_add_edges(
    py: Python<'_>,
    graph: PyRef<'_, PyGraph>,
    first: usize,
    names: Vec<Option<String>>,
    parts: Vec<PyRows<'_>>,
    default_weight: Weight,
) -> PyResult<()> {
    let parts = Rows::read(parts, names.len())?;
    graph.taken(py, |g| {
        graph
            .edit(py, || add_edges(g, &parts, &names, default_weight.0))?
            .map_err(|r| r.error("edges", first, &names))
    })
}

// --- writing ----------------------------------------------------------------------------------

/// The Arrow type of a column.
#[derive(Clone, Debug, PartialEq)]
enum Kind {
    /// Nothing has a value.
    Null,
    Bool,
    Int,
    /// Weights, which no attribute has as its type.
    UInt,
    Float,
    Str,
    List(Box<Kind>),
    Struct(BTreeMap<Arc<str>, Kind>),
}

/// Why an attribute has no Arrow type, and the place inside its values. In an error, the name of the
/// attribute and the place come before what `is` says, and `why` after the name of the node or edge.
struct Untyped {
    place: String,
    is: &'static str,
    why: String,
}

impl Untyped {
    fn inside(mut self, step: &str) -> Untyped {
        self.place.insert_str(0, step);
        self
    }
}

impl Kind {
    /// The name that [`Value::type_name`] has for it.
    fn name(&self) -> &'static str {
        match self {
            Kind::Null => "null",
            Kind::Bool => "bool",
            Kind::Int | Kind::UInt => "int",
            Kind::Float => "float",
            Kind::Str => "str",
            Kind::List(_) => "list",
            Kind::Struct(_) => "map",
        }
    }

    /// Makes this the type that holds `value` exactly, besides what it holds already.
    fn include(&mut self, value: &Value) -> Result<(), Untyped> {
        if *self == Kind::Null {
            *self = match value {
                Value::Null => Kind::Null,
                Value::Bool(_) => Kind::Bool,
                Value::Int(_) => Kind::Int,
                Value::Float(_) => Kind::Float,
                Value::Str(_) => Kind::Str,
                Value::List(_) => Kind::List(Box::new(Kind::Null)),
                Value::Map(_) => Kind::Struct(BTreeMap::new()),
            };
        }
        match (&mut *self, value) {
            (_, Value::Null)
            | (Kind::Bool, Value::Bool(_))
            | (Kind::Int, Value::Int(_))
            | (Kind::Float, Value::Float(_))
            | (Kind::Str, Value::Str(_)) => {}
            (Kind::List(kind), Value::List(items)) => {
                for item in items.iter() {
                    kind.include(item).map_err(|e| e.inside("[]"))?;
                }
            }
            (Kind::Struct(fields), Value::Map(map)) => {
                for (name, value) in map.iter() {
                    let step = || format!("[{}]", quoted(name));
                    if value.is_null() {
                        return Err(Untyped {
                            place: step(),
                            is: "None",
                            why: "which a struct cannot tell from a missing entry".into(),
                        });
                    }
                    field(fields, name)
                        .include(value)
                        .map_err(|e| e.inside(&step()))?;
                }
            }
            (kind, value) => {
                return Err(Untyped {
                    place: String::new(),
                    is: value.type_name(),
                    why: format!("but {} before, and a column has one type", kind.name()),
                });
            }
        }
        Ok(())
    }

    /// How many cells a row takes.
    fn width(&self) -> usize {
        match self {
            Kind::Struct(fields) => fields.values().map(Kind::width).sum::<usize>().max(1),
            _ => 1,
        }
    }
}

/// The type of the field `name`, which is added if there is none.
fn field<'k>(fields: &'k mut BTreeMap<Arc<str>, Kind>, name: &Arc<str>) -> &'k mut Kind {
    if !fields.contains_key(name) {
        fields.insert(name.clone(), Kind::Null);
    }
    fields.get_mut(name).expect("a field")
}

/// How many cells `value` fills.
fn filled(value: &Value) -> usize {
    match value {
        Value::Map(map) => map.values().map(filled).sum(),
        _ => 1,
    }
}

/// An upper bound of what any offset grows by when `value` is appended: the bytes of its strings and
/// the items of its lists.
fn extent(value: &Value) -> usize {
    match value {
        Value::Str(s) => s.len(),
        Value::List(items) => items.len() + items.iter().map(extent).sum::<usize>(),
        Value::Map(map) => map.values().map(extent).sum(),
        _ => 0,
    }
}

/// An Arrow array in the making.
struct Array {
    len: usize,
    nulls: usize,
    /// The bitmap of the rows that have a value.
    valid: Vec<u8>,
    content: Content,
}

enum Content {
    Null,
    Bool(Vec<u8>),
    /// The Arrow type and the bytes of numbers of 64 bits.
    Number(&'static str, Vec<u8>),
    /// Offsets and text.
    Str(Vec<u8>, Vec<u8>),
    /// Offsets and items.
    List(Vec<u8>, Box<Array>),
    Struct(Vec<(Arc<str>, Array)>),
}

/// Appends bit `i` to a bitmap.
fn push_bit(bits: &mut Vec<u8>, i: usize, bit: bool) {
    if i.is_multiple_of(8) {
        bits.push(0);
    }
    bits[i / 8] |= u8::from(bit) << (i % 8);
}

/// Appends an offset. [`Chunks`] keeps all of them within 31 bits.
fn push_offset(offsets: &mut Vec<u8>, at: usize) {
    offsets.extend((at as i32).to_ne_bytes());
}

impl Array {
    fn new(kind: &Kind) -> Array {
        let mut offsets = Vec::new();
        push_offset(&mut offsets, 0);
        Array {
            len: 0,
            nulls: 0,
            valid: Vec::new(),
            content: match kind {
                Kind::Null => Content::Null,
                Kind::Bool => Content::Bool(Vec::new()),
                Kind::Int => Content::Number("int64", Vec::new()),
                Kind::UInt => Content::Number("uint64", Vec::new()),
                Kind::Float => Content::Number("float64", Vec::new()),
                Kind::Str => Content::Str(offsets, Vec::new()),
                Kind::List(kind) => Content::List(offsets, Box::new(Array::new(kind))),
                Kind::Struct(fields) => {
                    let fields = fields.iter().map(|(name, k)| (name.clone(), Array::new(k)));
                    Content::Struct(fields.collect())
                }
            },
        }
    }

    /// Counts a row that has a value, or none.
    fn count(&mut self, valid: bool) {
        push_bit(&mut self.valid, self.len, valid);
        self.len += 1;
        self.nulls += usize::from(!valid);
    }

    /// Appends a string to an array of strings.
    fn push_text(&mut self, s: &str) {
        self.count(true);
        if let Content::Str(offsets, text) = &mut self.content {
            text.extend_from_slice(s.as_bytes());
            push_offset(offsets, text.len());
        }
    }

    /// Appends a weight to an array of weights.
    fn push_weight(&mut self, weight: u64) {
        self.count(true);
        if let Content::Number(_, bytes) = &mut self.content {
            bytes.extend(weight.to_ne_bytes());
        }
    }

    /// Appends a value, which the array's kind includes, or a row without one.
    fn push(&mut self, value: Option<&Value>) {
        let value = value.filter(|v| !v.is_null());
        let row = self.len;
        self.count(value.is_some());
        match (&mut self.content, value) {
            (Content::Null, _) => {}
            (Content::Bool(bits), v) => push_bit(bits, row, matches!(v, Some(Value::Bool(true)))),
            (Content::Number(_, bytes), v) => bytes.extend(match v {
                Some(Value::Int(i)) => i.to_ne_bytes(),
                Some(Value::Float(x)) => x.to_ne_bytes(),
                _ => [0; 8],
            }),
            (Content::Str(offsets, text), v) => {
                if let Some(Value::Str(s)) = v {
                    text.extend_from_slice(s.as_bytes());
                }
                push_offset(offsets, text.len());
            }
            (Content::List(offsets, items), v) => {
                if let Some(Value::List(values)) = v {
                    values.iter().for_each(|x| items.push(Some(x)));
                }
                push_offset(offsets, items.len);
            }
            (Content::Struct(fields), v) => {
                let map = match v {
                    Some(Value::Map(map)) => Some(map),
                    _ => None,
                };
                for (name, field) in fields {
                    field.push(map.and_then(|m| m.get(name)));
                }
            }
        }
    }

    /// `(kind, length, rows without a value, buffers, [(name, child)])`, of which
    /// `chronograph._arrow` makes the array.
    fn into_py(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let buffer = |bytes: Vec<u8>| Some(PyBytes::new(py, &bytes).unbind());
        let valid = (self.nulls > 0).then(|| buffer(self.valid)).flatten();
        let mut children: Vec<(String, Py<PyAny>)> = Vec::new();
        let (kind, buffers) = match self.content {
            Content::Null => ("null", vec![None]),
            Content::Bool(bits) => ("bool", vec![valid, buffer(bits)]),
            Content::Number(kind, bytes) => (kind, vec![valid, buffer(bytes)]),
            Content::Str(offsets, text) => ("string", vec![valid, buffer(offsets), buffer(text)]),
            Content::List(offsets, items) => {
                children.push(("item".into(), items.into_py(py)?));
                ("list", vec![valid, buffer(offsets)])
            }
            Content::Struct(fields) => {
                for (name, field) in fields {
                    children.push((name.to_string(), field.into_py(py)?));
                }
                ("struct", vec![valid])
            }
        };
        let parts = (kind, self.len, self.nulls, buffers, children);
        Ok(parts.into_pyobject(py)?.into_any().unbind())
    }
}

/// A column in the making. A new array begins where an offset of the last one could exceed `limit`.
struct Chunks {
    name: String,
    kind: Kind,
    limit: usize,
    /// The sum of the extents of the rows of the last array.
    used: usize,
    arrays: Vec<Array>,
}

impl Chunks {
    fn new(name: &str, kind: Kind, limit: usize) -> Chunks {
        Chunks {
            name: name.to_owned(),
            arrays: vec![Array::new(&kind)],
            kind,
            limit,
            used: 0,
        }
    }

    /// The array for the next row, whose value has the given [`extent`].
    fn next(&mut self, extent: usize) -> core::Result<&mut Array> {
        if self.used.saturating_add(extent) > self.limit {
            if extent > self.limit {
                return Err(core::Error::LimitExceeded(format!(
                    "a value of column {:?} has {extent} bytes or items, more than an Arrow array holds",
                    self.name
                )));
            }
            self.arrays.push(Array::new(&self.kind));
            self.used = 0;
        }
        self.used += extent;
        Ok(self.arrays.last_mut().expect("an array"))
    }

    fn into_py(self, py: Python<'_>) -> PyResult<PyChunks> {
        let arrays = self.arrays.into_iter().map(|a| a.into_py(py));
        Ok((self.name, arrays.collect::<PyResult<_>>()?))
    }
}

/// The name of a column and its arrays (see [`Array::into_py`]).
type PyChunks = (String, Vec<Py<PyAny>>);

/// A table with this many cells or more is refused if fewer than one in [`SPARSE`] has a value: every
/// different attribute is a column with a cell in every row.
const MANY_CELLS: u128 = 1_000_000_000;
const SPARSE: u128 = 1_000;

/// The columns of a table with a row for each of `rows`: those that `fill` fills, and one for every
/// attribute, sorted by name. `describe` names a row in errors.
fn columns<T>(
    rows: &[T],
    mut fixed: Vec<Chunks>,
    limit: usize,
    fill: impl Fn(&T, &mut [Chunks]) -> core::Result<()>,
    attrs_of: impl Fn(&T) -> &Attrs,
    describe: impl Fn(&T) -> String,
) -> core::Result<Vec<Chunks>> {
    let mut kinds: BTreeMap<Arc<str>, Kind> = BTreeMap::new();
    let mut values = 0u128;
    for (i, row) in rows.iter().enumerate() {
        tick(i);
        for (name, value) in attrs_of(row) {
            values += filled(value) as u128;
            field(&mut kinds, name).include(value).map_err(|e| {
                let Untyped { place, is, why } = e;
                let row = describe(row);
                core::Error::InvalidArgument(format!(
                    "attribute {name:?}{place} is {is} for {row}, {why}"
                ))
            })?;
        }
    }
    if let Some(column) = fixed.iter().find(|c| kinds.contains_key(c.name.as_str())) {
        return Err(core::Error::InvalidArgument(format!(
            "attribute {:?} has the name of another column; pass a different name for that one",
            column.name
        )));
    }
    let width: usize = kinds.values().map(Kind::width).sum();
    let cells = rows.len() as u128 * width as u128;
    if cells >= MANY_CELLS && values < cells / SPARSE {
        return Err(core::Error::LimitExceeded(format!(
            "a table of {} rows with a column for each of {width} attributes would have {cells} cells for \
             {values} values",
            rows.len()
        )));
    }
    let mut attributes: Vec<(Arc<str>, Chunks)> = kinds
        .into_iter()
        .map(|(name, kind)| (name.clone(), Chunks::new(&name, kind, limit)))
        .collect();
    for (i, row) in rows.iter().enumerate() {
        tick(i);
        fill(row, &mut fixed)?;
        let mut attrs = attrs_of(row).iter().peekable();
        for (name, chunks) in &mut attributes {
            let value = attrs.next_if(|(k, _)| *k == name).map(|(_, x)| x);
            chunks.next(value.map_or(0, extent))?.push(value);
        }
    }
    fixed.extend(attributes.into_iter().map(|(_, chunks)| chunks));
    Ok(fixed)
}

/// The names of the columns for the source, the target, the key and the weight of an edge (`None`: the
/// weights are left out) and for the node IDs.
type ColumnNames = (String, String, String, Option<String>, String);

/// The columns of the edges and those of the nodes, sorted like [`core::Snapshot::edges`] and
/// [`core::Snapshot::nodes`].
fn tables(
    s: &core::Snapshot,
    (source, target, key, weight, id): &ColumnNames,
    limit: usize,
) -> core::Result<(Vec<Chunks>, Vec<Chunks>)> {
    let text = |name: &str| Chunks::new(name, Kind::Str, limit);
    let weights = weight
        .iter()
        .map(|name| Chunks::new(name, Kind::UInt, limit));
    // The columns of an edge: its ends, its key in a multigraph, and its weight unless it is left out.
    let fill = |texts: &[&str], weight: u64, columns: &mut [Chunks]| -> core::Result<()> {
        for (text, chunks) in texts.iter().zip(&mut *columns) {
            chunks.next(text.len())?.push_text(text);
        }
        for chunks in &mut columns[texts.len()..] {
            chunks.next(0)?.push_weight(weight);
        }
        Ok(())
    };
    let edges = if s.is_multigraph() {
        let fixed = [text(source), text(target), text(key)];
        columns(
            &s.parallel_edges()?,
            fixed.into_iter().chain(weights).collect(),
            limit,
            |e, columns| fill(&[&e.u, &e.v, &e.key], e.weight, columns),
            |e| &e.attrs,
            |e| format!("parallel edge ({:?}, {:?}, {:?})", e.u, e.v, e.key),
        )?
    } else {
        columns(
            &s.edges_with_attrs(),
            [text(source), text(target)]
                .into_iter()
                .chain(weights)
                .collect(),
            limit,
            |(u, v, w, _), columns| fill(&[u, v], *w, columns),
            |e| &e.3,
            |e| format!("edge ({:?}, {:?})", e.0, e.1),
        )?
    };
    let nodes = columns(
        &s.nodes_with_attrs(),
        vec![text(id)],
        limit,
        |(n, _), columns| fill(&[n], 0, columns),
        |n| &n.1,
        |n| format!("node {:?}", n.0),
    )?;
    Ok((edges, nodes))
}

/// The columns of the edges and those of the nodes of a snapshot for `to_arrow`, each as its name and
/// arrays. No offset within an array exceeds `limit`.
#[pyfunction]
fn _arrow_tables(
    py: Python<'_>,
    snapshot: PyRef<'_, PySnapshot>,
    names: ColumnNames,
    limit: usize,
) -> PyResult<(Vec<PyChunks>, Vec<PyChunks>)> {
    let s = snapshot.inner.clone();
    let limit = limit.min(i32::MAX as usize);
    let (edges, nodes) = py
        .compute(move || tables(&s, &names, limit))?
        .map_err(to_py_err)?;
    let table = |columns: Vec<Chunks>| -> PyResult<Vec<PyChunks>> {
        columns.into_iter().map(|c| c.into_py(py)).collect()
    };
    Ok((table(edges)?, table(nodes)?))
}

/// Adds the Arrow functions to the extension module.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyColumn>()?;
    m.add_function(wrap_pyfunction!(_arrow_arguments, m)?)?;
    m.add_function(wrap_pyfunction!(_arrow_add_nodes, m)?)?;
    m.add_function(wrap_pyfunction!(_arrow_add_edges, m)?)?;
    m.add_function(wrap_pyfunction!(_arrow_tables, m)?)?;
    Ok(())
}
