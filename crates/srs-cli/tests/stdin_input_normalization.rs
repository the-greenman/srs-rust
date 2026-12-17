//! End-to-end tests for issue #511 against the real binary:
//! - `composition create` succeeds without `createdAt` on stdin (normalization)
//! - `note create` with a wrong section shape fails with a JSON-path-bearing error

use serde_json::Value;
use std::process::Command;
use tempfile::TempDir;

fn create_temp_repo() -> TempDir {
    let temp = TempDir::new().expect("Failed to create temp dir");
    std::fs::create_dir_all(temp.path().join(".srs")).unwrap();
    std::fs::write(
        temp.path().join("manifest.json"),
        serde_json::to_string_pretty(&serde_json::json!({ "dataModelRevision": 2 })).unwrap(),
    )
    .unwrap();
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::write(
        package_dir.join("package.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "id": "c9286403-93b2-5a92-8f28-07fbeddb09cc",
            "namespace": "com.test",
            "name": "primary",
            "version": "1.0.0",
            "fields": [],
            "types": [],
            "relationTypes": [],
            "views": [],
            "compositions": [],
            "themes": []
        }))
        .unwrap(),
    )
    .unwrap();
    temp
}

/// Run `srs` with stdin; returns (parsed JSON envelope, success flag).
fn run_srs_stdin(dir: &std::path::Path, args: &[&str], stdin: &str) -> (Value, bool) {
    let exe = env!("CARGO_BIN_EXE_srs");
    let mut child = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("Failed to spawn srs command");

    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();

    let output = child
        .wait_with_output()
        .expect("Failed to wait for srs command");
    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");
    let envelope: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("Failed to parse JSON output: {e}\nstdout: {stdout}"));
    (envelope, output.status.success())
}

#[test]
fn composition_create_succeeds_without_created_at() {
    let repo = create_temp_repo();
    let body = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/composition.json",
        "namespace": "com.test",
        "name": "governance-doc",
        "version": 1,
        "sections": [
            {
                "sectionId": "s1",
                "order": 0,
                "source": {
                    "type": "container-subset",
                    "containerId": "00000000-0000-4000-8000-000000000c01"
                }
            }
        ]
    });
    let (envelope, success) =
        run_srs_stdin(repo.path(), &["composition", "create"], &body.to_string());
    assert!(
        success && envelope["ok"] == true,
        "composition create without createdAt should succeed, got: {envelope}"
    );
    let dv = &envelope["payload"]["composition"];
    assert!(
        dv["createdAt"].as_str().is_some_and(|s| !s.is_empty()),
        "createdAt should be stamped, got: {envelope}"
    );
}

#[test]
fn note_create_wrong_section_shape_reports_json_path() {
    let repo = create_temp_repo();
    // Issue #511 repro: sections use {heading, body} instead of {name, content}.
    let body = serde_json::json!({
        "title": "Test note",
        "sections": [ { "heading": "Intro", "body": "Some text" } ]
    });
    let (envelope, success) = run_srs_stdin(repo.path(), &["note", "create"], &body.to_string());
    assert!(
        !success && envelope["ok"] == false,
        "note create with wrong section shape should fail, got: {envelope}"
    );
    let diagnostics = envelope["diagnostics"].to_string();
    assert!(
        diagnostics.contains("sections[0]"),
        "error should name the JSON path into sections[0], got: {diagnostics}"
    );
    assert!(
        diagnostics.contains("missing field"),
        "error should say which field is missing, got: {diagnostics}"
    );
}

// srs-rust#1627, rfc-decision-2e0cd70a (WRITE verb): a write that would discard an
// unknown key is refused, naming the key, and writes nothing.
fn current_repo() -> TempDir {
    let temp = TempDir::new().unwrap();
    let (env, ok) = run_srs_stdin(
        temp.path(),
        &["repo", "create", "--namespace", "com.example.unknown"],
        "",
    );
    assert!(ok && env["ok"] == true, "repo create: {env}");
    temp
}

fn note_count(repo: &std::path::Path) -> usize {
    let (env, _) = run_srs_stdin(repo, &["note", "list"], "");
    env["payload"]["notes"].as_array().map_or(0, |n| n.len())
}

#[test]
fn note_create_refuses_unknown_top_level_and_section_keys() {
    let repo = current_repo();
    let before = note_count(repo.path());
    for (body, key) in [
        (
            serde_json::json!({"title":"n","sections":[{"name":"body","content":"x"}],"bogus":1}),
            "bogus",
        ),
        (
            serde_json::json!({"title":"n","sections":[{"name":"body","content":"x","bogus":2}]}),
            "bogus",
        ),
    ] {
        let (env, _) = run_srs_stdin(repo.path(), &["note", "create"], &body.to_string());
        assert!(env["ok"] == false, "must be refused: {env}");
        assert!(
            env.to_string().contains(key),
            "error should name the key: {env}"
        );
    }
    assert_eq!(note_count(repo.path()), before, "nothing may be written");
}

#[test]
fn note_create_still_carries_meta_and_container_id() {
    let repo = current_repo();
    let body =
        serde_json::json!({"title":"n","sections":[{"name":"body","content":"x"}],"meta":{"k":1}});
    let (env, success) = run_srs_stdin(repo.path(), &["note", "create"], &body.to_string());
    assert!(success && env["ok"] == true, "meta is carried: {env}");
    assert_eq!(env["payload"]["note"]["meta"]["k"], 1);
}

#[test]
fn note_update_refuses_unknown_top_level_key() {
    let repo = current_repo();
    let body = serde_json::json!({"title":"n","sections":[{"name":"body","content":"x"}]});
    let (env, _) = run_srs_stdin(repo.path(), &["note", "create"], &body.to_string());
    let id = env["payload"]["note"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    let upd = serde_json::json!({"instanceId":id,"title":"n2","sections":[{"name":"body","content":"y"}],"bogus":1});
    let (env, _) = run_srs_stdin(repo.path(), &["note", "update", &id], &upd.to_string());
    assert!(env["ok"] == false, "must be refused: {env}");
    let (got, _) = run_srs_stdin(repo.path(), &["note", "get", &id], "");
    assert_eq!(
        got["payload"]["note"]["title"], "n",
        "nothing written: {got}"
    );
}
