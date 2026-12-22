//! Compilation to a program of a Pike VM, and leftmost-first matching with capture slots in time
//! linear in the input (Thompson's construction; Pike's VM keeps one thread per instruction).

use super::class::CharSet;
use super::parse::{Flags, Node};

/// Instructions beyond this make the pattern "too large" (counted repetitions are expanded).
pub(super) const MAX_INSTRUCTIONS: usize = 100_000;

#[derive(Clone, Debug)]
pub(super) enum Inst {
    /// One character of `sets[i]`.
    Set(usize),
    /// One character equal to the given one.
    Char(char),
    /// One character other than `\n` and `\r`, or any character with `true`.
    Any(bool),
    /// Continue at both, preferring the first.
    Split(usize, usize),
    Jmp(usize),
    Save(usize),
    Assert(Look),
    Match,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Look {
    StartText,
    EndText,
    /// `^` with the `m` flag: the start, or after a `\n` that is not the last character.
    StartLine,
    /// `$` with the `m` flag: before a `\n`, or the end if the text does not end with `\n`.
    EndLine,
}

impl Look {
    fn holds(self, text: &str, pos: usize) -> bool {
        let b = text.as_bytes();
        match self {
            Look::StartText => pos == 0,
            Look::EndText => pos == b.len(),
            Look::StartLine => pos == 0 || (b[pos - 1] == b'\n' && pos < b.len()),
            Look::EndLine => {
                (pos < b.len() && b[pos] == b'\n') || (pos == b.len() && b.last() != Some(&b'\n'))
            }
        }
    }
}

/// A compiled program: instructions and the character sets they test.
#[derive(Clone, Debug)]
pub(super) struct Program {
    pub(super) insts: Vec<Inst>,
    pub(super) sets: Vec<CharSet>,
    /// Capture slots: two per group, group 0 included.
    pub(super) slots: usize,
}

struct Compiler {
    insts: Vec<Inst>,
    sets: Vec<CharSet>,
    flags: Flags,
}

impl Compiler {
    fn push(&mut self, inst: Inst) -> Result<usize, String> {
        if self.insts.len() >= MAX_INSTRUCTIONS {
            return Err(format!(
                "the pattern is too large (more than {MAX_INSTRUCTIONS} instructions once \
                 counted repetitions are expanded)"
            ));
        }
        self.insts.push(inst);
        Ok(self.insts.len() - 1)
    }

    fn patch(&mut self, at: usize, target: usize) {
        match &mut self.insts[at] {
            Inst::Jmp(t) => *t = target,
            Inst::Split(_, b) => *b = target,
            _ => unreachable!("only jumps and splits are patched"),
        }
    }

    fn node(&mut self, n: &Node) -> Result<(), String> {
        match n {
            Node::Empty => {}
            Node::Set(set) => {
                if let Some(c) = set.as_single() {
                    self.push(Inst::Char(c))?;
                } else {
                    self.sets.push(set.clone());
                    self.push(Inst::Set(self.sets.len() - 1))?;
                }
            }
            Node::Dot => {
                self.push(Inst::Any(self.flags.dot_all))?;
            }
            Node::Start => {
                let look = if self.flags.multi_line {
                    Look::StartLine
                } else {
                    Look::StartText
                };
                self.push(Inst::Assert(look))?;
            }
            Node::End => {
                let look = if self.flags.multi_line {
                    Look::EndLine
                } else {
                    Look::EndText
                };
                self.push(Inst::Assert(look))?;
            }
            Node::Group(inner, number) => match number {
                Some(k) => {
                    self.push(Inst::Save(2 * k))?;
                    self.node(inner)?;
                    self.push(Inst::Save(2 * k + 1))?;
                }
                None => self.node(inner)?,
            },
            Node::Concat(items) => {
                for item in items {
                    self.node(item)?;
                }
            }
            Node::Alt(branches) => {
                let mut exits = Vec::new();
                for (i, b) in branches.iter().enumerate() {
                    if i + 1 < branches.len() {
                        let split = self.push(Inst::Split(0, 0))?;
                        let body = self.insts.len();
                        self.insts[split] = Inst::Split(body, 0);
                        self.node(b)?;
                        exits.push(self.push(Inst::Jmp(0))?);
                        let next = self.insts.len();
                        self.patch(split, next);
                    } else {
                        self.node(b)?;
                    }
                }
                let end = self.insts.len();
                for e in exits {
                    self.patch(e, end);
                }
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
            } => {
                for _ in 0..*min {
                    self.node(node)?;
                }
                match max {
                    None => {
                        // L: split body, exit; body; jmp L
                        let split = self.push(Inst::Split(0, 0))?;
                        self.node(node)?;
                        self.push(Inst::Jmp(split))?;
                        let exit = self.insts.len();
                        self.insts[split] = self.split(split + 1, exit, *greedy);
                    }
                    Some(max) => {
                        let mut splits = Vec::new();
                        for _ in *min..*max {
                            let split = self.push(Inst::Split(0, 0))?;
                            splits.push(split);
                            self.node(node)?;
                        }
                        let exit = self.insts.len();
                        for s in splits {
                            self.insts[s] = self.split(s + 1, exit, *greedy);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn split(&self, body: usize, exit: usize, greedy: bool) -> Inst {
        if greedy {
            Inst::Split(body, exit)
        } else {
            Inst::Split(exit, body)
        }
    }
}

pub(super) fn compile(node: &Node, groups: usize, flags: Flags) -> Result<Program, String> {
    let mut c = Compiler {
        insts: Vec::new(),
        sets: Vec::new(),
        flags,
    };
    c.push(Inst::Save(0))?;
    c.node(node)?;
    c.push(Inst::Save(1))?;
    c.push(Inst::Match)?;
    Ok(Program {
        insts: c.insts,
        sets: c.sets,
        slots: 2 * (groups + 1),
    })
}

/// The threads of one step: instructions in priority order, each with its capture slots.
struct Threads {
    dense: Vec<usize>,
    sparse: Vec<usize>,
    slots: Vec<Option<usize>>,
    width: usize,
}

impl Threads {
    fn new(n: usize, width: usize) -> Threads {
        Threads {
            dense: Vec::with_capacity(n),
            sparse: vec![0; n],
            slots: vec![None; n * width],
            width,
        }
    }

    fn contains(&self, pc: usize) -> bool {
        let i = self.sparse[pc];
        i < self.dense.len() && self.dense[i] == pc
    }

    fn insert(&mut self, pc: usize) {
        self.sparse[pc] = self.dense.len();
        self.dense.push(pc);
    }

    fn clear(&mut self) {
        self.dense.clear();
    }

    fn slots_of(&mut self, pc: usize) -> &mut [Option<usize>] {
        &mut self.slots[pc * self.width..(pc + 1) * self.width]
    }
}

enum Frame {
    Explore(usize),
    Restore(usize, Option<usize>),
}

impl Program {
    /// Follows the empty transitions from `pc` at `pos`, adding a thread for every instruction
    /// that consumes a character or matches, in priority order.
    fn add(
        &self,
        list: &mut Threads,
        pc: usize,
        pos: usize,
        text: &str,
        slots: &mut [Option<usize>],
        stack: &mut Vec<Frame>,
    ) {
        stack.push(Frame::Explore(pc));
        while let Some(frame) = stack.pop() {
            let pc = match frame {
                Frame::Restore(slot, old) => {
                    slots[slot] = old;
                    continue;
                }
                Frame::Explore(pc) => pc,
            };
            if list.contains(pc) {
                continue;
            }
            list.insert(pc);
            match self.insts[pc] {
                Inst::Jmp(t) => stack.push(Frame::Explore(t)),
                Inst::Split(a, b) => {
                    stack.push(Frame::Explore(b));
                    stack.push(Frame::Explore(a));
                }
                Inst::Save(k) => {
                    if k < slots.len() {
                        stack.push(Frame::Restore(k, slots[k]));
                        slots[k] = Some(pos);
                    }
                    stack.push(Frame::Explore(pc + 1));
                }
                Inst::Assert(look) => {
                    if look.holds(text, pos) {
                        stack.push(Frame::Explore(pc + 1));
                    }
                }
                Inst::Set(_) | Inst::Char(_) | Inst::Any(_) | Inst::Match => {
                    list.slots_of(pc).copy_from_slice(slots);
                }
            }
        }
    }

    fn step(&self, pc: usize, c: char) -> bool {
        match self.insts[pc] {
            Inst::Char(x) => x == c,
            Inst::Set(i) => self.sets[i].contains(c),
            Inst::Any(all) => all || (c != '\n' && c != '\r'),
            _ => false,
        }
    }

    /// The leftmost-first match starting at or after `start`, with `width` capture slots
    /// (0 to only test for a match, 2 for the match bounds, `self.slots` for every group).
    /// Returns whether a match was found; `out` receives its slots.
    pub(super) fn search(
        &self,
        text: &str,
        start: usize,
        width: usize,
        out: &mut [Option<usize>],
    ) -> bool {
        let n = self.insts.len();
        let mut clist = Threads::new(n, width);
        let mut nlist = Threads::new(n, width);
        let mut stack = Vec::new();
        let mut scratch = vec![None; width];
        let mut matched = false;
        let mut pos = start;
        loop {
            if !matched {
                scratch.iter_mut().for_each(|s| *s = None);
                self.add(&mut clist, 0, pos, text, &mut scratch, &mut stack);
            } else if clist.dense.is_empty() {
                break;
            }
            let next = text[pos..].chars().next();
            for i in 0..clist.dense.len() {
                let pc = clist.dense[i];
                if let Inst::Match = self.insts[pc] {
                    out[..width].copy_from_slice(clist.slots_of(pc));
                    matched = true;
                    if width == 0 {
                        return true;
                    }
                    // Lower-priority threads are cut off.
                    break;
                }
                if let Some(c) = next
                    && self.step(pc, c)
                {
                    scratch.copy_from_slice(clist.slots_of(pc));
                    self.add(
                        &mut nlist,
                        pc + 1,
                        pos + c.len_utf8(),
                        text,
                        &mut scratch,
                        &mut stack,
                    );
                }
            }
            let Some(c) = next else { break };
            pos += c.len_utf8();
            std::mem::swap(&mut clist, &mut nlist);
            nlist.clear();
        }
        matched
    }
}
