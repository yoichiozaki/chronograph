//! Regular expressions in the flavour of XML Schema and XPath (`fn:matches`, `fn:replace`), as
//! SHACL's `sh:pattern` and SPARQL's `REGEX` and `REPLACE` use them.
//!
//! Matching takes time linear in the length of the input (Thompson's construction run by a
//! Pike VM; no backtracking), so a pattern can never make validation or a query hang.
//!
//! # Syntax
//!
//! The regular expressions of XML Schema 1.1 Part 2 (Appendix G) with the extensions of XPath
//! and XQuery Functions and Operators 3.1 (section 5.6.1):
//!
//! * branches `a|b`, groups `( )`, non-capturing groups `(?: )`;
//! * quantifiers `?`, `*`, `+`, `{n}`, `{n,}`, `{n,m}` (at most 1,000 repetitions), each
//!   reluctant with a trailing `?` (`*?`, `{2,5}?`);
//! * `.` (any character but `\n` and `\r`), `^` and `$` anchors;
//! * character classes `[a-z]`, `[^0-9]`, subtractions `[a-z-[aeiou]]`; a `-` is literal at the
//!   start or the end of a class;
//! * escapes `\n \r \t \\ \| \. \- \^ \$ \? \* \+ \( \) \{ \} \[ \]`, the multi-character
//!   escapes `\s \S \i \I \c \C \d \D \w \W` of XML Schema (`\d` is `\p{Nd}`, `\w` everything
//!   but punctuation, separators and other characters, `\i` and `\c` the XML 1.0 name start
//!   and name characters), general categories `\p{Lu}`, `\p{L}`, ... and blocks
//!   `\p{IsBasicLatin}` (and their complements `\P{...}`) of Unicode 18.0.
//!
//! Back-references (`\1`) are rejected: they would make matching exponential, and XML Schema
//! has none. Other syntax errors (unbalanced parentheses, a quantifier without an atom, an
//! unescaped `{`, `}` or `]`, an unknown property) are reported with the character position.
//!
//! Two limits are syntax errors too, so that a pattern from an untrusted source is safe to
//! compile: groups and class subtractions nest at most 128 levels deep, together, and a pattern
//! has at most 100,000 instructions once its counted repetitions are expanded (`a{3}` is `aaa`).
//!
//! # Flags
//!
//! `s` (`.` matches every character), `m` (`^` and `$` match at line starts and ends: after a
//! `\n` that is not the last character, before a `\n` or at the end of a text that does not
//! end with `\n`), `i` (case-insensitive: a character or a range matches the case variants of
//! its characters, which share their lower or upper case with them; categories and other
//! escapes are unaffected), `x` (white space outside character classes is removed from the
//! pattern before it is read) and `q` (the pattern is a plain string). Any other flag is an
//! error.
//!
//! # Semantics
//!
//! Like XPath, a pattern matches anywhere in the text unless it is anchored. The match is the
//! leftmost one, and among the matches that start there, alternatives and quantifiers are
//! preferred as a backtracking matcher prefers them (leftmost-first: earlier alternatives
//! first, greedy quantifiers more iterations, reluctant ones fewer). One exception: an
//! iteration of `*`, `+` or `{n,}` never starts again at the position where an iteration
//! started, so when such a loop's body can match the empty string, the end of the match and
//! the groups can differ from Perl-style engines (whether the pattern matches, and where the
//! leftmost match starts, never do). [`Regex::replace`] is `fn:replace`.
//!
//! ```
//! use chronograph_core::regex::Regex;
//!
//! let re = Regex::new(r"^\p{Lu}[a-z]+-(\d{2,})$", "")?;
//! assert!(re.is_match("Tokyo-2024"));
//! assert!(!re.is_match("tokyo-2024"));
//! let re = Regex::new("(a+)(b*)", "i")?;
//! assert_eq!(re.find("xxAAbBy").map(|m| m.as_str()), Some("AAbB"));
//! assert_eq!(re.replace("xxAAbBy", "[$2$1]")?, "xx[bBAA]y");
//! # Ok::<(), chronograph_core::Error>(())
//! ```

mod class;
mod parse;
mod unicode;
mod vm;

use std::fmt;
use std::ops::Range;

use crate::error::{Error, Result};

use parse::Flags;
use vm::Program;

/// The Unicode version of the general categories and blocks (`\p{...}`, `\d`, `\w`).
pub const UNICODE_VERSION: &str = unicode::VERSION;

/// A compiled regular expression (see the [module documentation](self)). Immutable, cheap to
/// share between threads.
#[derive(Clone)]
pub struct Regex {
    pattern: String,
    flags: String,
    literal: bool,
    groups: usize,
    program: Program,
}

impl fmt::Debug for Regex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Regex")
            .field("pattern", &self.pattern)
            .field("flags", &self.flags)
            .finish()
    }
}

/// A match: byte offsets into the text it was found in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match<'t> {
    text: &'t str,
    start: usize,
    end: usize,
}

impl<'t> Match<'t> {
    /// Byte offset of the first character of the match.
    pub fn start(&self) -> usize {
        self.start
    }

    /// Byte offset just past the match.
    pub fn end(&self) -> usize {
        self.end
    }

    /// The byte range of the match.
    pub fn range(&self) -> Range<usize> {
        self.start..self.end
    }

    /// The matched text.
    pub fn as_str(&self) -> &'t str {
        &self.text[self.start..self.end]
    }
}

fn invalid(message: String) -> Error {
    Error::InvalidArgument(message)
}

impl Regex {
    /// Compiles `pattern` with `flags` (any combination of `s`, `m`, `i`, `x` and `q`).
    /// `InvalidArgument` for an invalid pattern (with the character position of the problem)
    /// or flag.
    pub fn new(pattern: &str, flags: &str) -> Result<Regex> {
        let f = Flags::parse(flags)
            .map_err(|e| invalid(format!("invalid regular expression flags {flags:?}: {e}")))?;
        let (code, groups) = parse::parse(pattern, f).map_err(|(message, at)| {
            invalid(format!(
                "invalid regular expression {pattern:?} at character {at}: {message}"
            ))
        })?;
        Ok(Regex {
            pattern: pattern.to_string(),
            flags: flags.to_string(),
            literal: f.literal,
            groups,
            program: Program::new(code, groups),
        })
    }

    /// The pattern.
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// The flags.
    pub fn flags(&self) -> &str {
        &self.flags
    }

    /// Number of capturing groups (`(?:...)` groups are not counted).
    pub fn group_count(&self) -> usize {
        self.groups
    }

    /// Whether the pattern matches somewhere in `text` (`fn:matches`).
    pub fn is_match(&self, text: &str) -> bool {
        self.program.search(text, 0, 0, &mut [])
    }

    /// The leftmost match in `text`, if any.
    pub fn find<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.find_at(text, 0)
    }

    fn find_at<'t>(&self, text: &'t str, start: usize) -> Option<Match<'t>> {
        let mut slots = [None, None];
        if !self.program.search(text, start, 2, &mut slots) {
            return None;
        }
        Some(Match {
            text,
            start: slots[0].expect("a match has a start"),
            end: slots[1].expect("a match has an end"),
        })
    }

    /// Replaces every non-overlapping match in `text` (leftmost first) by `replacement`, as
    /// `fn:replace` does: `$0` is the whole match, `$1` to `$9` and beyond the groups (a group
    /// that did not take part, or a number above the group count up to 9, gives the empty
    /// string; digits beyond the group count are literal), `\$` and `\\` are a literal `$` and
    /// `\`. With the `q` flag the replacement is literal. `InvalidArgument` if the pattern
    /// matches the empty string (it would match everywhere) or the replacement has a `$`
    /// without a digit or a lone `\`.
    pub fn replace(&self, text: &str, replacement: &str) -> Result<String> {
        if self.is_match("") {
            return Err(invalid(format!(
                "the regular expression {:?} matches the empty string, so it cannot replace \
                 anything",
                self.pattern
            )));
        }
        let template = if self.literal {
            vec![Piece::Text(replacement.to_string())]
        } else {
            parse_replacement(replacement)?
        };
        let width = self.program.slots;
        let mut slots = vec![None; width];
        let mut out = String::with_capacity(text.len());
        let mut pos = 0;
        while pos <= text.len() && self.program.search(text, pos, width, &mut slots) {
            let (start, end) = (slots[0].expect("start"), slots[1].expect("end"));
            out.push_str(&text[pos..start]);
            for piece in &template {
                match piece {
                    Piece::Text(s) => out.push_str(s),
                    Piece::Group(g) => self.push_group(text, &slots, g, &mut out),
                }
            }
            if end == start {
                // Unreachable for patterns that do not match "" (checked above).
                let Some(c) = text[end..].chars().next() else {
                    pos = text.len() + 1;
                    break;
                };
                out.push(c);
                pos = end + c.len_utf8();
            } else {
                pos = end;
            }
        }
        if pos <= text.len() {
            out.push_str(&text[pos..]);
        }
        Ok(out)
    }

    /// Appends the text of group reference `digits` (`$` followed by them) per `fn:replace`.
    fn push_group(&self, text: &str, slots: &[Option<usize>], digits: &str, out: &mut String) {
        let mut n = digits.len();
        // Strip trailing digits until the number names a group or is at most 9.
        while n > 1 {
            let value: usize = digits[..n].parse().unwrap_or(usize::MAX);
            if value <= self.groups || value <= 9 {
                break;
            }
            n -= 1;
        }
        let value: usize = digits[..n].parse().expect("digits");
        if value <= self.groups
            && let (Some(s), Some(e)) = (slots[2 * value], slots[2 * value + 1])
        {
            out.push_str(&text[s..e]);
        }
        out.push_str(&digits[n..]);
    }
}

enum Piece {
    Text(String),
    /// `$` and its digits.
    Group(String),
}

fn parse_replacement(replacement: &str) -> Result<Vec<Piece>> {
    let bad = |why: &str| {
        invalid(format!(
            "invalid replacement string {replacement:?}: {why} (write a literal $ as \\$ and a \
             literal \\ as \\\\)"
        ))
    };
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = replacement.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(e @ ('\\' | '$')) => text.push(e),
                _ => return Err(bad("a \\ must be followed by \\ or $")),
            },
            '$' => {
                let mut digits = String::new();
                while let Some(d) = chars.peek().filter(|d| d.is_ascii_digit()) {
                    digits.push(*d);
                    chars.next();
                }
                if digits.is_empty() {
                    return Err(bad("a $ must be followed by a digit"));
                }
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                pieces.push(Piece::Group(digits));
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    Ok(pieces)
}

#[cfg(test)]
mod tests;
