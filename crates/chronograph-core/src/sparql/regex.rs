//! `REGEX` and `REPLACE`.
//!
//! These two functions are the only place where SPARQL needs a regular-expression engine (XPath
//! regular expressions with the flags `s`, `m`, `i`, `x` and `q`). Chronograph will share one
//! engine between SPARQL and SHACL (`sh:pattern`, issue #264) instead of embedding two; until
//! it is wired in here, [`compile`] reports that the functions are not supported, and a query
//! that evaluates either function fails with that error (it is never treated as an expression
//! error, which would silently drop solutions).

use crate::error::{Error, Result};

/// A compiled pattern.
#[derive(Debug)]
pub(crate) enum Regex {}

impl Regex {
    /// Whether the pattern matches somewhere in `text` (`fn:matches`).
    pub(crate) fn is_match(&self, _text: &str) -> bool {
        match *self {}
    }

    /// `text` with every match replaced by `replacement` (`fn:replace`, with `$1` group
    /// references).
    pub(crate) fn replace_all(&self, _text: &str, _replacement: &str) -> Result<String> {
        match *self {}
    }
}

/// Compiles an XPath regular expression with `flags`; the hook for the shared engine.
pub(crate) fn compile(_pattern: &str, _flags: &str) -> Result<Regex> {
    Err(Error::InvalidArgument(
        "REGEX and REPLACE are not supported yet: they will use the regular-expression engine \
         that SPARQL shares with SHACL (issue #264)"
            .into(),
    ))
}
