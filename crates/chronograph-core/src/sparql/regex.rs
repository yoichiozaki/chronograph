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
/// constant: it is compiled once, not once per solution). `None` records an invalid one. Before
/// they get larger than [`MAX_SIZE`] together, all are forgotten, and compiled again when needed.
#[derive(Default)]
pub(crate) struct Patterns {
    compiled: HashMap<(String, String), Option<Arc<Regex>>>,
    /// Instructions and pattern bytes of `compiled`.
    size: usize,
}

/// The most `Patterns::size` may be. A query can compute a pattern of 100,000 instructions for
/// every solution; it forgets the patterns so far when they get too large together.
const MAX_SIZE: usize = 1_000_000;

impl Patterns {
    /// The compiled pattern, or `None` if the pattern or the flags are invalid.
    pub(crate) fn get(&mut self, pattern: &str, flags: &str) -> Option<Arc<Regex>> {
        let key = (pattern.to_owned(), flags.to_owned());
        if let Some(re) = self.compiled.get(&key) {
            return re.clone();
        }
        let re = Regex::new(pattern, flags).ok().map(Arc::new);
        let size = pattern.len() + re.as_ref().map_or(0, |re| re.size());
        if self.size + size > MAX_SIZE {
            self.compiled.clear();
            self.size = 0;
        }
        self.size += size;
        self.compiled.insert(key, re.clone());
        re
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computed_patterns_do_not_pile_up() {
        let mut patterns = Patterns::default();
        let first = patterns.get("a", "").unwrap();
        assert!(Arc::ptr_eq(&first, &patterns.get("a", "").unwrap()));
        for i in 0..30 {
            let re = patterns.get(&format!("(a{{1000}}){{90}}{i}"), "").unwrap();
            assert!(re.size() > 90_000 && patterns.compiled.len() <= 12);
        }
        let last = patterns.get("a", "").unwrap();
        assert!(!Arc::ptr_eq(&first, &last), "forgotten, so compiled again");
        assert!(last.is_match("cat") && patterns.get("(", "").is_none());
    }
}
