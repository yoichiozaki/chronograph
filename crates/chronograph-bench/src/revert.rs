//! `chronograph-bench revert`: the cost of `revert` on long histories, and the metadata that merge
//! records keep alive.
//!
//! The histories are generated in code (no random numbers); every commit adds one node, so no
//! revert conflicts.
//!
//! * `ancestor`: a linear history of `--commits` commits; `revert` on the tip of the commit at
//!   distance 1, 100, 10,000 and of the oldest one after the root, so that finding it visits
//!   that many versions plus one.
//! * `merged`: `--merges` rounds, each a commit on the main line and a side branch of four
//!   commits from the same version, merged into it; `revert` on the final tip of the last side
//!   commit of the newest, the middle and the oldest round. Finding it visits every version
//!   newer than it (six per later round).
//! * Both against the same change applied by hand: `apply_diff(diff(commit, parent))` on a
//!   branch of the tip and a commit, with the change computed outside the timed block.
//! * `retained`: the heap bytes that the final tip of `merged` holds once every other handle is
//!   dropped (its graph and its metadata, including the merged side branches' when merges record
//!   them), measured with the counting allocator; and the time to drop each history's last owner
//!   (once).
//!
//! A refused revert (`LineageError`, as before merges recorded the version they merged) is
//! reported as such. Every successful revert's content is checked against the change applied by
//! hand, outside the timed blocks.

use std::hint::black_box;
use std::time::Instant;

use chronograph_core::{Graph, Snapshot, diff, merge, revert};
use serde_json::{Value, json};

use crate::memory;

fn median(mut xs: Vec<f64>) -> f64 {
    xs.sort_by(f64::total_cmp);
    xs[xs.len() / 2]
}

/// Median microseconds of `reps` runs of `f`.
fn micros<T>(reps: usize, mut f: impl FnMut() -> T) -> f64 {
    let mut xs = Vec::with_capacity(reps);
    for _ in 0..reps {
        let t = Instant::now();
        black_box(f());
        xs.push(t.elapsed().as_secs_f64() * 1e6);
    }
    median(xs)
}

/// Times `revert(tip, commit)` against the commit's change applied by hand, and checks that both
/// give the same content.
fn measure(
    tip: &Snapshot,
    commit: &Snapshot,
    parent: &Snapshot,
    reps: usize,
) -> Result<Value, String> {
    let change = diff(commit, parent).map_err(|e| e.to_string())?;
    let by_hand = |tip: &Snapshot| {
        let mut w = tip.branch();
        w.apply_diff(&change).map(|()| w.commit("by hand"))
    };
    let expected = by_hand(tip).map_err(|e| e.to_string())?;
    let hand_us = micros(reps, || by_hand(tip));
    match revert(tip, commit.version_id(), "revert") {
        Err(e) => Ok(json!({"refused": e.to_string(), "by_hand_us": hand_us})),
        Ok(r) => {
            if r.content_digest() != expected.content_digest() {
                return Err(format!(
                    "revert of {} differs from the change applied by hand",
                    commit.version_id()
                ));
            }
            let revert_us = micros(reps, || revert(tip, commit.version_id(), "revert"));
            Ok(json!({"revert_us": revert_us, "by_hand_us": hand_us}))
        }
    }
}

pub fn main(args: Vec<String>) -> Result<(Value, Option<String>), String> {
    let (mut commits, mut merges, mut reps, mut out) = (100_000usize, 1_000usize, 7usize, None);
    let mut it = args.into_iter();
    while let Some(flag) = it.next() {
        let val = it.next().ok_or(format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--commits" => commits = val.parse().map_err(|e| format!("--commits: {e}"))?,
            "--merges" => merges = val.parse().map_err(|e| format!("--merges: {e}"))?,
            "--rep" => reps = val.parse().map_err(|e| format!("--rep: {e}"))?,
            "--out" => out = Some(val),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    if reps == 0 || commits < 2 || merges == 0 {
        return Err("--rep and --merges must be at least 1, --commits at least 2".into());
    }

    // A linear history: the version at depth i adds node v{i}.
    let distances: Vec<usize> = [1, 100, 10_000, commits - 1]
        .into_iter()
        .filter(|&d| d < commits)
        .collect();
    let mut g = Graph::directed();
    let mut kept = vec![g.commit("root")];
    for i in 1..=commits {
        g.add_node(&format!("v{i}")).map_err(|e| e.to_string())?;
        let s = g.commit("");
        // Keep the targets and their parents only.
        if distances
            .iter()
            .any(|&d| i + d == commits || i + d + 1 == commits)
        {
            kept.push(s.clone());
        }
        if i == commits {
            kept.push(s);
        }
    }
    let tip = kept.last().expect("the tip").clone();
    let at_depth = |depth: u64| kept.iter().find(|s| s.depth() == depth).cloned();
    let mut ancestor = Vec::new();
    for &d in &distances {
        let depth = tip.depth() - d as u64;
        let (commit, parent) = (
            at_depth(depth).ok_or("a target")?,
            at_depth(depth - 1).ok_or("a parent")?,
        );
        let mut row = measure(&tip, &commit, &parent, reps)?;
        row["distance"] = json!(d);
        row["visited"] = json!(d + 1);
        ancestor.push(row);
    }
    // Dropping the last owner of the whole chain (once).
    drop((g, kept));
    let t = Instant::now();
    drop(tip);
    let ancestor_drop_us = t.elapsed().as_secs_f64() * 1e6;

    // Rounds of merges: a main commit, and a side branch of four commits merged into it.
    let before = memory::live();
    let mut g = Graph::directed();
    let mut tip = g.commit("root");
    drop(g);
    let rounds = [merges - 1, merges / 2, 0];
    let mut targets = Vec::new();
    for r in 0..merges {
        let mut side = tip.branch();
        let mut parent = tip.clone();
        for j in 0..4 {
            side.add_node(&format!("s{r}-{j}"))
                .map_err(|e| e.to_string())?;
            let s = side.commit("");
            if j == 3 && rounds.contains(&r) {
                targets.push((r, s.clone(), parent.clone()));
            }
            parent = s;
        }
        let mut main = tip.branch();
        main.add_node(&format!("m{r}")).map_err(|e| e.to_string())?;
        tip = merge(&main.commit(""), &parent, "merge").map_err(|e| e.to_string())?;
    }
    let mut merged = Vec::new();
    for (r, commit, parent) in &targets {
        let mut row = measure(&tip, commit, parent, reps)?;
        row["round"] = json!(r);
        row["visited"] = json!(6 * (merges - 1 - r) + 3);
        merged.push(row);
    }
    drop(targets);
    let held = memory::live().saturating_sub(before);
    let t = Instant::now();
    drop(tip);
    let merged_drop_us = t.elapsed().as_secs_f64() * 1e6;
    let after = memory::live().saturating_sub(before);
    let doc = json!({
        "schema": "chronograph-bench-revert/1",
        "commits": commits,
        "merges": merges,
        "rep": reps,
        "ancestor": ancestor,
        "ancestor_drop_us": ancestor_drop_us,
        "merged": merged,
        "merged_drop_us": merged_drop_us,
        "retained": {
            "tip_bytes": held.saturating_sub(after),
            "versions": 1 + 6 * merges,
            "side_commits": 4 * merges,
        },
    });
    Ok((doc, out))
}
