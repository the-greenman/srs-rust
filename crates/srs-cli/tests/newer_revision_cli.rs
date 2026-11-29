//! A repository newer than the build is refused by the CLI with the stable code
//! `data-model-revision-too-new`, for a read and for a write (srs-rust#1736, C-011).

use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

fn srs(dir: &std::path::Path, args: &[&str], stdin: &str) -> Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_srs"))
        .args(args)
        .current_dir(dir)
        .env_remove("SRS_ACTOR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "bad output ({e}): {} / {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn code(v: &Value) -> &str {
    assert_eq!(v["ok"], false, "{v}");
    v["errors"][0]["code"].as_str().unwrap()
}

#[test]
fn every_command_refuses_a_repository_newer_than_the_build() {
    let temp = tempfile::tempdir().unwrap();
    let created = srs(
        temp.path(),
        &["repo", "create", "--namespace", "com.example.newer"],
        "",
    );
    assert_eq!(created["ok"], true, "{created}");

    let manifest_path = temp.path().join("manifest.json");
    let mut m: Value = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    let current = m["dataModelRevision"].as_u64().unwrap();
    m["dataModelRevision"] = serde_json::json!(current + 1);
    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&m).unwrap()).unwrap();

    const EXPECTED: &str = "data-model-revision-too-new";
    let note = r#"{"title":"T","sections":[{"name":"intro","content":"text"}]}"#;
    assert_eq!(code(&srs(temp.path(), &["note", "create"], note)), EXPECTED);
    assert_eq!(code(&srs(temp.path(), &["repo", "map"], "")), EXPECTED);
    assert_eq!(code(&srs(temp.path(), &["repo", "validate"], "")), EXPECTED);
    assert_eq!(
        code(&srs(temp.path(), &["repo", "migrations"], "")),
        EXPECTED
    );
    assert_eq!(code(&srs(temp.path(), &["repo", "doctor"], "")), EXPECTED);
    assert_eq!(
        code(&srs(temp.path(), &["repo", "doctor", "--fix"], "")),
        EXPECTED
    );
    for id in [
        "tier1-removal",
        "rfc043-container-entries",
        "rfc038-storage",
    ] {
        assert_eq!(
            code(&srs(
                temp.path(),
                &["repo", "apply-migration", "--id", id],
                ""
            )),
            EXPECTED,
            "{id}"
        );
    }
    let after: Value = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    assert_eq!(after, m, "no command may restamp a newer manifest");
    assert!(
        !temp.path().join("notes").exists()
            || std::fs::read_dir(temp.path().join("notes"))
                .unwrap()
                .next()
                .is_none(),
        "the refused create must write nothing"
    );
}
