//! The syntax of XML Schema regular expressions with the XPath extensions (F&O 3.1, 5.6.1):
//! anchors `^` and `$`, reluctant quantifiers, non-capturing groups `(?:...)` and the flags.

use super::class::{self, CharSet};

/// A parsed regular expression.
#[derive(Clone, Debug)]
pub(super) enum Node {
    Empty,
    /// One character of a set.
    Set(CharSet),
    /// `.`: any character but `\n` and `\r` (any character at all with the `s` flag).
    Dot,
    /// `^`.
    Start,
    /// `$`.
    End,
    /// A capturing group (its number, from 1) or a non-capturing one.
    Group(Box<Node>, Option<usize>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    },
}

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
pub(super) const MAX_REPEAT: u32 = 1000;

/// A syntax error: the message and the character index of the problem.
pub(super) type SyntaxError = (String, usize);

/// Removes the white space of the `x` flag: `#x9`, `#xA`, `#xD` and `#x20` outside character
/// class expressions.
fn strip_white_space(pattern: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(pattern.len());
    let mut depth = 0usize;
    let mut escaped = false;
    for &c in pattern {
        if depth == 0 && matches!(c, '\t' | '\n' | '\r' | ' ') {
            continue;
        }
        out.push(c);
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
    out
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    flags: Flags,
    groups: usize,
}

/// Parses `pattern`; returns the expression and its number of capturing groups.
pub(super) fn parse(pattern: &str, flags: Flags) -> Result<(Node, usize), SyntaxError> {
    let raw: Vec<char> = pattern.chars().collect();
    if flags.literal {
        let mut items = Vec::with_capacity(raw.len());
        for c in raw {
            items.push(Node::Set(literal(c, flags)));
        }
        return Ok((Node::Concat(items), 0));
    }
    let chars = if flags.extended {
        strip_white_space(&raw)
    } else {
        raw
    };
    let mut p = Parser {
        chars,
        pos: 0,
        flags,
        groups: 0,
    };
    let node = p.alternation()?;
    if p.pos < p.chars.len() {
        return Err(p.error(match p.chars[p.pos] {
            ')' => "unbalanced ')'".to_string(),
            c => format!("unexpected {c:?}"),
        }));
    }
    Ok((node, p.groups))
}

/// The set a literal character matches: itself, and its case variants with the `i` flag.
fn literal(c: char, flags: Flags) -> CharSet {
    if flags.case_insensitive {
        class::variants(c)
    } else {
        CharSet::single(c)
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

    fn alternation(&mut self) -> Result<Node, SyntaxError> {
        let mut branches = vec![self.branch()?];
        while self.eat('|') {
            branches.push(self.branch()?);
        }
        Ok(if branches.len() == 1 {
            branches.pop().expect("one branch")
        } else {
            Node::Alt(branches)
        })
    }

    fn branch(&mut self) -> Result<Node, SyntaxError> {
        let mut pieces = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            pieces.push(self.piece()?);
        }
        Ok(match pieces.len() {
            0 => Node::Empty,
            1 => pieces.pop().expect("one piece"),
            _ => Node::Concat(pieces),
        })
    }

    fn piece(&mut self) -> Result<Node, SyntaxError> {
        let atom = self.atom()?;
        let (min, max) = match self.peek() {
            Some('?') => (0, Some(1)),
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('{') => return self.counted(atom),
            _ => return Ok(atom),
        };
        self.pos += 1;
        let greedy = !self.eat('?');
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn number(&mut self) -> Result<Option<u32>, SyntaxError> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return Ok(None);
        }
        let digits: String = self.chars[start..self.pos].iter().collect();
        match digits.parse::<u32>() {
            Ok(n) if n <= MAX_REPEAT => Ok(Some(n)),
            _ => Err((
                format!("a quantifier may repeat at most {MAX_REPEAT} times"),
                start,
            )),
        }
    }

    /// `{n}`, `{n,}` or `{n,m}`, optionally reluctant.
    fn counted(&mut self, atom: Node) -> Result<Node, SyntaxError> {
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
        if !self.eat('}') {
            return Err(self.error("unterminated quantifier (expected '}')"));
        }
        if max.is_some_and(|m| m < min) {
            return Err((
                format!(
                    "quantifier {{{min},{}}} has its maximum below its minimum",
                    max.unwrap_or(0)
                ),
                open,
            ));
        }
        let greedy = !self.eat('?');
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn atom(&mut self) -> Result<Node, SyntaxError> {
        let c = self.peek().expect("an atom");
        match c {
            '(' => {
                self.pos += 1;
                let number = if self.peek() == Some('?') {
                    if self.peek_at(1) != Some(':') {
                        return Err(self.error(
                            "'(?' must start a non-capturing group '(?:' (other group kinds are not \
                             part of the syntax)",
                        ));
                    }
                    self.pos += 2;
                    None
                } else {
                    self.groups += 1;
                    Some(self.groups)
                };
                let inner = self.alternation()?;
                if !self.eat(')') {
                    return Err(self.error("unbalanced '(' (expected ')')"));
                }
                Ok(Node::Group(Box::new(inner), number))
            }
            '[' => {
                self.pos += 1;
                Ok(Node::Set(self.class_expr()?))
            }
            '.' => {
                self.pos += 1;
                Ok(Node::Dot)
            }
            '^' => {
                self.pos += 1;
                Ok(Node::Start)
            }
            '$' => {
                self.pos += 1;
                Ok(Node::End)
            }
            '\\' => {
                let set = self.escape(false)?;
                Ok(Node::Set(set.into_set(self.flags)))
            }
            '?' | '*' | '+' | '{' => Err(self.error(format!("nothing to repeat before {c:?}"))),
            '}' | ']' => Err(self.error(format!("{c:?} must be escaped"))),
            _ => {
                self.pos += 1;
                Ok(Node::Set(literal(c, self.flags)))
            }
        }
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
                Escaped::Set(class::multi_char_escape(c).expect("a multi-character escape"))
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
                let set = class::property(&name).ok_or_else(|| {
                    (
                        format!(
                            "unknown character property {name:?} (a general category such as Lu \
                             or a block such as IsBasicLatin)"
                        ),
                        name_start,
                    )
                })?;
                Escaped::Set(if c == 'P' { set.negate() } else { set })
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

    /// A character class expression after its `[`, up to and including its `]`.
    fn class_expr(&mut self) -> Result<CharSet, SyntaxError> {
        let open = self.pos - 1;
        let negated = self.peek() == Some('^') && self.peek_at(1) != Some(']') && self.eat('^');
        let mut set = CharSet::empty();
        let mut first = true;
        loop {
            let Some(c) = self.peek() else {
                return Err(("unterminated character class (expected ']')".into(), open));
            };
            match c {
                ']' if !first => {
                    self.pos += 1;
                    break;
                }
                '-' if self.peek_at(1) == Some('[') => {
                    if first {
                        return Err(
                            self.error("a character class subtraction needs a group before it")
                        );
                    }
                    self.pos += 2;
                    let minus = self.class_expr()?;
                    if !self.eat(']') {
                        return Err(self.error("a class subtraction must end its character class"));
                    }
                    let base = if negated { set.negate() } else { set };
                    return Ok(base.subtract(&minus));
                }
                '[' => return Err(self.error("'[' must be escaped inside a character class")),
                ']' => return Err(self.error("empty character class")),
                _ => {}
            }
            let item = self.class_item(first)?;
            set = set.union(&item);
            first = false;
        }
        Ok(if negated { set.negate() } else { set })
    }

    /// One range, character or escape of a character class.
    fn class_item(&mut self, first: bool) -> Result<CharSet, SyntaxError> {
        let start = self.pos;
        let lo = match self.peek().expect("an item") {
            '\\' => match self.escape(true)? {
                Escaped::Set(s) => return Ok(s),
                Escaped::Char(c) => c,
            },
            '-' => {
                self.pos += 1;
                // A '-' is a literal at the start or the end of a group.
                if first || self.peek() == Some(']') {
                    return Ok(literal('-', self.flags));
                }
                return Err((
                    "'-' must be escaped inside a character class unless it starts or ends it"
                        .into(),
                    start,
                ));
            }
            c => {
                self.pos += 1;
                c
            }
        };
        if self.peek() == Some('-') && !matches!(self.peek_at(1), Some(']') | Some('[') | None) {
            self.pos += 1;
            let hi = match self.peek().expect("a range end") {
                '\\' => match self.escape(true)? {
                    Escaped::Char(c) => c,
                    Escaped::Set(_) => {
                        return Err((
                            "a range must end with a single character, not a class escape".into(),
                            start,
                        ));
                    }
                },
                c @ ('-' | '[') => {
                    return Err(self.error(format!("{c:?} must be escaped as the end of a range")));
                }
                c => {
                    self.pos += 1;
                    c
                }
            };
            if hi < lo {
                return Err((format!("range {lo:?}-{hi:?} is out of order"), start));
            }
            let range = CharSet::range(lo as u32, hi as u32);
            return Ok(if self.flags.case_insensitive {
                range.with_case_variants()
            } else {
                range
            });
        }
        Ok(literal(lo, self.flags))
    }
}

/// What an escape denotes: one character, or a set (a multi-character or category escape).
enum Escaped {
    Char(char),
    Set(CharSet),
}

impl Escaped {
    fn into_set(self, flags: Flags) -> CharSet {
        match self {
            Escaped::Char(c) => literal(c, flags),
            Escaped::Set(s) => s,
        }
    }
}
