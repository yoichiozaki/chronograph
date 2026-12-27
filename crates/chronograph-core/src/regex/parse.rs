//! The syntax of XML Schema regular expressions with the XPath extensions (F&O 3.1, 5.6.1):
//! anchors `^` and `$`, reluctant quantifiers, non-capturing groups `(?:...)` and the flags.
//!
//! The parser emits the program as it reads (Thompson's construction). There is no syntax tree,
//! and nothing recurses: the open groups are on a stack of their own.

use std::collections::HashMap;
use std::sync::Arc;

use super::class::{self, CharSet, Union};
use super::vm::{Inst, Look};

/// The code of a part of the pattern. Its jumps are relative, so it can be moved and repeated.
type Code = Vec<Inst>;

/// The flags of a regular expression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Flags {
    pub(super) dot_all: bool,
    pub(super) multi_line: bool,
    pub(super) case_insensitive: bool,
    pub(super) extended: bool,
    pub(super) literal: bool,
}

impl Flags {
    pub(super) fn parse(flags: &str) -> Result<Flags, String> {
        let mut f = Flags::default();
        for c in flags.chars() {
            match c {
                's' => f.dot_all = true,
                'm' => f.multi_line = true,
                'i' => f.case_insensitive = true,
                'x' => f.extended = true,
                'q' => f.literal = true,
                other => {
                    return Err(format!(
                        "invalid flag {other:?} (the flags are \"s\", \"m\", \"i\", \"x\" and \"q\")"
                    ));
                }
            }
        }
        Ok(f)
    }
}

/// The most repetitions a quantifier may ask for (`{n,m}` is expanded into copies).
pub(super) const MAX_REPEAT: usize = 1000;

/// Instructions beyond this make the pattern "too large" (counted repetitions are expanded).
pub(super) const MAX_INSTRUCTIONS: usize = 100_000;

/// Code point ranges beyond this in the character classes make the pattern "too large" as well
/// (`\w` alone has some 700).
const MAX_RANGES: usize = 1_000_000;

/// How deep groups and character class subtractions may nest, together. (Closing a group moves
/// its code, so the time to compile a pattern grows with the depth.)
pub(super) const MAX_NESTING: usize = 128;

/// A syntax error: the message and the character index of the problem.
pub(super) type SyntaxError = (String, usize);

/// Removes the white space of the `x` flag: `#x9`, `#xA`, `#xD` and `#x20` outside character
/// class expressions. Returns the characters left and where in `pattern` each of them was.
fn strip_white_space(pattern: &[char]) -> (Vec<char>, Vec<usize>) {
    let mut out = Vec::with_capacity(pattern.len());
    let mut places = Vec::with_capacity(pattern.len());
    let mut depth = 0usize;
    let mut escaped = false;
    for (i, &c) in pattern.iter().enumerate() {
        if depth == 0 && matches!(c, '\t' | '\n' | '\r' | ' ') {
            continue;
        }
        out.push(c);
        places.push(i);
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '[' if depth == 0 || out.len() >= 2 && out[out.len() - 2] == '-' => depth += 1,
            ']' if depth > 0 => depth -= 1,
            _ => {}
        }
    }
    (out, places)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    flags: Flags,
    groups: usize,
    /// Instructions emitted so far.
    size: usize,
    /// Ranges of the character classes so far.
    ranges: usize,
    /// The sets of the escapes met so far, by the text of the escape.
    escapes: HashMap<String, Arc<CharSet>>,
}

/// Compiles `pattern`: its code, which goes on at the instruction after it, and its number of
/// capturing groups.
pub(super) fn parse(pattern: &str, flags: Flags) -> Result<(Code, usize), SyntaxError> {
    let raw: Vec<char> = pattern.chars().collect();
    let end = raw.len();
    let (chars, places) = if flags.extended && !flags.literal {
        let (chars, places) = strip_white_space(&raw);
        (chars, Some(places))
    } else {
        (raw, None)
    };
    let mut p = Parser {
        chars,
        pos: 0,
        flags,
        groups: 0,
        size: 0,
        ranges: 0,
        escapes: HashMap::new(),
    };
    let code = if flags.literal {
        p.plain_string()
    } else {
        p.expression()
    };
    match code {
        Ok(code) => Ok((code, p.groups)),
        // The error names a character of the pattern as it is written.
        Err((message, at)) => Err((
            message,
            places.map_or(at, |places| places.get(at).copied().unwrap_or(end)),
        )),
    }
}

/// The set a literal character matches: itself, and its case variants with the `i` flag.
fn literal(c: char, flags: Flags) -> CharSet {
    if flags.case_insensitive {
        class::variants(c)
    } else {
        CharSet::single(c)
    }
}

/// One character of `set`.
fn one_of(set: Arc<CharSet>) -> Inst {
    match set.as_single() {
        Some(c) => Inst::Char(c),
        None => Inst::Set(set),
    }
}

/// A group that is open, or the whole pattern: the code of its finished branches and of the
/// current one.
#[derive(Default)]
struct Open {
    /// The number of a capturing group.
    number: Option<usize>,
    branches: Vec<Code>,
    branch: Code,
}

impl Open {
    /// The code that tries the branches in order.
    fn finish(self) -> Code {
        if self.branches.is_empty() {
            return self.branch;
        }
        // Every branch but the last is `split 1, next; branch; jmp end`.
        let mut rest = self.branches.iter().map(|b| b.len() + 2).sum::<usize>() + self.branch.len();
        let mut code = Vec::with_capacity(rest);
        for branch in self.branches {
            let next = branch.len() + 2;
            rest -= next;
            code.push(Inst::Split(1, next as i32));
            code.extend(branch);
            code.push(Inst::Jmp(rest as i32 + 1));
        }
        code.extend(self.branch);
        code
    }
}

impl Parser {
    fn error(&self, message: impl Into<String>) -> SyntaxError {
        (message.into(), self.pos)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, k: usize) -> Option<char> {
        self.chars.get(self.pos + k).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Counts `added` more instructions in place of `removed` ones.
    fn resize(&mut self, removed: usize, added: usize) -> Result<(), SyntaxError> {
        self.size = self.size - removed + added;
        if self.size <= MAX_INSTRUCTIONS {
            return Ok(());
        }
        Err(self.error(format!(
            "the pattern is too large (more than {MAX_INSTRUCTIONS} instructions once counted \
             repetitions are expanded)"
        )))
    }

    /// Counts the ranges of `set`, a part of a character class.
    fn count_ranges(&mut self, set: &CharSet) -> Result<(), SyntaxError> {
        self.ranges += set.len();
        if self.ranges <= MAX_RANGES {
            return Ok(());
        }
        Err(self.error(format!(
            "the pattern is too large (more than {MAX_RANGES} ranges in its character classes)"
        )))
    }

    /// Checks that a group or a class subtraction may open at the current position, inside
    /// `levels` others.
    fn check_nesting(&self, levels: usize) -> Result<(), SyntaxError> {
        if levels < MAX_NESTING {
            return Ok(());
        }
        Err(self.error(format!(
            "groups and character class subtractions are nested more than {MAX_NESTING} levels deep"
        )))
    }

    /// The pattern of the `q` flag: every character stands for itself.
    fn plain_string(&mut self) -> Result<Code, SyntaxError> {
        self.resize(0, self.chars.len())?;
        let flags = self.flags;
        Ok(self
            .chars
            .iter()
            .map(|&c| one_of(literal(c, flags).into()))
            .collect())
    }

    fn expression(&mut self) -> Result<Code, SyntaxError> {
        let mut outer: Vec<Open> = Vec::new();
        let mut open = Open::default();
        while let Some(c) = self.peek() {
            let atom = match c {
                '|' => {
                    self.resize(0, 2)?;
                    self.pos += 1;
                    let branch = std::mem::take(&mut open.branch);
                    open.branches.push(branch);
                    continue;
                }
                '(' => {
                    self.check_nesting(outer.len())?;
                    let group = Open {
                        number: self.group_start()?,
                        ..Open::default()
                    };
                    outer.push(std::mem::replace(&mut open, group));
                    continue;
                }
                ')' => {
                    let Some(enclosing) = outer.pop() else {
                        return Err(self.error("unbalanced ')'"));
                    };
                    self.pos += 1;
                    let group = std::mem::replace(&mut open, enclosing);
                    let number = group.number;
                    let mut code = group.finish();
                    if let Some(k) = number {
                        self.resize(0, 2)?;
                        code.insert(0, Inst::Save(2 * k));
                        code.push(Inst::Save(2 * k + 1));
                    }
                    code
                }
                _ => {
                    self.resize(0, 1)?;
                    vec![self.atom(c, outer.len())?]
                }
            };
            let piece = self.quantified(atom)?;
            open.branch.extend(piece);
        }
        if !outer.is_empty() {
            return Err(self.error("unbalanced '(' (expected ')')"));
        }
        Ok(open.finish())
    }

    /// `(` or `(?:`: the number of a capturing group, `None` for a non-capturing one.
    fn group_start(&mut self) -> Result<Option<usize>, SyntaxError> {
        self.pos += 1;
        if self.peek() != Some('?') {
            self.groups += 1;
            return Ok(Some(self.groups));
        }
        if self.peek_at(1) != Some(':') {
            return Err(self.error(
                "'(?' must start a non-capturing group '(?:' (other group kinds are not part of \
                 the syntax)",
            ));
        }
        self.pos += 2;
        Ok(None)
    }

    /// `atom` repeated as the quantifier at the current position says, if there is one.
    fn quantified(&mut self, atom: Code) -> Result<Code, SyntaxError> {
        let (min, max) = match self.peek() {
            Some('?') => (0, Some(1)),
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('{') => self.counted()?,
            _ => return Ok(atom),
        };
        // A counted quantifier is left at its '}'.
        self.pos += 1;
        let greedy = !self.eat('?');
        let n = atom.len();
        let optional = match max {
            None => n + 2,
            Some(max) => (max - min) * (n + 1),
        };
        self.resize(n, min * n + optional)?;
        let split = |body: usize, exit: usize| {
            let (body, exit) = (body as i32, exit as i32);
            if greedy {
                Inst::Split(body, exit)
            } else {
                Inst::Split(exit, body)
            }
        };
        let mut code = Vec::with_capacity(min * n + optional);
        for _ in 0..min {
            code.extend_from_slice(&atom);
        }
        match max {
            None => {
                // L: split 1, exit; atom; jmp L
                code.push(split(1, n + 2));
                code.extend(atom);
                code.push(Inst::Jmp(-(n as i32 + 1)));
            }
            Some(max) => {
                for left in (1..=max - min).rev() {
                    code.push(split(1, left * (n + 1)));
                    code.extend_from_slice(&atom);
                }
            }
        }
        Ok(code)
    }

    fn number(&mut self) -> Result<Option<usize>, SyntaxError> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return Ok(None);
        }
        let digits: String = self.chars[start..self.pos].iter().collect();
        match digits.parse::<usize>() {
            Ok(n) if n <= MAX_REPEAT => Ok(Some(n)),
            _ => Err((
                format!("a quantifier may repeat at most {MAX_REPEAT} times"),
                start,
            )),
        }
    }

    /// `{n}`, `{n,}` or `{n,m}` up to its `}`: the least and the most repetitions.
    fn counted(&mut self) -> Result<(usize, Option<usize>), SyntaxError> {
        let open = self.pos;
        self.pos += 1;
        let Some(min) = self.number()? else {
            return Err(self.error("a quantifier needs a number after '{'"));
        };
        let max = if self.eat(',') {
            self.number()?
        } else {
            Some(min)
        };
        if self.peek() != Some('}') {
            return Err(self.error("unterminated quantifier (expected '}')"));
        }
        if let Some(max) = max.filter(|&m| m < min) {
            return Err((
                format!("quantifier {{{min},{max}}} has its maximum below its minimum"),
                open,
            ));
        }
        Ok((min, max))
    }

    /// The atom that starts with `c` at the current position, inside `levels` groups: one
    /// character or an anchor.
    fn atom(&mut self, c: char, levels: usize) -> Result<Inst, SyntaxError> {
        let look =
            |one: Look, line: Look| Inst::Assert(if self.flags.multi_line { line } else { one });
        let inst = match c {
            '[' => return Ok(one_of(self.class_expr(levels)?.into())),
            '\\' => {
                let set = self.escape(false)?;
                return Ok(one_of(set.into_set(self.flags)));
            }
            '.' => Inst::Any(self.flags.dot_all),
            '^' => look(Look::StartText, Look::StartLine),
            '$' => look(Look::EndText, Look::EndLine),
            '?' | '*' | '+' | '{' => {
                return Err(self.error(format!("nothing to repeat before {c:?}")));
            }
            '}' | ']' => return Err(self.error(format!("{c:?} must be escaped"))),
            _ => one_of(literal(c, self.flags).into()),
        };
        self.pos += 1;
        Ok(inst)
    }

    /// An escape (`\` at the current position). Inside a character class `\$` is not an
    /// escape of XML Schema but is accepted as in XPath.
    fn escape(&mut self, in_class: bool) -> Result<Escaped, SyntaxError> {
        let start = self.pos;
        self.pos += 1;
        let Some(c) = self.peek() else {
            return Err((
                "the pattern ends with an unfinished escape '\\'".into(),
                start,
            ));
        };
        self.pos += 1;
        Ok(match c {
            'n' => Escaped::Char('\n'),
            'r' => Escaped::Char('\r'),
            't' => Escaped::Char('\t'),
            '\\' | '|' | '.' | '?' | '*' | '+' | '(' | ')' | '{' | '}' | '-' | '[' | ']' | '^'
            | '$' => Escaped::Char(c),
            's' | 'S' | 'i' | 'I' | 'c' | 'C' | 'd' | 'D' | 'w' | 'W' => {
                let set = || class::multi_char_escape(c).expect("a multi-character escape");
                let shared = self.escapes.entry(c.to_string());
                Escaped::Set(shared.or_insert_with(|| set().into()).clone())
            }
            'p' | 'P' => {
                if !self.eat('{') {
                    return Err(self.error(format!("expected '{{' after \\{c}")));
                }
                let name_start = self.pos;
                while self.peek().is_some_and(|x| x != '}') {
                    self.pos += 1;
                }
                let name: String = self.chars[name_start..self.pos].iter().collect();
                if !self.eat('}') {
                    return Err(self.error(format!("unterminated \\{c}{{...}}")));
                }
                let escape = format!("{c}{name}");
                if let Some(set) = self.escapes.get(&escape) {
                    return Ok(Escaped::Set(set.clone()));
                }
                let set = class::property(&name).ok_or_else(|| {
                    (
                        format!(
                            "unknown character property {name:?} (a general category such as Lu \
                             or a block such as IsBasicLatin)"
                        ),
                        name_start,
                    )
                })?;
                let set = Arc::new(if c == 'P' { set.negate() } else { set });
                self.escapes.insert(escape, set.clone());
                Escaped::Set(set)
            }
            '0'..='9' if !in_class => {
                return Err((
                    "back-references are not supported (matching stays linear in the input)".into(),
                    start,
                ));
            }
            other => {
                return Err((format!("invalid escape \\{other}"), start));
            }
        })
    }

    /// A character class expression from its `[` up to and including its `]`, inside `levels`
    /// groups.
    fn class_expr(&mut self, levels: usize) -> Result<CharSet, SyntaxError> {
        // The classes that end in a subtraction, outermost first: `[a-[b-[c]]]` is `a - (b - c)`.
        let mut minuends: Vec<CharSet> = Vec::new();
        let mut set = loop {
            let (set, subtraction) = self.class_group()?;
            if !subtraction {
                break set;
            }
            self.check_nesting(levels + minuends.len())?;
            minuends.push(set);
        };
        while let Some(base) = minuends.pop() {
            if !self.eat(']') {
                return Err(self.error("a class subtraction must end its character class"));
            }
            set = base.subtract(&set);
        }
        Ok(set)
    }

    /// The members of a character class from its `[` up to and including its `]` (`false`), or up
    /// to the `-` of its subtraction (`true`: the class to subtract follows).
    fn class_group(&mut self) -> Result<(CharSet, bool), SyntaxError> {
        let open = self.pos;
        self.pos += 1;
        let negated = self.eat('^');
        let mut members = Union::default();
        let mut first = true;
        let subtraction = loop {
            let Some(c) = self.peek() else {
                return Err(("unterminated character class (expected ']')".into(), open));
            };
            match c {
                ']' if !first => break false,
                '-' if self.peek_at(1) == Some('[') => {
                    if first {
                        return Err(
                            self.error("a character class subtraction needs a group before it")
                        );
                    }
                    break true;
                }
                '[' => return Err(self.error("'[' must be escaped inside a character class")),
                ']' if negated => {
                    return Err(self.error("empty character class (a '^' at its start negates it)"));
                }
                ']' => return Err(self.error("empty character class")),
                _ => {}
            }
            let item = self.class_item()?;
            self.count_ranges(&item)?;
            members.add(&item);
            first = false;
        };
        self.pos += 1;
        let set = members.finish();
        Ok((if negated { set.negate() } else { set }, subtraction))
    }

    /// One range, character or escape of a character class.
    ///
    /// What a '-' means follows from its neighbours (XML Schema 1.1 Part 2, G.4.1). Before a '[' it is the
    /// operator of a subtraction, which ends the members. After a character it makes a range with the next
    /// one, unless a ']' or the operator follows. Everywhere else it is a character.
    fn class_item(&mut self) -> Result<Arc<CharSet>, SyntaxError> {
        let start = self.pos;
        let lo = match self.class_char()? {
            Escaped::Set(s) => return Ok(s),
            Escaped::Char(c) => c,
        };
        let is_range = self.peek() == Some('-')
            && match self.peek_at(1) {
                Some('-') => self.peek_at(2) != Some('['),
                next => !matches!(next, Some('[' | ']') | None),
            };
        if !is_range {
            return Ok(literal(lo, self.flags).into());
        }
        let bare = |at: usize, end: &str| {
            let message = format!("'-' must be escaped as the {end} of a range");
            Err((message, at))
        };
        if self.pos == start + 1 && lo == '-' {
            return bare(start, "start");
        }
        self.pos += 1;
        if self.peek() == Some('-') {
            return bare(self.pos, "end");
        }
        let Escaped::Char(hi) = self.class_char()? else {
            return Err((
                "a range must end with a single character, not a class escape".into(),
                start,
            ));
        };
        if hi < lo {
            return Err((format!("range {lo:?}-{hi:?} is out of order"), start));
        }
        let range = CharSet::range(lo as u32, hi as u32);
        Ok(Arc::new(if self.flags.case_insensitive {
            range.with_case_variants()
        } else {
            range
        }))
    }

    /// The next character of a character class, or an escape.
    fn class_char(&mut self) -> Result<Escaped, SyntaxError> {
        let c = self.peek().expect("a character");
        if c == '\\' {
            return self.escape(true);
        }
        self.pos += 1;
        Ok(Escaped::Char(c))
    }
}

/// What an escape denotes: one character, or a set (a multi-character or category escape).
enum Escaped {
    Char(char),
    Set(Arc<CharSet>),
}

impl Escaped {
    fn into_set(self, flags: Flags) -> Arc<CharSet> {
        match self {
            Escaped::Char(c) => literal(c, flags).into(),
            Escaped::Set(s) => s,
        }
    }
}
