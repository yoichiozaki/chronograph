//! The plan of a query, as [`query::explain`](crate::query::explain) and
//! [`sparql::explain`](crate::sparql::explain) give it: a tree of steps with a text form.

use std::fmt;

/// How a query is answered: its steps, in the order in which they run, and whether a standing query
/// maintains it.
///
/// The text form (`to_string`) has one line for each step, indented below the step that it is a
/// part of, and one for standing queries. It is for people: later versions may word it differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryPlan {
    /// The steps of the whole query.
    pub steps: Vec<PlanStep>,
    /// Whether a standing query with this text updates its result from version to version. (A change
    /// can still make it evaluate a version from scratch: see the statistics of the standing query.)
    pub maintained: bool,
    /// Why not: the reason that the statistics of the standing query give.
    pub reason: Option<String>,
    /// Of a query that is maintained: the steps of its subqueries from which no relationship of their patterns leads
    /// to a variable from outside, each as `(x) in EXISTS { ... }`. A change that such a step can bind may concern
    /// every row, so it makes the standing query evaluate the version from scratch.
    pub rebuilds: Vec<String>,
}

/// One step of a [`QueryPlan`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanStep {
    /// What the step does, such as `"match"`, `"start"` or `"expand"` (`docs/slow-queries.md` lists them).
    pub kind: &'static str,
    /// The part of the query that it stands for.
    pub part: String,
    /// The variables that it binds.
    pub binds: Vec<String>,
    /// How it finds its candidates, such as `"label"` or `"neighbors"`; `None` for a step that takes
    /// the rows of the one before it.
    pub access: Option<&'static str>,
    /// The same in words, with the label, attribute, value or variable (empty without `access`).
    pub lookup: String,
    /// The number of candidates that the choice of the access was based on. `None` where it depends
    /// on the row.
    pub estimate: Option<u64>,
    /// How many rows the step gave, if the query was run.
    pub rows: Option<u64>,
    /// How many candidates it looked at, if the query was run and the step has any. For a `"service"`:
    /// how many requests it sent.
    pub tried: Option<u64>,
    /// The steps that it consists of.
    pub steps: Vec<PlanStep>,
}

impl fmt::Display for QueryPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (depth, step) in nested(&self.steps) {
            writeln!(f, "{:1$}{step}", "", 2 * depth)?;
        }
        match &self.reason {
            None => write!(f, "standing query: maintained")?,
            Some(reason) => write!(f, "standing query: not maintained, {reason}")?,
        }
        if !self.rebuilds.is_empty() {
            let each = match self.rebuilds.len() {
                1 => "this step",
                _ => "one of these steps",
            };
            write!(
                f,
                ", but evaluated from scratch after every change that {each} can bind:"
            )?;
        }
        self.rebuilds
            .iter()
            .try_for_each(|step| write!(f, "\n  {step}"))
    }
}

/// `steps` and all steps inside them in the order of their lines, each with its depth.
pub(crate) fn nested(steps: &[PlanStep]) -> impl Iterator<Item = (usize, &PlanStep)> {
    // (On a list of its own: steps nest as deep as a query does.)
    let mut open: Vec<(usize, &PlanStep)> = steps.iter().rev().map(|s| (0, s)).collect();
    std::iter::from_fn(move || {
        let (depth, step) = open.pop()?;
        open.extend(step.steps.iter().rev().map(|s| (depth + 1, s)));
        Some((depth, step))
    })
}

/// The line of the step, without the steps that it consists of.
impl fmt::Display for PlanStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.part)?;
        if self.access.is_some() {
            write!(f, "  <- {}", self.lookup)?;
        }
        if let Some(n) = self.estimate {
            write!(f, ", {}", counted(n, "candidate"))?;
        }
        match (self.rows, self.tried) {
            (Some(rows), Some(tried)) if self.kind == "service" => {
                let requests = counted(tried, "request");
                write!(f, "  [{} from {requests}]", counted(rows, "row"))
            }
            (Some(rows), Some(tried)) => {
                write!(f, "  [{} from {tried}]", counted(rows, "row"))
            }
            (Some(rows), None) => write!(f, "  [{}]", counted(rows, "row")),
            _ => Ok(()),
        }
    }
}

fn counted(n: u64, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// `text` cut to what fits in a line.
pub(crate) fn short(text: &str) -> String {
    const MOST: usize = 60;
    match text.char_indices().nth(MOST) {
        None => text.to_owned(),
        Some((end, _)) => format!("{}...", &text[..end]),
    }
}
