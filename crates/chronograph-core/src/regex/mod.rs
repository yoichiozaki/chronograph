//! Regular expressions in the flavour of XML Schema and XPath (`fn:matches`, `fn:replace`), as
//! SHACL's `sh:pattern` and SPARQL's `REGEX` and `REPLACE` use them.
//!
//! Matching takes time linear in the length of the input (Thompson's construction run by a
//! Pike VM; no backtracking), so a pattern can never make validation or a query hang. That holds
//! for [`Regex::replace`] too, which goes on where a match ends and does not read the rest of the text
//! again after each.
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
//! * character classes `[a-z]`, `[^0-9]`, subtractions `[a-z-[aeiou]]`; a `-` that is neither part of
//!   a range nor the operator of a subtraction is a character (`[-a]`, `[a-]`, `[a-k-z]`), and so is a
//!   `^` that is not the first one, but a range cannot start or end with a `-` that is not escaped
//!   (`[--z]`), and `[^]` is empty;
//! * escapes `\n \r \t \\ \| \. \- \^ \$ \? \* \+ \( \) \{ \} \[ \]`, the multi-character
//!   escapes `\s \S \i \I \c \C \d \D \w \W` of XML Schema (`\d` is `\p{Nd}`, `\w` everything
//!   but punctuation, separators and other characters, `\i` and `\c` the XML 1.0 name start
//!   and name characters), general categories `\p{Lu}`, `\p{L}`, ... and blocks
//!   `\p{IsBasicLatin}` (and their complements `\P{...}`) of Unicode 18.0.
//!
//! Back-references (`\1`) are rejected: they would make matching exponential, and XML Schema
//! has none. Other syntax errors (unbalanced parentheses, a quantifier without an atom, an
//! unescaped `{`, `}` or `]`, an unknown property) are reported with the position, counted in
//! characters of the pattern as it is written (also with the `x` flag).
//!
//! Exceeding a limit is a syntax error too, so that a pattern from an untrusted source is safe
//! to compile: groups and class subtractions nest at most 128 levels deep, together, and a pattern
//! has at most 100,000 instructions once its counted repetitions are expanded (`a{3}` is `aaa`)
//! and at most 1,000,000 ranges in its character classes (`[\w-]` has about 700).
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

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;

use crate::error::{Error, Result};

use parse::Flags;
use vm::{MAX_POSITIONS, Matcher, Program};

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

/// Expressions are equal if they were compiled from the same pattern with the same flags.
impl PartialEq for Regex {
    fn eq(&self, other: &Self) -> bool {
        self.pattern == other.pattern && self.flags == other.flags
    }
}

impl Eq for Regex {}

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

    /// Number of instructions of the compiled pattern.
    pub(crate) fn size(&self) -> usize {
        self.program.len()
    }

    /// Whether the pattern matches somewhere in `text` (`fn:matches`).
    pub fn is_match(&self, text: &str) -> bool {
        self.matcher(&[]).first(text, 0, |_| {})
    }

    /// The leftmost match in `text`, if any.
    pub fn find<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.find_at(text, 0)
    }

    fn find_at<'t>(&self, text: &'t str, from: usize) -> Option<Match<'t>> {
        let mut found = None;
        self.matcher(&[0]).first(text, from, |positions| {
            found = Some(Match {
                text,
                start: positions[0],
                end: positions[1],
            });
        });
        found
    }

    /// A matcher that captures no group or one, which is always within its limit.
    fn matcher(&self, groups: &[usize]) -> Matcher<'_> {
        Matcher::new(&self.program, groups).expect("few positions")
    }

    /// Replaces every non-overlapping match in `text` (leftmost first) by `replacement`, as
    /// `fn:replace` does: `$N` is what group `N` matched and `$0` the whole match (the empty
    /// string for a group that did not take part), `\$` and `\\` are a literal `$` and `\`.
    ///
    /// `N` is "the decimal number formed by taking all the digits that consecutively follow the
    /// `$` character" (F&O 3.1, 5.6.4), so zeros in front do not count: `$01` is `$1`, and `$00`
    /// is `$0`. If there is no group `N`, then up to 9 it stands for the empty string, and beyond
    /// 9 its last digit is literal and the rule applies to the digits before it: with one group,
    /// `$12` is `$1` and a `2`.
    ///
    /// With the `q` flag the replacement is literal. `InvalidArgument` if the pattern
    /// matches the empty string (it would match everywhere), if the replacement has a `$`
    /// without a digit or a lone `\`, or if it uses so many groups of so large a pattern that
    /// their positions would take more than 16 MiB.
    ///
    /// Matches can wait: `a.*z|a` finds every `a`, but a `z` at the end of the text would make one match
    /// of all. If their groups and what the search itself needs would take more than 16 MiB, it keeps
    /// only where they start and end (16 bytes for each), and finds the groups of a match when it is
    /// certain, by reading it again.
    pub fn replace(&self, text: &str, replacement: &str) -> Result<String> {
        self.replace_within(text, replacement, MAX_POSITIONS)
    }

    /// [`Regex::replace`] with `limit` positions for the search and the groups of the matches that wait.
    fn replace_within(&self, text: &str, replacement: &str, limit: usize) -> Result<String> {
        if self.is_match("") {
            return Err(invalid(format!(
                "the regular expression {:?} matches the empty string, so it cannot replace \
                 anything",
                self.pattern
            )));
        }
        let template = if self.literal {
            Template {
                pieces: vec![Piece::Text(replacement.to_string())],
                groups: vec![0],
            }
        } else {
            Template::parse(replacement, self.groups)?
        };
        let mut matcher = Matcher::new(&self.program, &template.groups).ok_or_else(|| {
            invalid(format!(
                "invalid replacement string {replacement:?}: it uses {} groups, too many for a \
                 pattern of {} instructions",
                template.groups.len() - 1,
                self.size()
            ))
        })?;
        let mut result = Replaced {
            text,
            pieces: &template.pieces,
            out: String::with_capacity(text.len()),
            copied: 0,
        };
        if !matcher.all(text, 0, limit, |positions| result.add(positions)) {
            let mut extents = self.matcher(&[0]);
            extents.all(text, result.copied, usize::MAX, |extent| {
                result.add(matcher.groups(text, extent[0], extent[1]));
            });
        }
        result.out.push_str(&text[result.copied..]);
        Ok(result.out)
    }
}

/// A text of which the matches are replaced one after the other.
struct Replaced<'a> {
    text: &'a str,
    pieces: &'a [Piece],
    out: String,
    /// How much of the text `out` has.
    copied: usize,
}

impl Replaced<'_> {
    /// Adds the text up to the next match and what replaces this, given the positions of the groups.
    fn add(&mut self, positions: &[usize]) {
        self.out.push_str(&self.text[self.copied..positions[0]]);
        for piece in self.pieces {
            self.out.push_str(match piece {
                Piece::Text(s) => s,
                // The positions of a group that did not take part are not in the text.
                Piece::Group(i) => {
                    let group = positions[2 * i]..positions[2 * i + 1];
                    self.text.get(group).unwrap_or("")
                }
            });
        }
        self.copied = positions[1];
    }
}

/// A replacement string.
struct Template {
    pieces: Vec<Piece>,
    /// The groups to capture: the whole match, then those the pieces use.
    groups: Vec<usize>,
}

enum Piece {
    Text(String),
    /// What the group `groups[i]` matched.
    Group(usize),
}

impl Template {
    /// Reads a replacement string for a pattern with `count` groups.
    fn parse(replacement: &str, count: usize) -> Result<Template> {
        let bad = |why: &str| {
            invalid(format!(
                "invalid replacement string {replacement:?}: {why} (write a literal $ as \\$ and a \
                 literal \\ as \\\\)"
            ))
        };
        let mut pieces = Vec::new();
        let mut groups = vec![0];
        let mut index = HashMap::from([(0, 0)]);
        let mut text = String::new();
        let mut chars = replacement.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some(e @ ('\\' | '$')) => text.push(e),
                    _ => return Err(bad("a \\ must be followed by \\ or $")),
                },
                '$' => {
                    // The longest number that names a group or is at most 9; the digits after it
                    // are literal.
                    let mut number = None;
                    while let Some(d) = chars.peek().and_then(|d| d.to_digit(10)) {
                        let longer = 10 * number.unwrap_or(0) + d as usize;
                        if longer > count.max(9) {
                            break;
                        }
                        number = Some(longer);
                        chars.next();
                    }
                    let Some(number) = number else {
                        return Err(bad("a $ must be followed by a digit"));
                    };
                    if number > count {
                        continue;
                    }
                    let i = *index.entry(number).or_insert_with(|| {
                        groups.push(number);
                        groups.len() - 1
                    });
                    if !text.is_empty() {
                        pieces.push(Piece::Text(std::mem::take(&mut text)));
                    }
                    pieces.push(Piece::Group(i));
                }
                c => text.push(c),
            }
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(text));
        }
        Ok(Template { pieces, groups })
    }
}

#[cfg(test)]
mod tests;
