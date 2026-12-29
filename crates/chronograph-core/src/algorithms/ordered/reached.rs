//! What a search knows of the nodes that it has reached.

use std::cell::RefCell;

thread_local! {
    /// Memory that the searches of this thread have left for the next ones, all of it 0.
    static SPARE: RefCell<Vec<Vec<u32>>> = const { RefCell::new(Vec::new()) };
}

/// How many pieces of it a thread keeps at most, as a search from both ends takes two, and for how many nodes. So it is
/// never more than 32 MB.
const KEPT: (usize, usize) = (2, 1 << 22);

/// The nodes that a search has reached, each with a number: its place among them. What the search remembers of a node
/// lies in a list by this number. So a search that stays near its source costs the same in a graph of any size.
#[derive(Debug)]
pub(super) struct Reached {
    nodes: Vec<u32>,
    /// For every node of the graph its number plus 1, or 0.
    numbers: Vec<u32>,
}

impl Reached {
    /// None yet, of a graph with so many nodes.
    pub(super) fn new(nodes: usize) -> Reached {
        let spare = SPARE.with_borrow_mut(Vec::pop).unwrap_or_default();
        Reached {
            nodes: Vec::new(),
            numbers: if spare.len() < nodes {
                vec![0; nodes]
            } else {
                spare
            },
        }
    }

    /// Gives `v` the next number, unless it has one. Whether it had none.
    pub(super) fn insert(&mut self, v: u32) -> bool {
        let number = &mut self.numbers[v as usize];
        let new = *number == 0;
        if new {
            self.nodes.push(v);
            *number = self.nodes.len() as u32;
        }
        new
    }

    pub(super) fn number(&self, v: u32) -> Option<usize> {
        (self.numbers[v as usize] as usize).checked_sub(1)
    }

    /// The nodes by number.
    pub(super) fn nodes(&self) -> &[u32] {
        &self.nodes
    }

    pub(super) fn into_nodes(mut self) -> Vec<u32> {
        self.clear()
    }

    fn clear(&mut self) -> Vec<u32> {
        for &v in &self.nodes {
            self.numbers[v as usize] = 0;
        }
        std::mem::take(&mut self.nodes)
    }
}

impl Drop for Reached {
    fn drop(&mut self) {
        self.clear();
        let numbers = std::mem::take(&mut self.numbers);
        if numbers.len() <= KEPT.1 {
            SPARE.with_borrow_mut(|spare| {
                spare.truncate(KEPT.0 - 1);
                spare.push(numbers);
            });
        }
    }
}
