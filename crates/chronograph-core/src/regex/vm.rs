//! The program of a regular expression (Thompson's construction, see `super::parse`) and its
//! matcher, a Pike VM: threads read the text in step, in the order in which a backtracking
//! matcher would try them, and at most one waits at each instruction. A run is therefore linear in
//! the length of the text, however many matches it finds.

use std::collections::VecDeque;
use std::sync::Arc;

use super::class::CharSet;
use crate::cancel::Ticker;

/// Most positions that a matcher holds, which are 16 MiB: those of its threads, and those of matches that
/// a better one may still void.
pub(super) const MAX_POSITIONS: usize = 1 << 21;

/// The position of a group that did not take part in a match.
const NONE: usize = usize::MAX;

/// An instruction. The targets of jumps are relative to it.
#[derive(Clone, Debug)]
pub(super) enum Inst {
    /// One character of the set (shared by the copies of a repeated part).
    Set(Arc<CharSet>),
    /// One character equal to the given one.
    Char(char),
    /// One character other than `\n` and `\r`, or any character with `true`.
    Any(bool),
    /// Continue at both, preferring the first.
    Split(i32, i32),
    Jmp(i32),
    /// Position `2k` or `2k + 1` of group `k`: its start or its end.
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
    /// Instructions that read a character, where threads wait.
    readers: usize,
    groups: usize,
}

impl Program {
    /// The program that matches `code`, an expression with `groups` capturing groups, anywhere.
    pub(super) fn new(code: Vec<Inst>, groups: usize) -> Program {
        let mut insts = Vec::with_capacity(code.len() + 3);
        insts.push(Inst::Save(0));
        insts.extend(code);
        insts.extend([Inst::Save(1), Inst::Match]);
        let reads = |i: &&Inst| matches!(i, Inst::Set(_) | Inst::Char(_) | Inst::Any(_));
        Program {
            readers: insts.iter().filter(reads).count(),
            insts,
            groups,
        }
    }

    /// Number of instructions.
    pub(super) fn len(&self) -> usize {
        self.insts.len()
    }

    /// Whether the instruction at `pc` reads `c`.
    fn reads(&self, pc: usize, c: char) -> bool {
        match &self.insts[pc] {
            Inst::Char(x) => *x == c,
            Inst::Set(set) => set.contains(c),
            Inst::Any(all) => *all || (c != '\n' && c != '\r'),
            _ => false,
        }
    }
}

/// The threads that wait for the next character, by falling priority.
#[derive(Default)]
struct Threads {
    /// The instruction each one waits at.
    at: Vec<usize>,
    /// How many matches there are before the one each looks for.
    rank: Vec<usize>,
    /// The positions each one has captured.
    captures: Vec<usize>,
}

impl Threads {
    fn clear(&mut self) {
        self.at.clear();
        self.rank.clear();
        self.captures.clear();
    }
}

enum Frame {
    Visit(usize),
    /// Put a captured position back, on the way to an alternative.
    Restore(usize, usize),
}

/// Runs a program and captures some of its groups. The memory of a run is used for the next one.
pub(super) struct Matcher<'p> {
    program: &'p Program,
    /// Where a thread keeps the position of a `Save`, by its number (`NONE`: nowhere).
    places: Vec<usize>,
    /// Positions a thread keeps.
    width: usize,
    /// The threads at the current position, and those already at the next.
    now: Threads,
    next: Threads,
    /// The step in which each instruction was visited last.
    visited: Vec<u32>,
    step: u32,
    stack: Vec<Frame>,
    /// The positions captured by the thread that is followed.
    captures: Vec<usize>,
    ticker: Ticker,
}

impl<'p> Matcher<'p> {
    /// A matcher that captures `groups` (0 is the whole match), or `None` if that could take more
    /// than [`MAX_POSITIONS`]: two for every group and every instruction that reads a character, for
    /// the threads at one position and for those at the next.
    pub(super) fn new(program: &'p Program, groups: &[usize]) -> Option<Matcher<'p>> {
        let width = 2 * groups.len();
        if program.readers.saturating_mul(2 * width) > MAX_POSITIONS {
            return None;
        }
        let mut places = Vec::new();
        if width > 0 {
            places.resize(2 * (program.groups + 1), NONE);
            for (i, &group) in groups.iter().enumerate() {
                places[2 * group] = 2 * i;
                places[2 * group + 1] = 2 * i + 1;
            }
        }
        Some(Matcher {
            program,
            places,
            width,
            now: Threads::default(),
            next: Threads::default(),
            visited: vec![0; program.insts.len()],
            step: 0,
            stack: Vec::new(),
            captures: vec![NONE; width],
            ticker: Ticker::new(),
        })
    }

    /// Finds the leftmost match at or after byte `from` of `text` and calls `found` with the start and
    /// the end of every captured group, in the order given to [`Matcher::new`] (`usize::MAX` for one that
    /// did not take part). Returns whether there is a match.
    pub(super) fn first(
        &mut self,
        text: &str,
        from: usize,
        mut found: impl FnMut(&[usize]),
    ) -> bool {
        let mut any = false;
        self.run(text, from, None, |positions| {
            any = true;
            found(positions);
        });
        any
    }

    /// Finds every match at or after byte `from` of `text`, each one after the end of the one before, and
    /// calls `found` as [`Matcher::first`] does. The expression must not match the empty string.
    ///
    /// The search for the next match starts as soon as one is found, although a thread of a higher
    /// priority may still find a better match and void both. The new search has a lower priority than
    /// those threads and leaves out what one of them does already at the same position: if that leads to
    /// a match, the new search is void, and if not, it would have found nothing there either. (It misses
    /// nothing that the matching thread left unvisited: an instruction on the way to the end of a match is
    /// never on the way of a search that starts there, or the expression would match the empty string.)
    ///
    /// The matches that can still be void wait with their positions. If these and those of the threads
    /// are more than `limit`, the run gives up and returns `false`. `found` has had the matches before.
    pub(super) fn all(
        &mut self,
        text: &str,
        from: usize,
        limit: usize,
        found: impl FnMut(&[usize]),
    ) -> bool {
        let threads = self.program.readers * 2 * self.width;
        self.run(text, from, Some(limit.saturating_sub(threads)), found)
    }

    /// Finds one match, or all with `room` for the positions of those that can still be void. `false` if
    /// there is not enough.
    fn run(
        &mut self,
        text: &str,
        from: usize,
        room: Option<usize>,
        mut found: impl FnMut(&[usize]),
    ) -> bool {
        let width = self.width;
        // Matches reported, matches that may still be voided, and the captures of these.
        let mut certain = 0;
        let mut open = 0;
        let mut captured: VecDeque<usize> = VecDeque::new();
        let mut positions = Vec::with_capacity(width);
        let mut report = |captured: &mut VecDeque<usize>| {
            positions.clear();
            positions.extend(captured.drain(..width));
            found(&positions);
        };
        let mut at = from;
        let mut rest = text[from..].chars();
        #[cfg(test)]
        let held = count::Held::new();
        self.begin_step();
        loop {
            if room.is_some() || open == 0 {
                self.captures.fill(NONE);
                if self.follow(0, certain + open, at, text) {
                    captured.extend(&self.captures);
                    open += 1;
                }
            }
            #[cfg(test)]
            held.set(self.held() + captured.len());
            // Nothing can void a match that no thread is before.
            let ahead = self.next.rank.first().map_or(open, |rank| rank - certain);
            for _ in 0..ahead {
                report(&mut captured);
                if room.is_none() {
                    return true;
                }
            }
            certain += ahead;
            open -= ahead;
            if room.is_some_and(|room| captured.len() > room) {
                return false;
            }
            let Some(c) = rest.next() else { break };
            at += c.len_utf8();
            if let Some(rank) = self.read(c, at, text) {
                // The matches of the threads that this one cut off are void.
                open = rank - certain;
                captured.truncate(open * width);
                captured.extend(&self.captures);
                open += 1;
            }
        }
        for _ in 0..open {
            report(&mut captured);
        }
        true
    }

    /// The positions of the captured groups in the match from `start` to `end` that another run of the
    /// program has found.
    ///
    /// A match belongs to the first thread, by priority, of those that start there and find one at all.
    /// So the first that finds one at `end` is this thread, and what comes after `end` need not be read.
    pub(super) fn groups(&mut self, text: &str, start: usize, end: usize) -> &[usize] {
        #[cfg(test)]
        let held = count::Held::new();
        self.begin_step();
        self.captures.fill(NONE);
        self.follow(0, 0, start, text);
        let mut at = start;
        let mut found = false;
        for c in text[start..end].chars() {
            at += c.len_utf8();
            found = self.read(c, at, text).is_some();
            #[cfg(test)]
            held.set(self.held());
        }
        assert!(found, "another run has found this match");
        &self.captures
    }

    /// Lets the threads read `c`, which ends at byte `at`. If one of them finds a match, those after it,
    /// which have a lower priority, are cut off. Returns its rank then; its positions are in `captures`.
    fn read(&mut self, c: char, at: usize, text: &str) -> Option<usize> {
        #[cfg(test)]
        count::READ.set(count::READ.get() + 1);
        std::mem::swap(&mut self.now, &mut self.next);
        self.ticker.tick_by(1 + self.now.at.len());
        self.begin_step();
        for i in 0..self.now.at.len() {
            if !self.program.reads(self.now.at[i], c) {
                continue;
            }
            let captures = i * self.width..(i + 1) * self.width;
            self.captures.copy_from_slice(&self.now.captures[captures]);
            let rank = self.now.rank[i];
            if self.follow(self.now.at[i] + 1, rank, at, text) {
                return Some(rank);
            }
        }
        None
    }

    /// How many positions the threads hold.
    #[cfg(test)]
    fn held(&self) -> usize {
        self.now.captures.len() + self.next.captures.len()
    }

    fn begin_step(&mut self) {
        self.next.clear();
        self.step = self.step.checked_add(1).unwrap_or_else(|| {
            self.visited.fill(0);
            1
        });
    }

    /// Follows the empty transitions from `pc` at byte `at` and adds a thread to `next` for every
    /// instruction that reads a character, by falling priority. If the expression ends here, it
    /// stops and returns `true`: what it has not visited yet has a lower priority.
    fn follow(&mut self, pc: usize, rank: usize, at: usize, text: &str) -> bool {
        self.stack.push(Frame::Visit(pc));
        while let Some(frame) = self.stack.pop() {
            let pc = match frame {
                Frame::Restore(place, position) => {
                    self.captures[place] = position;
                    continue;
                }
                Frame::Visit(pc) => pc,
            };
            if self.visited[pc] == self.step {
                continue;
            }
            self.visited[pc] = self.step;
            match &self.program.insts[pc] {
                Inst::Jmp(offset) => self.stack.push(Frame::Visit(target(pc, *offset))),
                Inst::Split(first, second) => {
                    self.stack.push(Frame::Visit(target(pc, *second)));
                    self.stack.push(Frame::Visit(target(pc, *first)));
                }
                Inst::Save(k) => {
                    let place = self.places.get(*k).copied().unwrap_or(NONE);
                    if place != NONE {
                        let old = std::mem::replace(&mut self.captures[place], at);
                        self.stack.push(Frame::Restore(place, old));
                    }
                    self.stack.push(Frame::Visit(pc + 1));
                }
                Inst::Assert(look) => {
                    if look.holds(text, at) {
                        self.stack.push(Frame::Visit(pc + 1));
                    }
                }
                Inst::Set(_) | Inst::Char(_) | Inst::Any(_) => {
                    self.next.at.push(pc);
                    self.next.rank.push(rank);
                    self.next.captures.extend_from_slice(&self.captures);
                }
                Inst::Match => {
                    self.stack.clear();
                    return true;
                }
            }
        }
        false
    }
}

/// What the matchers of a test do.
#[cfg(test)]
pub(super) mod count {
    use std::cell::Cell;

    thread_local! {
        /// Positions that they hold, and the most that they held at once.
        static HELD: Cell<usize> = const { Cell::new(0) };
        pub(crate) static PEAK: Cell<usize> = const { Cell::new(0) };
        /// Characters that they have read.
        pub(crate) static READ: Cell<usize> = const { Cell::new(0) };
    }

    /// A run, with the positions that others held when it began.
    pub(super) struct Held(usize);

    impl Held {
        pub(super) fn new() -> Held {
            Held(HELD.get())
        }

        /// The run holds this many now.
        pub(super) fn set(&self, positions: usize) {
            HELD.set(self.0 + positions);
            PEAK.set(PEAK.get().max(HELD.get()));
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            HELD.set(self.0);
        }
    }
}
