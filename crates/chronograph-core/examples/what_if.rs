//! The Tokyo what-if scenario from the README, in Rust.
//!
//! Run with `cargo run -p chronograph-core --example what_if`.

use chronograph_core::{Graph, Result, ShortestPaths, UpdateMode, diff};

fn main() -> Result<()> {
    let mut g = Graph::directed();
    for n in ["Tokyo", "Nagoya", "Osaka", "Fukuoka"] {
        g.add_node(n)?;
    }
    g.add_edge("Tokyo", "Nagoya", 3)?;
    g.add_edge("Nagoya", "Osaka", 2)?;
    g.add_edge("Tokyo", "Osaka", 9)?;
    g.add_edge("Osaka", "Fukuoka", 4)?;
    let base = g.commit("baseline");
    let paths = ShortestPaths::build(&base, "Tokyo")?;

    let mut express = base.branch();
    express.add_edge("Tokyo", "Fukuoka", 6)?;
    let express = express.commit("new link");

    let mut outage = base.branch();
    outage.remove_edge("Nagoya", "Osaka")?;
    let outage = outage.commit("closure");

    // Fresh recomputation on each branch.
    let fresh_fast = ShortestPaths::build(&express, "Tokyo")?;
    let fresh_slow = ShortestPaths::build(&outage, "Tokyo")?;
    // Index advanced from the baseline (incremental where possible).
    let fast = paths.at(&express)?;
    let slow = paths.at(&outage)?;

    assert_eq!(paths.distance_to("Fukuoka")?, Some(9));
    assert_eq!(fresh_fast.distance_to("Fukuoka")?, Some(6));
    assert_eq!(fresh_slow.distance_to("Fukuoka")?, Some(13));
    assert_eq!(fast.distance_to("Fukuoka")?, Some(6));
    assert_eq!(slow.distance_to("Fukuoka")?, Some(13));
    assert_eq!(fast.mode(), UpdateMode::Incremental);
    assert_eq!(slow.mode(), UpdateMode::Rebuild);
    // The parent version is unchanged by both branches.
    assert_eq!(base.edge_count(), 4);
    assert!(base.has_edge("Nagoya", "Osaka") && !base.has_edge("Tokyo", "Fukuoka"));
    assert_eq!(
        ShortestPaths::build(&base, "Tokyo")?.distance_to("Fukuoka")?,
        Some(9)
    );

    println!(
        "baseline {} -> Fukuoka: {:?}",
        base.version_id(),
        paths.distance_to("Fukuoka")?
    );
    println!(
        "express  {} -> Fukuoka: {:?} via {:?}",
        express.version_id(),
        fast.distance_to("Fukuoka")?,
        fast.path_to("Fukuoka")?
    );
    println!(
        "outage   {} -> Fukuoka: {:?} via {:?}",
        outage.version_id(),
        slow.distance_to("Fukuoka")?,
        slow.path_to("Fukuoka")?
    );
    println!("distance diff baseline->express: {:?}", paths.diff(&fast)?);
    println!("distance diff baseline->outage:  {:?}", paths.diff(&slow)?);
    println!(
        "structural diff express->outage: {:?}",
        diff(&express, &outage)?
    );
    println!("express stats: {:?}", fast.stats());
    println!("outage stats:  {:?}", slow.stats());
    Ok(())
}
