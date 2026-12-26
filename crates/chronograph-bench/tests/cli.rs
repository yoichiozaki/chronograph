//! The command line of the harness, run as a process: whoever consumes its JSON must not get a document
//! of a campaign that measured nothing or something else than it was asked for.

use std::process::{Command, Output};

use serde_json::Value;

fn bench(args: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_chronograph-bench"))
        .args(args.split_whitespace())
        .output()
        .expect("the harness starts")
}

#[test]
fn invalid_campaigns_end_with_the_usage_and_without_a_document() {
    let out = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("campaign.json");
    std::fs::write(&out, "an earlier result").unwrap();
    for args in [
        "indexes --scenarios 0",
        "run --scenarios 0",
        "run --family retain --retain-limit 0",
        "run --method BROKEN --scenarios 1",
        "run --cohorts insert --scenarios 1",
        "run --kind conn --cohorts local --scenarios 1",
        "indexes --cohorts delete",
        "storage --edits 0",
        "rdf --rep 0",
        "sparql --entities 0",
        "revert --merges 0",
        "campaign",
    ] {
        let result = bench(&format!("{args} --out {}", out.display()));
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(2), "{args}: {stderr}");
        assert!(
            stderr.starts_with("error: ") && stderr.contains("usage:"),
            "{args}: {stderr}"
        );
        assert!(result.stdout.is_empty(), "{args}");
        let kept = std::fs::read_to_string(&out).unwrap();
        assert_eq!(kept, "an earlier result", "{args}");
    }
}

#[test]
fn an_index_document_is_verified_only_if_its_results_were_compared() {
    for (verify, verified) in [("all", true), ("none", false)] {
        let result = bench(&format!(
            "indexes --index cores --scenarios 1 --verify {verify}"
        ));
        assert!(result.status.success(), "{result:?}");
        let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(doc["verified"], verified);
        for cohort in doc["cohorts"].as_array().unwrap() {
            assert_eq!(cohort["records"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn plans_of_both_kinds_are_exported_without_naming_cohorts() {
    for (kind, cohorts) in [
        ("sssp", ["delete", "local"]),
        ("conn", ["delete", "insert"]),
    ] {
        let result = bench(&format!("export --kind {kind} --scenarios 1"));
        assert!(result.status.success(), "{result:?}");
        let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
        let plans = doc["cohorts"].as_object().unwrap();
        assert_eq!(plans.keys().collect::<Vec<_>>(), cohorts);
    }
}
