//! The program of a regular expression (Thompson's construction, see `super::parse`), and
//! leftmost-first matching with capture slots in time linear in the input (Pike's VM keeps one
//! thread per instruction).

use super::class::CharSet;

/// An instruction. The targets of jumps are relative to it.
#[derive(Clone, Debug)]
pub(super) enum Inst {
    /// One character of the set.
    Set(CharSet),
    /// One character equal to the given one.
    Char(char),
    /// One character other than `\n` and `\r`, or any character with `true`.
    Any(bool),
    /// Continue at both, preferring the first.
    Split(i32, i32),
    Jmp(i32),
    Save(usize),
    Assert(Look),
    Match,
}

/// The instruction that a jump at `pc` leads to.
fn target(pc: usize, offset: i32) -> usize {
    pc.wrapping_add_signed(offset as isize)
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

/// A compiled program.
#[derive(Clone, Debug)]
pub(super) struct Program {
    insts: Vec<Inst>,
    /// Capture slots: two per group, group 0 included.
    pub(super) slots: usize,
}

impl Program {
    /// The program that matches `code`, an expression with `groups` capturing groups, anywhere.
    pub(super) fn new(code: Vec<Inst>, groups: usize) -> Program {
        let mut insts = Vec::with_capacity(code.len() + 3);
        insts.push(Inst::Save(0));
        insts.extend(code);
        insts.extend([Inst::Save(1), Inst::Match]);
        Program {
            insts,
            slots: 2 * (groups + 1),
        }
    }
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
                Inst::Jmp(t) => stack.push(Frame::Explore(target(pc, t))),
                Inst::Split(a, b) => {
                    stack.push(Frame::Explore(target(pc, b)));
                    stack.push(Frame::Explore(target(pc, a)));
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
        match &self.insts[pc] {
            Inst::Char(x) => *x == c,
            Inst::Set(set) => set.contains(c),
            Inst::Any(all) => *all || (c != '\n' && c != '\r'),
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
