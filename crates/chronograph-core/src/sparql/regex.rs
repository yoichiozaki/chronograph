//! `REGEX` and `REPLACE`: XPath's `fn:matches` and `fn:replace` on the regular-expression
//! engine that SPARQL shares with SHACL ([`crate::regex`]).
//!
//! The pattern language is XML Schema's with the XPath extensions, and the flags are those of
//! XPath: `s`, `m`, `i`, `x`, and `q` (from XPath 3.0, which SPARQL 1.2 refers to). An invalid
//! pattern or flag, and a `REPLACE` pattern that matches the empty string or an invalid
//! replacement string, raise an expression error, as the XPath functions do (`err:FORX0001`
//! to `err:FORX0004`): a `FILTER` rejects the solution and a `BIND` leaves its variable
//! unbound. Back-references (`\1`), which XPath has and XML Schema does not, are such an error
//! too: the engine runs in linear time and has none.

use std::collections::HashMap;
use std::sync::Arc;

use crate::regex::Regex;

/// The patterns compiled during one evaluation, by pattern and flags (a pattern is usually a
/// constant: it is compiled once, not once per solution). `None` records an invalid one.
#[derive(Default)]
pub(crate) struct Patterns {
    compiled: HashMap<(String, String), Option<Arc<Regex>>>,
}

impl Patterns {
    /// The compiled pattern, or `None` if the pattern or the flags are invalid.
    pub(crate) fn get(&mut self, pattern: &str, flags: &str) -> Option<Arc<Regex>> {
        let key = (pattern.to_owned(), flags.to_owned());
        if let Some(re) = self.compiled.get(&key) {
            return re.clone();
        }
        let re = Regex::new(pattern, flags).ok().map(Arc::new);
        self.compiled.insert(key, re.clone());
        re
    }
}
