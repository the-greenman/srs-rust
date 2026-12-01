//! srs-rust#1275: `repo agent-index` options leave out core-package types and counts,
//! and the default output is unchanged.

use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn srs(dir: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_srs"))
        .args(args)
        .current_dir(dir)
        .env_remove("SRS_ACTOR")
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true, "{args:?}: {v}");
    v
}

#[test]
fn agent_index_options() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    srs(d, &["repo", "create", "--namespace", "com.example.idx"]);

    let plain = srs(d, &["repo", "agent-index"]);
    let rendered = plain["payload"]["rendered"].as_str().unwrap();
    assert!(rendered.contains("Contents:"));
    assert!(rendered.contains("com.semanticops.core/"));
    assert!(plain["payload"]["agentIndex"]["totalInstances"].is_number());

    let trimmed = srs(
        d,
        &["repo", "agent-index", "--exclude-core-types", "--no-counts"],
    );
    let rendered = trimmed["payload"]["rendered"].as_str().unwrap();
    assert!(!rendered.contains("Contents:"));
    assert!(!rendered.contains("com.semanticops.core/"));
    let idx = &trimmed["payload"]["agentIndex"];
    for k in ["totalInstances", "records", "notes"] {
        assert!(idx.get(k).is_none(), "{k} must be absent");
    }
}
