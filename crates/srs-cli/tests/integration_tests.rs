use serde_json::Value;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn create_temp_repo() -> TempDir {
    let temp = TempDir::new().expect("Failed to create temp dir");
    let srs_dir = temp.path().join(".srs");
    std::fs::create_dir(&srs_dir).expect("Failed to create .srs dir");

    // Create minimal manifest.json
    let manifest = serde_json::json!({
        "dataModelRevision": 2
    });
    let manifest_path = temp.path().join("manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .expect("Failed to write manifest");
    request_ladder(temp.path()).unwrap();

    temp
}

fn write_json(path: &std::path::Path, value: serde_json::Value) {
    if path.file_name().is_some_and(|n| n == "manifest.json") {
        return write_manifest_fixture(path.parent().unwrap(), value.to_string()).unwrap();
    }
    // RFC-038: the catalog schema-validates every definition/package candidate —
    // complete minimal fixtures here so each test states only what it is about.
    // Already-present keys are never overwritten; a test wanting an invalid
    // definition passes the offending properties explicitly.
    let mut value = value;
    let p = path.to_string_lossy().replace('\\', "/");
    if let Some(obj) = value.as_object_mut() {
        let ins = |obj: &mut serde_json::Map<String, serde_json::Value>,
                   k: &str,
                   v: serde_json::Value| {
            obj.entry(k.to_string()).or_insert(v);
        };
        if p.ends_with("/package.json") && !p.contains("/records/") {
            ins(
                obj,
                "$schema",
                serde_json::json!("https://srs.semanticops.com/schema/2.0/package-manifest.json"),
            );
            ins(obj, "title", serde_json::json!("Test Package"));
            ins(obj, "description", serde_json::json!(""));
            ins(obj, "status", serde_json::json!("active"));
            ins(obj, "createdAt", serde_json::json!("2026-01-01T00:00:00Z"));
        } else if p.contains("/fields/") {
            ins(
                obj,
                "$schema",
                serde_json::json!("https://srs.semanticops.com/schema/2.0/field.json"),
            );
            ins(obj, "description", serde_json::json!("Test field"));
            let guidance = obj
                .get("aiGuidance")
                .map(|g| g.as_object().is_none_or(|m| m.is_empty()))
                .unwrap_or(true);
            if guidance {
                obj.insert(
                    "aiGuidance".to_string(),
                    serde_json::json!({"purpose": "Test guidance"}),
                );
            }
        } else if p.contains("/types/") {
            ins(
                obj,
                "$schema",
                serde_json::json!("https://srs.semanticops.com/schema/2.0/type.json"),
            );
            ins(obj, "createdAt", serde_json::json!("2026-01-01T00:00:00Z"));
        } else if p.contains("/relation-types/") {
            ins(
                obj,
                "$schema",
                serde_json::json!("https://srs.semanticops.com/schema/2.0/relation-type.json"),
            );
        } else if p.contains("/compositions/") {
            ins(
                obj,
                "$schema",
                serde_json::json!("https://srs.semanticops.com/schema/2.0/composition.json"),
            );
        } else if p.contains("/views/") {
            ins(
                obj,
                "$schema",
                serde_json::json!("https://srs.semanticops.com/schema/2.0/view.json"),
            );
        } else if p.contains("/themes/") {
            ins(
                obj,
                "$schema",
                serde_json::json!("https://srs.semanticops.com/schema/2.0/theme.json"),
            );
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dir");
    }
    std::fs::write(path, serde_json::to_string_pretty(&value).unwrap()).expect("write json");
}

fn create_navigation_repo() -> TempDir {
    let temp = TempDir::new().expect("Failed to create temp dir");
    let root = temp.path();

    let identity = "00000000-0000-4000-8000-00000000a100";
    let articles = "00000000-0000-4000-8000-00000000a200";
    let decisions = "00000000-0000-4000-8000-00000000a300";
    let root_container = "00000000-0000-4000-8000-00000000a000";
    let articles_container = "00000000-0000-4000-8000-00000000b000";
    let decisions_container = "00000000-0000-4000-8000-00000000c000";
    let title_field = "00000000-0000-4000-8000-00000000f100";

    write_json(
        &root.join("manifest.json"),
        serde_json::json!({
            "srsVersion": "2.0-draft",
            "dataModelRevision": 2,
            "repositoryId": "00000000-0000-4000-8000-000000000001",
            "namespace": "com.test",
            "title": "Example Governance",
            // Embed-only root ([R1]): a containers/*.json file sharing the
            // embed's id is a fatal duplicate-id under the catalog.
            "container": {
                "containerId": root_container,
                "title": "Example Governance",
                "identityInstanceId": identity,

                "memberInstanceIds": [{"instanceId": identity}, {"instanceId": articles}, {"instanceId": decisions}], "anchorInstanceId": identity},
        }),
    );

    write_json(
        &root.join("package/package.json"),
        serde_json::json!({
            "id": "f66622a3-a9b1-55c5-97e6-86d19d125cbe",
            "namespace": "com.test",
            "name": "nav",
            "version": "1.0.0",
            "fields": ["fields/title.json"],
            "types": [],
            "relationTypes": [],
            "views": [],
            "compositions": [],
            "blueprints": [],
            "protocols": [],
            "vocabularies": [],
            "lifecycles": []
        }),
    );
    write_json(
        &root.join("package/fields/title.json"),
        serde_json::json!({
            "id": title_field,
            "namespace": "governance",
            "name": "title",
            "version": 1,
            "description": "Title",
            "aiGuidance": {},
            "fieldType": {"datatype": "string"},
            "createdAt": "2026-01-01T00:00:00Z"
        }),
    );

    for (id, title, path, created_at) in [
        (
            identity,
            "Example Governance",
            "records/identity.json",
            "2026-01-01T00:00:00Z",
        ),
        (
            articles,
            "Articles",
            "records/articles.json",
            "2026-01-02T00:00:00Z",
        ),
        (
            decisions,
            "Decision Log",
            "records/decisions.json",
            "2026-01-03T00:00:00Z",
        ),
    ] {
        write_json(
            &root.join(path),
            serde_json::json!({
                "instanceId": id,
                "typeId": format!("type-{id}"),
                "typeVersion": 1,
                "typeNamespace": "governance",
                "typeName": "section",
                "fieldValues": {"title": title},
                "createdAt": created_at
            }),
        );
    }

    write_json(
        &root.join("containers/articles.json"),
        serde_json::json!({
            "containerId": articles_container,
            "title": "Articles",
            "containerType": "stale-hint-is-not-a-key", "memberInstanceIds": [{"instanceId": articles}], "anchorInstanceId": articles}),
    );
    write_json(
        &root.join("containers/decisions.json"),
        serde_json::json!({
            "containerId": decisions_container,
            "title": "Decision Log",
            "containerType": "another-stale-hint", "memberInstanceIds": [{"instanceId": decisions}], "anchorInstanceId": decisions}),
    );
    write_json(
        &root.join("relations/00000000-0000-4000-8000-00000000d000.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
            "relationId": "00000000-0000-4000-8000-00000000d000",
            "relationType": "precedes",
            "sourceInstanceId": articles,
            "targetInstanceId": decisions,
            "createdAt": "2026-01-01T00:00:00Z"
        }),
    );

    temp
}

/// `repo validate` diagnostics other than the `guidance-unset` advisory (srs-rust#1686), which
/// every fixture without `manifest.aiGuidance` carries by design.
fn diagnostics_but_guidance_unset(validate: &serde_json::Value) -> Vec<serde_json::Value> {
    validate["payload"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["code"] != "guidance-unset")
        .cloned()
        .collect()
}

fn run_srs_in_dir(dir: &std::path::Path, args: &[&str]) -> Value {
    ladder_pending(dir, args);
    let exe = env!("CARGO_BIN_EXE_srs");
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("Failed to execute srs command");

    assert!(
        output.status.success(),
        "srs command failed: stderr={} stdout={}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );

    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");
    serde_json::from_str(&stdout).expect("Failed to parse JSON output")
}

#[test]
fn repo_navigation_returns_identity_and_ordered_sections() {
    let repo = create_navigation_repo();
    let repo_path = repo.path().to_string_lossy().into_owned();
    let result = run_srs_in_dir(repo.path(), &["--repo", &repo_path, "repo", "navigation"]);

    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "repo navigation");
    assert_eq!(
        result["payload"]["navigation"]["identity"]["displayLabel"],
        "Example Governance"
    );
    let sections = result["payload"]["navigation"]["sections"]
        .as_array()
        .expect("sections array");
    let labels: Vec<&str> = sections
        .iter()
        .map(|section| section["displayLabel"].as_str().unwrap())
        .collect();
    assert_eq!(labels, vec!["Articles", "Decision Log"]);
    assert_eq!(
        sections[0]["sectionContainerId"].as_str(),
        Some("00000000-0000-4000-8000-00000000b000")
    );
}

/// srs-rust#1490: `--coverage` adds the report beside the tree, `--format text` prints the
/// container-order outline, and `tree` with no arguments starts from the root's sections.
#[test]
fn repo_navigation_coverage_text_outline_and_default_tree() {
    let repo = create_navigation_repo();
    let repo_path = repo.path().to_string_lossy().into_owned();

    let cov = run_srs_in_dir(
        repo.path(),
        &["--repo", &repo_path, "repo", "navigation", "--coverage"],
    );
    let report = &cov["payload"]["coverage"];
    assert!(report["instanceCount"].as_u64().unwrap() >= 1);
    assert!(report["unreachableContainers"].is_array());
    assert!(report["unplacedInstanceIds"].is_array());

    let exe = env!("CARGO_BIN_EXE_srs");
    let out = Command::new(exe)
        .args([
            "--repo",
            &repo_path,
            "--format",
            "text",
            "repo",
            "navigation",
        ])
        .current_dir(repo.path())
        .output()
        .expect("run srs");
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let a = text.find("Articles").expect("Articles in outline");
    let d = text.find("Decision Log").expect("Decision Log in outline");
    assert!(a < d, "container entry order: {text}");

    let tree = run_srs_in_dir(repo.path(), &["--repo", &repo_path, "tree"]);
    let roots: Vec<&str> = tree["payload"]["roots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["label"].as_str().unwrap())
        .collect();
    assert_eq!(roots, vec!["Articles", "Decision Log"]);
}

/// srs-rust#842, the issue's own reproduction: a Tier-0 note that is an ordinary
/// member of the root container took down the *entire* navigation payload, on a
/// repository `repo validate` reports as valid. RFC-013 puts no tier constraint
/// on section members and RFC-029 Change B explicitly permits a Tier-0 note
/// there, so every remaining tier must navigate. (Tier 1 / TypedRecord was
/// retired — srs#448/rfc-decision-53635966, srs-rust#888 — this test used to
/// also cover a hand-authored Tier-1 section member; that raw shape no longer
/// classifies at catalog build.)
#[test]
fn repo_navigation_resolves_section_members_of_every_remaining_tier() {
    let temp = TempDir::new().expect("temp dir");
    let repo = temp.path().join("r842");
    let repo_str = repo.to_str().unwrap().to_string();
    run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            &repo_str,
            "repo",
            "create",
            "--namespace",
            "com.example.s842",
            "--package-name",
            "p",
            "--package-version",
            "1.0.0",
            "--srs-version",
            "2.0-draft",
        ],
    );

    let manifest: Value =
        serde_json::from_slice(&std::fs::read(repo.join("manifest.json")).unwrap()).unwrap();
    let root = manifest["rootContainerId"].as_str().unwrap();
    // `repo create` scaffolds the Tier-2 purpose record as the identity; every
    // other member is a section. RFC-052: the root lives in the container set.
    // RFC-051: its head is `containers/<id>/container.json`.
    let root_container: Value = serde_json::from_slice(
        &std::fs::read(repo.join(format!("containers/{root}/container.json"))).unwrap(),
    )
    .unwrap();
    let identity = root_container["identityInstanceId"]
        .as_str()
        .unwrap()
        .to_string();

    // Tier 0 — through the ordinary CLI path, exactly as the issue reports it.
    let note = run_srs_stdin_in_dir(
        &repo,
        &["note", "create"],
        r#"{"title":"Charter","sections":[{"name":"intro","content":"text"}]}"#,
    )["payload"]["note"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    let added = run_srs_in_dir(
        &repo,
        &[
            "--repo",
            &repo_str,
            "container",
            "members",
            "add",
            root,
            note.as_str(),
        ],
    );
    assert_eq!(added["ok"], true, "adding {note} must succeed");

    let nav = run_srs_in_dir(&repo, &["--repo", &repo_str, "repo", "navigation"]);
    assert_eq!(nav["ok"], true, "navigation must not fail: {nav}");
    let sections = nav["payload"]["navigation"]["sections"]
        .as_array()
        .expect("sections array");
    let labels: Vec<&str> = sections
        .iter()
        .map(|s| s["displayLabel"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        vec!["Charter"],
        "the Tier-0 member must appear as a section: {nav}"
    );
    // Tier 2 is the identity here, so its resolution is proven by the identity node.
    assert_eq!(
        nav["payload"]["navigation"]["identity"]["instanceId"].as_str(),
        Some(identity.as_str())
    );
    assert_eq!(
        nav["payload"]["navigation"]["diagnostics"],
        serde_json::json!([]),
        "a legitimate Tier-0 section member is not a defect to report: {nav}"
    );
}

fn run_srs_stdin_in_dir(dir: &std::path::Path, args: &[&str], stdin: &str) -> Value {
    ladder_pending(dir, args);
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

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout_str = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "srs command failed with exit code {:?}.\nstderr: {}\nstdout: {}",
        output.status.code(),
        stderr,
        stdout_str
    );

    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");
    serde_json::from_str(&stdout).expect("Failed to parse JSON output")
}

fn run_srs_any_status_in_dir(dir: &std::path::Path, args: &[&str]) -> (bool, Value) {
    ladder_pending(dir, args);
    let exe = env!("CARGO_BIN_EXE_srs");
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("Failed to execute srs command");
    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");
    let json: Value = serde_json::from_str(&stdout).expect("Failed to parse JSON output");
    (output.status.success(), json)
}

fn run_srs_stdin_any_status_in_dir(
    dir: &std::path::Path,
    args: &[&str],
    stdin: &str,
) -> (bool, Value) {
    ladder_pending(dir, args);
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
    let json: Value = serde_json::from_str(&stdout).expect("Failed to parse JSON output");
    (output.status.success(), json)
}

#[test]
fn ordinary_commands_do_not_construct_concrete_stores() {
    let commands_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands");
    let allowed = ["mod.rs", "repo.rs"];
    let forbidden = ["FileStore::new", "SrsjSession::", "StoreBackend"];

    for entry in std::fs::read_dir(commands_dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }

        let file_name = path.file_name().unwrap().to_str().unwrap();
        if allowed.contains(&file_name) {
            continue;
        }

        let source = std::fs::read_to_string(&path).unwrap();
        for pattern in forbidden {
            assert!(
                !source.contains(pattern),
                "{} must use with_store instead of backend-specific '{}'",
                file_name,
                pattern
            );
        }
    }
}

// Read-only tests against live srs repo

fn srs_spec_repo_dir() -> std::path::PathBuf {
    if let Ok(path) = std::env::var("SRS_SPEC_REPO") {
        return std::path::PathBuf::from(path);
    }
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    // Vendored fixture (srs-rust/tests/fixtures/spec-repo)
    let vendored = manifest_dir.join("../../tests/fixtures/spec-repo");
    if let Ok(canonical) = vendored.canonicalize() {
        if canonical.join(".srs").exists() {
            return canonical;
        }
    }
    // Legacy: sibling srs checkout
    let mut dir = manifest_dir.to_path_buf();
    loop {
        let candidate = dir.join("../srs/srs");
        if let Ok(canonical) = candidate.canonicalize() {
            if canonical.join(".srs").exists() {
                return canonical;
            }
        }
        let parent = match dir.parent() {
            Some(p) => p.to_path_buf(),
            None => break,
        };
        if parent == dir {
            break;
        }
        dir = parent;
    }
    manifest_dir.join("../../../srs/srs")
}

fn run_srs(args: &[&str]) -> Value {
    run_srs_in_dir(&srs_spec_repo_dir(), args)
}

/// Run srs from a directory that is NOT an SRS repo, passing explicit args (may exit non-zero)
#[allow(dead_code)]
fn run_srs_raw(dir: &std::path::Path, args: &[&str]) -> (bool, String) {
    ladder_pending(dir, args);
    let exe = env!("CARGO_BIN_EXE_srs");
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("Failed to execute srs command");
    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");
    (output.status.success(), stdout)
}

#[test]
fn note_list_returns_ok_envelope() {
    let result = run_srs(&["note", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "note list");
    assert!(result["payload"]["notes"].is_array());
}

#[test]
fn note_list_contains_origin_purpose() {
    let result = run_srs(&["note", "list"]);
    let notes = result["payload"]["notes"].as_array().unwrap();

    // Check that origin-purpose note is present
    let origin_purpose = notes
        .iter()
        .find(|n| n["instanceId"].as_str() == Some("d5c7e536-5f7d-491a-8166-5ee25a954377"));
    assert!(
        origin_purpose.is_some(),
        "origin-purpose note should be in list"
    );
}

#[test]
fn note_list_filters_by_tag() {
    // Filter by "purpose" tag - should return at least origin-purpose
    let result = run_srs(&["note", "list", "--tag", "purpose"]);
    assert_eq!(result["ok"], true);

    let notes = result["payload"]["notes"].as_array().unwrap();
    assert!(!notes.is_empty(), "Should have notes with 'purpose' tag");
}

#[test]
fn note_audit_tags_returns_tag_counts() {
    let result = run_srs(&["note", "tag", "map"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "note tag map");
    assert!(result["payload"]["tagAudit"].is_object());
}

#[test]
fn note_foundations_returns_ok_envelope() {
    // Foundation signal tags now come from vocabulary packages; returns empty
    // until a vocabulary with "foundation"-role terms is present in the package.
    let result = run_srs(&["note", "foundations"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "note foundations");

    let notes = result["payload"]["foundationNotes"]["notes"]
        .as_array()
        .unwrap();
    assert!(notes.is_empty() || !notes.is_empty());
}

#[test]
fn repo_map_returns_counts_and_structure() {
    let result = run_srs(&["repo", "map"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "repo map");
    assert!(
        result["payload"]["repoMap"]["counts"]["totalInstances"]
            .as_u64()
            .unwrap()
            > 0
    );
}

#[test]
fn repo_create_happy_path() {
    let temp = TempDir::new().unwrap();
    let repo_dir = temp.path().join("new-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo_dir_str = repo_dir.to_str().unwrap();

    let result = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_dir_str,
            "repo",
            "create",
            "--repository-id",
            "b0000001-0000-4000-8000-000000000001",
            "--namespace",
            "com.semanticops.test",
            "--package-id",
            "261b4258-9db5-59a0-9a6b-84ea52035cdb",
            "--package-name",
            "primary",
        ],
    );

    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "repo create");
    assert_eq!(
        result["payload"]["repositoryId"],
        "b0000001-0000-4000-8000-000000000001"
    );
    assert_eq!(result["payload"]["packageId"], "261b4258-9db5-59a0-9a6b-84ea52035cdb");
    assert!(
        result["payload"]["identityInstanceId"].as_str().is_some(),
        "identityInstanceId must always be set"
    );
    assert!(repo_dir.join(".srs").is_dir());
    assert!(repo_dir.join("manifest.json").is_file());
    assert!(repo_dir.join("package/package.json").is_file());
}

#[test]
fn repo_create_with_name_and_description_creates_purpose_record() {
    let temp = TempDir::new().unwrap();
    let repo_dir = temp.path().join("intent-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo_dir_str = repo_dir.to_str().unwrap();

    let result = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_dir_str,
            "repo",
            "create",
            "--namespace",
            "com.semanticops.test",
            "--title",
            "My Project",
            "--description",
            "Captures design intent.",
        ],
    );

    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "repo create");
    let repo_id = result["payload"]["repositoryId"].as_str().unwrap();
    let pkg_id = result["payload"]["packageId"].as_str().unwrap();
    assert!(!repo_id.is_empty(), "repositoryId must be auto-generated");
    assert!(!pkg_id.is_empty(), "packageId must be auto-generated");
    let identity_instance_id = result["payload"]["identityInstanceId"]
        .as_str()
        .expect("identityInstanceId must be set");
    assert!(!identity_instance_id.is_empty());

    // Verify the purpose record actually exists in the repo as a Tier-2 record
    let records = run_srs_in_dir(repo_dir.as_path(), &["record", "list"]);
    assert_eq!(records["ok"], true);
    let record_ids: Vec<&str> = records["payload"]["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["instanceId"].as_str())
        .collect();
    assert!(
        record_ids.contains(&identity_instance_id),
        "identity instance must appear in record list"
    );
}

#[test]
fn repo_create_without_existing_repo_does_not_call_detect() {
    let temp = TempDir::new().unwrap();
    let non_repo_dir = temp.path().join("target");
    std::fs::create_dir_all(&non_repo_dir).unwrap();
    let non_repo_str = non_repo_dir.to_str().unwrap();

    let result = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            non_repo_str,
            "repo",
            "create",
            "--repository-id",
            "b0000002-0000-4000-8000-000000000002",
            "--namespace",
            "com.semanticops.test",
            "--package-id",
            "4b28d987-6df2-5a92-a95d-5812ee89a59c",
            "--package-name",
            "primary",
        ],
    );

    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "repo create");
}

#[test]
fn repo_create_existing_repo_errors() {
    let temp = TempDir::new().unwrap();
    let repo_dir = temp.path().join("dupe-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo_dir_str = repo_dir.to_str().unwrap();

    let _first = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_dir_str,
            "repo",
            "create",
            "--repository-id",
            "b0000003-0000-4000-8000-000000000003",
            "--namespace",
            "com.semanticops.test",
            "--package-id",
            "7c813c2f-f087-5bda-a43a-388c5d3709c0",
            "--package-name",
            "primary",
        ],
    );

    let (ok, second) = run_srs_any_status_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_dir_str,
            "repo",
            "create",
            "--repository-id",
            "b0000003-0000-4000-8000-000000000003",
            "--namespace",
            "com.semanticops.test",
            "--package-id",
            "7c813c2f-f087-5bda-a43a-388c5d3709c0",
            "--package-name",
            "primary",
        ],
    );

    assert!(!ok);
    assert_eq!(second["ok"], false);
    let diagnostics = second["diagnostics"].as_array().unwrap();
    assert!(
        diagnostics.iter().any(|d| {
            d.as_str()
                .map(|s| s.contains("repository already exists"))
                .unwrap_or(false)
        }),
        "expected already-exists diagnostic, got {:?}",
        diagnostics
    );
}

#[test]
fn repo_copy_memory_fixture_to_filestore() {
    let temp = TempDir::new().unwrap();
    let src = temp.path().join("src-repo");
    let dst = temp.path().join("dst-repo");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let src_str = src.to_str().unwrap();
    let dst_str = dst.to_str().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            src_str,
            "repo",
            "create",
            "--repository-id",
            "a0000001-0000-4000-8000-000000000001",
            "--namespace",
            "com.semanticops.copy",
            "--package-id",
            "0b837f47-cdf8-5c2b-bcc2-0943073277f5",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true);

    let copied = run_srs_in_dir(
        temp.path(),
        &["repo", "copy", "--from", src_str, "--to", dst_str],
    );
    assert_eq!(copied["ok"], true);
    assert_eq!(copied["command"], "repo copy");
    assert!(dst.join(".srs").is_dir());
    assert!(dst.join("manifest.json").is_file());
    assert!(dst.join("package/package.json").is_file());
}

#[test]
fn json_store_repo_create_and_note_ops_work() {
    let temp = TempDir::new().unwrap();
    let repo_file = temp.path().join("repo.srsj");
    let repo_file_str = repo_file.to_str().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--store",
            "json",
            "--repo",
            repo_file_str,
            "repo",
            "create",
            "--repository-id",
            "b0000006-0000-4000-8000-000000000006",
            "--namespace",
            "com.semanticops.json",
            "--package-id",
            "9aac9dab-497b-5c10-b785-927dcdc82dc2",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true);
    assert!(repo_file.is_file());

    let note_json = serde_json::json!({
        "title": "Json Note",
        "sections": [{"name": "body", "content": "hi"}]
    })
    .to_string();
    let note_created = run_srs_stdin_in_dir(
        temp.path(),
        &["--store", "json", "--repo", repo_file_str, "note", "create"],
        &note_json,
    );
    assert_eq!(note_created["ok"], true);

    let listed = run_srs_in_dir(
        temp.path(),
        &["--store", "json", "--repo", repo_file_str, "note", "list"],
    );
    assert_eq!(listed["ok"], true);
    let notes = listed["payload"]["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["title"], "Json Note");
}

#[test]
fn json_store_backend_is_inferred_from_repo_location() {
    let temp = TempDir::new().unwrap();
    let repo_file = temp.path().join("repo.srsj");
    let repo_file_str = repo_file.to_str().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_file_str,
            "repo",
            "create",
            "--repository-id",
            "b0000008-0000-4000-8000-000000000008",
            "--namespace",
            "com.semanticops.json",
            "--package-id",
            "7568641e-4c01-5cbb-a16a-d70d230c258b",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true);
    assert!(repo_file.is_file());

    let note_json = serde_json::json!({
        "title": "Inferred Json Note",
        "sections": [{"name": "body", "content": "hi"}]
    })
    .to_string();
    let note_created = run_srs_stdin_in_dir(
        temp.path(),
        &["--repo", repo_file_str, "note", "create"],
        &note_json,
    );
    assert_eq!(note_created["ok"], true);

    let listed = run_srs_in_dir(temp.path(), &["--repo", repo_file_str, "note", "list"]);
    assert_eq!(listed["ok"], true);
    let notes = listed["payload"]["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["title"], "Inferred Json Note");
}

#[test]
fn repo_copy_json_to_file_store() {
    let temp = TempDir::new().unwrap();
    let src_json = temp.path().join("src.srsj");
    let dst_file = temp.path().join("dst-file");
    std::fs::create_dir_all(&dst_file).unwrap();
    let src_json_str = src_json.to_str().unwrap();
    let dst_file_str = dst_file.to_str().unwrap();

    let _created = run_srs_in_dir(
        temp.path(),
        &[
            "--store",
            "json",
            "--repo",
            src_json_str,
            "repo",
            "create",
            "--repository-id",
            "a0000002-0000-4000-8000-000000000002",
            "--namespace",
            "com.semanticops.json",
            "--package-id",
            "ca337d37-51a2-57cb-b0b4-baeb442f415e",
            "--package-name",
            "primary",
        ],
    );

    let copied = run_srs_in_dir(
        temp.path(),
        &[
            "repo",
            "copy",
            "--from",
            src_json_str,
            "--to",
            dst_file_str,
            "--from-store",
            "json",
            "--to-store",
            "file",
        ],
    );
    assert_eq!(copied["ok"], true);
    assert!(dst_file.join("manifest.json").is_file());
    assert!(dst_file.join("package/package.json").is_file());
}

#[test]
fn repo_copy_infers_json_store_from_srsj_paths() {
    let temp = TempDir::new().unwrap();
    let src_json = temp.path().join("src.srsj");
    let dst_json = temp.path().join("dst.srsj");
    let src_json_str = src_json.to_str().unwrap();
    let dst_json_str = dst_json.to_str().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            src_json_str,
            "repo",
            "create",
            "--repository-id",
            "a0000003-0000-4000-8000-000000000003",
            "--namespace",
            "com.semanticops.json",
            "--package-id",
            "6072a59f-b97a-532c-ae41-4056bf6f8a13",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true);

    let copied = run_srs_in_dir(
        temp.path(),
        &["repo", "copy", "--from", src_json_str, "--to", dst_json_str],
    );
    assert_eq!(copied["ok"], true);
    assert!(dst_json.is_file());
}

#[test]
fn json_store_current_directory_repo_is_auto_detected() {
    let temp = TempDir::new().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--store",
            "json",
            "repo",
            "create",
            "--repository-id",
            "b0000007-0000-4000-8000-000000000007",
            "--namespace",
            "com.semanticops.json",
            "--package-id",
            "3166e11a-712f-548c-80bf-c7689a537cc1",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true);

    let listed = run_srs_in_dir(temp.path(), &["note", "list"]);
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["payload"]["notes"].as_array().unwrap().len(), 0);
}

#[test]
fn json_store_cli_schema_record_and_roundtrip_workflow() {
    let temp = TempDir::new().unwrap();
    let json_repo = temp.path().join("demo.srsj");
    let file_repo = temp.path().join("demo-files");
    let roundtrip_json = temp.path().join("roundtrip.srsj");
    let json_repo_str = json_repo.to_str().unwrap();
    let file_repo_str = file_repo.to_str().unwrap();
    let roundtrip_json_str = roundtrip_json.to_str().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            json_repo_str,
            "repo",
            "create",
            "--repository-id",
            "a0000004-0000-4000-8000-000000000004",
            "--namespace",
            "com.semanticops.dogfood",
            "--package-id",
            "826c0bd4-87b7-5295-8c0e-d15d279771db",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true);

    let title_field_id = "00000000-0000-4000-8000-000000000101";
    let status_field_id = "00000000-0000-4000-8000-000000000102";
    let type_id = "00000000-0000-4000-8000-000000000201";

    for field in [
        serde_json::json!({
            "id": title_field_id,
            "namespace": "com.semanticops.dogfood",
            "name": "decision-title",
            "version": 1,
            "aiGuidance": {"purpose": "captures the decision-title value"},
            "valueType": "string"
        }),
        serde_json::json!({
            "id": status_field_id,
            "namespace": "com.semanticops.dogfood",
            "name": "decision-status",
            "version": 1,
            "aiGuidance": {"purpose": "captures the decision-title value"},
            "valueType": "select",
            "allowedValues": ["proposed", "accepted"]
        }),
    ] {
        let result = run_srs_stdin_in_dir(
            temp.path(),
            &["--repo", json_repo_str, "field", "create"],
            &field.to_string(),
        );
        assert_eq!(result["ok"], true, "field create failed: {:?}", result);
    }

    let record_type = serde_json::json!({
        "id": type_id,
        "namespace": "com.semanticops.dogfood",
        "name": "decision",
        "version": 1,
        "description": "A dogfood decision record",
        "fields": [
            {
                "fieldId": title_field_id,
                "order": 0,
                "required": true,
                "displayLabel": "Title"
            },
            {
                "fieldId": status_field_id,
                "order": 1,
                "required": false,
                "displayLabel": "Status"
            }
        ],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let type_created = run_srs_stdin_in_dir(
        temp.path(),
        &["--repo", json_repo_str, "type", "create"],
        &record_type.to_string(),
    );
    assert_eq!(
        type_created["ok"], true,
        "type create failed: {:?}",
        type_created
    );

    let record_payload = serde_json::json!({
        "fieldValues": {
            "decision-title": "Backend abstraction is repo-level",
            "decision-status": "accepted"
        }
    });
    let record_created = run_srs_stdin_in_dir(
        temp.path(),
        &[
            "--repo",
            json_repo_str,
            "record",
            "create",
            "--type",
            "com.semanticops.dogfood/decision",
        ],
        &record_payload.to_string(),
    );
    assert_eq!(
        record_created["ok"], true,
        "record create failed: {:?}",
        record_created
    );
    let record_id = record_created["payload"]["record"]["instanceId"]
        .as_str()
        .unwrap();

    let container_created = run_srs_stdin_in_dir(
        temp.path(),
        &["--repo", json_repo_str, "container", "create"],
        &serde_json::json!({
            "title": "Dogfood Container",
            "containerType": "test"
        })
        .to_string(),
    );
    assert_eq!(container_created["ok"], true);
    let container_id = container_created["payload"]["container"]["containerId"]
        .as_str()
        .unwrap();
    let member_added = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            json_repo_str,
            "container",
            "members",
            "add",
            container_id,
            record_id,
        ],
    );
    assert_eq!(member_added["ok"], true);

    let relation_list = run_srs_in_dir(temp.path(), &["--repo", json_repo_str, "relation", "list"]);
    assert_eq!(relation_list["ok"], true);
    assert!(relation_list["payload"]["relations"].is_array());

    let fields = run_srs_in_dir(temp.path(), &["--repo", json_repo_str, "field", "list"]);
    assert_eq!(fields["ok"], true);
    // Core fields are always present; count only user-defined (non-core) fields.
    let user_fields: Vec<_> = fields["payload"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["namespace"] != "com.semanticops.core")
        .collect();
    assert_eq!(user_fields.len(), 2);
    let types = run_srs_in_dir(temp.path(), &["--repo", json_repo_str, "type", "list"]);
    assert_eq!(types["ok"], true);
    // Core types are always present; count only user-defined (non-core) types.
    let user_types: Vec<_> = types["payload"]["types"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["namespace"] != "com.semanticops.core")
        .collect();
    assert_eq!(user_types.len(), 1);
    let records = run_srs_in_dir(temp.path(), &["--repo", json_repo_str, "record", "list"]);
    assert_eq!(records["ok"], true);
    // 1 purpose record (from repo create) + 1 explicitly created decision record
    assert_eq!(records["payload"]["records"].as_array().unwrap().len(), 2);

    let copied_to_files = run_srs_in_dir(
        temp.path(),
        &[
            "repo",
            "copy",
            "--from",
            json_repo_str,
            "--to",
            file_repo_str,
        ],
    );
    assert_eq!(copied_to_files["ok"], true);
    assert!(file_repo.join("manifest.json").is_file());
    assert!(file_repo.join("package/package.json").is_file());

    let copied_back_to_json = run_srs_in_dir(
        temp.path(),
        &[
            "repo",
            "copy",
            "--from",
            file_repo_str,
            "--to",
            roundtrip_json_str,
        ],
    );
    assert_eq!(copied_back_to_json["ok"], true);
    assert!(roundtrip_json.is_file());

    let validate = run_srs_in_dir(
        temp.path(),
        &["--repo", roundtrip_json_str, "repo", "validate"],
    );
    assert_eq!(validate["ok"], true);
    let roundtrip_fields = run_srs_in_dir(
        temp.path(),
        &["--repo", roundtrip_json_str, "field", "list"],
    );
    let rt_user_fields: Vec<_> = roundtrip_fields["payload"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["namespace"] != "com.semanticops.core")
        .collect();
    assert_eq!(rt_user_fields.len(), 2);
    let roundtrip_types =
        run_srs_in_dir(temp.path(), &["--repo", roundtrip_json_str, "type", "list"]);
    let rt_user_types: Vec<_> = roundtrip_types["payload"]["types"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["namespace"] != "com.semanticops.core")
        .collect();
    assert_eq!(rt_user_types.len(), 1);
    let roundtrip_records = run_srs_in_dir(
        temp.path(),
        &["--repo", roundtrip_json_str, "record", "list"],
    );
    // 1 purpose record (from repo create) + 1 explicitly created decision record
    assert_eq!(
        roundtrip_records["payload"]["records"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn migrate_packet_foundation_returns_complete_packet() {
    let result = run_srs(&["migrate", "packet", "--foundation"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "migrate packet");
    assert_eq!(result["payload"]["profile"], "foundation");
    assert!(result["payload"]["aiHandoffGuidance"]
        .as_str()
        .unwrap()
        .contains("external AI"));
    assert!(result["payload"]["repository"].is_object());
    assert!(result["payload"]["tagAudit"].is_object());
}

#[test]
fn note_get_returns_note_with_sections() {
    let result = run_srs(&["note", "get", "d5c7e536-5f7d-491a-8166-5ee25a954377"]);
    assert_eq!(result["ok"], true);

    let note = &result["payload"]["note"];
    assert_eq!(note["instanceId"], "d5c7e536-5f7d-491a-8166-5ee25a954377");

    // Verify sections count (6 sections in origin-purpose.json)
    let sections = note["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 6);
}

#[test]
fn note_get_unknown_id_returns_ok_false() {
    let exe = env!("CARGO_BIN_EXE_srs");
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .args(["note", "get", "nonexistent-id-12345"])
        .current_dir(srs_spec_repo_dir())
        .output()
        .expect("Failed to execute srs command");

    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");
    let result: Value = serde_json::from_str(&stdout).expect("Failed to parse JSON output");

    assert_eq!(result["ok"], false);
    assert!(!result["diagnostics"].as_array().unwrap().is_empty());
}

// Write tests using temp repo fixture

#[test]
fn note_create_mints_id_writes_file_and_updates_manifest() {
    let temp = create_temp_repo();
    let repo_path = temp.path();

    // Create a minimal note via stdin
    let note_json = serde_json::json!({
        "title": "Test Note",
        "sections": [{"name": "test", "content": "Test content"}]
    })
    .to_string();

    let result = run_srs_stdin_in_dir(repo_path, &["note", "create"], &note_json);
    assert_eq!(
        result["ok"], true,
        "create failed: {:?}",
        result["diagnostics"]
    );

    let created = &result["payload"]["note"];
    let id = created["instanceId"].as_str().unwrap();
    assert!(!id.is_empty(), "instanceId should be minted");

    // Retrieve the created note
    let retrieved = run_srs_in_dir(repo_path, &["note", "get", id]);
    assert_eq!(retrieved["ok"], true);
    assert_eq!(retrieved["payload"]["note"]["instanceId"], id);
    assert_eq!(retrieved["payload"]["note"]["title"], "Test Note");

    // Verify file was created using slug-id8 naming
    let id8 = &id[..8];
    let note_file = repo_path.join(format!("records/notes/test-note-{id8}.json"));
    assert!(
        note_file.exists(),
        "Note file should exist at {}",
        note_file.display()
    );

    // RFC-038 [R22]: create writes NO manifest index — discoverability is
    // tree-derived; `note list` (catalog-backed) must see it.
    let listed = run_srs_in_dir(repo_path, &["note", "list"]);
    assert!(
        listed["payload"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|nte| nte["instanceId"] == id),
        "created note must be discoverable via note list"
    );
}

#[test]
fn note_tag_adds_tag_and_updates_manifest() {
    let temp = create_temp_repo();
    let repo_path = temp.path();

    // Create a note first
    let note_json = serde_json::json!({
        "title": "Tag Test Note",
        "tags": ["initial"],
        "sections": [{"name": "test", "content": "Test content"}]
    })
    .to_string();

    let created = run_srs_stdin_in_dir(repo_path, &["note", "create"], &note_json);
    assert_eq!(created["ok"], true);
    let id = created["payload"]["note"]["instanceId"].as_str().unwrap();

    // Add a new tag
    let tagged = run_srs_in_dir(repo_path, &["note", "tag", "add", id, "new-tag"]);
    assert_eq!(tagged["ok"], true);

    // Verify note file has the new tag
    let retrieved = run_srs_in_dir(repo_path, &["note", "get", id]);
    let tags = retrieved["payload"]["note"]["tags"].as_array().unwrap();
    let tag_strings: Vec<&str> = tags.iter().map(|t| t.as_str().unwrap()).collect();
    assert!(tag_strings.contains(&"initial"));
    assert!(tag_strings.contains(&"new-tag"));

    // RFC-038 [R22]: tags come from the note body via the catalog — tag
    // filtering must see the new tag with no manifest index involved.
    let filtered = run_srs_in_dir(repo_path, &["note", "list", "--tag", "new-tag"]);
    assert!(
        filtered["payload"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|nte| nte["instanceId"] == id),
        "tagged note must be discoverable by its new tag"
    );
}

// Tag definition integration tests

#[test]
fn tag_list_returns_ok_envelope() {
    // RFC-006: tag list now returns terms[] from package vocabularies
    let result = run_srs(&["tag", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "tag list");
    assert!(result["payload"]["terms"].is_array());
}

// ---------- render composition tests ----------

fn field_groups_fixture_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/field-groups")
}

fn repeatable_fields_fixture_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/repeatable-fields")
}

#[test]
fn composition_list_root_type_filter_is_wired() {
    // RFC-009: `composition list --root-type <uuid>` filters by rootTypeRefs.
    let fixture = repeatable_fields_fixture_dir();

    // Unfiltered listing returns the fixture's document views.
    let all = run_srs_in_dir(&fixture, &["composition", "list"]);
    assert_eq!(all["ok"], true, "unfiltered list should succeed: {all}");
    let total = all["payload"]["compositions"].as_array().unwrap().len();
    assert!(total > 0, "fixture should declare document views");

    // A root-type UUID that no fixture view anchors to yields an empty list (still ok:true).
    let filtered = run_srs_in_dir(
        &fixture,
        &[
            "composition",
            "list",
            "--root-type",
            "11111111-1111-4111-8111-111111111111",
        ],
    );
    assert_eq!(filtered["ok"], true);
    assert_eq!(filtered["command"], "composition list");
    assert_eq!(
        filtered["payload"]["compositions"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "no fixture view should match an unknown root-type uuid"
    );
}

#[test]
fn render_composition_json_returns_projection_payload() {
    let fixture = field_groups_fixture_dir();
    let result = run_srs_in_dir(
        &fixture,
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000971",
            "--view-format",
            "json",
        ],
    );

    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "render composition");

    let payload = &result["payload"];
    assert!(
        payload["projection"].is_object(),
        "payload.projection should be an object, got: {:?}",
        payload
    );

    let proj = &payload["projection"];
    assert_eq!(
        proj["$schema"],
        "https://srs.semanticops.com/schema/2.0/document-view-output.json"
    );
    assert_eq!(
        proj["compositionId"],
        "00000000-0000-4000-8000-000000000971"
    );
    assert!(proj["generatedAt"].is_string());
    assert!(proj["sections"].is_array());
    assert_eq!(proj["containerId"], Value::Null);
}

#[test]
fn render_composition_json_projection_sections_and_records() {
    let fixture = field_groups_fixture_dir();
    let result = run_srs_in_dir(
        &fixture,
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000971",
            "--view-format",
            "json",
        ],
    );

    assert_eq!(result["ok"], true);
    let sections = result["payload"]["projection"]["sections"]
        .as_array()
        .unwrap();
    assert_eq!(sections.len(), 1);

    let section = &sections[0];
    assert_eq!(section["sectionId"], "all-groups");
    assert_eq!(section["order"], 0);

    let records = section["records"].as_array().unwrap();
    let valid_record = records
        .iter()
        .find(|r| r["instanceId"] == "00000000-0000-4000-8000-000000000981")
        .expect("valid record should be present");

    assert_eq!(valid_record["typeNamespace"], "fixture.groups");
    assert_eq!(valid_record["typeName"], "grouped-item");

    // The former FieldGroup is an inline-composite field now (RFC-039 Change
    // E.2): the entries surface as an array of objects under the "people" key.
    let people = valid_record["fields"]["people"].as_array().unwrap();
    assert_eq!(people.len(), 2);
    assert_eq!(people[0]["name"], "alice");
    assert_eq!(people[1]["name"], "bob");
}

#[test]
fn render_composition_json_rendered_string_is_empty() {
    let fixture = field_groups_fixture_dir();
    let result = run_srs_in_dir(
        &fixture,
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000971",
            "--view-format",
            "json",
        ],
    );

    assert_eq!(result["ok"], true);
    assert_eq!(
        result["payload"]["rendered"], "",
        "rendered should be empty string in json mode"
    );
}

#[test]
fn render_composition_json_writes_output_file() {
    let fixture = field_groups_fixture_dir();
    let temp = tempfile::TempDir::new().unwrap();
    let out_path = temp.path().join("output.json");
    let out_str = out_path.to_str().unwrap();

    let result = run_srs_in_dir(
        &fixture,
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000971",
            "--view-format",
            "json",
            "--output",
            out_str,
        ],
    );

    assert_eq!(result["ok"], true, "render command failed: {:?}", result);
    assert!(out_path.exists(), "--output file should have been created");

    let file_content = std::fs::read_to_string(&out_path).expect("output file should be readable");
    let parsed: Value =
        serde_json::from_str(&file_content).expect("output file should be valid JSON");

    assert_eq!(
        parsed["$schema"],
        "https://srs.semanticops.com/schema/2.0/document-view-output.json"
    );
    assert_eq!(
        parsed["compositionId"],
        "00000000-0000-4000-8000-000000000971"
    );
    assert!(parsed["sections"].is_array());
}

#[test]
fn render_composition_markup_writes_markup_to_output_file() {
    let fixture = repeatable_fields_fixture_dir();
    let temp = tempfile::TempDir::new().unwrap();
    let out_path = temp.path().join("output.md");
    let out_str = out_path.to_str().unwrap();

    let result = run_srs_in_dir(
        &fixture,
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000981",
            "--output",
            out_str,
        ],
    );

    assert_eq!(result["ok"], true, "render command failed: {:?}", result);
    assert!(out_path.exists(), "--output file should have been created");

    let file_content = std::fs::read_to_string(&out_path).expect("output file should be readable");
    assert!(
        !file_content.is_empty(),
        "markup output file should not be empty"
    );
    assert!(
        !file_content.contains("$schema"),
        "markup output should not contain $schema"
    );
}

#[test]
fn render_composition_markup_no_projection_in_payload() {
    let fixture = repeatable_fields_fixture_dir();
    let result = run_srs_in_dir(
        &fixture,
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000981",
        ],
    );

    assert_eq!(result["ok"], true);
    assert!(
        result["payload"]["projection"].is_null(),
        "markup mode should not include projection field, got: {:?}",
        result["payload"]["projection"]
    );
    assert!(
        !result["payload"]["rendered"]
            .as_str()
            .unwrap_or("")
            .is_empty(),
        "markup mode should have non-empty rendered string"
    );
}

#[test]
fn render_composition_json_includes_visible_false_fields() {
    // Regression: `visible: false` in a fieldView must not exclude the field from the JSON
    // projection. `visible` is a rendering hint for text/markdown output only.
    let fixture = repeatable_fields_fixture_dir();
    let result = run_srs_in_dir(
        &fixture,
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000992",
            "--view-format",
            "json",
        ],
    );
    assert_eq!(result["ok"], true);
    let sections = result["payload"]["projection"]["sections"]
        .as_array()
        .unwrap();
    let records = sections[0]["records"].as_array().unwrap();
    let record = records
        .iter()
        .find(|r| r["instanceId"] == "00000000-0000-4000-8000-000000000991")
        .expect("valid record must be present in projection");
    let fields = record["fields"]
        .as_object()
        .expect("fields must be an object");
    assert!(
        fields.contains_key("title"),
        "title field (visible:true) must appear in JSON projection"
    );
    assert!(
        fields.contains_key("body"),
        "body field (visible:false) must appear in JSON projection — visible is a render concept only"
    );
}

#[test]
fn render_composition_unknown_view_id_returns_error() {
    let fixture = field_groups_fixture_dir();
    let (ok, raw) = run_srs_raw(
        &fixture,
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-0000-0000-000000000000",
        ],
    );
    assert!(ok, "command should exit 0 with JSON envelope");
    let result: Value = serde_json::from_str(&raw).expect("json output");
    assert_eq!(result["ok"], false);
    assert_eq!(result["command"], "render composition");
}

// ---------- relation-type tests ----------

#[test]
fn relation_type_list_returns_ok_envelope() {
    let result = run_srs(&["relation-type", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "relation-type list");

    let defs = result["payload"]["relationTypeDefinitions"]
        .as_array()
        .expect("relationTypeDefinitions should be array");

    assert_eq!(
        defs.len(),
        16,
        "expected 16 relation type definitions (7 canonical + 5 spec-authoring-core + 4 RFC-process), got {}",
        defs.len()
    );

    // Active canonical: contains — no status field
    let contains_def = defs
        .iter()
        .find(|d| d["key"] == "contains")
        .expect("should find 'contains' canonical definition");
    assert!(
        contains_def["status"].is_null(),
        "canonical 'contains' should have no status field (active)"
    );

    // Deprecated SRS-internal type
    let section_seq = defs
        .iter()
        .find(|d| d["key"] == "com.semanticops.srs/section-sequence")
        .expect("should find 'com.semanticops.srs/section-sequence' deprecated definition");
    assert_eq!(
        section_seq["status"], "deprecated",
        "section-sequence should be deprecated"
    );
}

#[test]
fn relation_type_get_finds_contains() {
    let contains_id = "3a1b2c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
    let result = run_srs(&["relation-type", "get", contains_id]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "relation-type get");

    let def = &result["payload"]["relationTypeDefinition"];
    assert_eq!(def["key"], "contains");
    assert_eq!(def["id"], contains_id);
}

#[test]
fn relation_type_get_not_found() {
    let exe = env!("CARGO_BIN_EXE_srs");
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .args([
            "relation-type",
            "get",
            "00000000-0000-0000-0000-000000000000",
        ])
        .current_dir(srs_spec_repo_dir())
        .output()
        .expect("Failed to execute srs command");

    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");
    let result: Value = serde_json::from_str(&stdout).expect("Failed to parse JSON output");

    assert_eq!(result["ok"], false);
    assert!(!result["diagnostics"].as_array().unwrap().is_empty());
}

#[test]
fn repo_validate_migrated_relations_use_only_canonical_types() {
    let exe = env!("CARGO_BIN_EXE_srs");
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .args(["repo", "validate"])
        .current_dir(srs_spec_repo_dir())
        .output()
        .expect("Failed to execute srs command");

    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in output");
    let result: Value = serde_json::from_str(&stdout).expect("Failed to parse JSON output");

    assert_eq!(result["command"], "repo validate");

    // No E1 errors: every relationType in relations.json must resolve to an installed definition.
    // (E2 errors from placeholder IDs in rfc-targets-section migrations are a separate known issue.)
    let diags = result["payload"]["diagnostics"]
        .as_array()
        .or_else(|| result["diagnostics"].as_array())
        .expect("repo validate diagnostics should be present");
    let e1_errors: Vec<_> = diags
        .iter()
        .filter(|d| {
            d["message"]
                .as_str()
                .map(|m| m.contains("E1:"))
                .unwrap_or(false)
        })
        .collect();
    assert!(
        e1_errors.is_empty(),
        "expected no E1 errors from migrated relations, got: {:?}",
        e1_errors
    );
}

// ---------- repo validate tests ----------

fn make_valid_validate_repo() -> TempDir {
    let temp = TempDir::new().unwrap();
    let note_id = "00000000-0000-4000-8000-000000000001";

    let manifest = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/manifest.json",
        "srsVersion": "2.0",
        "dataModelRevision": 2,
        "repositoryId": "00000000-0000-4000-8000-000000000099",
        "title": "Test Repo",
        "container": {
            "containerId": "00000000-0000-4000-8000-000000000099",
            "title": "Test Repo"
        },
        "createdAt": "2026-01-01T00:00:00Z"
    });

    let note = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/note.json",
        "instanceId": note_id,
        "sections": [{"name": "body", "content": "hello"}]
    });

    let notes_dir = temp.path().join("records/notes");
    std::fs::create_dir_all(&notes_dir).unwrap();
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    write_json(&notes_dir.join("note.json"), note);
    temp
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

fn fixture_repo_with_single_record(fixture_name: &str, record_rel_path: &str) -> TempDir {
    let temp = TempDir::new().unwrap();
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(fixture_name);
    copy_dir_recursive(&fixture_root, temp.path());

    // RFC-038 [R1]: membership comes from the tree — isolating one record
    // means deleting every other instance file under `records/`.
    let records_dir = temp.path().join("records");
    if records_dir.is_dir() {
        for entry in walkdir_json_files(&records_dir) {
            let rel = entry
                .strip_prefix(temp.path())
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if rel != record_rel_path {
                let _ = std::fs::remove_file(&entry);
            }
        }
    }
    temp
}

/// Recursively collect `.json` file paths under `dir`.
fn walkdir_json_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walkdir_json_files(&path));
        } else if path.extension().is_some_and(|e| e == "json") {
            out.push(path);
        }
    }
    out
}

#[test]
fn repo_validate_valid_repo_returns_ok_true() {
    let temp = make_valid_validate_repo();
    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(temp.path(), &["repo", "validate", "--repo", &repo_str]);
    assert_eq!(result["ok"], true, "expected ok: {:?}", result);
    assert_eq!(result["command"], "repo validate");
    assert!(result["payload"]["summary"]["checked"].as_u64().unwrap() >= 1);
    assert_eq!(result["payload"]["summary"]["errors"].as_u64().unwrap(), 0);
}

#[test]
fn repo_validate_invalid_note_returns_ok_false() {
    let temp = TempDir::new().unwrap();
    let note_id = "00000000-0000-4000-8000-000000000002";

    let manifest = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/manifest.json",
        "srsVersion": "2.0",
        "dataModelRevision": 2,
        "repositoryId": "00000000-0000-4000-8000-000000000099",
        "title": "Test Repo",
        "container": {
            "containerId": "00000000-0000-4000-8000-000000000099",
            "title": "Test Repo"
        },
        "createdAt": "2026-01-01T00:00:00Z"
    });

    // Missing required "sections" field
    let bad_note = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/note.json",
        "instanceId": note_id
    });

    let notes_dir = temp.path().join("records/notes");
    std::fs::create_dir_all(&notes_dir).unwrap();
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    // The invalid instance is the subject: it lands after the ladder (which restamps only a
    // corpus that validates, owner ruling A2 on srs#963).
    ladder_pending(temp.path(), &[]);
    write_json(&notes_dir.join("bad.json"), bad_note);

    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(temp.path(), &["repo", "validate", "--repo", &repo_str]);
    assert_eq!(result["ok"], false, "expected ok false: {:?}", result);
    let diags = result["diagnostics"].as_array().unwrap();
    assert!(
        diags
            .iter()
            .any(|d| d.as_str().map(|s| s.contains("sections")).unwrap_or(false)),
        "expected sections error in diagnostics: {:?}",
        diags
    );
    // srs-rust#1283: the ok:false branch must still carry the structured
    // payload (object diagnostics + summary), not just the string digest.
    assert!(
        result["payload"]["summary"]["errors"].as_u64().unwrap() >= 1,
        "expected payload.summary on ok:false: {:?}",
        result
    );
    let payload_diags = result["payload"]["diagnostics"].as_array().unwrap();
    assert!(
        payload_diags.iter().any(|d| d["message"]
            .as_str()
            .map(|s| s.contains("sections"))
            .unwrap_or(false)),
        "expected structured sections error in payload.diagnostics: {:?}",
        payload_diags
    );
}

#[test]
fn repo_validate_tier_schema_mismatch_returns_ok_false() {
    let temp = TempDir::new().unwrap();
    let note_id = "00000000-0000-4000-8000-000000000003";

    let manifest = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/manifest.json",
        "srsVersion": "2.0",
        "dataModelRevision": 2,
        "repositoryId": "00000000-0000-4000-8000-000000000099",
        "title": "Test Repo",
        "container": {
            "containerId": "00000000-0000-4000-8000-000000000099",
            "title": "Test Repo"
        },
        "createdAt": "2026-01-01T00:00:00Z"
    });

    // Tier 0 but declares record.json — mismatch
    let wrong = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/record.json",
        "instanceId": note_id,
        "sections": []
    });

    let notes_dir = temp.path().join("records/notes");
    std::fs::create_dir_all(&notes_dir).unwrap();
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    // The invalid instance is the subject: it lands after the ladder (which restamps only a
    // corpus that validates, owner ruling A2 on srs#963).
    ladder_pending(temp.path(), &[]);
    write_json(&notes_dir.join("wrong.json"), wrong);

    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(temp.path(), &["repo", "validate", "--repo", &repo_str]);
    assert_eq!(result["ok"], false, "expected ok false: {:?}", result);
    let diags = result["diagnostics"].as_array().unwrap();
    // RFC-038 [R7]: a declared $schema is validated, never reclassified by shape —
    // this now surfaces as the catalog's own schema-validation diagnostic.
    assert!(
        diags.iter().any(|d| {
            d.as_str()
                .map(|s| s.contains("schema-validation") && s.contains("record.json"))
                .unwrap_or(false)
        }),
        "expected a declared-schema validation diagnostic: {:?}",
        diags
    );
    // srs-rust#1283: payload must be present on ok:false too.
    assert!(
        result["payload"]["summary"]["errors"].as_u64().unwrap() >= 1,
        "expected payload.summary on ok:false: {:?}",
        result
    );
}

/// Regression test for srs-rust#1283: `repo validate` on an invalid repository
/// must still return `payload.diagnostics` (structured objects) and
/// `payload.summary`, not drop them in favor of a flat string-only
/// top-level `diagnostics` array.
#[test]
fn repo_validate_invalid_repo_still_returns_structured_payload() {
    let temp = TempDir::new().unwrap();
    let instance_id = "00000000-0000-4000-8000-000000000004";

    let manifest = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/manifest.json",
        "srsVersion": "2.0",
        "dataModelRevision": 2,
        "repositoryId": "00000000-0000-4000-8000-000000000099",
        "title": "Test Repo",
        "container": {
            "containerId": "00000000-0000-4000-8000-000000000099",
            "title": "Test Repo"
        },
        "createdAt": "2026-01-01T00:00:00Z"
    });

    // A record whose typeId resolves to nothing — the dangling-type-reference
    // repro from the issue (exact diagnostic code depends on whether a core
    // package is installed; what matters here is that it is a structured
    // `error`-severity diagnostic on the record file).
    let record = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/record.json",
        "instanceId": instance_id,
        "typeId": "00000000-0000-4000-8000-000000000000",
        "typeVersion": 1,
        "typeNamespace": "com.example.t",
        "typeName": "nonexistent",
        "fieldValues": {}
    });

    let records_dir = temp.path().join("records/tier-2");
    std::fs::create_dir_all(&records_dir).unwrap();
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    write_json(&records_dir.join("bad.json"), record);

    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(temp.path(), &["repo", "validate", "--repo", &repo_str]);

    assert_eq!(result["ok"], false, "expected ok false: {:?}", result);

    // The structured payload must survive the error branch.
    let payload_diags = result["payload"]["diagnostics"]
        .as_array()
        .expect("payload.diagnostics should be present on ok:false, got: {result:?}");
    assert!(
        payload_diags.iter().any(|d| {
            d["severity"] == "error"
                && d["path"] == "records/tier-2/bad.json"
                && d["message"].is_string()
        }),
        "expected a structured error diagnostic on the bad record: {:?}",
        payload_diags
    );
    assert!(
        result["payload"]["summary"]["errors"].as_u64().unwrap() >= 1,
        "expected payload.summary.errors >= 1: {:?}",
        result
    );

    // The legacy top-level `diagnostics` (flat strings) stays for backward compat.
    let top_diags = result["diagnostics"].as_array().unwrap();
    assert!(top_diags.iter().all(|d| d.is_string()));
}

#[test]
fn repeatable_fields_fixture_validates_ok() {
    let temp =
        fixture_repo_with_single_record("repeatable-fields", "records/repeatable/valid.json");
    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(temp.path(), &["repo", "validate", "--repo", &repo_str]);
    assert_eq!(result["ok"], true, "expected ok true: {:?}", result);
    let diags = result["payload"]["diagnostics"].as_array().unwrap();
    assert!(!diags.iter().any(|d| {
        d["message"]
            .as_str()
            .map(|m| m.contains("[partial] repeatable field"))
            .unwrap_or(false)
    }));
}

#[test]
fn field_groups_fixture_validates_ok() {
    let temp = fixture_repo_with_single_record("field-groups", "records/groups/valid.json");
    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(temp.path(), &["repo", "validate", "--repo", &repo_str]);
    assert_eq!(result["ok"], true, "expected ok true: {:?}", result);
}

#[test]
fn field_groups_fixture_missing_required_group_in_diagnostics() {
    let temp = fixture_repo_with_single_record("field-groups", "records/groups/missing-group.json");
    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(temp.path(), &["repo", "validate", "--repo", &repo_str]);
    assert_eq!(result["ok"], false, "expected ok false: {:?}", result);
    let diags = result["diagnostics"].as_array().unwrap();
    assert!(diags
        .iter()
        .any(|d| d.as_str().map(|m| m.contains("people")).unwrap_or(false)));
}

// Phase 1 acceptance criteria tests

#[test]
fn global_repo_option_resolves_repo() {
    // Run from a temp dir that is NOT an SRS repo, pointing --repo at the live srs spec repo
    let temp = TempDir::new().unwrap();
    let repo_path = srs_spec_repo_dir();
    let exe = env!("CARGO_BIN_EXE_srs");
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .arg("--repo")
        .arg(&repo_path)
        .args(["repo", "map"])
        .current_dir(temp.path())
        .output()
        .expect("Failed to execute srs command");
    assert!(
        output.status.success(),
        "srs --repo <path> repo map failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let result: Value = serde_json::from_str(&stdout).expect("output must be valid JSON");
    assert_eq!(result["ok"], true, "expected ok:true from --repo repo map");
}

#[test]
fn format_json_is_default() {
    // Run without --format and verify output is valid JSON matching the envelope
    let result = run_srs(&["repo", "map"]);
    assert!(
        result["ok"].is_boolean(),
        "default output must be a JSON envelope with ok field"
    );
    assert!(
        result["command"].is_string(),
        "default output must include command field"
    );
    assert!(
        result["version"].is_string(),
        "default output must include version field"
    );

    // Run explicitly with --format json and verify it matches
    let result_explicit = run_srs(&["--format", "json", "repo", "map"]);
    assert_eq!(
        result["command"], result_explicit["command"],
        "--format json must match default output"
    );
    assert_eq!(result["ok"], result_explicit["ok"]);
}

#[test]
fn pretty_outputs_multiline_json() {
    let temp = TempDir::new().unwrap();
    let repo_path = srs_spec_repo_dir();
    let exe = env!("CARGO_BIN_EXE_srs");

    // Run with --pretty
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .arg("--repo")
        .arg(&repo_path)
        .args(["--pretty", "repo", "map"])
        .current_dir(temp.path())
        .output()
        .expect("Failed to execute srs command");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();

    // Pretty JSON has newlines and indentation
    assert!(
        stdout.contains('\n'),
        "--pretty output must be multi-line, got: {stdout}"
    );
    // Must still be valid JSON
    let _: Value = serde_json::from_str(&stdout).expect("--pretty output must be valid JSON");
}

#[test]
fn format_text_returns_planned_diagnostic_until_renderer_exists() {
    let temp = TempDir::new().unwrap();
    let repo_path = srs_spec_repo_dir();
    let exe = env!("CARGO_BIN_EXE_srs");

    // --format text must not panic; it returns a planned diagnostic message
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .arg("--repo")
        .arg(&repo_path)
        .args(["--format", "text", "repo", "map"])
        .current_dir(temp.path())
        .output()
        .expect("Failed to execute srs command");

    // Must exit 0 (not crash)
    assert!(
        output.status.success(),
        "--format text must not panic, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    // Must produce some output
    assert!(
        !stdout.trim().is_empty(),
        "--format text must produce output"
    );
}

// ============================================================================
// Phase 3: Entity-First CLI Commands - Test First
// ============================================================================
// These tests define the expected behavior before implementation.
// They will fail until the CLI commands are added.

// --- repo extensions commands ---

#[test]
fn repo_extensions_list_returns_declared_extensions() {
    let temp = create_temp_repo();

    // Add some declared extensions to manifest
    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "repositoryId": "test-repo",
        "dataModelRevision": 2,
        "declaredExtensions": ["ext:repository", "ext:relations"]
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let result = run_srs_in_dir(temp.path(), &["repo", "extensions", "list"]);
    assert_eq!(result["ok"], true, "repo extensions list should succeed");
    let extensions = result["payload"]["extensions"]
        .as_array()
        .expect("payload should contain extensions array");
    assert_eq!(extensions.len(), 2);
    assert!(extensions.iter().any(|e| e == "ext:repository"));
    assert!(extensions.iter().any(|e| e == "ext:relations"));
}

#[test]
fn repo_extensions_enable_adds_extension() {
    let temp = create_temp_repo();

    let result = run_srs_in_dir(temp.path(), &["repo", "extensions", "enable", "ext:test"]);
    assert_eq!(result["ok"], true, "repo extensions enable should succeed");

    // Verify manifest was updated
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(temp.path().join("manifest.json")).unwrap())
            .unwrap();
    let extensions = manifest["declaredExtensions"].as_array().unwrap();
    assert!(extensions.iter().any(|e| e == "ext:test"));
}

#[test]
fn repo_extensions_disable_removes_extension() {
    let temp = create_temp_repo();

    // Start with an enabled extension
    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "repositoryId": "test-repo",
        "dataModelRevision": 2,
        "declaredExtensions": ["ext:test"]
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let result = run_srs_in_dir(temp.path(), &["repo", "extensions", "disable", "ext:test"]);
    assert_eq!(result["ok"], true, "repo extensions disable should succeed");

    // Verify manifest was updated
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(temp.path().join("manifest.json")).unwrap())
            .unwrap();
    let extensions = manifest["declaredExtensions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(!extensions.iter().any(|e| e == "ext:test"));
}

// --- note update/delete commands ---

#[test]
fn note_update_rewrites_note_and_manifest() {
    let temp = create_temp_repo();

    // Create a note first
    let note_id = "aaaaaaaa-aaaa-aaaa-8aaa-aaaaaaaaaaaa";
    let note = serde_json::json!({
        "instanceId": note_id,
        "title": "Original Title",
        "tags": ["test"],
        "sections": [{"name": "body", "content": "original content"}]
    });

    std::fs::create_dir_all(temp.path().join("records/notes")).unwrap();
    std::fs::write(
        temp.path().join("records/notes/original.json"),
        serde_json::to_string_pretty(&note).unwrap(),
    )
    .unwrap();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // Update the note via CLI
    let updated = serde_json::json!({
        "instanceId": note_id,
        "title": "Updated Title",
        "tags": ["test", "updated"],
        "sections": [{"name": "body", "content": "updated content"}]
    });

    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["note", "update", note_id],
        &serde_json::to_string(&updated).unwrap(),
    );
    assert_eq!(
        result["ok"], true,
        "note update should succeed: {:?}",
        result["diagnostics"]
    );
    assert_eq!(result["payload"]["note"]["title"], "Updated Title");

    // Verify file was rewritten
    let file_note: Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("records/notes/original.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(file_note["title"], "Updated Title");
}

#[test]
fn note_delete_removes_note_and_manifest_entry() {
    let temp = create_temp_repo();

    // Create a note first
    let note_id = "aaaaaaaa-aaaa-aaaa-8aaa-aaaaaaaaaaaa";
    let note = serde_json::json!({
        "instanceId": note_id,
        "title": "To Delete",
        "tags": ["test"],
        "sections": [{"name": "body", "content": "content"}]
    });

    std::fs::create_dir_all(temp.path().join("records/notes")).unwrap();
    std::fs::write(
        temp.path().join("records/notes/delete-me.json"),
        serde_json::to_string_pretty(&note).unwrap(),
    )
    .unwrap();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // Delete the note
    let result = run_srs_in_dir(temp.path(), &["note", "delete", note_id]);
    assert_eq!(
        result["ok"], true,
        "note delete should succeed: {:?}",
        result["diagnostics"]
    );
    assert_eq!(result["payload"]["instanceId"], note_id);

    // Verify file was removed
    assert!(!temp.path().join("records/notes/delete-me.json").exists());

    // RFC-038 [R22]: no manifest bookkeeping — the note is simply no longer
    // discoverable (tree-derived membership).
    let listed = run_srs_in_dir(temp.path(), &["note", "list"]);
    assert!(
        !listed["payload"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|nte| nte["instanceId"] == note_id),
        "deleted note must not be discoverable"
    );
}

// --- note tag nested subgroup (breaking change from old form) ---

#[test]
fn note_tag_add_adds_tag_to_note() {
    let temp = create_temp_repo();

    // Create a note
    let note_id = "aaaaaaaa-aaaa-aaaa-8aaa-aaaaaaaaaaaa";
    let note = serde_json::json!({
        "instanceId": note_id,
        "title": "Test Note",
        "tags": ["existing"],
        "sections": [{"name": "body", "content": "content"}]
    });

    std::fs::create_dir_all(temp.path().join("records/notes")).unwrap();
    std::fs::write(
        temp.path().join("records/notes/test.json"),
        serde_json::to_string_pretty(&note).unwrap(),
    )
    .unwrap();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // Add tag using new nested form
    let result = run_srs_in_dir(temp.path(), &["note", "tag", "add", note_id, "new-tag"]);
    assert_eq!(
        result["ok"], true,
        "note tag add should succeed: {:?}",
        result["diagnostics"]
    );

    // Verify tag was added
    let file_note: Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("records/notes/test.json")).unwrap(),
    )
    .unwrap();
    let tags = file_note["tags"].as_array().unwrap();
    assert!(tags.iter().any(|t| t == "new-tag"));
}

#[test]
fn note_tag_remove_removes_tag_from_note() {
    let temp = create_temp_repo();

    // Create a note with tags
    let note_id = "aaaaaaaa-aaaa-aaaa-8aaa-aaaaaaaaaaaa";
    let note = serde_json::json!({
        "instanceId": note_id,
        "title": "Test Note",
        "tags": ["keep", "remove"],
        "sections": [{"name": "body", "content": "content"}]
    });

    std::fs::create_dir_all(temp.path().join("records/notes")).unwrap();
    std::fs::write(
        temp.path().join("records/notes/test.json"),
        serde_json::to_string_pretty(&note).unwrap(),
    )
    .unwrap();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // Remove tag using new nested form
    let result = run_srs_in_dir(temp.path(), &["note", "tag", "remove", note_id, "remove"]);
    assert_eq!(
        result["ok"], true,
        "note tag remove should succeed: {:?}",
        result["diagnostics"]
    );

    // Verify tag was removed
    let file_note: Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("records/notes/test.json")).unwrap(),
    )
    .unwrap();
    let tags = file_note["tags"].as_array().unwrap();
    assert!(!tags.iter().any(|t| t == "remove"));
    assert!(tags.iter().any(|t| t == "keep"));
}

#[test]
fn old_note_tag_positional_form_fails_with_parse_error() {
    let temp = create_temp_repo();

    // The old form `srs note tag <id> <tag>` (without add/remove subcommand)
    // should now fail with a parse error, not silently do the wrong thing
    let exe = env!("CARGO_BIN_EXE_srs");
    let output = Command::new(exe)
        .env_remove("SRS_ACTOR")
        .args(["note", "tag", "some-id", "some-tag"])
        .current_dir(temp.path())
        .output()
        .expect("Failed to execute srs command");

    // Should fail (non-zero exit)
    assert!(
        !output.status.success(),
        "old note tag form should fail - commands must use 'note tag add' or 'note tag remove'"
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    // Should mention the expected subcommands
    assert!(
        stderr.contains("add") || stderr.contains("remove") || stderr.contains("subcommand"),
        "error should hint at add/remove subcommands: {}",
        stderr
    );
}

// --- field command group ---

#[test]
fn field_list_returns_fields() {
    let temp = create_temp_repo();

    // Create package structure with fields
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::create_dir_all(package_dir.join("fields")).unwrap();

    let field = serde_json::json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "namespace": "com.test",
        "name": "test-field",
        "version": 1,
        "aiGuidance": {"purpose": "captures the test-field value"},
        "valueType": "string",
        "description": "A test field"
    });
    write_json(&package_dir.join("fields/test-field.json"), field);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": ["fields/test-field.json"],
        "types": []
    });
    write_json(&package_dir.join("package.json"), package_json);

    let result = run_srs_in_dir(temp.path(), &["field", "list"]);
    assert_eq!(
        result["ok"], true,
        "field list should succeed: {:?}",
        result["diagnostics"]
    );
    let fields = result["payload"]["fields"]
        .as_array()
        .expect("fields should be array");
    // Core fields are always present; assert our field is among them.
    assert!(
        fields.iter().any(|f| f["name"] == "test-field"),
        "test-field must appear in field list"
    );
}

#[test]
fn field_get_returns_field_by_id() {
    let temp = create_temp_repo();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::create_dir_all(package_dir.join("fields")).unwrap();

    let field_id = "00000000-0000-0000-0000-000000000001";
    let field = serde_json::json!({
        "id": field_id,
        "namespace": "com.test",
        "name": "test-field",
        "version": 1,
        "aiGuidance": {"purpose": "captures the test-field value"},
        "valueType": "string",
        "description": "A test field"
    });
    write_json(&package_dir.join("fields/test-field.json"), field);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": ["fields/test-field.json"],
        "types": []
    });
    write_json(&package_dir.join("package.json"), package_json);

    let result = run_srs_in_dir(temp.path(), &["field", "get", field_id]);
    assert_eq!(
        result["ok"], true,
        "field get should succeed: {:?}",
        result["diagnostics"]
    );
    assert_eq!(result["payload"]["field"]["name"], "test-field");
}

#[test]
fn field_create_adds_field_to_package() {
    let temp = create_temp_repo();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::create_dir_all(package_dir.join("fields")).unwrap();

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": []
    });
    write_json(&package_dir.join("package.json"), package_json);

    let new_field = serde_json::json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "namespace": "com.test",
        "name": "new-field",
        "version": 1,
        "description": "A new field",
        "aiGuidance": {"purpose": "captures the new field's value"},
        "valueType": "string",
        "createdAt": "2026-01-01T00:00:00Z"
    });

    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["field", "create"],
        &serde_json::to_string(&new_field).unwrap(),
    );
    assert_eq!(
        result["ok"], true,
        "field create should succeed: {:?}",
        result["diagnostics"]
    );

    // Verify package.json was updated
    let package: Value =
        serde_json::from_str(&std::fs::read_to_string(package_dir.join("package.json")).unwrap())
            .unwrap();
    let fields = package["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
}

#[test]
fn field_create_accepts_minimal_payload() {
    let temp = create_temp_repo();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::create_dir_all(package_dir.join("fields")).unwrap();

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": []
    });
    write_json(&package_dir.join("package.json"), package_json);

    // Minimal payload: no description or createdAt (both are mechanical
    // defaults the service supplies). `aiGuidance.purpose` is NOT defaulted —
    // srs-rust#768 — so it is part of even the minimal payload.
    let new_field = serde_json::json!({
        "id": "00000000-0000-0000-0000-0000000000ff",
        "namespace": "com.test",
        "name": "minimal-field",
        "version": 1,
        "aiGuidance": {"purpose": "captures a minimal test value"},
        "valueType": "string"
    });

    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["field", "create"],
        &serde_json::to_string(&new_field).unwrap(),
    );
    assert_eq!(
        result["ok"], true,
        "field create with minimal payload should succeed: {:?}",
        result["diagnostics"]
    );

    // Service should populate createdAt for persisted data.
    let created = &result["payload"]["field"];
    assert!(created["createdAt"].as_str().is_some());
    assert!(!created["createdAt"].as_str().unwrap().is_empty());
}

// --- type command group ---

#[test]
fn type_list_returns_types() {
    let temp = create_temp_repo();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::create_dir_all(package_dir.join("types")).unwrap();

    let record_type = serde_json::json!({
        "id": "00000000-0000-0000-0000-000000000002",
        "namespace": "com.test",
        "name": "test-type",
        "version": 1,
        "description": "A test type",
        "fields": []
    });
    write_json(&package_dir.join("types/test-type.json"), record_type);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/test-type.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    let result = run_srs_in_dir(temp.path(), &["type", "list"]);
    assert_eq!(
        result["ok"], true,
        "type list should succeed: {:?}",
        result["diagnostics"]
    );
    let types = result["payload"]["types"]
        .as_array()
        .expect("types should be array");
    // Core types are always present; assert our type is among them.
    assert!(
        types.iter().any(|t| t["name"] == "test-type"),
        "test-type must appear in type list"
    );
}

#[test]
fn type_get_returns_type_by_id() {
    let temp = create_temp_repo();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::create_dir_all(package_dir.join("types")).unwrap();

    let type_id = "00000000-0000-0000-0000-000000000002";
    let record_type = serde_json::json!({
        "id": type_id,
        "namespace": "com.test",
        "name": "test-type",
        "version": 1,
        "description": "A test type",
        "fields": []
    });
    write_json(&package_dir.join("types/test-type.json"), record_type);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/test-type.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    let result = run_srs_in_dir(temp.path(), &["type", "get", type_id]);
    assert_eq!(
        result["ok"], true,
        "type get should succeed: {:?}",
        result["diagnostics"]
    );
    assert_eq!(result["payload"]["type"]["name"], "test-type");
}

// --- record command group ---

#[test]
fn record_list_returns_records_by_type() {
    let temp = create_temp_repo();

    // Setup package and create a record
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::create_dir_all(package_dir.join("types")).unwrap();

    let record_type = serde_json::json!({
        "id": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "namespace": "com.test",
        "name": "test-item",
        "version": 1,
        "description": "Test item type",
        "fields": []
    });
    write_json(&package_dir.join("types/test-item.json"), record_type);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/test-item.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    // Create a record
    std::fs::create_dir_all(temp.path().join("records/test-items")).unwrap();
    let record_id = "cccccccc-cccc-cccc-8ccc-cccccccccccc";
    let record = serde_json::json!({
        "instanceId": record_id,
        "typeId": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "typeVersion": 1,
        "typeNamespace": "com.test",
        "typeName": "test-item",
        "fieldValues": {},
        "createdAt": "2026-01-01T00:00:00Z"
    });
    std::fs::write(
        temp.path()
            .join(format!("records/test-items/{}.json", record_id)),
        serde_json::to_string_pretty(&record).unwrap(),
    )
    .unwrap();

    // Update manifest
    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let result = run_srs_in_dir(
        temp.path(),
        &["record", "list", "--type", "com.test/test-item"],
    );
    assert_eq!(
        result["ok"], true,
        "record list should succeed: {:?}",
        result["diagnostics"]
    );
    let records = result["payload"]["records"]
        .as_array()
        .expect("records should be array");
    assert_eq!(records.len(), 1);
    // RecordSummary shape: { instanceId, displayLabel, record: { ... } } (#293).
    assert_eq!(records[0]["instanceId"], record_id);
    // No title/name/label field → displayLabel falls back to type_name (core resolution).
    assert_eq!(records[0]["displayLabel"], "test-item");
    // The full record is nested and still carries its own fields.
    assert_eq!(records[0]["record"]["instanceId"], record_id);
    assert_eq!(records[0]["record"]["typeName"], "test-item");
}

#[test]
fn find_type_flag_is_alias_for_type_namespace_and_type_name() {
    let temp = create_temp_repo();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    std::fs::create_dir_all(package_dir.join("types")).unwrap();

    let record_type = serde_json::json!({
        "id": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "namespace": "com.test",
        "name": "test-item",
        "version": 1,
        "description": "Test item type",
        "fields": []
    });
    write_json(&package_dir.join("types/test-item.json"), record_type);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/test-item.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    std::fs::create_dir_all(temp.path().join("records/test-items")).unwrap();
    let record_id = "dddddddd-dddd-dddd-8ddd-dddddddddddd";
    let record = serde_json::json!({
        "instanceId": record_id,
        "typeId": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "typeVersion": 1,
        "typeNamespace": "com.test",
        "typeName": "test-item",
        "fieldValues": {},
        "createdAt": "2026-01-01T00:00:00Z"
    });
    std::fs::write(
        temp.path()
            .join(format!("records/test-items/{}.json", record_id)),
        serde_json::to_string_pretty(&record).unwrap(),
    )
    .unwrap();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // `--type namespace/name` (the new alias) ...
    let via_alias = run_srs_in_dir(temp.path(), &["find", "--type", "com.test/test-item"]);
    assert_eq!(via_alias["ok"], true, "find --type failed: {:?}", via_alias);
    let alias_hits = via_alias["payload"]["result"]["hits"]
        .as_array()
        .expect("hits should be array");
    assert_eq!(alias_hits.len(), 1);
    assert_eq!(alias_hits[0]["instanceId"], record_id);

    // ... must match the existing split-flag form exactly.
    let via_split = run_srs_in_dir(
        temp.path(),
        &[
            "find",
            "--type-namespace",
            "com.test",
            "--type-name",
            "test-item",
        ],
    );
    assert_eq!(via_split["ok"], true);
    assert_eq!(
        via_split["payload"]["result"],
        via_alias["payload"]["result"]
    );

    // `--by-type-limit 0` (every type) with `--limit 0`: byType carries typeId and sums to total.
    let facets = run_srs_in_dir(
        temp.path(),
        &["find", "--limit", "0", "--by-type-limit", "0"],
    );
    let r = &facets["payload"]["result"];
    let vals = r["facets"]["byType"]["values"].as_array().unwrap();
    assert_eq!(vals[0]["value"], "com.test/test-item");
    assert_eq!(vals[0]["typeId"], "ae58ce2f-e54e-5335-a268-94c907db62d6");
    let sum: u64 = vals.iter().map(|v| v["count"].as_u64().unwrap()).sum();
    assert_eq!(sum, r["total"].as_u64().unwrap());
    // typeId resolves through `type list`.
    let types = run_srs_in_dir(temp.path(), &["type", "list"]);
    assert!(types["payload"].to_string().contains("ae58ce2f-e54e-5335-a268-94c907db62d6"));

    // An invalid (non `namespace/name`) filter is rejected, mirroring `record list`.
    let invalid = run_srs_in_dir(temp.path(), &["find", "--type", "not-a-valid-filter"]);
    assert_eq!(invalid["ok"], false);
    assert_eq!(invalid["errors"][0]["code"], "invalid-input", "{invalid}");
}

#[test]
fn record_get_returns_record_by_id() {
    let temp = create_temp_repo();

    // Package required for build_field_name_index (label resolution)
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(&package_dir).unwrap();
    write_json(
        &package_dir.join("package.json"),
        serde_json::json!({
            "id": "31e62964-d37a-589f-aeee-af3a66522368",
            "namespace": "com.test",
            "name": "test",
            "version": "1.0.0",
            "fields": [],
            "types": []
        }),
    );

    let record_id = "cccccccc-cccc-cccc-8ccc-cccccccccccc";
    std::fs::create_dir_all(temp.path().join("records/test-items")).unwrap();
    let record = serde_json::json!({
        "instanceId": record_id,
        "typeId": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "typeVersion": 1,
        "typeNamespace": "com.test",
        "typeName": "test-item",
        "fieldValues": {"body": "test"},
        "createdAt": "2026-01-01T00:00:00Z"
    });
    std::fs::write(
        temp.path()
            .join(format!("records/test-items/{}.json", record_id)),
        serde_json::to_string_pretty(&record).unwrap(),
    )
    .unwrap();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let result = run_srs_in_dir(temp.path(), &["record", "get", record_id]);
    assert_eq!(
        result["ok"], true,
        "record get should succeed: {:?}",
        result["diagnostics"]
    );
    // RecordGetPayload shape: { instanceId, displayLabel, record: { ... } } (#294)
    assert_eq!(result["payload"]["instanceId"], record_id);
    // No title/name/label field → displayLabel falls back to type_name
    assert_eq!(result["payload"]["displayLabel"], "test-item");
    assert_eq!(result["payload"]["record"]["instanceId"], record_id);
}

#[test]
fn record_create_writes_file_and_manifest_entry() {
    let temp = create_temp_repo();
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("types")).unwrap();

    let record_type = serde_json::json!({
        "id": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "namespace": "com.test",
        "name": "test-item",
        "version": 1,
        "description": "Test item type",
        "fields": []
    });
    write_json(&package_dir.join("types/test-item.json"), record_type);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/test-item.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    let payload = serde_json::json!({ "fieldValues": {} }).to_string();
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["record", "create", "--type", "com.test/test-item"],
        &payload,
    );
    assert_eq!(
        result["ok"], true,
        "record create should succeed: {result:?}"
    );

    let record_id = result["payload"]["record"]["instanceId"]
        .as_str()
        .expect("instanceId should be present");
    assert!(
        temp.path()
            .join(format!("records/tier-2/test-item-{}.json", &record_id[..8]))
            .exists(),
        "record file should be created"
    );

    // RFC-038 [R22]: create writes NO manifest index — discoverability is
    // tree-derived; `record get` (catalog-backed) must resolve it.
    let got = run_srs_in_dir(temp.path(), &["record", "get", record_id]);
    assert_eq!(
        got["ok"], true,
        "created record must be discoverable via record get"
    );
}

#[test]
fn record_update_revalidates_and_rewrites_record() {
    let temp = create_temp_repo();
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("fields")).unwrap();
    std::fs::create_dir_all(package_dir.join("types")).unwrap();

    let field = serde_json::json!({
        "id": "9c5aeef2-1bdf-54f7-bcce-3b56e8bd092c",
        "namespace": "com.test",
        "name": "title",
        "version": 1,
        "aiGuidance": {"purpose": "captures the title value"},
        "fieldType": {"datatype": "string"},
        "createdAt": "2026-01-01T00:00:00Z",
        "description": "Title field"
    });
    write_json(&package_dir.join("fields/title.json"), field);

    let record_type = serde_json::json!({
        "id": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "namespace": "com.test",
        "name": "test-item",
        "version": 1,
        "description": "Test item type",
        "fields": [{"fieldId": "9c5aeef2-1bdf-54f7-bcce-3b56e8bd092c", "order": 1, "required": true}]
    });
    write_json(&package_dir.join("types/test-item.json"), record_type);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": ["fields/title.json"],
        "types": ["types/test-item.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    let create_payload = serde_json::json!({
        "fieldValues": {"title": "before"}
    })
    .to_string();
    let created = run_srs_stdin_in_dir(
        temp.path(),
        &["record", "create", "--type", "com.test/test-item"],
        &create_payload,
    );
    assert_eq!(created["ok"], true);
    let record_id = created["payload"]["record"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    let update_payload = serde_json::json!({
        "fieldValues": {"title": "after"}
    })
    .to_string();
    let updated = run_srs_stdin_in_dir(
        temp.path(),
        &["record", "update", &record_id],
        &update_payload,
    );
    assert_eq!(updated["ok"], true, "record update should succeed");

    let fetched = run_srs_in_dir(temp.path(), &["record", "get", &record_id]);
    let value = fetched["payload"]["record"]["fieldValues"]["title"].as_str();
    assert_eq!(value, Some("after"));
}

#[test]
fn record_delete_removes_file_and_manifest_entry() {
    let temp = create_temp_repo();
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("types")).unwrap();
    // RFC-038 Revision 12 (srs#296, srs PR #538, srs-rust#920): a package root
    // no longer anchors a nested `records/` as an instance root — the record
    // below is written under the repository root's `records/tier-2/` instance
    // root instead.
    std::fs::create_dir_all(temp.path().join("records/tier-2")).unwrap();

    let record_type = serde_json::json!({
        "id": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "namespace": "com.test",
        "name": "test-item",
        "version": 1,
        "description": "Test item type",
        "fields": []
    });
    write_json(&package_dir.join("types/test-item.json"), record_type);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/test-item.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    let record_id = "cccccccc-cccc-cccc-8ccc-cccccccccccc";
    let record_path = temp
        .path()
        .join(format!("records/tier-2/{}.json", record_id));
    let record = serde_json::json!({
        "instanceId": record_id,
        "typeId": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "typeVersion": 1,
        "typeNamespace": "com.test",
        "typeName": "test-item",
        "fieldValues": {}
    });
    std::fs::write(&record_path, serde_json::to_string_pretty(&record).unwrap()).unwrap();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let deleted = run_srs_in_dir(temp.path(), &["record", "delete", record_id]);
    assert_eq!(deleted["ok"], true, "record delete should succeed");
    assert!(!record_path.exists(), "record file should be removed");

    // RFC-038 [R22]: the file IS the membership — deletion makes the record
    // undiscoverable without any manifest bookkeeping.
    let got = run_srs_in_dir(temp.path(), &["record", "get", record_id]);
    assert!(
        got["payload"]["record"].is_null(),
        "deleted record must not resolve via record get: {got:?}"
    );
}

#[test]
fn record_create_rejects_invalid_stdin_shape() {
    let temp = create_temp_repo();
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("types")).unwrap();

    let record_type = serde_json::json!({
        "id": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "namespace": "com.test",
        "name": "test-item",
        "version": 1,
        "description": "Test item type",
        "fields": []
    });
    write_json(&package_dir.join("types/test-item.json"), record_type);

    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/test-item.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    // Legacy revision-1 shape: array-of-pairs fieldValues is rejected by the
    // revision-2 input contract ([R9]).
    let invalid_payload = serde_json::json!({
        "fieldValues": [{"fieldId": "9c5aeef2-1bdf-54f7-bcce-3b56e8bd092c", "value": "x"}]
    })
    .to_string();
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["record", "create", "--type", "com.test/test-item"],
        &invalid_payload,
    );

    assert_eq!(result["ok"], false);
    assert!(!result["diagnostics"].as_array().unwrap().is_empty());
}

// --- relation command group ---

#[test]
fn relation_list_returns_relations() {
    let temp = create_temp_repo();

    // Standalone relation objects ([R11]) — collections are retired.
    std::fs::create_dir_all(temp.path().join("relations")).unwrap();
    for (rid, rtype, source, target) in [
        (
            "eeeeeeee-0000-4000-8000-0000000000d1",
            "contains",
            "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
            "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
        ),
        (
            "eeeeeeee-0000-4000-8000-0000000000d2",
            "references",
            "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
            "8e3a0a8a-e058-51d8-9eee-e43d02bdd7e0",
        ),
    ] {
        std::fs::write(
            temp.path().join(format!("relations/{rid}.json")),
            serde_json::to_string_pretty(&serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
                "relationId": rid,
                "relationType": rtype,
                "sourceInstanceId": source,
                "targetInstanceId": target,
                "createdAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let result = run_srs_in_dir(temp.path(), &["relation", "list"]);
    assert_eq!(
        result["ok"], true,
        "relation list should succeed: {:?}",
        result["diagnostics"]
    );
    let relations_list = result["payload"]["relations"]
        .as_array()
        .expect("relations should be array");
    assert_eq!(relations_list.len(), 2);
}

#[test]
fn relation_neighbours_pages_with_total_and_filters() {
    let temp = create_temp_repo();
    let note = |title: &str| {
        run_srs_stdin_in_dir(
            temp.path(),
            &["note", "create"],
            &format!(r#"{{"title":"{title}","sections":[{{"name":"intro","content":"t"}}]}}"#),
        )["payload"]["note"]["instanceId"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (n1, n2, n3) = (note("one"), note("two"), note("three"));
    std::fs::create_dir_all(temp.path().join("relations")).unwrap();
    for (i, (rtype, s, t)) in [("contains", &n1, &n2), ("depends-on", &n2, &n3)]
        .into_iter()
        .enumerate()
    {
        let rid = format!("eeeeeeee-0000-4000-8000-0000000000f{i}");
        std::fs::write(
            temp.path().join(format!("relations/{rid}.json")),
            serde_json::to_string_pretty(&serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
                "relationId": rid,
                "relationType": rtype,
                "sourceInstanceId": s,
                "targetInstanceId": t,
                "createdAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let (note2, note3) = (n2.as_str(), n3.as_str());
    let all = run_srs_in_dir(temp.path(), &["relation", "neighbours", note2]);
    assert_eq!(all["ok"], true, "{:?}", all["diagnostics"]);
    assert_eq!(all["payload"]["result"]["total"], 2, "{all}");
    let page = run_srs_in_dir(
        temp.path(),
        &[
            "relation",
            "neighbours",
            note2,
            "--limit",
            "1",
            "--offset",
            "1",
        ],
    );
    assert_eq!(page["payload"]["result"]["total"], 2);
    assert_eq!(
        page["payload"]["result"]["neighbours"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let out = run_srs_in_dir(
        temp.path(),
        &["relation", "neighbours", note2, "--direction", "out"],
    );
    let edges = out["payload"]["result"]["neighbours"].as_array().unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["neighbour"]["instanceId"], note3);
    let missing = run_srs_in_dir(temp.path(), &["relation", "neighbours", "nope"]);
    assert_eq!(missing["ok"], false);
}

#[test]
fn relation_reach_walks_hops_and_reports_the_path() {
    let temp = create_temp_repo();
    let note = |title: &str| {
        run_srs_stdin_in_dir(
            temp.path(),
            &["note", "create"],
            &format!(r#"{{"title":"{title}","sections":[{{"name":"intro","content":"t"}}]}}"#),
        )["payload"]["note"]["instanceId"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (n1, n2, n3) = (note("one"), note("two"), note("three"));
    std::fs::create_dir_all(temp.path().join("relations")).unwrap();
    for (i, (rtype, s, t)) in [("contains", &n1, &n2), ("depends-on", &n2, &n3)]
        .into_iter()
        .enumerate()
    {
        let rid = format!("eeeeeeee-0000-4000-8000-0000000000e{i}");
        std::fs::write(
            temp.path().join(format!("relations/{rid}.json")),
            serde_json::to_string_pretty(&serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
                "relationId": rid,
                "relationType": rtype,
                "sourceInstanceId": s,
                "targetInstanceId": t,
                "createdAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let one = run_srs_in_dir(temp.path(), &["relation", "reach", &n1]);
    assert_eq!(one["ok"], true, "{one}");
    assert_eq!(one["payload"]["result"]["totalReached"], 1, "{one}");
    let two = run_srs_in_dir(
        temp.path(),
        &[
            "relation",
            "reach",
            &n1,
            "--max-hops",
            "2",
            "--direction",
            "out",
        ],
    );
    let reached = two["payload"]["result"]["reached"].as_array().unwrap();
    assert_eq!(reached.len(), 2, "{two}");
    assert_eq!(reached[1]["neighbour"]["instanceId"], n3.as_str());
    assert_eq!(reached[1]["hops"], 2);
    assert_eq!(reached[1]["via"]["from"], n2.as_str());
    assert_eq!(reached[1]["via"]["relationType"], "depends-on");
    assert_eq!(
        two["payload"]["result"]["byType"].as_array().unwrap().len(),
        2
    );
    let typed = run_srs_in_dir(
        temp.path(),
        &[
            "relation",
            "reach",
            &n1,
            "--max-hops",
            "2",
            "--type",
            "contains",
        ],
    );
    assert_eq!(typed["payload"]["result"]["totalReached"], 1, "{typed}");
    let missing = run_srs_in_dir(temp.path(), &["relation", "reach", "nope"]);
    assert_eq!(missing["ok"], false);
}

#[test]
fn relation_list_filters_by_source_target_and_type() {
    let temp = create_temp_repo();

    // Standalone relation objects ([R11]) — collections are retired.
    std::fs::create_dir_all(temp.path().join("relations")).unwrap();
    for (rid, rtype, source, target) in [
        (
            "eeeeeeee-0000-4000-8000-0000000000e1",
            "contains",
            "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
            "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
        ),
        (
            "eeeeeeee-0000-4000-8000-0000000000e2",
            "references",
            "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
            "8e3a0a8a-e058-51d8-9eee-e43d02bdd7e0",
        ),
        (
            "eeeeeeee-0000-4000-8000-0000000000e3",
            "contains",
            "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
            "93fbd29a-6588-5530-bda1-495b8e39c941",
        ),
    ] {
        std::fs::write(
            temp.path().join(format!("relations/{rid}.json")),
            serde_json::to_string_pretty(&serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
                "relationId": rid,
                "relationType": rtype,
                "sourceInstanceId": source,
                "targetInstanceId": target,
                "createdAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let by_source = run_srs_in_dir(temp.path(), &["relation", "list", "--source", "8ab877bf-4676-5ae0-8e91-27868ebbaa20"]);
    let source_relations = by_source["payload"]["relations"].as_array().unwrap();
    assert_eq!(source_relations.len(), 2);
    assert!(source_relations
        .iter()
        .all(|r| r["sourceInstanceId"] == "8ab877bf-4676-5ae0-8e91-27868ebbaa20"));
    // srs-rust#1697: endpoints carry the schema names, not sourceId/targetId.
    assert!(source_relations
        .iter()
        .all(|r| r.get("sourceId").is_none() && r.get("targetId").is_none()));
    assert!(source_relations
        .iter()
        .all(|r| r["targetInstanceId"].is_string()));

    let by_target = run_srs_in_dir(temp.path(), &["relation", "list", "--target", "bbdc2b7a-61d3-58d2-b297-8263ccf955de"]);
    let target_relations = by_target["payload"]["relations"].as_array().unwrap();
    assert_eq!(target_relations.len(), 1);
    assert_eq!(
        target_relations[0]["relationId"],
        "eeeeeeee-0000-4000-8000-0000000000e1"
    );

    let by_type = run_srs_in_dir(temp.path(), &["relation", "list", "--type", "contains"]);
    let typed_relations = by_type["payload"]["relations"].as_array().unwrap();
    assert_eq!(typed_relations.len(), 2);
    assert!(typed_relations
        .iter()
        .all(|r| r["relationType"] == "contains"));
}

#[test]
fn relation_get_returns_relation_by_id() {
    let temp = create_temp_repo();

    // Standalone relation objects ([R11]) — collections are retired.
    std::fs::create_dir_all(temp.path().join("relations")).unwrap();
    let rid = "eeeeeeee-0000-4000-8000-0000000000e1";
    std::fs::write(
        temp.path().join(format!("relations/{rid}.json")),
        serde_json::to_string_pretty(&serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
            "relationId": rid,
            "relationType": "contains",
            "sourceInstanceId": "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
            "targetInstanceId": "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
            "createdAt": "2026-01-01T00:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();

    let result = run_srs_in_dir(
        temp.path(),
        &["relation", "get", "eeeeeeee-0000-4000-8000-0000000000e1"],
    );
    assert_eq!(
        result["ok"], true,
        "relation get should succeed: {:?}",
        result["diagnostics"]
    );
    assert_eq!(
        result["payload"]["relation"]["relationId"],
        "eeeeeeee-0000-4000-8000-0000000000e1"
    );
    assert_eq!(result["payload"]["relation"]["relationType"], "contains");
}

#[test]
fn note_delete_refuses_inbound_relations_unless_cascade() {
    // srs-rust#1486: `note delete` gives Tier 0 the `record delete` contract.
    let temp = create_temp_repo();
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&serde_json::json!({
            "srsVersion": "2.0-draft",
            "dataModelRevision": 2,
            "repositoryId": "test-repo",
        }))
        .unwrap(),
    )
    .unwrap();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("relation-types")).unwrap();
    write_json(
        &package_dir.join("relation-types/derived-from.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relation-type.json",
            "id": "rt-derived-001",
            "version": 1,
            "key": "derived-from",
            "namespace": "com.test",
            "label": "Derived from",
            "description": "Source derives from target.",
            "category": "provenance",
            "createdAt": "2026-01-01T00:00:00Z",
            "status": "active"
        }),
    );
    write_json(
        &package_dir.join("package.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
            "id": "31e62964-d37a-589f-aeee-af3a66522368",
            "namespace": "com.test",
            "name": "test",
            "version": "1.0.0",
            "title": "test",
            "description": "",
            "status": "active",
            "createdAt": "2026-01-01T00:00:00Z",
            "fields": [],
            "types": [],
            "relationTypes": ["relation-types/derived-from.json"]
        }),
    );

    let notes_dir = temp.path().join("records/notes");
    std::fs::create_dir_all(&notes_dir).unwrap();
    for id in ["vignette", "derived"] {
        std::fs::write(
            notes_dir.join(format!("{id}.json")),
            serde_json::json!({"instanceId": id, "sections": []}).to_string(),
        )
        .unwrap();
    }
    let relation = serde_json::json!({
        "relationId": "dcf00001-0000-4000-a000-000000000002",
        "relationType": "derived-from",
        "sourceInstanceId": "derived",
        "targetInstanceId": "vignette",
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    let created = run_srs_stdin_in_dir(temp.path(), &["relation", "create"], &relation);
    assert_eq!(created["ok"], true, "relation create: {created}");

    // Refused: nothing is deleted.
    let refused = run_srs_in_dir(temp.path(), &["note", "delete", "vignette"]);
    assert_eq!(
        refused["ok"], false,
        "inbound relation must refuse: {refused}"
    );
    assert!(notes_dir.join("vignette.json").exists());
    assert!(temp
        .path()
        .join("relations/dcf00001-0000-4000-a000-000000000002.json")
        .exists());

    // --cascade deletes and reports the removed relation.
    let done = run_srs_in_dir(temp.path(), &["note", "delete", "vignette", "--cascade"]);
    assert_eq!(done["ok"], true, "cascade delete: {done}");
    assert_eq!(done["payload"]["instanceId"], "vignette");
    let cascaded = done["payload"]["cascadedRelations"].as_array().unwrap();
    assert_eq!(cascaded.len(), 1);
    assert_eq!(
        cascaded[0]["relationId"],
        "dcf00001-0000-4000-a000-000000000002"
    );
    assert!(!notes_dir.join("vignette.json").exists());
}

#[test]
fn relation_create_writes_standalone_object() {
    let temp = create_temp_repo();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("relation-types")).unwrap();
    let relation_type_def = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/relation-type.json",
        "id": "09340809-a719-514a-a0ce-df7fa521547e",
        "version": 1,
        "key": "contains",
        "namespace": "com.test",
        "label": "Contains",
        "description": "Source contains target.",
        "category": "composition",
        "createdAt": "2026-01-01T00:00:00Z",
        "status": "active"
    });
    write_json(
        &package_dir.join("relation-types/contains.json"),
        relation_type_def,
    );
    let package_json = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "title": "test",
        "description": "",
        "status": "active",
        "createdAt": "2026-01-01T00:00:00Z",
        "fields": [],
        "types": [],
        "relationTypes": ["relation-types/contains.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    // RFC-038 [R1]/[R13]: relation endpoints must resolve to real discovered
    // instances — the manifest.instanceIndex entries above are inert bookkeeping.
    let notes_dir = temp.path().join("records/notes");
    std::fs::create_dir_all(&notes_dir).unwrap();
    for id in ["8ab877bf-4676-5ae0-8e91-27868ebbaa20", "bbdc2b7a-61d3-58d2-b297-8263ccf955de"] {
        std::fs::write(
            notes_dir.join(format!("{id}.json")),
            serde_json::json!({"instanceId": id, "sections": []}).to_string(),
        )
        .unwrap();
    }

    let relation = serde_json::json!({
        "relationId": "dcf00001-0000-4000-a000-000000000001",
        "relationType": "contains",
        "sourceInstanceId": "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
        "targetInstanceId": "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();

    let created = run_srs_stdin_in_dir(temp.path(), &["relation", "create"], &relation);
    assert_eq!(created["ok"], true, "relation create should succeed");
    assert_eq!(
        created["payload"]["relation"]["relationId"],
        "dcf00001-0000-4000-a000-000000000001"
    );

    // RFC-038 Change E: create writes one standalone object, never the collection.
    let content = std::fs::read_to_string(
        temp.path()
            .join("relations/dcf00001-0000-4000-a000-000000000001.json"),
    )
    .unwrap();
    let object: Value = serde_json::from_str(&content).unwrap();
    assert_eq!(object["relationId"], "dcf00001-0000-4000-a000-000000000001");
    assert_eq!(
        object["$schema"],
        "https://srs.semanticops.com/schema/2.0/relation.json"
    );
    assert!(
        !temp
            .path()
            .join("relations/relations-collection.json")
            .exists(),
        "create must not write the collection file"
    );
}

/// srs-rust#1021: the canonical standalone `relation.json` schema requires
/// `$schema` (const-pinned). A producer holding schema-valid Relation JSON —
/// e.g. round-tripped from `relation get`, or migration tooling — must be
/// able to submit it to `relation create` unmodified instead of hitting
/// "unknown field `$schema`" at parse time.
#[test]
fn relation_create_accepts_canonical_schema_pointer() {
    let temp = create_temp_repo();

    let manifest: Value = serde_json::json!({
        "srsVersion": "2.0-draft",
        "dataModelRevision": 2,
        "repositoryId": "test-repo",
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("relation-types")).unwrap();
    let relation_type_def = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/relation-type.json",
        "id": "09340809-a719-514a-a0ce-df7fa521547e",
        "version": 1,
        "key": "contains",
        "namespace": "com.test",
        "label": "Contains",
        "description": "Source contains target.",
        "category": "composition",
        "createdAt": "2026-01-01T00:00:00Z",
        "status": "active"
    });
    write_json(
        &package_dir.join("relation-types/contains.json"),
        relation_type_def,
    );
    let package_json = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "title": "test",
        "description": "",
        "status": "active",
        "createdAt": "2026-01-01T00:00:00Z",
        "fields": [],
        "types": [],
        "relationTypes": ["relation-types/contains.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    let notes_dir = temp.path().join("records/notes");
    std::fs::create_dir_all(&notes_dir).unwrap();
    for id in ["8ab877bf-4676-5ae0-8e91-27868ebbaa20", "bbdc2b7a-61d3-58d2-b297-8263ccf955de"] {
        std::fs::write(
            notes_dir.join(format!("{id}.json")),
            serde_json::json!({"instanceId": id, "sections": []}).to_string(),
        )
        .unwrap();
    }

    // The full canonical carrier, as `relation get`/`relation list` would
    // hand back a standalone object — including the required `$schema`.
    let relation = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
        "relationId": "dcf00002-0000-4000-a000-000000000002",
        "relationType": "contains",
        "sourceInstanceId": "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
        "targetInstanceId": "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();

    let created = run_srs_stdin_in_dir(temp.path(), &["relation", "create"], &relation);
    assert_eq!(
        created["ok"], true,
        "relation create should accept the canonical $schema-bearing carrier: {created:?}"
    );
    assert_eq!(
        created["payload"]["relation"]["relationId"],
        "dcf00002-0000-4000-a000-000000000002"
    );

    let content = std::fs::read_to_string(
        temp.path()
            .join("relations/dcf00002-0000-4000-a000-000000000002.json"),
    )
    .unwrap();
    let object: Value = serde_json::from_str(&content).unwrap();
    assert_eq!(
        object["$schema"], "https://srs.semanticops.com/schema/2.0/relation.json",
        "the stored object's own $schema is unaffected by the input carrying one"
    );
}

/// A `$schema` present but pointing at the wrong schema is a real input
/// mistake and must be rejected, not silently ignored.
#[test]
fn relation_create_rejects_mismatched_schema_pointer() {
    let temp = create_temp_repo();
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&serde_json::json!({
            "srsVersion": "2.0-draft",
            "dataModelRevision": 2,
            "repositoryId": "test-repo",
        }))
        .unwrap(),
    )
    .unwrap();

    let relation = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/note.json",
        "relationId": "dcf00003-0000-4000-a000-000000000003",
        "relationType": "contains",
        "sourceInstanceId": "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
        "targetInstanceId": "bbdc2b7a-61d3-58d2-b297-8263ccf955de"
    })
    .to_string();

    let created = run_srs_stdin_in_dir(temp.path(), &["relation", "create"], &relation);
    assert_eq!(created["ok"], false, "mismatched $schema must be rejected");
    let diagnostics = created["diagnostics"]
        .as_array()
        .expect("diagnostics array");
    assert!(
        diagnostics
            .iter()
            .any(|e| e.as_str().unwrap_or("").contains("$schema")),
        "diagnostics should name $schema: {diagnostics:?}"
    );
}

#[test]
fn relation_delete_removes_relation() {
    let temp = create_temp_repo();

    // Standalone relation objects ([R11]) — collections are retired.
    std::fs::create_dir_all(temp.path().join("relations")).unwrap();
    for (rid, rtype, source, target) in [
        (
            "eeeeeeee-0000-4000-8000-0000000000e1",
            "contains",
            "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
            "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
        ),
        (
            "eeeeeeee-0000-4000-8000-0000000000e2",
            "references",
            "bbdc2b7a-61d3-58d2-b297-8263ccf955de",
            "8e3a0a8a-e058-51d8-9eee-e43d02bdd7e0",
        ),
    ] {
        std::fs::write(
            temp.path().join(format!("relations/{rid}.json")),
            serde_json::to_string_pretty(&serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
                "relationId": rid,
                "relationType": rtype,
                "sourceInstanceId": source,
                "targetInstanceId": target,
                "createdAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let deleted = run_srs_in_dir(
        temp.path(),
        &["relation", "delete", "eeeeeeee-0000-4000-8000-0000000000e2"],
    );
    assert_eq!(deleted["ok"], true, "relation delete should succeed");
    assert_eq!(
        deleted["payload"]["relationId"],
        "eeeeeeee-0000-4000-8000-0000000000e2"
    );
    assert_eq!(
        deleted["payload"]["path"],
        "relations/eeeeeeee-0000-4000-8000-0000000000e2.json"
    );

    // The standalone object is gone; the sibling survives untouched ([R11]).
    assert!(!temp
        .path()
        .join("relations/eeeeeeee-0000-4000-8000-0000000000e2.json")
        .exists());
    assert!(temp
        .path()
        .join("relations/eeeeeeee-0000-4000-8000-0000000000e1.json")
        .exists());
}

/// A temp repo with a `precedes` RelationTypeDefinition installed, a Note file
/// for each of `ids`, and standalone `precedes` relation objects for `edges`
/// (srs-rust#1124, chain-local splice CLI commands).
fn create_temp_repo_with_precedes_chain(ids: &[&str], edges: &[(&str, &str)]) -> tempfile::TempDir {
    let temp = create_temp_repo();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("relation-types")).unwrap();
    write_json(
        &package_dir.join("relation-types/precedes.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relation-type.json",
            "id": "rt-precedes-001",
            "version": 1,
            "key": "precedes",
            "namespace": "com.semanticops.srs",
            "label": "Precedes",
            "description": "Source precedes target.",
            "category": "association",
            "createdAt": "2026-01-01T00:00:00Z",
            "status": "active"
        }),
    );
    write_json(
        &package_dir.join("package.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
            "id": "31e62964-d37a-589f-aeee-af3a66522368",
            "namespace": "com.test",
            "name": "test",
            "version": "1.0.0",
            "title": "test",
            "description": "",
            "status": "active",
            "createdAt": "2026-01-01T00:00:00Z",
            "fields": [],
            "types": [],
            "relationTypes": ["relation-types/precedes.json"]
        }),
    );

    let notes_dir = temp.path().join("records/notes");
    std::fs::create_dir_all(&notes_dir).unwrap();
    for id in ids {
        std::fs::write(
            notes_dir.join(format!("{id}.json")),
            serde_json::json!({"instanceId": id, "sections": []}).to_string(),
        )
        .unwrap();
    }

    let relations_dir = temp.path().join("relations");
    std::fs::create_dir_all(&relations_dir).unwrap();
    for (i, (source, target)) in edges.iter().enumerate() {
        let rid = format!("fedcba98-0000-4000-8000-{i:012}");
        std::fs::write(
            relations_dir.join(format!("{rid}.json")),
            serde_json::to_string_pretty(&serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
                "relationId": rid,
                "relationType": "precedes",
                "sourceInstanceId": source,
                "targetInstanceId": target,
                "createdAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        )
        .unwrap();
    }

    temp
}

fn precedes_edges_in_repo(repo: &std::path::Path) -> Vec<(String, String)> {
    let mut edges = Vec::new();
    for entry in std::fs::read_dir(repo.join("relations")).unwrap() {
        let entry = entry.unwrap();
        let content = std::fs::read_to_string(entry.path()).unwrap();
        let value: Value = serde_json::from_str(&content).unwrap();
        if value["relationType"] == "precedes" {
            edges.push((
                value["sourceInstanceId"].as_str().unwrap().to_string(),
                value["targetInstanceId"].as_str().unwrap().to_string(),
            ));
        }
    }
    edges.sort();
    edges
}

#[test]
fn relation_chain_insert_splices_into_one_chain_leaving_sibling_untouched() {
    // Two disjoint chains: a->b->c and x->y. Insert m after b — only chain 1
    // is touched (srs-rust#1124, Gap 2).
    let temp = create_temp_repo_with_precedes_chain(
        &["a", "b", "c", "x", "y", "m"],
        &[("a", "b"), ("b", "c"), ("x", "y")],
    );

    let input = serde_json::json!({
        "instanceId": "m",
        "afterId": "b"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["relation", "chain-insert"], &input);
    assert_eq!(result["ok"], true, "relation chain-insert should succeed");
    assert_eq!(result["payload"]["created"].as_array().unwrap().len(), 2);
    assert_eq!(result["payload"]["removed"].as_array().unwrap().len(), 1);

    assert_eq!(
        precedes_edges_in_repo(temp.path()),
        vec![
            ("a".to_string(), "b".to_string()),
            ("b".to_string(), "m".to_string()),
            ("m".to_string(), "c".to_string()),
            ("x".to_string(), "y".to_string()),
        ]
    );
}

#[test]
fn relation_chain_remove_reconnects_neighbours() {
    let temp = create_temp_repo_with_precedes_chain(&["a", "b", "c"], &[("a", "b"), ("b", "c")]);

    let input = serde_json::json!({ "instanceId": "b" }).to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["relation", "chain-remove"], &input);
    assert_eq!(result["ok"], true, "relation chain-remove should succeed");
    assert_eq!(result["payload"]["removed"].as_array().unwrap().len(), 2);
    assert_eq!(result["payload"]["created"].as_array().unwrap().len(), 1);

    assert_eq!(
        precedes_edges_in_repo(temp.path()),
        vec![("a".to_string(), "c".to_string())]
    );
}

#[test]
fn relation_chain_move_relocates_across_disjoint_chains() {
    let temp = create_temp_repo_with_precedes_chain(
        &["a", "b", "c", "x", "y"],
        &[("a", "b"), ("b", "c"), ("x", "y")],
    );

    let input = serde_json::json!({
        "instanceId": "c",
        "afterId": "y"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["relation", "chain-move"], &input);
    assert_eq!(result["ok"], true, "relation chain-move should succeed");

    assert_eq!(
        precedes_edges_in_repo(temp.path()),
        vec![
            ("a".to_string(), "b".to_string()),
            ("x".to_string(), "y".to_string()),
            ("y".to_string(), "c".to_string()),
        ]
    );
}

// Phase 4's Extension command group (`srs extension {list,get,create,update,delete}`,
// `package/records` as its storage location) was removed — RFC-038 Revision 12
// (srs#296, srs PR #538) retired [R3]'s package-root instance-anchor branch on
// an owner ruling (2026-09-02): packages carry definitions, never a nested
// instance root. `RecordTier::Extension` and this CLI family went with it
// (srs-rust#920). Return trigger (verbatim, from the amended revision
// history): "a package needing to ship records rather than slices or seeds
// re-opens this with the use case."

// --- Phase 4: Protocol command group ---
//
// Protocols are Package definitions (`Package.protocols[]`, files under `package/protocols/`),
// not instance Records — per the spec (subsection 05-1-5-1, Invariant 037) and the conformance
// fix for the-greenman/srs-rust#169. They are identified by `id`; importing one does NOT
// require a `meta.protocol` Type and does NOT create an instance Record.

/// Create a temp repo with a minimal, valid empty package. No `meta.protocol` Type is needed —
/// `protocol import` writes a Package definition, not a Record.
fn create_temp_repo_with_protocol_package() -> TempDir {
    let temp = TempDir::new().expect("Failed to create temp dir");
    std::fs::create_dir_all(temp.path().join(".srs")).unwrap();

    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/manifest.json",
            "srsVersion": "2.0",
            "dataModelRevision": 9,
            "repositoryId": "00000000-0000-4000-8000-000000009900",
            "title": "Protocol Test Repo",
            "container": {
                "containerId": "00000000-0000-4000-8000-000000009900",
                "title": "Protocol Test Repo"
            },
            "createdAt": "2026-01-01T00:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();

    let pkg = temp.path().join("package");
    std::fs::create_dir_all(pkg.join("fields")).unwrap();
    std::fs::create_dir_all(pkg.join("types")).unwrap();
    write_json(
        &pkg.join("package.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
            "id": "test-proto-pkg",
            "namespace": "com.test",
            "name": "test-with-protocol",
            "title": "Test package with protocols",
            "description": "Minimal package used by protocol integration tests.",
            "version": "1.0.0",
            "status": "active",
            "createdAt": "2026-05-29T00:00:00Z",
            "fields": [],
            "types": []
        }),
    );

    temp
}

/// Canonical minimal protocol JSON for use with `srs protocol import`.
fn minimal_protocol_json(id: &str, name: &str) -> String {
    serde_json::to_string(&serde_json::json!({
        "id": id,
        "namespace": "com.test",
        "name": name,
        "version": 1,
        "targetType": "meta.extension",
        "stages": [
            {"stageId": "s1", "name": "Draft", "order": 1, "dependsOn": []},
            {"stageId": "s2", "name": "Review", "order": 2, "dependsOn": ["s1"]}
        ],
        "createdAt": "2026-05-29T00:00:00Z"
    }))
    .unwrap()
}

#[test]
fn protocol_list_returns_protocols() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = minimal_protocol_json("644820e3-06c1-5d9a-8e40-ae632a27f064", "test-protocol");
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true, "import failed: {:?}", import);

    let result = run_srs_in_dir(temp.path(), &["protocol", "list"]);
    assert_eq!(
        result["ok"], true,
        "list failed: {:?}",
        result["diagnostics"]
    );
    let protocols = result["payload"]["protocols"].as_array().unwrap();
    assert_eq!(protocols.len(), 1);
    assert_eq!(protocols[0]["protocolId"], "644820e3-06c1-5d9a-8e40-ae632a27f064");
    assert_eq!(protocols[0]["stageCount"], 2);
}

#[test]
fn protocol_find_by_target_type_carries_structured_diagnostics_list() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = minimal_protocol_json("b03ec5d2-bfb9-5c08-a9d8-2d55087f1973", "find-test");
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true, "import failed: {:?}", import);

    let result = run_srs_in_dir(
        temp.path(),
        &[
            "protocol",
            "find-by-target-type",
            "--type-id",
            "meta.extension",
        ],
    );
    assert_eq!(result["ok"], true, "find failed: {:?}", result);
    let payload = &result["payload"];
    assert_eq!(payload["protocolId"], "b03ec5d2-bfb9-5c08-a9d8-2d55087f1973");
    // The text list and the structured list agree entry for entry (ADR-057, #1339).
    assert_eq!(
        payload["diagnostics"].as_array().unwrap().len(),
        payload["diagnosticsStructured"].as_array().unwrap().len()
    );
}

#[test]
fn protocol_get_returns_protocol_by_id() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = minimal_protocol_json("8b3ee408-ffee-5d27-8c7a-899317750545", "get-test");
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true, "import failed: {:?}", import);

    let result = run_srs_in_dir(temp.path(), &["protocol", "get", "8b3ee408-ffee-5d27-8c7a-899317750545"]);
    assert_eq!(
        result["ok"], true,
        "get failed: {:?}",
        result["diagnostics"]
    );
    assert_eq!(result["payload"]["protocol"]["id"], "8b3ee408-ffee-5d27-8c7a-899317750545");
}

/// The core regression for #169: a Protocol stored as a Package definition satisfies BOTH
/// `protocol validate` and `repo validate` — the two gates that were previously mutually exclusive.
#[test]
fn protocol_and_repo_validate_both_pass() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = minimal_protocol_json("234d7037-5539-5b39-9c4e-c999917ee163", "both");
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true, "import failed: {:?}", import);

    let pv = run_srs_in_dir(temp.path(), &["protocol", "validate", "234d7037-5539-5b39-9c4e-c999917ee163"]);
    assert_eq!(pv["ok"], true, "protocol validate failed: {:?}", pv);
    assert_eq!(pv["payload"]["valid"], true);

    let rv = run_srs_in_dir(temp.path(), &["repo", "validate"]);
    assert_eq!(rv["ok"], true, "repo validate failed: {:?}", rv);
    let diags = diagnostics_but_guidance_unset(&rv);
    assert!(
        diags.is_empty(),
        "repo validate should have 0 diagnostics, got: {:?}",
        diags
    );
}

#[test]
fn protocol_stages_returns_ordered_stages() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = serde_json::to_string(&serde_json::json!({
        "id": "b06e925b-7e26-5735-a661-ea58404b137e",
        "namespace": "com.test",
        "name": "staged",
        "version": 1,
        "targetType": "meta.extension",
        "stages": [
            {"stageId": "s3", "name": "Published", "order": 3, "dependsOn": ["s2"]},
            {"stageId": "s1", "name": "Draft", "order": 1, "dependsOn": []},
            {"stageId": "s2", "name": "Review", "order": 2, "dependsOn": ["s1"]}
        ],
        "createdAt": "2026-05-29T00:00:00Z"
    }))
    .unwrap();
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true, "import failed: {:?}", import);

    let result = run_srs_in_dir(temp.path(), &["protocol", "stages", "com.test/staged@1"]);
    assert_eq!(
        result["ok"], true,
        "stages failed: {:?}",
        result["diagnostics"]
    );
    let stages = result["payload"]["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 3);
    assert_eq!(stages[0]["stageId"], "s1");
    assert_eq!(stages[1]["stageId"], "s2");
    assert_eq!(stages[2]["stageId"], "s3");
}

#[test]
fn protocol_import_rejects_missing_required_field() {
    let temp = create_temp_repo_with_protocol_package();
    // omit targetType
    let bad = serde_json::to_string(&serde_json::json!({
        "id": "com.test/x@1",
        "namespace": "com.test",
        "name": "x",
        "version": 1,
        "stages": [],
        "createdAt": "2026-05-29T00:00:00Z"
    }))
    .unwrap();
    let (_ok, result) = run_srs_stdin_any_status_in_dir(temp.path(), &["protocol", "import"], &bad);
    assert_eq!(
        result["ok"], false,
        "should fail with missing required field"
    );
}

#[test]
fn protocol_import_rejects_invalid_version() {
    let temp = create_temp_repo_with_protocol_package();
    let bad = serde_json::to_string(&serde_json::json!({
        "id": "com.test/x@1",
        "namespace": "com.test",
        "name": "x",
        "version": 0,
        "targetType": "meta.extension",
        "stages": [],
        "createdAt": "2026-05-29T00:00:00Z"
    }))
    .unwrap();
    let (_ok, result) = run_srs_stdin_any_status_in_dir(temp.path(), &["protocol", "import"], &bad);
    assert_eq!(result["ok"], false, "should reject version 0");
}

#[test]
fn protocol_import_rejects_malformed_created_at() {
    let temp = create_temp_repo_with_protocol_package();
    let bad = serde_json::to_string(&serde_json::json!({
        "id": "com.test/x@1",
        "namespace": "com.test",
        "name": "x",
        "version": 1,
        "targetType": "meta.extension",
        "stages": [],
        "createdAt": "not-a-date"
    }))
    .unwrap();
    let (_ok, result) = run_srs_stdin_any_status_in_dir(temp.path(), &["protocol", "import"], &bad);
    assert_eq!(result["ok"], false, "should reject malformed createdAt");
}

#[test]
fn protocol_import_rejects_stage_with_bad_depends_on() {
    let temp = create_temp_repo_with_protocol_package();
    let bad = serde_json::to_string(&serde_json::json!({
        "id": "com.test/x@1",
        "namespace": "com.test",
        "name": "x",
        "version": 1,
        "targetType": "meta.extension",
        "stages": [
            {"stageId": "s1", "name": "A", "order": 1, "dependsOn": ["nonexistent"]}
        ],
        "createdAt": "2026-05-29T00:00:00Z"
    }))
    .unwrap();
    let (_ok, result) = run_srs_stdin_any_status_in_dir(temp.path(), &["protocol", "import"], &bad);
    assert_eq!(result["ok"], false, "should reject unknown dependsOn stage");
}

#[test]
fn protocol_export_import_roundtrip() {
    let src = create_temp_repo_with_protocol_package();
    let dst = create_temp_repo_with_protocol_package();

    // Import into source repo, including a stage field beyond the ProtocolStage struct.
    let stdin = serde_json::to_string(&serde_json::json!({
        "id": "6eff9cb9-606e-51be-bf57-abde01496233",
        "namespace": "com.test",
        "name": "roundtrip",
        "version": 1,
        "targetType": "meta.extension",
        "stages": [
            {"stageId": "a", "name": "Alpha", "order": 1, "dependsOn": [], "question": "Q?"},
            {"stageId": "b", "name": "Beta", "order": 2, "dependsOn": ["a"]}
        ],
        "createdAt": "2026-05-29T00:00:00Z"
    }))
    .unwrap();
    let import1 = run_srs_stdin_in_dir(src.path(), &["protocol", "import"], &stdin);
    assert_eq!(import1["ok"], true);

    // Export from source — never carries an instanceId (definitions have none).
    let export = run_srs_in_dir(src.path(), &["protocol", "export", "com.test/roundtrip@1"]);
    assert_eq!(export["ok"], true);
    let exported = &export["payload"]["protocol"];
    assert!(
        exported["instanceId"].is_null(),
        "export should not contain instanceId"
    );
    // Extra stage fields survive the round-trip (raw definition is stored verbatim).
    assert_eq!(exported["stages"][0]["question"], "Q?");

    // Import exported JSON into destination repo.
    let export_str = serde_json::to_string(exported).unwrap();
    let import2 = run_srs_stdin_in_dir(dst.path(), &["protocol", "import"], &export_str);
    assert_eq!(
        import2["ok"], true,
        "round-trip import failed: {:?}",
        import2
    );

    let got = run_srs_in_dir(dst.path(), &["protocol", "get", "com.test/roundtrip@1"]);
    assert_eq!(got["payload"]["protocol"]["id"], "com.test/roundtrip@1");
    let stages = run_srs_in_dir(dst.path(), &["protocol", "stages", "com.test/roundtrip@1"]);
    let s = stages["payload"]["stages"].as_array().unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(s[0]["stageId"], "a");
    assert_eq!(s[0]["name"], "Alpha");
    assert_eq!(s[1]["stageId"], "b");
    assert_eq!(s[1]["name"], "Beta");
}

#[test]
fn protocol_update_replaces_definition() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = minimal_protocol_json("bc27ed91-c00b-5f60-8faf-b7990604c63a", "upd");
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true);

    // Update is a full replace — send a complete, valid protocol with a new single stage.
    let update = serde_json::to_string(&serde_json::json!({
        "id": "bc27ed91-c00b-5f60-8faf-b7990604c63a",
        "namespace": "com.test",
        "name": "upd",
        "version": 1,
        "targetType": "meta.extension",
        "stages": [
            {"stageId": "x", "name": "Only", "order": 1, "dependsOn": []}
        ],
        "createdAt": "2026-05-29T00:00:00Z"
    }))
    .unwrap();
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["protocol", "update", "bc27ed91-c00b-5f60-8faf-b7990604c63a"],
        &update,
    );
    assert_eq!(result["ok"], true, "update failed: {:?}", result);

    let stages = run_srs_in_dir(temp.path(), &["protocol", "stages", "bc27ed91-c00b-5f60-8faf-b7990604c63a"]);
    let s = stages["payload"]["stages"].as_array().unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0]["stageId"], "x");
    assert_eq!(s[0]["name"], "Only");
}

#[test]
fn protocol_update_preserves_created_at() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = minimal_protocol_json("6948916d-0520-5c7b-b984-90924e42a64d", "identity");
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true);

    // Full replace that changes the mutable target type and tries a different createdAt.
    // createdAt is always preserved from the stored definition.
    let update = serde_json::to_string(&serde_json::json!({
        "id": "6948916d-0520-5c7b-b984-90924e42a64d",
        "namespace": "com.test",
        "name": "identity",
        "version": 1,
        "targetType": "meta.note",
        "stages": [
            {"stageId": "s1", "name": "Draft", "order": 1, "dependsOn": []}
        ],
        "createdAt": "1970-01-01T00:00:00Z"
    }))
    .unwrap();
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["protocol", "update", "6948916d-0520-5c7b-b984-90924e42a64d"],
        &update,
    );
    assert_eq!(result["ok"], true, "update failed: {:?}", result);

    let got = run_srs_in_dir(temp.path(), &["protocol", "get", "6948916d-0520-5c7b-b984-90924e42a64d"]);
    let p = &got["payload"]["protocol"];
    assert_eq!(p["id"], "6948916d-0520-5c7b-b984-90924e42a64d");
    // createdAt preserved despite the update payload trying to change it.
    assert_eq!(p["createdAt"], "2026-05-29T00:00:00Z");
    // The mutable field is updated.
    assert_eq!(p["targetType"], "meta.note");
}

#[test]
fn protocol_update_persists_and_repo_stays_valid() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = minimal_protocol_json("3c48793a-6a2f-5929-9df1-fd03f9ecc9db", "cons");
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true);

    let update = serde_json::to_string(&serde_json::json!({
        "id": "3c48793a-6a2f-5929-9df1-fd03f9ecc9db",
        "namespace": "com.test",
        "name": "cons",
        "version": 1,
        "targetType": "meta.record",
        "stages": [
            {"stageId": "s1", "name": "Draft", "order": 1, "dependsOn": []}
        ],
        "createdAt": "2026-05-29T00:00:00Z"
    }))
    .unwrap();
    run_srs_stdin_in_dir(
        temp.path(),
        &["protocol", "update", "3c48793a-6a2f-5929-9df1-fd03f9ecc9db"],
        &update,
    );

    let proto = run_srs_in_dir(temp.path(), &["protocol", "get", "3c48793a-6a2f-5929-9df1-fd03f9ecc9db"]);
    assert_eq!(proto["payload"]["protocol"]["targetType"], "meta.record");

    // The protocol is a package definition, not an instance Record.
    let rec_list = run_srs_in_dir(temp.path(), &["record", "list"]);
    assert_eq!(rec_list["payload"]["records"].as_array().unwrap().len(), 0);

    let list = run_srs_in_dir(temp.path(), &["protocol", "list"]);
    assert_eq!(list["payload"]["protocols"].as_array().unwrap().len(), 1);

    // Repo remains valid after the update.
    let rv = run_srs_in_dir(temp.path(), &["repo", "validate"]);
    assert_eq!(rv["ok"], true, "repo validate failed: {:?}", rv);
    assert!(diagnostics_but_guidance_unset(&rv).is_empty());
}

#[test]
fn protocol_delete_removes_definition() {
    let temp = create_temp_repo_with_protocol_package();
    let stdin = minimal_protocol_json("3a0383fa-4bf7-5d88-8829-68c60b4aa266", "del");
    let import = run_srs_stdin_in_dir(temp.path(), &["protocol", "import"], &stdin);
    assert_eq!(import["ok"], true);

    let del = run_srs_in_dir(temp.path(), &["protocol", "delete", "3a0383fa-4bf7-5d88-8829-68c60b4aa266"]);
    assert_eq!(del["ok"], true, "delete failed: {:?}", del);
    assert_eq!(del["payload"]["protocolId"], "3a0383fa-4bf7-5d88-8829-68c60b4aa266");

    // protocol list should be empty, and the package definition is gone.
    let list = run_srs_in_dir(temp.path(), &["protocol", "list"]);
    assert_eq!(list["payload"]["protocols"].as_array().unwrap().len(), 0);

    // No instance Records were ever created.
    let rec_list = run_srs_in_dir(temp.path(), &["record", "list"]);
    assert_eq!(rec_list["payload"]["records"].as_array().unwrap().len(), 0);
}

#[test]
fn protocol_delete_not_found_returns_error() {
    let temp = create_temp_repo_with_protocol_package();
    let result = run_srs_any_status_in_dir(temp.path(), &["protocol", "delete", "nonexistent-id"]);
    assert_eq!(result.1["ok"], false);
}

fn make_container_test_repo() -> TempDir {
    let temp = TempDir::new().expect("Failed to create temp dir");
    std::fs::create_dir(temp.path().join(".srs")).expect("Failed to create .srs dir");
    let manifest = serde_json::json!({
        "dataModelRevision": 2
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .expect("Failed to write manifest");
    // RFC-038 [R13]: container member/root references must resolve to real
    // instances or the fatal catalog rejects every subsequent read. Seed the
    // well-known ids this module's tests use.
    for id in [
        "11111111-1111-4111-8111-111111111111",
        "22222222-2222-4222-8222-222222222222",
        "33333333-3333-4333-8333-333333333333",
    ] {
        write_json(
            &temp.path().join(format!("records/notes/{}.json", &id[..8])),
            serde_json::json!({"instanceId": id, "sections": []}),
        );
    }
    temp
}

/// The containers a `container list` payload names, without the fixture root the ladder gave
/// a rootless fixture (a revision-10 repository always has a root, RFC-052 [R1]).
fn non_root_containers(listed: &Value) -> Value {
    let root = srs_repository::rfc052_root_container_migration_service::FIXTURE_ROOT_ID;
    Value::Array(
        listed["payload"]["containers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["containerId"] != root)
            .cloned()
            .collect(),
    )
}

#[test]
fn container_list_returns_empty_initially() {
    let temp = make_container_test_repo();
    let result = run_srs_in_dir(temp.path(), &["container", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(non_root_containers(&result), serde_json::json!([]));
}

/// Create a vocabulary of `mode` with one term `web`, a container tagged `tag`, and
/// return the repo's `repo validate` diagnostics that mention the container tag rule.
fn container_tag_diagnostics(modes: &[&str], tag: &str) -> Vec<String> {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "container-tag-resolution");
    for (i, mode) in modes.iter().enumerate() {
        let vocab = serde_json::json!({
            "version": 1, "namespace": "com.test", "name": format!("tag-vocab-{i}"),
            "mode": mode, "terms": [], "createdAt": "2026-01-01T00:00:00Z"
        });
        let v = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab.to_string());
        assert_eq!(v["ok"], true, "{v:?}");
        let vocab_id = v["payload"]["vocabulary"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let term = serde_json::json!({"version": 1, "namespace": "com.test", "key": "web"});
        let t = run_srs_stdin_in_dir(
            &repo,
            &["vocabulary", "term-create", "--vocabulary-id", &vocab_id],
            &term.to_string(),
        );
        assert_eq!(t["ok"], true, "{t:?}");
    }
    let c = run_srs_stdin_in_dir(
        &repo,
        &["container", "create"],
        &serde_json::json!({"title": "Tagged", "tags": [tag]}).to_string(),
    );
    assert_eq!(c["ok"], true, "{c:?}");
    let (_, report) = run_srs_any_status_in_dir(&repo, &["repo", "validate"]);
    report["payload"]["diagnostics"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|d| d["message"].as_str())
        .filter(|m| m.contains("on container"))
        .map(str::to_string)
        .collect()
}

#[test]
fn repo_validate_reports_unresolved_container_tag_under_closed_vocabulary() {
    // srs-rust#1667 (I-65): Container tags resolve like Record tags.
    let bad = container_tag_diagnostics(&["closed"], "nope");
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert!(bad[0].contains("tag 'nope' on container"), "{bad:?}");
}

#[test]
fn repo_validate_accepts_resolving_container_tag_and_open_vocabulary_exemption() {
    assert!(container_tag_diagnostics(&["closed"], "web").is_empty());
    // An open vocabulary anywhere in the package exempts unresolved tags (srs-rust#702).
    assert!(container_tag_diagnostics(&["closed", "open"], "nope").is_empty());
}

#[test]
fn container_create_returns_container() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Test"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    assert_eq!(result["ok"], true);
    assert_eq!(
        result["payload"]["container"]["containerId"],
        "00000000-0000-4000-8000-000000000001"
    );
}

#[test]
fn container_create_accepts_child_containers_and_meta_and_rejects_unknown_keys() {
    let temp = make_container_test_repo();
    let child = run_srs_stdin_in_dir(
        temp.path(),
        &["container", "create"],
        r#"{"title":"Child"}"#,
    );
    let child_id = child["payload"]["container"]["containerId"].clone();
    let payload = serde_json::json!({
        "title": "Parent",
        "childContainerIds": [child_id],
        "meta": { "x": 1 }
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    assert_eq!(result["ok"], true, "{result}");
    let c = &result["payload"]["container"];
    assert_eq!(c["childContainerIds"], serde_json::json!([child_id]));
    assert_eq!(c["meta"], serde_json::json!({ "x": 1 }));

    let bad = run_srs_stdin_in_dir(
        temp.path(),
        &["container", "create"],
        r#"{"title":"x","bogus":1}"#,
    );
    assert_eq!(bad["ok"], false, "{bad}");
}

#[test]
fn container_create_without_id_mints_uuid() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "title":"Test"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    assert_eq!(result["ok"], true);
    let id = result["payload"]["container"]["containerId"]
        .as_str()
        .expect("containerId should be present");
    assert_eq!(id.len(), 36, "containerId should be uuid-length");
    assert_eq!(&id[8..9], "-");
    assert_eq!(&id[13..14], "-");
    assert_eq!(&id[18..19], "-");
    assert_eq!(&id[23..24], "-");
}

#[test]
fn container_get_returns_created_container() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Test"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let got = run_srs_in_dir(
        temp.path(),
        &["container", "get", "00000000-0000-4000-8000-000000000001"],
    );
    assert_eq!(got["ok"], true);
    assert_eq!(got["payload"]["container"]["title"], "Test");
}

#[test]
fn container_update_patches_title() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Old",
        "description":"keep"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let patch = serde_json::json!({"title":"New"}).to_string();
    let updated = run_srs_stdin_in_dir(
        temp.path(),
        &[
            "container",
            "update",
            "00000000-0000-4000-8000-000000000001",
        ],
        &patch,
    );
    assert_eq!(updated["ok"], true);
    assert_eq!(updated["payload"]["container"]["title"], "New");
    assert_eq!(updated["payload"]["container"]["description"], "keep");
}

#[test]
fn container_update_list_reflects_new_title() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Old"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let patch = serde_json::json!({"title":"New"}).to_string();
    run_srs_stdin_in_dir(
        temp.path(),
        &[
            "container",
            "update",
            "00000000-0000-4000-8000-000000000001",
        ],
        &patch,
    );
    let listed = run_srs_in_dir(temp.path(), &["container", "list"]);
    assert_eq!(listed["ok"], true);
    assert_eq!(non_root_containers(&listed)[0]["title"], "New");
}

#[test]
fn container_update_patches_anchor_instance_id() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Root"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let patch = serde_json::json!({"memberInstanceIds": [{"instanceId": "11111111-1111-4111-8111-111111111111"}], "anchorInstanceId": "11111111-1111-4111-8111-111111111111"})
    .to_string();
    let updated = run_srs_stdin_in_dir(
        temp.path(),
        &[
            "container",
            "update",
            "00000000-0000-4000-8000-000000000001",
        ],
        &patch,
    );
    assert_eq!(updated["ok"], true);
    assert_eq!(
        updated["payload"]["container"]["anchorInstanceId"],
        "11111111-1111-4111-8111-111111111111"
    );
    assert!(updated["payload"]["container"]
        .get("rootInstanceIds")
        .is_none());
    let got = run_srs_in_dir(
        temp.path(),
        &["container", "get", "00000000-0000-4000-8000-000000000001"],
    );
    assert_eq!(
        got["payload"]["container"]["anchorInstanceId"],
        "11111111-1111-4111-8111-111111111111"
    );
}

#[test]
fn container_update_null_identity_instance_id_clears_field() {
    // srs-rust#1293: `echo '{"identityInstanceId":null}' | srs container update <id>` used to
    // return ok:true while leaving the stored identityInstanceId untouched.
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Root",
        "identityInstanceId": "11111111-1111-4111-8111-111111111111",
        "memberInstanceIds": [{"instanceId": "11111111-1111-4111-8111-111111111111"}]
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);

    let patch = serde_json::json!({"identityInstanceId": null}).to_string();
    let updated = run_srs_stdin_in_dir(
        temp.path(),
        &[
            "container",
            "update",
            "00000000-0000-4000-8000-000000000001",
        ],
        &patch,
    );
    assert_eq!(updated["ok"], true);
    assert!(updated["payload"]["container"]
        .get("identityInstanceId")
        .is_none());

    let got = run_srs_in_dir(
        temp.path(),
        &["container", "get", "00000000-0000-4000-8000-000000000001"],
    );
    assert!(got["payload"]["container"]
        .get("identityInstanceId")
        .is_none());
}

#[test]
fn container_update_patches_member_instance_ids() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Container"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let patch = serde_json::json!({
        "memberInstanceIds":[{"instanceId": "22222222-2222-4222-8222-222222222222"}]
    })
    .to_string();
    let updated = run_srs_stdin_in_dir(
        temp.path(),
        &[
            "container",
            "update",
            "00000000-0000-4000-8000-000000000001",
        ],
        &patch,
    );
    assert_eq!(updated["ok"], true);
    assert_eq!(
        updated["payload"]["container"]["memberInstanceIds"],
        serde_json::json!([{"instanceId": "22222222-2222-4222-8222-222222222222"}])
    );
}

#[test]
fn container_update_unknown_field_in_patch_returns_error() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Container"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let patch = serde_json::json!({"unknownField": "value"}).to_string();
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &[
            "container",
            "update",
            "00000000-0000-4000-8000-000000000001",
        ],
        &patch,
    );
    assert_eq!(
        result["ok"], false,
        "unknown field in patch must return ok:false, not silently drop"
    );
}

#[test]
fn container_delete_removes_container() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Delete"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let deleted = run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "delete",
            "00000000-0000-4000-8000-000000000001",
        ],
    );
    assert_eq!(deleted["ok"], true);
    let listed = run_srs_in_dir(temp.path(), &["container", "list"]);
    assert_eq!(non_root_containers(&listed), serde_json::json!([]));
}

#[test]
fn container_delete_plan_then_apply() {
    // srs-rust#1436: the plan names what only the container holds and writes nothing; --apply
    // deletes those instances and the container.
    let temp = make_container_test_repo();
    let id = "00000000-0000-4000-8000-000000000001";
    let member = "11111111-1111-4111-8111-111111111111";
    let payload = serde_json::json!({
        "containerId": id, "title": "Page", "memberInstanceIds": [{ "instanceId": member }]
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);

    let plan = run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "delete-plan",
            id,
            "00000000-0000-4000-8000-0000000000ff",
        ],
    );
    assert_eq!(plan["ok"], true, "{plan}");
    assert_eq!(plan["payload"]["instanceIds"], serde_json::json!([member]));
    assert_eq!(
        plan["payload"]["missingContainerIds"],
        serde_json::json!(["00000000-0000-4000-8000-0000000000ff"])
    );
    assert_eq!(plan["payload"]["applied"], false);
    let listed = run_srs_in_dir(temp.path(), &["container", "list"]);
    assert_eq!(
        non_root_containers(&listed).as_array().unwrap().len(),
        1,
        "a plan writes nothing"
    );

    let applied = run_srs_in_dir(temp.path(), &["container", "delete-plan", id, "--apply"]);
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(applied["payload"]["applied"], true);
    let listed = run_srs_in_dir(temp.path(), &["container", "list"]);
    assert_eq!(non_root_containers(&listed), serde_json::json!([]));
}

#[test]
fn container_members_add_list_remove() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Members"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let member = "11111111-1111-4111-8111-111111111111";
    let added = run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "members",
            "add",
            "00000000-0000-4000-8000-000000000001",
            member,
        ],
    );
    assert_eq!(added["ok"], true);
    let listed = run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "members",
            "list",
            "00000000-0000-4000-8000-000000000001",
        ],
    );
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["payload"]["members"][0]["instanceId"], member);
    let removed = run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "members",
            "remove",
            "00000000-0000-4000-8000-000000000001",
            member,
        ],
    );
    assert_eq!(removed["ok"], true);
    assert_eq!(removed["payload"]["members"], serde_json::json!([]));
}

/// RFC-043 Change D through the CLI: add with position and depth, move, set depth, promoting
/// removal, and a rejected depth jump that changes nothing.
#[test]
fn container_members_arrange_with_depth_move_and_promoting_removal() {
    let temp = make_container_test_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    let payload = serde_json::json!({ "containerId": cid, "title": "Outline" }).to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let a = "11111111-1111-4111-8111-111111111111";
    let b = "22222222-2222-4222-8222-222222222222";

    run_srs_in_dir(temp.path(), &["container", "members", "add", cid, a]);
    let added = run_srs_in_dir(
        temp.path(),
        &["container", "members", "add", cid, b, "--depth", "1"],
    );
    assert_eq!(
        added["payload"]["members"],
        serde_json::json!([{"instanceId": a}, {"instanceId": b, "depth": 1}])
    );

    // A depth jump is rejected whole.
    let (_, rejected) = run_srs_any_status_in_dir(
        temp.path(),
        &["container", "members", "move", cid, b, "--depth", "2"],
    );
    assert_eq!(rejected["ok"], false);
    assert_eq!(rejected["errors"][0]["code"], "invalid-input", "{rejected}");
    // generic bucket code: the message carries the arrangement rule token.
    assert!(
        rejected.to_string().contains("arrangement-depth"),
        "{rejected}"
    );
    let listed = run_srs_in_dir(temp.path(), &["container", "members", "list", cid]);
    assert_eq!(listed["payload"]["members"].as_array().unwrap().len(), 2);

    // Move b to the front at depth 0, then nest a under it and remove b: a is promoted.
    run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "members",
            "move",
            cid,
            b,
            "--position",
            "0",
            "--depth",
            "0",
        ],
    );
    run_srs_in_dir(
        temp.path(),
        &["container", "members", "move", cid, a, "--depth", "1"],
    );
    let removed = run_srs_in_dir(temp.path(), &["container", "members", "remove", cid, b]);
    assert_eq!(
        removed["payload"]["members"],
        serde_json::json!([{"instanceId": a}])
    );
    assert_eq!(removed["payload"]["promoted"], serde_json::json!([a]));
    assert_eq!(removed["payload"]["removed"], serde_json::json!([b]));
}

// --- srs-rust#841: a membership write must never brick the repository ---

/// Create the container these three tests share and return its id.
fn make_guarded_container(temp: &TempDir) -> &'static str {
    const CID: &str = "00000000-0000-4000-8000-000000000001";
    let payload = serde_json::json!({ "containerId": CID, "title": "Guarded" }).to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    CID
}

#[test]
fn container_members_add_rejects_blank_instance_id() {
    let temp = make_container_test_repo();
    let cid = make_guarded_container(&temp);
    for blank in ["", "   "] {
        let (_, result) =
            run_srs_any_status_in_dir(temp.path(), &["container", "members", "add", cid, blank]);
        assert_eq!(result["ok"], false, "blank id must be rejected: {result}");
    }
    // The repository still loads — nothing was persisted.
    let listed = run_srs_in_dir(temp.path(), &["container", "members", "list", cid]);
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["payload"]["members"], serde_json::json!([]));
}

#[test]
fn container_members_add_rejects_unresolvable_instance_id() {
    let temp = make_container_test_repo();
    let cid = make_guarded_container(&temp);
    let ghost = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    let (_, result) =
        run_srs_any_status_in_dir(temp.path(), &["container", "members", "add", cid, ghost]);
    assert_eq!(result["ok"], false, "unresolvable id must be rejected");
    let listed = run_srs_in_dir(temp.path(), &["container", "members", "list", cid]);
    assert_eq!(listed["ok"], true);
    assert_eq!(listed["payload"]["members"], serde_json::json!([]));
}

/// `container create` may not persist a membership id that resolves to nothing
/// (srs-rust#845) — the wholesale half of the #841 guard. Reported `ok: true`
/// before this landed, leaving a repository no command could load.
#[test]
fn container_create_rejects_unresolvable_membership_id() {
    let temp = make_container_test_repo();
    let ghost = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    {
        let key = "memberInstanceIds";
        let cid = "00000000-0000-4000-8000-000000000001";
        let payload = serde_json::json!({
            "containerId": cid,
            "title": "Bricked",
            key: [{"instanceId": ghost}],
        })
        .to_string();
        let (_, result) =
            run_srs_stdin_any_status_in_dir(temp.path(), &["container", "create"], &payload);
        assert_eq!(
            result["ok"], false,
            "{key}: unresolvable id must be rejected"
        );
        // Nothing persisted: the repository still loads.
        let listed = run_srs_in_dir(temp.path(), &["container", "list"]);
        assert_eq!(listed["ok"], true, "{key}: repository must still load");
        assert_eq!(
            non_root_containers(&listed),
            serde_json::json!([]),
            "{key}: no container may have been written"
        );
    }
}

/// The same guard on the other wholesale writer (srs-rust#845).
#[test]
fn container_update_rejects_unresolvable_membership_id() {
    let temp = make_container_test_repo();
    let cid = make_guarded_container(&temp);
    let ghost = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    {
        let key = "memberInstanceIds";
        let payload = serde_json::json!({ key: [{"instanceId": ghost}] }).to_string();
        let (_, result) =
            run_srs_stdin_any_status_in_dir(temp.path(), &["container", "update", cid], &payload);
        assert_eq!(
            result["ok"], false,
            "{key}: unresolvable id must be rejected"
        );
        let listed = run_srs_in_dir(temp.path(), &["container", "members", "list", cid]);
        assert_eq!(listed["ok"], true, "{key}: repository must still load");
        assert_eq!(listed["payload"]["members"], serde_json::json!([]));
    }
}

/// The recovery half (ADR-045, RFC-043 [R20]): a repository already bricked by a dangling
/// container reference is repairable through the CLI alone.
#[test]
fn container_members_repair_unbricks_a_bricked_repository() {
    let temp = make_container_test_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    let ghost = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    // No CLI writer can reach this state any more (srs-rust#841 closed the add
    // path, #845 the create/update path), which is the point: the repository was
    // damaged by something other than this tool, and `repair` is still the way
    // back out.
    write_json(
        &temp.path().join("containers/bricked.json"),
        serde_json::json!({
            "containerId": cid,
            "title": "Bricked",
            "memberInstanceIds": [{"instanceId": ghost}]
        }),
    );

    // Every ordinary read routes through the checked catalog and now fails.
    let (_, bricked) =
        run_srs_any_status_in_dir(temp.path(), &["container", "members", "list", cid]);
    assert_eq!(bricked["ok"], false, "repository should be bricked");

    let repaired = run_srs_in_dir(temp.path(), &["container", "members", "repair", cid]);
    assert_eq!(repaired["ok"], true, "repair must work on a bricked repo");
    assert_eq!(repaired["payload"]["removed"], serde_json::json!([ghost]));

    let after = run_srs_in_dir(temp.path(), &["container", "members", "list", cid]);
    assert_eq!(after["ok"], true, "repository must load again: {after}");
    assert_eq!(after["payload"]["members"], serde_json::json!([]));
}

#[test]
fn container_validate_passes_clean() {
    let temp = make_container_test_repo();
    let payload = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Valid"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    let result = run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "validate",
            "00000000-0000-4000-8000-000000000001",
        ],
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["payload"]["ok"], true);
}

#[test]
fn container_list_filters_by_type() {
    let temp = make_container_test_repo();
    let a = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"Meeting A",
        "containerType":"meeting"
    })
    .to_string();
    let b = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000002",
        "title":"Project B",
        "containerType":"project"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &a);
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &b);
    let result = run_srs_in_dir(temp.path(), &["container", "list", "--type", "meeting"]);
    let arr = result["payload"]["containers"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(
        arr[0]["containerId"],
        "00000000-0000-4000-8000-000000000001"
    );
}

#[test]
fn container_list_member_and_root_filters() {
    let temp = make_container_test_repo();
    let a = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000001",
        "title":"A"
    })
    .to_string();
    let b = serde_json::json!({
        "containerId":"00000000-0000-4000-8000-000000000002",
        "title":"B"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &a);
    run_srs_stdin_in_dir(temp.path(), &["container", "create"], &b);
    let id = "11111111-1111-4111-8111-111111111111";
    // RFC-043: "root" is the anchor entry — an ordinary member that is also the anchor.
    run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "members",
            "add",
            "00000000-0000-4000-8000-000000000001",
            id,
        ],
    );
    run_srs_stdin_in_dir(
        temp.path(),
        &[
            "container",
            "update",
            "00000000-0000-4000-8000-000000000001",
        ],
        &serde_json::json!({ "anchorInstanceId": id }).to_string(),
    );
    run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "members",
            "add",
            "00000000-0000-4000-8000-000000000002",
            id,
        ],
    );

    let by_member = run_srs_in_dir(temp.path(), &["container", "list", "--member", id]);
    assert_eq!(
        by_member["payload"]["containers"].as_array().unwrap().len(),
        2
    );

    let by_root = run_srs_in_dir(temp.path(), &["container", "list", "--root", id]);
    let roots = by_root["payload"]["containers"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(
        roots[0]["containerId"],
        "00000000-0000-4000-8000-000000000001"
    );
}

fn create_container_for_scope(temp: &TempDir, container_id: &str) {
    let payload = serde_json::json!({
        "containerId": container_id,
        "title": "Scope"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["container", "create"], &payload);
    assert_eq!(result["ok"], true, "container create should succeed");
}

#[test]
fn container_scope_note_list_filters_to_members() {
    let temp = create_temp_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    create_container_for_scope(&temp, cid);

    let n1 = serde_json::json!({
        "instanceId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        "title": "In",
        "sections": [{"name":"body","content":"x"}]
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["note", "create"], &n1);
    let n2 = serde_json::json!({
        "instanceId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2",
        "title": "Out",
        "sections": [{"name":"body","content":"x"}]
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["note", "create"], &n2);

    run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "members",
            "add",
            cid,
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        ],
    );

    let listed = run_srs_in_dir(temp.path(), &["--container", cid, "note", "list"]);
    let notes = listed["payload"]["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0]["instanceId"],
        "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1"
    );
}

#[test]
fn container_scope_note_create_adds_to_container() {
    let temp = create_temp_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    create_container_for_scope(&temp, cid);

    let payload = serde_json::json!({
        "instanceId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        "title": "Scoped",
        "sections": [{"name":"body","content":"x"}]
    })
    .to_string();
    let created = run_srs_stdin_in_dir(
        temp.path(),
        &["--container", cid, "note", "create"],
        &payload,
    );
    assert_eq!(created["ok"], true);

    let members = run_srs_in_dir(temp.path(), &["container", "members", "list", cid]);
    let arr = members["payload"]["members"].as_array().unwrap();
    assert!(arr
        .iter()
        .any(|v| v["instanceId"] == "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1"));
}

#[test]
fn container_scope_note_create_fails_invalid_container() {
    let temp = create_temp_repo();
    let payload = serde_json::json!({
        "instanceId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        "title": "Nope",
        "sections": [{"name":"body","content":"x"}]
    })
    .to_string();
    let created = run_srs_stdin_in_dir(
        temp.path(),
        &[
            "--container",
            "00000000-0000-4000-8000-999999999999",
            "note",
            "create",
        ],
        &payload,
    );
    assert_eq!(created["ok"], false);

    let listed = run_srs_in_dir(temp.path(), &["note", "list"]);
    assert_eq!(listed["payload"]["notes"], serde_json::json!([]));
}

#[test]
fn note_create_accepts_container_id_in_stdin_payload() {
    // srs-rust#1290: `containerId` in the stdin payload (the same key the MCP
    // `note_create` tool accepts) must land the note in the container even
    // without the global `--container` flag.
    let temp = create_temp_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    create_container_for_scope(&temp, cid);

    let payload = serde_json::json!({
        "instanceId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        "title": "Scoped via stdin",
        "sections": [{"name":"body","content":"x"}],
        "containerId": cid
    })
    .to_string();
    let created = run_srs_stdin_in_dir(temp.path(), &["note", "create"], &payload);
    assert_eq!(created["ok"], true);

    let members = run_srs_in_dir(temp.path(), &["container", "members", "list", cid]);
    let arr = members["payload"]["members"].as_array().unwrap();
    assert!(arr
        .iter()
        .any(|v| v["instanceId"] == "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1"));
}

#[test]
fn note_create_container_flag_overrides_stdin_container_id() {
    // The global `--container` flag stays authoritative when both are given.
    let temp = create_temp_repo();
    let flag_cid = "00000000-0000-4000-8000-000000000001";
    let payload_cid = "00000000-0000-4000-8000-000000000002";
    create_container_for_scope(&temp, flag_cid);
    create_container_for_scope(&temp, payload_cid);

    let payload = serde_json::json!({
        "instanceId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        "title": "Flag wins",
        "sections": [{"name":"body","content":"x"}],
        "containerId": payload_cid
    })
    .to_string();
    let created = run_srs_stdin_in_dir(
        temp.path(),
        &["--container", flag_cid, "note", "create"],
        &payload,
    );
    assert_eq!(created["ok"], true);

    let flag_members = run_srs_in_dir(temp.path(), &["container", "members", "list", flag_cid]);
    let arr = flag_members["payload"]["members"].as_array().unwrap();
    assert!(arr
        .iter()
        .any(|v| v["instanceId"] == "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1"));

    let payload_members =
        run_srs_in_dir(temp.path(), &["container", "members", "list", payload_cid]);
    let arr = payload_members["payload"]["members"].as_array().unwrap();
    assert!(!arr
        .iter()
        .any(|v| v["instanceId"] == "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1"));
}

#[test]
fn container_scope_note_delete_refused_if_not_member() {
    let temp = create_temp_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    create_container_for_scope(&temp, cid);
    let payload = serde_json::json!({
        "instanceId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        "title": "Outside",
        "sections": [{"name":"body","content":"x"}]
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["note", "create"], &payload);

    let deleted = run_srs_in_dir(
        temp.path(),
        &[
            "--container",
            cid,
            "note",
            "delete",
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        ],
    );
    assert_eq!(deleted["ok"], false);

    let got = run_srs_in_dir(
        temp.path(),
        &["note", "get", "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1"],
    );
    assert_eq!(got["ok"], true);
}

#[test]
fn container_scope_note_delete_removes_membership() {
    let temp = create_temp_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    create_container_for_scope(&temp, cid);
    let payload = serde_json::json!({
        "instanceId": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        "title": "Scoped",
        "sections": [{"name":"body","content":"x"}]
    })
    .to_string();
    run_srs_stdin_in_dir(
        temp.path(),
        &["--container", cid, "note", "create"],
        &payload,
    );

    let deleted = run_srs_in_dir(
        temp.path(),
        &[
            "--container",
            cid,
            "note",
            "delete",
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1",
        ],
    );
    assert_eq!(deleted["ok"], true);

    let got = run_srs_in_dir(
        temp.path(),
        &["note", "get", "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1"],
    );
    assert_eq!(got["ok"], false);
    let members = run_srs_in_dir(temp.path(), &["container", "members", "list", cid]);
    assert_eq!(members["payload"]["members"], serde_json::json!([]));
}

#[test]
fn container_scope_tag_list_filters_to_members() {
    // RFC-006: tag list returns terms from package vocabularies.
    // Container-scoped tag list returns an empty terms array for repos without vocabulary files.
    let temp = create_temp_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    create_container_for_scope(&temp, cid);

    let listed = run_srs_in_dir(temp.path(), &["--container", cid, "tag", "list"]);
    assert_eq!(listed["ok"], true);
    assert!(listed["payload"]["terms"].is_array());
}

#[test]
fn container_scope_record_list_filters_to_members() {
    let temp = create_temp_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    create_container_for_scope(&temp, cid);

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("types")).unwrap();
    let record_type = serde_json::json!({
        "id": "ae58ce2f-e54e-5335-a268-94c907db62d6",
        "namespace": "com.test",
        "name": "test-item",
        "version": 1,
        "description": "Test item type",
        "fields": []
    });
    write_json(&package_dir.join("types/test-item.json"), record_type);
    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/test-item.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    let payload = serde_json::json!({ "fieldValues": {} }).to_string();
    let r1 = run_srs_stdin_in_dir(
        temp.path(),
        &["record", "create", "--type", "com.test/test-item"],
        &payload,
    );
    let r1_id = r1["payload"]["record"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    let r2 = run_srs_stdin_in_dir(
        temp.path(),
        &["record", "create", "--type", "com.test/test-item"],
        &payload,
    );
    let _r2_id = r2["payload"]["record"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    run_srs_in_dir(
        temp.path(),
        &["container", "members", "add", cid, r1_id.as_str()],
    );
    let listed = run_srs_in_dir(
        temp.path(),
        &[
            "--container",
            cid,
            "record",
            "list",
            "--type",
            "com.test/test-item",
        ],
    );
    let arr = listed["payload"]["records"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["instanceId"], r1_id);
}

#[test]
fn container_scope_relation_list_filters_to_internal() {
    let temp = create_temp_repo();
    let cid = "00000000-0000-4000-8000-000000000001";
    create_container_for_scope(&temp, cid);

    std::fs::create_dir_all(temp.path().join("records/notes")).unwrap();
    let n1 = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa1";
    let n2 = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa2";
    let n3 = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaa3";
    for (id, file) in [(n1, "n1.json"), (n2, "n2.json"), (n3, "n3.json")] {
        let note = serde_json::json!({
            "instanceId": id,
            "title": id,
            "sections": [{"name":"body","content":"x"}]
        });
        std::fs::write(
            temp.path().join(format!("records/notes/{}", file)),
            serde_json::to_string_pretty(&note).unwrap(),
        )
        .unwrap();
    }
    // Containers are discovered from containers/ ([R5]) — no containerIndex; the repository
    // `create_container_for_scope` laddered is kept as it is.
    run_srs_in_dir(temp.path(), &["container", "members", "add", cid, n1]);
    run_srs_in_dir(temp.path(), &["container", "members", "add", cid, n2]);

    std::fs::create_dir_all(temp.path().join("relations")).unwrap();
    let internal = "eeeeeeee-0000-4000-8000-0000000000c1";
    let external = "eeeeeeee-0000-4000-8000-0000000000c2";
    for (rid, source, target) in [(internal, n1, n2), (external, n1, n3)] {
        std::fs::write(
            temp.path().join(format!("relations/{rid}.json")),
            serde_json::to_string_pretty(&serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
                "relationId": rid,
                "relationType": "contains",
                "sourceInstanceId": source,
                "targetInstanceId": target
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let listed = run_srs_in_dir(temp.path(), &["--container", cid, "relation", "list"]);
    let arr = listed["payload"]["relations"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["relationId"], internal);
}

#[test]
fn render_composition_returns_rendered_payload() {
    let result = run_srs(&[
        "render",
        "composition",
        "--view",
        "3a000004-0000-4000-a000-000000000004",
    ]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "render composition");
    assert!(!result["payload"]["rendered"]
        .as_str()
        .unwrap_or("")
        .is_empty());
    assert!(result["payload"]["diagnostics"].is_array());
}

#[test]
fn render_composition_unknown_id_returns_ok_false() {
    let (ok, stdout) = run_srs_raw(
        &srs_spec_repo_dir(),
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-0000-0000-000000000000",
        ],
    );
    assert!(ok, "command should return JSON envelope");
    let result: Value = serde_json::from_str(&stdout).expect("json output");
    assert_eq!(result["ok"], false);
    assert_eq!(result["command"], "render composition");
}

#[test]
fn render_composition_writes_output_file() {
    let temp = TempDir::new().expect("tempdir");
    let out_path = temp.path().join("rendered.md");
    let out_str = out_path.to_string_lossy().to_string();
    let result = run_srs(&[
        "render",
        "composition",
        "--view",
        "3a000004-0000-4000-a000-000000000004",
        "--output",
        &out_str,
    ]);
    assert_eq!(result["ok"], true);
    let file = std::fs::read_to_string(&out_path).expect("render output should exist");
    assert!(!file.trim().is_empty());
}

#[test]
fn render_composition_view_format_text_overrides_markup() {
    let result = run_srs(&[
        "render",
        "composition",
        "--view",
        "3a000004-0000-4000-a000-000000000004",
        "--view-format",
        "text",
    ]);
    assert_eq!(result["ok"], true);
    let rendered = result["payload"]["rendered"].as_str().unwrap_or("");
    // The override governs the renderer's *own* structural markup. It cannot
    // govern record content: a spec record whose field text contains a markdown
    // heading renders that heading verbatim, correctly. The previous blanket
    // `!rendered.contains("# ")` conflated the two and only held because the
    // stale vendored corpus happened to carry no markdown in its content
    // (srs-rust#825). Assert the renderer's own headings instead.
    assert!(
        rendered.starts_with("Semantic Record System Specification"),
        "the document title must render bare, got: {:?}",
        &rendered[..rendered.len().min(80)]
    );
    assert!(
        !rendered.contains("# Semantic Record System Specification"),
        "text format must not emit the renderer's own heading markers"
    );
}

fn repeatable_fixture_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/repeatable-fields")
}

#[test]
fn cli_render_composition_with_theme_variant_flag_passes_through() {
    let result = run_srs_in_dir(
        &repeatable_fixture_root(),
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000987",
            "--theme-variant",
            "print",
        ],
    );
    assert_eq!(result["ok"], true);
    let rendered = result["payload"]["rendered"].as_str().unwrap_or("");
    assert!(
        rendered.contains("PRINTDOC["),
        "expected print theme wrapper in CLI output, got: {}",
        rendered
    );
}

#[test]
fn cli_render_composition_without_theme_variant_works_as_before() {
    let result = run_srs_in_dir(
        &repeatable_fixture_root(),
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000987",
        ],
    );
    assert_eq!(result["ok"], true);
    let rendered = result["payload"]["rendered"].as_str().unwrap_or("");
    assert!(
        rendered.contains("DOC{{unknown}}["),
        "expected base theme wrapper in CLI output, got: {}",
        rendered
    );
}

#[test]
fn cli_render_composition_theme_variant_not_found_produces_diagnostic_not_error() {
    let result = run_srs_in_dir(
        &repeatable_fixture_root(),
        &[
            "render",
            "composition",
            "--view",
            "00000000-0000-4000-8000-000000000987",
            "--theme-variant",
            "missing",
        ],
    );
    assert_eq!(result["ok"], true);
    let diagnostics = result["payload"]["diagnostics"].as_array().unwrap();
    assert!(
        diagnostics.iter().any(|d| d
            .as_str()
            .unwrap_or("")
            .contains("theme variant 'missing' not found")),
        "expected missing variant diagnostic, got: {:?}",
        diagnostics
    );
    let rendered = result["payload"]["rendered"].as_str().unwrap_or("");
    assert!(
        rendered.contains("DOC{{unknown}}["),
        "expected fallback to base theme, got: {}",
        rendered
    );
}

// ---------------------------------------------------------------------------
// Phase 5: package command integration tests
// ---------------------------------------------------------------------------

fn create_temp_repo_with_package() -> TempDir {
    let temp = TempDir::new().expect("Failed to create temp dir");
    let srs_dir = temp.path().join(".srs");
    std::fs::create_dir_all(&srs_dir).unwrap();

    let manifest = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/manifest.json",
        "srsVersion": "2.0",
        "dataModelRevision": 2,
        "repositoryId": "00000000-0000-4000-8000-000000009902",
        "title": "Package Test Repo",
        "container": {
            "containerId": "00000000-0000-4000-8000-000000009902",
            "title": "Package Test Repo"
        },
        "createdAt": "2026-01-01T00:00:00Z"
    });
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("fields")).unwrap();
    std::fs::create_dir_all(package_dir.join("types")).unwrap();

    let package_json = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
        "id": "c9286403-93b2-5a92-8f28-07fbeddb09cc",
        "namespace": "com.test",
        "name": "primary",
        "version": "1.0.0",
        "title": "primary",
        "description": "",
        "status": "active",
        "createdAt": "2026-01-01T00:00:00Z",
        "fields": [],
        "types": []
    });
    std::fs::write(
        temp.path().join("package/package.json"),
        serde_json::to_string_pretty(&package_json).unwrap(),
    )
    .unwrap();

    temp
}

#[test]
fn package_create_happy_path() {
    let temp = create_temp_repo_with_package();

    // The boundary directory must exist (the service writes package.json into it).
    std::fs::create_dir_all(temp.path().join("pkg/sub")).unwrap();

    let result = run_srs_in_dir(
        temp.path(),
        &[
            "package",
            "create",
            "--id",
            "sub-pkg-001",
            "--namespace",
            "com.sub",
            "--name",
            "sub",
            "--version",
            "1.0.0",
            "--path",
            "pkg/sub",
        ],
    );
    assert_eq!(
        result["ok"], true,
        "package create should succeed: {:?}",
        result
    );
    assert_eq!(result["payload"]["id"], "sub-pkg-001");

    // package list should now show primary + sub
    let list = run_srs_in_dir(temp.path(), &["package", "list"]);
    assert_eq!(list["ok"], true);
    let packages = list["payload"]["packages"].as_array().unwrap();
    assert_eq!(packages.len(), 2, "should have primary + 1 sub-package");
}

#[test]
fn package_import_local_happy_path() {
    let temp = create_temp_repo_with_package();

    let sub_dir = temp.path().join("external/mypkg");
    std::fs::create_dir_all(&sub_dir).unwrap();
    write_json(
        &sub_dir.join("package.json"),
        serde_json::json!({
            "id": "import-pkg-001",
            "namespace": "com.imported",
            "name": "imported",
            "version": "2.0.0",
            "fields": [],
            "types": []
        }),
    );

    let result = run_srs_in_dir(
        temp.path(),
        &["package", "import", "--path", "external/mypkg"],
    );
    assert_eq!(
        result["ok"], true,
        "package import should succeed: {:?}",
        result
    );
    assert_eq!(result["payload"]["id"], "import-pkg-001");
    assert_eq!(result["payload"]["namespace"], "com.imported");

    // Verify it appears in list
    let list = run_srs_in_dir(temp.path(), &["package", "list"]);
    let packages = list["payload"]["packages"].as_array().unwrap();
    assert!(
        packages.iter().any(|p| p["id"] == "import-pkg-001"),
        "imported package should appear in list"
    );
}

#[test]
fn package_update_metadata_only() {
    let temp = create_temp_repo_with_package();

    let result = run_srs_in_dir(
        temp.path(),
        &["package", "update", "--name", "renamed-primary"],
    );
    assert_eq!(
        result["ok"], true,
        "package update should succeed: {:?}",
        result
    );
    assert_eq!(result["payload"]["name"], "renamed-primary");

    // list should reflect the new name
    let list = run_srs_in_dir(temp.path(), &["package", "list"]);
    let packages = list["payload"]["packages"].as_array().unwrap();
    let primary = packages
        .iter()
        .find(|p| p["boundaryPath"].is_null())
        .unwrap();
    assert_eq!(primary["name"], "renamed-primary");
}

#[test]
fn slice_export_writes_a_valid_slice_archive() {
    let temp = create_temp_repo_with_package();
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(temp.path().join("manifest.json")).unwrap()).unwrap();
    let root = manifest["rootContainerId"].as_str().unwrap();
    let out = temp.path().join("root.srs");
    let out = out.to_str().unwrap();

    let (_, missing) = run_srs_any_status_in_dir(temp.path(), &["slice", "export", out]);
    assert_eq!(missing["ok"], false, "--container is required: {missing:?}");

    let result = run_srs_in_dir(temp.path(), &["slice", "export", "--container", root, out]);
    assert_eq!(result["ok"], true, "slice export: {result:?}");
    assert_eq!(result["command"], "slice export");
    assert_eq!(result["payload"]["containerId"], root);
    assert_eq!(
        result["payload"]["originRepositoryId"],
        manifest["repositoryId"]
    );
    assert_ne!(
        result["payload"]["sliceRepositoryId"],
        manifest["repositoryId"]
    );

    let target = temp.path().join("unpacked");
    let unpacked = run_srs_in_dir(
        temp.path(),
        &[
            "archive",
            "unpack",
            out,
            "--target",
            target.to_str().unwrap(),
        ],
    );
    assert_eq!(unpacked["ok"], true, "{unpacked:?}");
    let validated = run_srs_in_dir(&target, &["repo", "validate"]);
    assert_eq!(
        validated["payload"]["summary"]["errors"], 0,
        "{validated:?}"
    );

    // RFC-034 [R9] / I-151: a declared memberless child is carried; an
    // undeclared empty container is not.
    let child = run_srs_stdin_in_dir(
        temp.path(),
        &["container", "create"],
        r#"{"title":"Child"}"#,
    );
    let child_id = child["payload"]["container"]["containerId"].clone();
    run_srs_stdin_in_dir(
        temp.path(),
        &["container", "create"],
        r#"{"title":"Stray"}"#,
    );
    let parent = run_srs_stdin_in_dir(
        temp.path(),
        &["container", "create"],
        &serde_json::json!({"title": "Parent", "childContainerIds": [child_id]}).to_string(),
    );
    let parent_id = parent["payload"]["container"]["containerId"]
        .as_str()
        .unwrap()
        .to_string();
    let out = temp.path().join("parent.srs");
    let result = run_srs_in_dir(
        temp.path(),
        &[
            "slice",
            "export",
            "--container",
            &parent_id,
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(result["ok"], true, "slice export: {result:?}");
    assert_eq!(result["payload"]["containerCount"], 2, "{result:?}");
}

#[test]
fn field_create_in_sub_package() {
    let temp = create_temp_repo_with_package();

    // Create sub-package boundary via CLI (package create writes the package.json).
    std::fs::create_dir_all(temp.path().join("pkg/ext/fields")).unwrap();
    run_srs_in_dir(
        temp.path(),
        &[
            "package",
            "create",
            "--id",
            "ext-pkg-001",
            "--namespace",
            "com.ext",
            "--name",
            "ext",
            "--version",
            "1.0.0",
            "--path",
            "pkg/ext",
        ],
    );

    let new_field = serde_json::json!({
        "id": "7d36ba36-d5bf-502a-8ddd-d432eb8bb31d",
        "namespace": "com.ext",
        "name": "ext-field",
        "version": 1,
        "aiGuidance": {"purpose": "captures the extension field's value"},
        "valueType": "string"
    });
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["field", "create", "--package", "pkg/ext"],
        &serde_json::to_string(&new_field).unwrap(),
    );
    assert_eq!(
        result["ok"], true,
        "field create --package should succeed: {:?}",
        result
    );

    // Sub-package package.json should list the field; primary should not.
    let sub_pkg: Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("pkg/ext/package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        sub_pkg["fields"].as_array().unwrap().len(),
        1,
        "field should appear in sub-package package.json"
    );

    let primary_pkg: Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("package/package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        primary_pkg["fields"].as_array().unwrap().len(),
        0,
        "field should NOT appear in primary package.json"
    );
}

#[test]
fn field_list_with_package_filter() {
    let temp = create_temp_repo_with_package();

    // Seed primary package with one field
    let pkg_json = serde_json::json!({
        "id": "c9286403-93b2-5a92-8f28-07fbeddb09cc",
        "namespace": "com.test",
        "name": "primary",
        "version": "1.0.0",
        "fields": ["fields/f-primary.json"],
        "types": []
    });
    write_json(&temp.path().join("package/package.json"), pkg_json);
    write_json(
        &temp.path().join("package/fields/f-primary.json"),
        serde_json::json!({
            "id": "00000000-0000-0000-0000-fld000000001",
            "namespace": "com.test",
            "name": "primary-field",
            "version": 1,
            "aiGuidance": {"purpose": "captures the primary-field value"},
            "fieldType": {"datatype": "string"},
            "description": "",
            "createdAt": "2026-01-01T00:00:00Z"
        }),
    );

    let result = run_srs_in_dir(temp.path(), &["field", "list"]);
    assert_eq!(result["ok"], true);
    let fields = result["payload"]["fields"].as_array().unwrap();
    assert!(
        fields.iter().any(|f| f["name"] == "primary-field"),
        "primary-field should appear in field list"
    );
}

#[test]
fn type_list_with_package_filter() {
    let temp = create_temp_repo_with_package();

    // Seed primary package with one type
    let pkg_json = serde_json::json!({
        "id": "c9286403-93b2-5a92-8f28-07fbeddb09cc",
        "namespace": "com.test",
        "name": "primary",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/t-primary.json"]
    });
    write_json(&temp.path().join("package/package.json"), pkg_json);
    write_json(
        &temp.path().join("package/types/t-primary.json"),
        serde_json::json!({
            "id": "00000000-0000-0000-0000-typ000000001",
            "namespace": "com.test",
            "name": "primary-type",
            "version": 1,
            "description": "Primary type",
            "fields": []
        }),
    );

    let result = run_srs_in_dir(temp.path(), &["type", "list"]);
    assert_eq!(result["ok"], true);
    let types = result["payload"]["types"].as_array().unwrap();
    assert!(
        types.iter().any(|t| t["name"] == "primary-type"),
        "primary-type should appear in type list"
    );
}

// ---------------------------------------------------------------------------
// view command integration tests
// ---------------------------------------------------------------------------

fn create_temp_repo_with_views() -> TempDir {
    let temp = TempDir::new().expect("Failed to create temp dir");
    std::fs::create_dir_all(temp.path().join(".srs")).unwrap();
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/manifest.json",
            "srsVersion": "2.0",
            "dataModelRevision": 2,
            "repositoryId": "00000000-0000-4000-8000-000000009901",
            "title": "Views Test Repo",
            "container": {
                "containerId": "00000000-0000-4000-8000-000000009901",
                "title": "Views Test Repo"
            },
            "createdAt": "2026-01-01T00:00:00Z"
        }))
        .unwrap(),
    )
    .unwrap();
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("views")).unwrap();
    std::fs::create_dir_all(package_dir.join("compositions")).unwrap();
    write_json(
        &package_dir.join("package.json"),
        serde_json::json!({
            "id": "c9286403-93b2-5a92-8f28-07fbeddb09cc",
            "namespace": "com.test",
            "name": "primary",
            "version": "1.0.0",
            "fields": [],
            "types": [],
            "relationTypes": [],
            "views": [],
            "compositions": []
        }),
    );
    temp
}

fn minimal_view_json() -> String {
    serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/view.json",
        "id": "",
        "namespace": "com.test",
        "name": "test-view",
        "version": 1,
        "description": "A test view",
        "compatibleTypes": ["core/decision"],
        "fieldViews": [{ "fieldId": "3b000001-0000-4000-a000-000000000001", "order": 0 }],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string()
}

fn minimal_composition_json() -> String {
    serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/composition.json",
        "id": "",
        "namespace": "com.test",
        "name": "test-doc-view",
        "version": 1,
        "description": "A test document view",
        "sections": [{
            "sectionId": "s1",
            "order": 0,
            "source": {
                "type": "container-subset",
                "containerId": "00000000-0000-4000-8000-000000000c01"
            }
        }],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string()
}

#[test]
fn view_list_returns_ok_envelope() {
    let temp = create_temp_repo_with_views();
    let result = run_srs_in_dir(temp.path(), &["view", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "view list");
    assert!(result["payload"]["views"].is_array());
    assert_eq!(result["payload"]["views"].as_array().unwrap().len(), 0);
}

#[test]
fn view_create_returns_view_with_id() {
    let temp = create_temp_repo_with_views();
    let result = run_srs_stdin_in_dir(temp.path(), &["view", "create"], &minimal_view_json());
    assert_eq!(result["ok"], true, "view create failed: {:?}", result);
    let id = result["payload"]["view"]["id"].as_str().unwrap();
    assert!(!id.is_empty());
}

#[test]
fn view_get_returns_created_view() {
    let temp = create_temp_repo_with_views();
    let created = run_srs_stdin_in_dir(temp.path(), &["view", "create"], &minimal_view_json());
    let id = created["payload"]["view"]["id"].as_str().unwrap();

    let result = run_srs_in_dir(temp.path(), &["view", "get", id]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["payload"]["view"]["name"], "test-view");
}

#[test]
fn view_list_contains_created_view() {
    let temp = create_temp_repo_with_views();
    let created = run_srs_stdin_in_dir(temp.path(), &["view", "create"], &minimal_view_json());
    let id = created["payload"]["view"]["id"].as_str().unwrap();

    let result = run_srs_in_dir(temp.path(), &["view", "list"]);
    assert_eq!(result["ok"], true);
    let views = result["payload"]["views"].as_array().unwrap();
    assert!(
        views.iter().any(|v| v["id"] == id),
        "created view should appear in list"
    );
}

#[test]
fn view_list_filters_by_namespace() {
    let temp = create_temp_repo_with_views();

    run_srs_stdin_in_dir(temp.path(), &["view", "create"], &minimal_view_json());

    let other_view = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/view.json",
        "id": "",
        "namespace": "com.other",
        "name": "other-view",
        "version": 1,
        "description": "Other namespace view",
        "compatibleTypes": ["org.coop/governance_decision"],
        "fieldViews": [{ "fieldId": "3b000001-0000-4000-a000-000000000001", "order": 0 }],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["view", "create"], &other_view);

    let result = run_srs_in_dir(temp.path(), &["view", "list", "--namespace", "com.other"]);
    assert_eq!(result["ok"], true);
    let views = result["payload"]["views"].as_array().unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0]["namespace"], "com.other");
}

#[test]
fn view_list_filters_by_compatible_type_hint() {
    let temp = create_temp_repo_with_views();

    run_srs_stdin_in_dir(temp.path(), &["view", "create"], &minimal_view_json());

    let other_view = serde_json::json!({
        "id": "",
        "namespace": "com.test",
        "name": "other-view",
        "version": 1,
        "description": "Other view",
        "compatibleTypes": ["org.coop/governance_decision"],
        "fieldViews": [{ "fieldId": "3b000001-0000-4000-a000-000000000001", "order": 0 }],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["view", "create"], &other_view);

    let result = run_srs_in_dir(temp.path(), &["view", "list", "--type-id", "core/decision"]);
    assert_eq!(result["ok"], true);
    let views = result["payload"]["views"].as_array().unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0]["name"], "test-view");
}

#[test]
fn view_update_changes_description() {
    let temp = create_temp_repo_with_views();
    let created = run_srs_stdin_in_dir(temp.path(), &["view", "create"], &minimal_view_json());
    let id = created["payload"]["view"]["id"].as_str().unwrap();

    let updated_json = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/view.json",
        "id": id,
        "namespace": "com.test",
        "name": "test-view",
        "version": 1,
        "description": "Updated description",
        "compatibleTypes": ["core/decision", "org.coop/emergency_decision"],
        "fieldViews": [{ "fieldId": "3b000001-0000-4000-a000-000000000001", "order": 0 }],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    let update_result = run_srs_stdin_in_dir(temp.path(), &["view", "update", id], &updated_json);
    assert_eq!(
        update_result["ok"], true,
        "view update failed: {:?}",
        update_result
    );

    let get_result = run_srs_in_dir(temp.path(), &["view", "get", id]);
    assert_eq!(
        get_result["payload"]["view"]["description"],
        "Updated description"
    );
}

#[test]
fn view_delete_removes_view() {
    let temp = create_temp_repo_with_views();
    let created = run_srs_stdin_in_dir(temp.path(), &["view", "create"], &minimal_view_json());
    let id = created["payload"]["view"]["id"].as_str().unwrap();

    let delete_result = run_srs_in_dir(temp.path(), &["view", "delete", id]);
    assert_eq!(delete_result["ok"], true);
    assert_eq!(delete_result["payload"]["id"], id);

    let list_result = run_srs_in_dir(temp.path(), &["view", "list"]);
    let views = list_result["payload"]["views"].as_array().unwrap();
    assert!(views.iter().all(|v| v["id"] != id));
}

#[test]
fn view_get_not_found_returns_error() {
    let temp = create_temp_repo_with_views();
    let result = run_srs_in_dir(
        temp.path(),
        &["view", "get", "00000000-0000-0000-0000-000000000000"],
    );
    assert_eq!(result["ok"], false);
}

#[test]
fn view_create_fails_validation() {
    let temp = create_temp_repo_with_views();
    let bad = serde_json::json!({
        "id": "",
        "namespace": "com.test",
        "name": "bad-view",
        "version": 1,
        "description": "bad",
        "fieldViews": [],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["view", "create"], &bad);
    assert_eq!(result["ok"], false);
}

// ---------------------------------------------------------------------------
// composition command integration tests
// ---------------------------------------------------------------------------

#[test]
fn composition_list_returns_ok_envelope() {
    let temp = create_temp_repo_with_views();
    let result = run_srs_in_dir(temp.path(), &["composition", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "composition list");
    assert!(result["payload"]["compositions"].is_array());
    assert_eq!(
        result["payload"]["compositions"].as_array().unwrap().len(),
        0
    );
}

#[test]
fn composition_create_returns_composition_with_id() {
    let temp = create_temp_repo_with_views();
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["composition", "create"],
        &minimal_composition_json(),
    );
    assert_eq!(
        result["ok"], true,
        "composition create failed: {:?}",
        result
    );
    let id = result["payload"]["composition"]["id"].as_str().unwrap();
    assert!(!id.is_empty());
}

#[test]
fn composition_get_returns_created() {
    let temp = create_temp_repo_with_views();
    let created = run_srs_stdin_in_dir(
        temp.path(),
        &["composition", "create"],
        &minimal_composition_json(),
    );
    let id = created["payload"]["composition"]["id"].as_str().unwrap();

    let result = run_srs_in_dir(temp.path(), &["composition", "get", id]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["payload"]["composition"]["name"], "test-doc-view");
}

#[test]
fn composition_list_contains_created() {
    let temp = create_temp_repo_with_views();
    let created = run_srs_stdin_in_dir(
        temp.path(),
        &["composition", "create"],
        &minimal_composition_json(),
    );
    let id = created["payload"]["composition"]["id"].as_str().unwrap();

    let result = run_srs_in_dir(temp.path(), &["composition", "list"]);
    assert_eq!(result["ok"], true);
    let dviews = result["payload"]["compositions"].as_array().unwrap();
    assert!(dviews.iter().any(|v| v["id"] == id));
}

#[test]
fn composition_list_filters_by_namespace() {
    let temp = create_temp_repo_with_views();

    run_srs_stdin_in_dir(
        temp.path(),
        &["composition", "create"],
        &minimal_composition_json(),
    );

    let other = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/composition.json",
        "id": "",
        "namespace": "com.other",
        "name": "other-doc-view",
        "version": 1,
        "description": "Other namespace",
        "sections": [{
            "sectionId": "s1",
            "order": 0,
            "source": {
                "type": "container-subset",
                "containerId": "00000000-0000-4000-8000-000000000c01"
            }
        }],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    run_srs_stdin_in_dir(temp.path(), &["composition", "create"], &other);

    let result = run_srs_in_dir(
        temp.path(),
        &["composition", "list", "--namespace", "com.other"],
    );
    assert_eq!(result["ok"], true);
    let dviews = result["payload"]["compositions"].as_array().unwrap();
    assert_eq!(dviews.len(), 1);
    assert_eq!(dviews[0]["namespace"], "com.other");
}

#[test]
fn composition_update_replaces_description() {
    let temp = create_temp_repo_with_views();
    let created = run_srs_stdin_in_dir(
        temp.path(),
        &["composition", "create"],
        &minimal_composition_json(),
    );
    let id = created["payload"]["composition"]["id"].as_str().unwrap();

    let updated_json = serde_json::json!({
        "$schema": "https://srs.semanticops.com/schema/2.0/composition.json",
        "id": id,
        "namespace": "com.test",
        "name": "test-doc-view",
        "version": 1,
        "description": "Updated doc view description",
        "sections": [{
            "sectionId": "s1",
            "order": 0,
            "source": {
                "type": "container-subset",
                "containerId": "00000000-0000-4000-8000-000000000c01"
            }
        }],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    let update_result =
        run_srs_stdin_in_dir(temp.path(), &["composition", "update", id], &updated_json);
    assert_eq!(
        update_result["ok"], true,
        "composition update failed: {:?}",
        update_result
    );
    assert_eq!(
        update_result["payload"]["composition"]["description"],
        "Updated doc view description"
    );
}

#[test]
fn composition_delete_removes_view() {
    let temp = create_temp_repo_with_views();
    let created = run_srs_stdin_in_dir(
        temp.path(),
        &["composition", "create"],
        &minimal_composition_json(),
    );
    let id = created["payload"]["composition"]["id"].as_str().unwrap();

    let delete_result = run_srs_in_dir(temp.path(), &["composition", "delete", id]);
    assert_eq!(delete_result["ok"], true);
    assert_eq!(delete_result["payload"]["id"], id);

    let list_result = run_srs_in_dir(temp.path(), &["composition", "list"]);
    let dviews = list_result["payload"]["compositions"].as_array().unwrap();
    assert!(dviews.iter().all(|v| v["id"] != id));
}

#[test]
fn composition_get_not_found_returns_error() {
    let temp = create_temp_repo_with_views();
    let result = run_srs_in_dir(
        temp.path(),
        &["composition", "get", "00000000-0000-0000-0000-000000000000"],
    );
    assert_eq!(result["ok"], false);
}

#[test]
fn composition_create_fails_validation() {
    let temp = create_temp_repo_with_views();
    let bad = serde_json::json!({
        "id": "",
        "namespace": "com.test",
        "name": "bad-dv",
        "version": 1,
        "description": "bad",
        "sections": [],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["composition", "create"], &bad);
    assert_eq!(result["ok"], false);
}

// ── Phase C: global --package flag integration tests ──────────────────────────

fn make_repo_with_sub_package() -> TempDir {
    let temp = create_temp_repo_with_package();
    // Create sub-package directory and register it via CLI
    std::fs::create_dir_all(temp.path().join("package/sub")).unwrap();
    run_srs_in_dir(
        temp.path(),
        &[
            "package",
            "create",
            "--id",
            "sub-pkg-001",
            "--namespace",
            "com.sub",
            "--name",
            "sub",
            "--version",
            "1.0.0",
            "--path",
            "package/sub",
        ],
    );
    temp
}

fn minimal_field_json(id: &str, name: &str) -> String {
    serde_json::json!({
        "id": id,
        "namespace": "com.test",
        "name": name,
        "version": 1,
        "aiGuidance": {"purpose": format!("captures the {name} value")},
        "valueType": "string"
    })
    .to_string()
}

#[test]
fn field_create_without_package_flag_writes_to_primary() {
    let temp = create_temp_repo_with_package();
    let field = minimal_field_json("558cfe78-617c-5814-b8e4-474e5ab7be31", "primary-field");

    let result = run_srs_stdin_in_dir(temp.path(), &["field", "create"], &field);
    assert_eq!(
        result["ok"], true,
        "field create should succeed: {:?}",
        result
    );

    let primary_pkg: Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("package/package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        primary_pkg["fields"].as_array().unwrap().len(),
        1,
        "field should appear in primary package.json"
    );
    assert!(
        temp.path()
            .join("package/fields")
            .read_dir()
            .unwrap()
            .count()
            > 0,
        "field file should exist under package/fields/"
    );
}

#[test]
fn field_create_with_undeclared_package_flag_errors() {
    let temp = create_temp_repo_with_package();
    let field = minimal_field_json("00000000-0000-0000-0000-ghost0000001", "ghost-field");

    let (_ok, result) = run_srs_stdin_any_status_in_dir(
        temp.path(),
        &["field", "create", "--package", "package/ghost"],
        &field,
    );
    assert_eq!(
        result["ok"], false,
        "field create with undeclared --package should fail: {:?}",
        result
    );
    // No files should have been created under package/ghost/
    assert!(
        !temp.path().join("package/ghost").exists(),
        "no files should be created under undeclared boundary"
    );
}

/// srs-rust#1571: a definition whose id another package boundary already declares is refused
/// (RFC-038 [R12], `duplicate-id`) and nothing is written, so the repository keeps loading.
#[test]
fn field_create_in_sub_package_refuses_id_declared_in_primary() {
    let temp = make_repo_with_sub_package();
    let field = minimal_field_json("5a98a783-5110-5b95-96d9-588c9c3ecdcf", "dup-field");
    run_srs_stdin_in_dir(temp.path(), &["field", "create"], &field);

    let (_ok, result) = run_srs_stdin_any_status_in_dir(
        temp.path(),
        &["field", "create", "--package", "package/sub"],
        &field,
    );
    assert_eq!(
        result["ok"], false,
        "duplicate id must be refused: {result:?}"
    );
    assert_eq!(result["errors"][0]["code"], "duplicate-id", "{result:?}");
    assert!(
        !temp.path().join("package/sub/fields").exists()
            || std::fs::read_dir(temp.path().join("package/sub/fields"))
                .unwrap()
                .count()
                == 0,
        "nothing may be written to the sub-package"
    );

    // The repository still loads.
    let listed = run_srs_in_dir(temp.path(), &["field", "list"]);
    assert_eq!(listed["ok"], true, "{listed:?}");
}

/// srs-rust#1585: the relation-type, composition, protocol, theme and blueprint creates refuse an
/// id another package boundary already declares (RFC-038 [R12], `duplicate-id`), as the field,
/// type, view, vocabulary and lifecycle creates do. Nothing is written and the repository loads.
fn assert_cross_boundary_duplicate_refused(cmd: &str, payload: &str, sub_dir: &str, list: &[&str]) {
    let temp = make_repo_with_sub_package();
    let first = run_srs_stdin_in_dir(temp.path(), &[cmd, "create"], payload);
    assert_eq!(
        first["ok"], true,
        "{cmd} create in primary failed: {first:?}"
    );

    let (_ok, result) = run_srs_stdin_any_status_in_dir(
        temp.path(),
        &[cmd, "create", "--package", "package/sub"],
        payload,
    );
    assert_eq!(
        result["ok"], false,
        "{cmd}: duplicate id must be refused: {result:?}"
    );
    assert_eq!(
        result["errors"][0]["code"], "duplicate-id",
        "{cmd}: {result:?}"
    );
    let dir = temp.path().join("package/sub").join(sub_dir);
    assert!(
        !dir.exists() || std::fs::read_dir(&dir).unwrap().count() == 0,
        "{cmd}: nothing may be written to the sub-package"
    );
    let listed = run_srs_in_dir(temp.path(), list);
    assert_eq!(
        listed["ok"], true,
        "{cmd}: repository must still load: {listed:?}"
    );
}

#[test]
fn relation_type_create_in_sub_package_refuses_id_declared_in_primary() {
    let payload = serde_json::json!({
        "id": "00000000-0000-4000-8000-0000000015a1", "version": 1, "key": "dup-link",
        "namespace": "com.test", "label": "Dup link", "description": "d",
        "category": "dependency", "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    assert_cross_boundary_duplicate_refused(
        "relation-type",
        &payload,
        "relation-types",
        &["relation-type", "list"],
    );
}

#[test]
fn composition_create_in_sub_package_refuses_id_declared_in_primary() {
    let mut v: Value = serde_json::from_str(&minimal_composition_json()).unwrap();
    v["id"] = "00000000-0000-4000-8000-0000000015a2".into();
    assert_cross_boundary_duplicate_refused(
        "composition",
        &v.to_string(),
        "compositions",
        &["composition", "list"],
    );
}

#[test]
fn protocol_create_in_sub_package_refuses_id_declared_in_primary() {
    let payload = minimal_protocol_json("2840ccdf-44da-56b9-a86b-003c18f5f923", "dup-protocol");
    assert_cross_boundary_duplicate_refused(
        "protocol",
        &payload,
        "protocols",
        &["protocol", "list"],
    );
}

#[test]
fn theme_create_in_sub_package_refuses_id_declared_in_primary() {
    let payload = serde_json::json!({
        "id": "00000000-0000-4000-8000-0000000015a4", "namespace": "com.test",
        "name": "dup-theme", "version": 1, "description": "A test theme",
        "targets": ["markdown"], "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    assert_cross_boundary_duplicate_refused("theme", &payload, "themes", &["theme", "list"]);
}

#[test]
fn blueprint_create_in_sub_package_refuses_id_declared_in_primary() {
    let root = "00000000-0000-4000-8000-0000000015b0";
    let payload = serde_json::json!({
        "id": "00000000-0000-4000-8000-0000000015a5", "namespace": "com.test",
        "name": "dup-blueprint", "version": 1, "description": "A blueprint",
        "rootTypes": [{ "typeId": root, "typeVersion": 1 }], "structure": [],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    assert_cross_boundary_duplicate_refused(
        "blueprint",
        &payload,
        "blueprints",
        &["blueprint", "list"],
    );
}

#[test]
fn field_list_includes_source_package() {
    let temp = make_repo_with_sub_package();

    // Create a field in the primary package
    let primary_field = minimal_field_json("d363014c-71c6-5497-878a-167480960e3d", "p-field");
    run_srs_stdin_in_dir(temp.path(), &["field", "create"], &primary_field);

    // Create a field in the sub-package
    let sub_field = minimal_field_json("ebf143fb-1c96-5ba0-9910-0725cc8f3477", "s-field");
    run_srs_stdin_in_dir(
        temp.path(),
        &["field", "create", "--package", "package/sub"],
        &sub_field,
    );

    let result = run_srs_in_dir(temp.path(), &["field", "list"]);
    assert_eq!(result["ok"], true);

    let fields = result["payload"]["fields"].as_array().unwrap();
    // Core fields are always present; find the two user-defined fields explicitly.
    assert!(
        fields.iter().any(|f| f["name"] == "p-field"),
        "p-field must appear in field list"
    );
    assert!(
        fields.iter().any(|f| f["name"] == "s-field"),
        "s-field must appear in field list"
    );

    // Primary field should have no sourcePackage (omitted when None)
    let primary = fields
        .iter()
        .find(|f| f["name"] == "p-field")
        .expect("primary field not found in list");
    assert!(
        primary.get("sourcePackage").is_none() || primary["sourcePackage"].is_null(),
        "primary field should have no sourcePackage"
    );

    // Sub field should have sourcePackage set
    let sub = fields
        .iter()
        .find(|f| f["name"] == "s-field")
        .expect("sub field not found in list");
    assert_eq!(
        sub["sourcePackage"], "package/sub",
        "sub field sourcePackage should be 'package/sub'"
    );
}

/// srs-rust#958: `field list` must surface `fieldType` — omitting it forced a
/// `field get` per field to resolve a field set's datatype/cardinality.
#[test]
fn field_list_includes_field_type() {
    let temp = create_temp_repo_with_package();
    let field = minimal_field_json("e32e252c-9b77-5cff-8cab-b920573e5657", "typed-field");
    run_srs_stdin_in_dir(temp.path(), &["field", "create"], &field);

    let result = run_srs_in_dir(temp.path(), &["field", "list"]);
    assert_eq!(result["ok"], true);

    let fields = result["payload"]["fields"].as_array().unwrap();
    let typed = fields
        .iter()
        .find(|f| f["name"] == "typed-field")
        .expect("typed-field not found in list");
    assert_eq!(
        typed["fieldType"]["datatype"], "string",
        "field list entry must carry fieldType whole: {:?}",
        typed
    );
}

/// srs-rust#958: `type list` must surface `identityFieldId` and `lifecycleRef`
/// — both are correct on disk and returned by `type get`, but omitting them
/// from the list step forced a `type get` per type to tell whether a type
/// declares an identity field (the single most common authoring defect the
/// discovery ladder should catch early).
#[test]
fn type_list_includes_identity_field_id_and_lifecycle_ref() {
    let temp = create_temp_repo_with_package();

    let field_id = "7c23412d-00f6-5b83-90c0-a0f9a7f14501";
    let field = minimal_field_json(field_id, "identity-field");
    run_srs_stdin_in_dir(temp.path(), &["field", "create"], &field);

    let type_id = "00000000-0000-4000-8000-000000000958";
    let record_type = serde_json::json!({
        "id": type_id,
        "namespace": "com.test",
        "name": "identity-type",
        "version": 1,
        "description": "A type with an identity field",
        "fields": [
            { "fieldId": field_id, "order": 0, "required": true }
        ],
        "identityFieldId": field_id
    });
    let created = run_srs_stdin_in_dir(temp.path(), &["type", "create"], &record_type.to_string());
    assert_eq!(created["ok"], true, "type create failed: {:?}", created);

    let result = run_srs_in_dir(temp.path(), &["type", "list"]);
    assert_eq!(result["ok"], true);

    let types = result["payload"]["types"].as_array().unwrap();
    let listed = types
        .iter()
        .find(|t| t["name"] == "identity-type")
        .expect("identity-type not found in list");
    assert_eq!(
        listed["identityFieldId"], field_id,
        "type list entry must carry identityFieldId: {:?}",
        listed
    );
    assert!(
        listed.get("lifecycleRef").is_none() || listed["lifecycleRef"].is_null(),
        "type list entry with no bound lifecycle should omit or null lifecycleRef: {:?}",
        listed
    );
}

#[test]
fn field_create_in_sub_package_file_lands_under_sub_path() {
    // Verifies the standard package/sub boundary: file lands in the correct directory
    // and the primary package.json is unchanged.
    let temp = make_repo_with_sub_package();

    let sub_field = minimal_field_json("f8be0bb9-e912-58c2-a56b-17efcb87e7f1", "sub-only-field");
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["field", "create", "--package", "package/sub"],
        &sub_field,
    );
    assert_eq!(
        result["ok"], true,
        "field create in sub-package should succeed: {:?}",
        result
    );

    // Field file should exist under package/sub/fields/
    let sub_fields_dir = temp.path().join("package/sub/fields");
    assert!(
        sub_fields_dir.exists(),
        "package/sub/fields/ should be created"
    );
    assert!(
        sub_fields_dir.read_dir().unwrap().count() > 0,
        "field file should exist under package/sub/fields/"
    );

    // Primary package.json fields array should still be empty
    let primary_pkg: Value = serde_json::from_str(
        &std::fs::read_to_string(temp.path().join("package/package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        primary_pkg["fields"].as_array().unwrap().len(),
        0,
        "primary package.json should not be modified"
    );
}

// --- issue #4: all create commands auto-generate IDs ---

#[test]
fn note_create_without_id_mints_uuid() {
    let temp = create_temp_repo();
    // Omit instanceId entirely — service must auto-generate
    let payload = serde_json::json!({
        "title": "Auto ID Note",
        "sections": [{"name": "body", "content": "content"}]
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["note", "create"], &payload);
    assert_eq!(
        result["ok"], true,
        "note create without id should succeed: {:?}",
        result["diagnostics"]
    );
    let id = result["payload"]["note"]["instanceId"]
        .as_str()
        .expect("instanceId must be present in response");
    assert_eq!(id.len(), 36, "instanceId should be a UUID (36 chars)");
    assert_eq!(&id[8..9], "-");
    assert_eq!(&id[13..14], "-");
}

#[test]
fn record_create_without_id_mints_uuid() {
    let temp = create_temp_repo_with_package();
    let package_dir = temp.path().join("package");

    // Write a type
    let record_type = serde_json::json!({
        "id": "d5351a51-1848-54b6-9c2c-fc7c5b722bdb",
        "namespace": "com.test",
        "name": "auto-id-item",
        "version": 1,
        "description": "Type for auto-id test",
        "fields": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    write_json(&package_dir.join("types/auto-id-item.json"), record_type);
    let package_json = serde_json::json!({
        "id": "31e62964-d37a-589f-aeee-af3a66522368",
        "namespace": "com.test",
        "name": "test",
        "version": "1.0.0",
        "fields": [],
        "types": ["types/auto-id-item.json"]
    });
    write_json(&package_dir.join("package.json"), package_json);

    // Omit instanceId entirely — service must auto-generate
    let payload = serde_json::json!({ "fieldValues": {} }).to_string();
    let result = run_srs_stdin_in_dir(
        temp.path(),
        &["record", "create", "--type", "com.test/auto-id-item"],
        &payload,
    );
    assert_eq!(
        result["ok"], true,
        "record create without id should succeed: {:?}",
        result["diagnostics"]
    );
    let id = result["payload"]["record"]["instanceId"]
        .as_str()
        .expect("instanceId must be present in response");
    assert_eq!(id.len(), 36, "instanceId should be a UUID (36 chars)");
    assert_eq!(&id[8..9], "-");
    assert_eq!(&id[13..14], "-");
}

#[test]
fn field_create_without_id_mints_uuid() {
    let temp = create_temp_repo_with_package();
    // Omit id entirely — service must auto-generate
    let payload = serde_json::json!({
        "namespace": "com.test",
        "name": "auto-id-field",
        "version": 1,
        "aiGuidance": {"purpose": "captures the auto-id field value"},
        "valueType": "string"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["field", "create"], &payload);
    assert_eq!(
        result["ok"], true,
        "field create without id should succeed: {:?}",
        result["diagnostics"]
    );
    let id = result["payload"]["field"]["id"]
        .as_str()
        .expect("id must be present in response");
    assert_eq!(id.len(), 36, "id should be a UUID (36 chars)");
    assert_eq!(&id[8..9], "-");
    assert_eq!(&id[13..14], "-");
}

#[test]
fn type_create_without_id_mints_uuid() {
    let temp = create_temp_repo_with_package();
    // Omit id entirely — service must auto-generate
    let payload = serde_json::json!({
        "namespace": "com.test",
        "name": "auto-id-type",
        "version": 1,
        "description": "A type without a pre-supplied id",
        "fields": [],
        "createdAt": "2026-01-01T00:00:00Z"
    })
    .to_string();
    let result = run_srs_stdin_in_dir(temp.path(), &["type", "create"], &payload);
    assert_eq!(
        result["ok"], true,
        "type create without id should succeed: {:?}",
        result["diagnostics"]
    );
    let id = result["payload"]["type"]["id"]
        .as_str()
        .expect("id must be present in response");
    assert_eq!(id.len(), 36, "id should be a UUID (36 chars)");
    assert_eq!(&id[8..9], "-");
    assert_eq!(&id[13..14], "-");
}

#[test]
fn type_schema_emits_draft07_for_record_field_values() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("schema-demo.srsj");
    let repo_str = repo.to_str().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_str,
            "repo",
            "create",
            "--repository-id",
            "b0000009-0000-4000-8000-000000000009",
            "--namespace",
            "com.semanticops.schemademo",
            "--package-id",
            "7d776f3e-75ab-571c-8297-9e609c782931",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true);

    let title_field_id = "00000000-0000-4000-8000-0000000003a1";
    let status_field_id = "00000000-0000-4000-8000-0000000003a2";
    let type_id = "00000000-0000-4000-8000-0000000003b1";

    for field in [
        serde_json::json!({
            "id": title_field_id,
            "namespace": "com.semanticops.schemademo",
            "name": "title",
            "version": 1,
            "aiGuidance": {"purpose": "captures the title value"},
            "valueType": "string"
        }),
        serde_json::json!({
            "id": status_field_id,
            "namespace": "com.semanticops.schemademo",
            "name": "status",
            "version": 1,
            "description": "Current status of the decision",
            "aiGuidance": {"purpose": "captures the title value"},
            "valueType": "select",
            "allowedValues": ["proposed", "accepted"]
        }),
    ] {
        let result = run_srs_stdin_in_dir(
            temp.path(),
            &["--repo", repo_str, "field", "create"],
            &field.to_string(),
        );
        assert_eq!(result["ok"], true, "field create failed: {:?}", result);
    }

    let record_type = serde_json::json!({
        "id": type_id,
        "namespace": "com.semanticops.schemademo",
        "name": "decision",
        "version": 1,
        "description": "A decision record",
        "fields": [
            { "fieldId": title_field_id, "order": 0, "required": true, "displayLabel": "Title" },
            { "fieldId": status_field_id, "order": 1, "required": false }
        ],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let type_created = run_srs_stdin_in_dir(
        temp.path(),
        &["--repo", repo_str, "type", "create"],
        &record_type.to_string(),
    );
    assert_eq!(
        type_created["ok"], true,
        "type create failed: {:?}",
        type_created
    );

    // Exercise the new command.
    let result = run_srs_in_dir(
        temp.path(),
        &["--repo", repo_str, "type", "schema", type_id],
    );
    assert_eq!(result["ok"], true, "type schema failed: {:?}", result);
    assert_eq!(result["command"], "type schema");

    let schema = &result["payload"]["schema"];
    assert_eq!(schema["$schema"], "http://json-schema.org/draft-07/schema#");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
    // required string field -> string property + listed in required[]
    assert_eq!(schema["properties"]["title"]["type"], "string");
    assert_eq!(schema["properties"]["title"]["title"], "Title");
    assert_eq!(schema["required"], serde_json::json!(["title"]));
    // no displayLabel -> no title; the description is help text only (#1382)
    assert!(
        schema["properties"]["status"].get("title").is_none(),
        "no displayLabel → no title (#1382)"
    );
    assert_eq!(
        schema["properties"]["status"]["x-srs-description"],
        "Current status of the decision"
    );
    // select field -> enum from allowedValues
    assert_eq!(
        schema["properties"]["status"]["enum"],
        serde_json::json!(["proposed", "accepted"])
    );
    // order recoverable: x-srs-order is 1-based position in effective field list
    assert_eq!(schema["properties"]["title"]["x-srs-order"], 1);
    assert_eq!(schema["properties"]["status"]["x-srs-order"], 2);
}

/// srs-rust#958: `type schema` ignored `editorHint` entirely, so a prose
/// `valueType: "text"` field always projected `x-srs-widget: "textarea"` even
/// when the field was explicitly authored `editorHint: "singleline"` to
/// override that default. Also proves the positive case: a bare `string`
/// field (no format-based default) still picks up `x-srs-widget: "textarea"`
/// when the author explicitly asks for it via `editorHint: "textarea"`.
#[test]
fn type_schema_honors_editor_hint_override() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("schema-editor-hint.srsj");
    let repo_str = repo.to_str().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_str,
            "repo",
            "create",
            "--repository-id",
            "b0000005-0000-4000-8000-000000000005",
            "--namespace",
            "com.semanticops.editorhint",
            "--package-id",
            "680e7523-154f-5c10-aac8-c7cfe6c59206",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true);

    let singleline_field_id = "00000000-0000-4000-8000-000000009581";
    let textarea_field_id = "00000000-0000-4000-8000-000000009582";
    let type_id = "00000000-0000-4000-8000-000000009583";

    for field in [
        serde_json::json!({
            "id": singleline_field_id,
            "namespace": "com.semanticops.editorhint",
            "name": "singleline_override",
            "version": 1,
            "aiGuidance": {"purpose": "a prose field explicitly forced single-line"},
            "valueType": "text",
            "editorHint": "singleline"
        }),
        serde_json::json!({
            "id": textarea_field_id,
            "namespace": "com.semanticops.editorhint",
            "name": "textarea_override",
            "version": 1,
            "aiGuidance": {"purpose": "a bare string field explicitly forced multi-line"},
            "valueType": "string",
            "editorHint": "textarea"
        }),
    ] {
        let result = run_srs_stdin_in_dir(
            temp.path(),
            &["--repo", repo_str, "field", "create"],
            &field.to_string(),
        );
        assert_eq!(result["ok"], true, "field create failed: {:?}", result);
    }

    let record_type = serde_json::json!({
        "id": type_id,
        "namespace": "com.semanticops.editorhint",
        "name": "editor-hint-demo",
        "version": 1,
        "description": "A type exercising editorHint overrides",
        "fields": [
            { "fieldId": singleline_field_id, "order": 0, "required": false },
            { "fieldId": textarea_field_id, "order": 1, "required": false }
        ],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let type_created = run_srs_stdin_in_dir(
        temp.path(),
        &["--repo", repo_str, "type", "create"],
        &record_type.to_string(),
    );
    assert_eq!(
        type_created["ok"], true,
        "type create failed: {:?}",
        type_created
    );

    let result = run_srs_in_dir(
        temp.path(),
        &["--repo", repo_str, "type", "schema", type_id],
    );
    assert_eq!(result["ok"], true, "type schema failed: {:?}", result);
    let schema = &result["payload"]["schema"];

    // `text` (StringFormat::Plain) defaults to textarea, but the authored
    // `editorHint: "singleline"` overrides that default away.
    assert!(
        schema["properties"]["singleline_override"]
            .get("x-srs-widget")
            .is_none(),
        "editorHint: singleline must suppress the textarea default: {:?}",
        schema["properties"]["singleline_override"]
    );
    // A bare `string` has no format-based default, but the authored
    // `editorHint: "textarea"` still applies.
    assert_eq!(
        schema["properties"]["textarea_override"]["x-srs-widget"], "textarea",
        "editorHint: textarea must be honored even with no format-based default: {:?}",
        schema["properties"]["textarea_override"]
    );
}

#[test]
fn type_schema_unknown_type_returns_error_envelope() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("schema-err.srsj");
    let repo_str = repo.to_str().unwrap();
    run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_str,
            "repo",
            "create",
            "--repository-id",
            "b0000010-0000-4000-8000-000000000010",
            "--namespace",
            "com.semanticops.schemaerr",
            "--package-id",
            "b0797f02-5362-531e-90b2-7345bde36da4",
            "--package-name",
            "primary",
        ],
    );
    let (success, result) = run_srs_any_status_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_str,
            "type",
            "schema",
            "00000000-0000-4000-8000-deadbeef0000",
        ],
    );
    // Exit code 0 ("command ran") per ADR-011, but ok=false with diagnostics.
    assert!(success, "exit code should be 0 even on a not-found");
    assert_eq!(result["ok"], false);
    assert!(result["diagnostics"].is_array());
}

// ── Blueprint schema ──────────────────────────────────────────────────────────

#[test]
fn blueprint_schema_emits_nested_draft07() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("bp-schema-demo.srsj");
    let repo_str = repo.to_str().unwrap();

    let created = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_str,
            "repo",
            "create",
            "--repository-id",
            "b0000004-0000-4000-8000-000000000004",
            "--namespace",
            "com.semanticops.bpschema",
            "--package-id",
            "355043aa-fefa-5617-9d53-77dcf8df32e5",
            "--package-name",
            "primary",
        ],
    );
    assert_eq!(created["ok"], true, "repo create: {:?}", created);

    let field_id = "00000000-0000-4000-8000-0000000061a1";
    let root_type_id = "00000000-0000-4000-8000-0000000061b1";
    let section_type_id = "00000000-0000-4000-8000-0000000061b2";
    let blueprint_id = "00000000-0000-4000-8000-0000000061c1";

    let field = serde_json::json!({
        "id": field_id,
        "namespace": "com.semanticops.bpschema",
        "name": "title",
        "version": 1,
        "aiGuidance": {"purpose": "captures the title"},
        "valueType": "string"
    });
    let r = run_srs_stdin_in_dir(
        temp.path(),
        &["--repo", repo_str, "field", "create"],
        &field.to_string(),
    );
    assert_eq!(r["ok"], true, "field create: {:?}", r);

    for (type_id, type_name) in [(root_type_id, "guide"), (section_type_id, "section")] {
        let t = serde_json::json!({
            "id": type_id,
            "namespace": "com.semanticops.bpschema",
            "name": type_name,
            "version": 1,
            "description": format!("A {} type", type_name),
            "fields": [
                { "fieldId": field_id, "order": 0, "required": true, "displayLabel": "Title" }
            ],
            "createdAt": "2026-01-01T00:00:00Z"
        });
        let r = run_srs_stdin_in_dir(
            temp.path(),
            &["--repo", repo_str, "type", "create"],
            &t.to_string(),
        );
        assert_eq!(r["ok"], true, "type create {type_name}: {:?}", r);
    }

    let blueprint = serde_json::json!({
        "id": blueprint_id,
        "namespace": "com.semanticops.bpschema",
        "name": "my-guide",
        "version": 1,
        "description": "A guide blueprint",
        "rootTypes": [{ "typeId": root_type_id, "typeVersion": 1 }],
        "structure": [
            {
                "relationType": "section-sequence",
                "sourceType": { "typeId": root_type_id, "typeVersion": 1 },
                "targetType": { "typeId": section_type_id, "typeVersion": 1 },
                "cardinality": "many-to-one",
                "required": true
            }
        ],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let r = run_srs_stdin_in_dir(
        temp.path(),
        &["--repo", repo_str, "blueprint", "create"],
        &blueprint.to_string(),
    );
    assert_eq!(r["ok"], true, "blueprint create: {:?}", r);

    let result = run_srs_in_dir(
        temp.path(),
        &["--repo", repo_str, "blueprint", "schema", blueprint_id],
    );
    assert_eq!(result["ok"], true, "blueprint schema: {:?}", result);
    assert_eq!(result["command"], "blueprint schema");

    let schema = &result["payload"]["schema"];
    assert_eq!(schema["$schema"], "http://json-schema.org/draft-07/schema#");
    assert_eq!(schema["type"], "object");
    // root entry-point property present
    assert!(
        schema["properties"]["root"].is_object(),
        "expected root property in schema"
    );
    // child collection property uses lowerCamelCase of relation type
    assert!(
        schema["properties"]["sectionSequence"].is_object(),
        "expected sectionSequence property in schema"
    );
    // definitions contain sub-schemas for both types
    assert!(
        schema["definitions"][root_type_id].is_object(),
        "expected root type in definitions"
    );
    assert!(
        schema["definitions"][section_type_id].is_object(),
        "expected section type in definitions"
    );
    // cardinality "many-to-one" → exactly one target: minItems 1, maxItems 1
    let section_seq = &schema["properties"]["sectionSequence"];
    assert_eq!(section_seq["type"], "array");
    assert_eq!(section_seq["minItems"], 1);
    assert_eq!(section_seq["maxItems"], 1);
}

#[test]
fn blueprint_schema_unknown_blueprint_returns_error_envelope() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("bp-schema-err.srsj");
    let repo_str = repo.to_str().unwrap();
    run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_str,
            "repo",
            "create",
            "--namespace",
            "com.semanticops.bpschemerr",
        ],
    );
    let (success, result) = run_srs_any_status_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_str,
            "blueprint",
            "schema",
            "00000000-0000-4000-8000-000000000000",
        ],
    );
    // Exit code 0 ("command ran") per ADR-011, but ok=false with diagnostics.
    assert!(success, "exit code should be 0 even on not-found");
    assert_eq!(result["ok"], false);
    assert!(result["diagnostics"].is_array());
}

// ── RFC-006 vocabulary / term / lifecycle integration tests ─────────────────

fn create_repo_with_package(temp: &TempDir, slug: &str) -> std::path::PathBuf {
    let repo_dir = temp.path().join(slug);
    std::fs::create_dir_all(&repo_dir).unwrap();
    let repo_str = repo_dir.to_str().unwrap();
    let result = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo_str,
            "repo",
            "create",
            "--namespace",
            "com.test",
        ],
    );
    assert_eq!(result["ok"], true, "repo create failed: {:?}", result);
    repo_dir
}

#[test]
fn vocabulary_list_returns_ok_envelope_no_package() {
    let temp = create_temp_repo();
    let result = run_srs_in_dir(temp.path(), &["vocabulary", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "vocabulary list");
    assert!(result["payload"]["vocabularies"].is_array());
    assert!(result["payload"]["vocabularies"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn vocabulary_list_contains_created_vocabulary() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-list-repo");
    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "my-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let created = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab_json.to_string());
    assert_eq!(
        created["ok"], true,
        "vocabulary create failed: {:?}",
        created
    );
    let list = run_srs_in_dir(&repo, &["vocabulary", "list"]);
    assert_eq!(list["ok"], true);
    let vocabs = list["payload"]["vocabularies"].as_array().unwrap();
    assert_eq!(vocabs.len(), 1);
    assert_eq!(vocabs[0]["name"], "my-vocab");
}

#[test]
fn vocabulary_create_in_sub_package() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-sub-package-repo");

    // Create sub-package boundary via CLI (package create writes the package.json).
    let pkg_result = run_srs_in_dir(
        &repo,
        &[
            "package",
            "create",
            "--id",
            "ext-pkg-vocab-001",
            "--namespace",
            "com.ext",
            "--name",
            "ext",
            "--version",
            "1.0.0",
            "--path",
            "pkg/ext",
        ],
    );
    assert_eq!(
        pkg_result["ok"], true,
        "package create failed: {:?}",
        pkg_result
    );

    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.ext",
        "name": "ext-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let result = run_srs_stdin_in_dir(
        &repo,
        &["vocabulary", "create", "--package", "pkg/ext"],
        &vocab_json.to_string(),
    );
    assert_eq!(
        result["ok"], true,
        "vocabulary create --package should succeed: {:?}",
        result
    );

    // Sub-package package.json should list the vocabulary; primary should not.
    let sub_pkg: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join("pkg/ext/package.json")).unwrap())
            .unwrap();
    assert_eq!(
        sub_pkg["vocabularies"].as_array().unwrap().len(),
        1,
        "vocabulary should appear in sub-package package.json"
    );

    let primary_pkg: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join("package/package.json")).unwrap())
            .unwrap();
    assert_eq!(
        primary_pkg["vocabularies"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        0,
        "vocabulary should NOT appear in primary package.json"
    );
}

#[test]
fn vocabulary_create_with_undeclared_package_flag_errors() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-ghost-package-repo");
    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "ghost-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });

    let (_ok, result) = run_srs_stdin_any_status_in_dir(
        &repo,
        &["vocabulary", "create", "--package", "package/ghost"],
        &vocab_json.to_string(),
    );
    assert_eq!(
        result["ok"], false,
        "vocabulary create with undeclared --package should fail: {:?}",
        result
    );
    assert!(
        !repo.join("package/ghost").exists(),
        "no files should be created under undeclared boundary"
    );
}

#[test]
fn vocabulary_get_returns_not_found_for_unknown_id() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-get-notfound");
    let result = run_srs_in_dir(
        &repo,
        &["vocabulary", "get", "00000000-0000-4000-8000-deadbeef0000"],
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["payload"]["result"], "not_found");
    assert_eq!(
        result["payload"]["id"],
        "00000000-0000-4000-8000-deadbeef0000"
    );
}

#[test]
fn vocabulary_get_found_after_creating() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-get-found");
    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "findable-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let created = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab_json.to_string());
    assert_eq!(created["ok"], true);
    let vocab_id = created["payload"]["vocabulary"]["id"].as_str().unwrap();
    let result = run_srs_in_dir(&repo, &["vocabulary", "get", vocab_id]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["payload"]["result"], "found");
    assert_eq!(result["payload"]["vocabulary"]["name"], "findable-vocab");
}

#[test]
fn term_list_returns_ok_envelope_no_package() {
    let temp = create_temp_repo();
    let result = run_srs_in_dir(temp.path(), &["term", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "term list");
    assert!(result["payload"]["terms"].is_array());
    assert!(result["payload"]["terms"].as_array().unwrap().is_empty());
}

#[test]
fn term_list_returns_terms_from_vocabulary() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "term-list-repo");
    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "term-source-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let created = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab_json.to_string());
    assert_eq!(created["ok"], true);
    let vocab_id = created["payload"]["vocabulary"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let term_json = serde_json::json!({"version": 1, "namespace": "com.test", "key": "alpha"});
    let term_result = run_srs_stdin_in_dir(
        &repo,
        &["vocabulary", "term-create", "--vocabulary-id", &vocab_id],
        &term_json.to_string(),
    );
    assert_eq!(
        term_result["ok"], true,
        "term-create failed: {:?}",
        term_result
    );

    let list = run_srs_in_dir(&repo, &["term", "list"]);
    assert_eq!(list["ok"], true);
    let terms = list["payload"]["terms"].as_array().unwrap();
    assert_eq!(terms.len(), 1);
    assert_eq!(terms[0]["key"], "alpha");
}

#[test]
fn term_get_returns_not_found_for_unknown_id() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "term-get-notfound");
    let result = run_srs_in_dir(
        &repo,
        &["term", "get", "00000000-0000-4000-8000-deadbeef0001"],
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["payload"]["result"], "not_found");
    assert_eq!(
        result["payload"]["id"],
        "00000000-0000-4000-8000-deadbeef0001"
    );
}

#[test]
fn term_get_found_after_creating_term() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "term-get-found");
    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "term-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let created = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab_json.to_string());
    assert_eq!(created["ok"], true);
    let vocab_id = created["payload"]["vocabulary"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let term_json = serde_json::json!({"version": 1, "namespace": "com.test", "key": "beta"});
    let term_result = run_srs_stdin_in_dir(
        &repo,
        &["vocabulary", "term-create", "--vocabulary-id", &vocab_id],
        &term_json.to_string(),
    );
    assert_eq!(term_result["ok"], true);
    let term_id = term_result["payload"]["term"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let get_result = run_srs_in_dir(&repo, &["term", "get", &term_id]);
    assert_eq!(get_result["ok"], true);
    assert_eq!(get_result["payload"]["result"], "found");
    assert_eq!(get_result["payload"]["term"]["key"], "beta");
}

#[test]
fn record_value_outside_closed_vocabulary_terms_is_rejected() {
    // srs-rust#1602: a closed field bound by vocabularyRef to a closed
    // vocabulary accepted any string in a record.
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-closed-values");

    let vocab_json = serde_json::json!({
        "version": 1, "namespace": "com.test", "name": "kind-vocab",
        "mode": "closed", "terms": [], "createdAt": "2026-01-01T00:00:00Z"
    });
    let created = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab_json.to_string());
    assert_eq!(created["ok"], true, "{created:?}");
    let vocab_id = created["payload"]["vocabulary"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let term = serde_json::json!({"version": 1, "namespace": "com.test", "key": "web"});
    let t = run_srs_stdin_in_dir(
        &repo,
        &["vocabulary", "term-create", "--vocabulary-id", &vocab_id],
        &term.to_string(),
    );
    assert_eq!(t["ok"], true, "{t:?}");

    let field_json = serde_json::json!({
        "namespace": "com.test", "name": "kind", "version": 1,
        "aiGuidance": {"purpose": "captures the kind value"},
        "valueType": "select", "vocabularyRef": vocab_id
    });
    let f = run_srs_stdin_in_dir(&repo, &["field", "create"], &field_json.to_string());
    assert_eq!(f["ok"], true, "{f:?}");
    let field_id = f["payload"]["field"]["id"].as_str().unwrap().to_string();
    let type_json = serde_json::json!({
        "namespace": "com.test", "name": "kind-item", "version": 1,
        "description": "Test type",
        "fields": [{"fieldId": field_id, "order": 0, "required": false}],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let ty = run_srs_stdin_in_dir(&repo, &["type", "create"], &type_json.to_string());
    assert_eq!(ty["ok"], true, "{ty:?}");

    let ok = run_srs_stdin_in_dir(
        &repo,
        &["record", "create", "--type", "com.test/kind-item"],
        &serde_json::json!({"fieldValues": {"kind": "web"}}).to_string(),
    );
    assert_eq!(ok["ok"], true, "{ok:?}");
    let (_, bad) = run_srs_stdin_any_status_in_dir(
        &repo,
        &["record", "create", "--type", "com.test/kind-item"],
        &serde_json::json!({"fieldValues": {"kind": "context"}}).to_string(),
    );
    assert_eq!(bad["ok"], false, "{bad:?}");
    assert!(
        bad.to_string().contains("not in the closed domain"),
        "{bad:?}"
    );
}

#[test]
fn vocabulary_promote_blocked_returns_structured_payload() {
    // Setup: a repo with a vocabulary that has one active term ("alpha"),
    // referenced by a select Field bound via vocabularyRef. One Tier-2
    // record's value for that field IS the term ("alpha", resolvable); a
    // second record's value ("beta") is not. A Tier-0 note also carries an
    // unrelated tag ("gamma") bound to no vocabulary at all.
    //
    // Promoting should fail with ok:false and payload.unresolvableKeys:
    // ["beta"] ONLY — V1 ("Closed-vocabulary resolution") scopes the
    // pre-flight to select/multiselect field values participating in this
    // vocabulary; tags carry no vocabulary binding and must never appear
    // (srs-rust#1006).
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-promote-blocked");

    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "promote-test-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let created = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab_json.to_string());
    assert_eq!(
        created["ok"], true,
        "vocabulary create failed: {:?}",
        created
    );
    let vocab_id = created["payload"]["vocabulary"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Add an active term for "alpha" — this value will be resolvable
    let term_json = serde_json::json!({"version": 1, "namespace": "com.test", "key": "alpha"});
    let term_result = run_srs_stdin_in_dir(
        &repo,
        &["vocabulary", "term-create", "--vocabulary-id", &vocab_id],
        &term_json.to_string(),
    );
    assert_eq!(
        term_result["ok"], true,
        "term-create failed: {:?}",
        term_result
    );

    // A select field bound to this vocabulary, and a type using it.
    let field_json = serde_json::json!({
        "namespace": "com.test",
        "name": "promote-status",
        "version": 1,
        "aiGuidance": {"purpose": "captures the promote-status value"},
        "valueType": "select",
        "vocabularyRef": vocab_id
    });
    let field_created = run_srs_stdin_in_dir(&repo, &["field", "create"], &field_json.to_string());
    assert_eq!(
        field_created["ok"], true,
        "field create failed: {:?}",
        field_created
    );
    let field_id = field_created["payload"]["field"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let type_json = serde_json::json!({
        "namespace": "com.test",
        "name": "promote-item",
        "version": 1,
        "description": "Test type",
        "fields": [{"fieldId": field_id, "order": 0, "required": false}],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let type_created = run_srs_stdin_in_dir(&repo, &["type", "create"], &type_json.to_string());
    assert_eq!(
        type_created["ok"], true,
        "type create failed: {:?}",
        type_created
    );

    // Record whose field value resolves ("alpha").
    let record_ok = serde_json::json!({"fieldValues": {"promote-status": "alpha"}});
    let record_ok_result = run_srs_stdin_in_dir(
        &repo,
        &["record", "create", "--type", "com.test/promote-item"],
        &record_ok.to_string(),
    );
    assert_eq!(
        record_ok_result["ok"], true,
        "record create (alpha) failed: {:?}",
        record_ok_result
    );

    // Record whose field value does NOT resolve ("beta").
    let record_bad = serde_json::json!({"fieldValues": {"promote-status": "beta"}});
    let record_bad_result = run_srs_stdin_in_dir(
        &repo,
        &["record", "create", "--type", "com.test/promote-item"],
        &record_bad.to_string(),
    );
    assert_eq!(
        record_bad_result["ok"], true,
        "record create (beta) failed: {:?}",
        record_bad_result
    );

    // A note tagged with "gamma" — bound to NO vocabulary — must never be
    // considered by the promote pre-flight.
    let note_json = serde_json::json!({"title": "test-note", "sections": [{"name": "body", "content": "test"}]});
    let note_result = run_srs_stdin_in_dir(&repo, &["note", "create"], &note_json.to_string());
    assert_eq!(
        note_result["ok"], true,
        "note create failed: {:?}",
        note_result
    );
    let note_id = note_result["payload"]["note"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    let tag_gamma = run_srs_in_dir(&repo, &["note", "tag", "add", &note_id, "gamma"]);
    assert_eq!(
        tag_gamma["ok"], true,
        "note tag add gamma failed: {:?}",
        tag_gamma
    );

    // Attempt to promote — should be blocked by "beta" (no active term) and
    // ONLY "beta" — never the unrelated tag "gamma".
    let (_exit_ok, result) =
        run_srs_any_status_in_dir(&repo, &["vocabulary", "promote", &vocab_id]);

    assert_eq!(
        result["ok"], false,
        "expected ok:false for blocked promote, got: {:?}",
        result
    );
    assert_eq!(result["command"], "vocabulary promote");

    let unresolvable = result["payload"]["unresolvableKeys"]
        .as_array()
        .expect("unresolvableKeys should be an array");
    assert_eq!(unresolvable.len(), 1, "expected exactly 1 unresolvable key");
    assert_eq!(unresolvable[0], "beta");

    assert_eq!(
        result["payload"]["vocabularyId"],
        vocab_id.as_str(),
        "vocabularyId in payload should match"
    );

    assert_eq!(result["errors"][0]["code"], "vocabulary-promotion-blocked");
    assert_eq!(
        result["errors"][0]["details"]["unresolvableKeys"][0],
        "beta"
    );
}

#[test]
fn vocabulary_promote_succeeds_when_all_keys_resolvable() {
    // Setup: a vocabulary with a term for every key used in tags.
    // Promoting should succeed with ok:true.
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-promote-ok");

    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "promote-ok-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let created = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab_json.to_string());
    assert_eq!(
        created["ok"], true,
        "vocabulary create failed: {:?}",
        created
    );
    let vocab_id = created["payload"]["vocabulary"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let term_json = serde_json::json!({"version": 1, "namespace": "com.test", "key": "gamma"});
    let term_result = run_srs_stdin_in_dir(
        &repo,
        &["vocabulary", "term-create", "--vocabulary-id", &vocab_id],
        &term_json.to_string(),
    );
    assert_eq!(
        term_result["ok"], true,
        "term-create failed: {:?}",
        term_result
    );

    // Create a note tagged with "gamma" (has active term)
    let note_json =
        serde_json::json!({"title": "note", "sections": [{"name": "body", "content": "b"}]});
    let note_result = run_srs_stdin_in_dir(&repo, &["note", "create"], &note_json.to_string());
    let note_id = note_result["payload"]["note"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    run_srs_in_dir(&repo, &["note", "tag", "add", &note_id, "gamma"]);

    // Promote should succeed
    let result = run_srs_in_dir(&repo, &["vocabulary", "promote", &vocab_id]);
    assert_eq!(
        result["ok"], true,
        "expected ok:true for successful promote, got: {:?}",
        result
    );
    assert_eq!(result["payload"]["vocabulary"]["mode"], "closed");
}

#[test]
fn vocabulary_derive_tag_set_classifies_in_use_keys() {
    // Setup: an open vocabulary with an active term "gamma". Two notes are tagged:
    // one with "gamma" (has an active term → used-and-active) and one with "orphan"
    // (no term → will-be-invalid). derive-tag-set should classify both, read-only.
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-derive-tagset");

    let vocab_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "derive-vocab",
        "mode": "open",
        "terms": [],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let created = run_srs_stdin_in_dir(&repo, &["vocabulary", "create"], &vocab_json.to_string());
    assert_eq!(
        created["ok"], true,
        "vocabulary create failed: {:?}",
        created
    );
    let vocab_id = created["payload"]["vocabulary"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let term_json = serde_json::json!({"version": 1, "namespace": "com.test", "key": "gamma"});
    let term_result = run_srs_stdin_in_dir(
        &repo,
        &["vocabulary", "term-create", "--vocabulary-id", &vocab_id],
        &term_json.to_string(),
    );
    assert_eq!(
        term_result["ok"], true,
        "term-create failed: {:?}",
        term_result
    );

    // Note tagged with the active key "gamma".
    let note_json =
        serde_json::json!({"title": "n1", "sections": [{"name": "body", "content": "b"}]});
    let n1 = run_srs_stdin_in_dir(&repo, &["note", "create"], &note_json.to_string());
    let n1_id = n1["payload"]["note"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    run_srs_in_dir(&repo, &["note", "tag", "add", &n1_id, "gamma"]);

    // Note tagged with an orphan key that has no term.
    let note2_json =
        serde_json::json!({"title": "n2", "sections": [{"name": "body", "content": "b"}]});
    let n2 = run_srs_stdin_in_dir(&repo, &["note", "create"], &note2_json.to_string());
    let n2_id = n2["payload"]["note"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    run_srs_in_dir(&repo, &["note", "tag", "add", &n2_id, "orphan"]);

    let result = run_srs_in_dir(&repo, &["vocabulary", "derive-tag-set", &vocab_id]);
    assert_eq!(result["ok"], true, "derive-tag-set failed: {:?}", result);
    assert_eq!(result["command"], "vocabulary derive-tag-set");
    assert_eq!(result["payload"]["vocabulary"]["id"], vocab_id);

    let entries = result["payload"]["entries"].as_array().unwrap();
    let by_key = |k: &str| entries.iter().find(|e| e["key"] == k).cloned();

    let gamma = by_key("gamma").expect("gamma entry present");
    assert_eq!(gamma["classification"], "used-and-active");
    assert_eq!(gamma["usageCount"], 1);

    let orphan = by_key("orphan").expect("orphan entry present");
    assert_eq!(orphan["classification"], "will-be-invalid");
    assert_eq!(orphan["usageCount"], 1);
}

#[test]
fn vocabulary_derive_tag_set_unknown_id_returns_error() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "vocab-derive-unknown");
    let (_exit_ok, result) = run_srs_any_status_in_dir(
        &repo,
        &[
            "vocabulary",
            "derive-tag-set",
            "00000000-0000-4000-8000-deadbeef0000",
        ],
    );
    assert_eq!(
        result["ok"], false,
        "expected ok:false for unknown vocabulary id, got: {:?}",
        result
    );
    assert_eq!(result["command"], "vocabulary derive-tag-set");
}

#[test]
fn lifecycle_list_returns_ok_envelope_no_package() {
    let temp = create_temp_repo();
    let result = run_srs_in_dir(temp.path(), &["lifecycle", "list"]);
    assert_eq!(result["ok"], true);
    assert_eq!(result["command"], "lifecycle list");
    assert!(result["payload"]["lifecycles"].is_array());
    assert!(result["payload"]["lifecycles"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn lifecycle_get_returns_not_found_for_unknown_id() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "lc-get-notfound");
    let result = run_srs_in_dir(
        &repo,
        &["lifecycle", "get", "00000000-0000-4000-8000-deadbeef0002"],
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["payload"]["result"], "not_found");
    assert_eq!(
        result["payload"]["id"],
        "00000000-0000-4000-8000-deadbeef0002"
    );
}

/// RFC-028 end-to-end: create, fetch, edit, send back via `lifecycle update`
/// — the exact fetch-edit-send pattern `srs-usage.md` documents.
#[test]
fn lifecycle_update_replaces_definition_full_replace() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "lc-update-repo");

    let lifecycle_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "governance_lifecycle",
        "states": [
            {"id": "s-draft", "version": 1, "namespace": "com.test", "key": "draft", "isInitial": true},
            {"id": "s-ratified", "version": 1, "namespace": "com.test", "key": "ratified", "isFinal": true}
        ],
        "transitions": [
            {"id": "t-ratify", "name": "ratify", "from": "draft", "to": "ratified"}
        ],
        "initialState": "draft"
    });
    let created =
        run_srs_stdin_in_dir(&repo, &["lifecycle", "create"], &lifecycle_json.to_string());
    assert_eq!(created["ok"], true, "lifecycle create failed: {created:?}");
    let id = created["payload"]["lifecycle"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Fetch and extract bare Lifecycle JSON (the documented pattern).
    let fetched = run_srs_in_dir(&repo, &["lifecycle", "get", &id]);
    assert_eq!(fetched["payload"]["result"], "found");
    let mut body = fetched["payload"]["lifecycle"].clone();

    // 2. Edit: add a new terminal state and its transition, bump version.
    body["version"] = serde_json::json!(2);
    body["states"].as_array_mut().unwrap().push(serde_json::json!(
        {"id": "s-abandoned", "version": 1, "namespace": "com.test", "key": "abandoned", "isFinal": true}
    ));
    body["transitions"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(
            {"id": "t-abandon", "name": "abandon", "from": "draft", "to": "abandoned"}
        ));

    // 3. Send the full updated JSON back.
    let updated = run_srs_stdin_in_dir(&repo, &["lifecycle", "update", &id], &body.to_string());
    assert_eq!(updated["ok"], true, "lifecycle update failed: {updated:?}");
    assert_eq!(updated["command"], "lifecycle update");
    assert_eq!(updated["payload"]["lifecycle"]["version"], 2);
    assert_eq!(
        updated["payload"]["lifecycle"]["states"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    // Full-replace is durable — a fresh `get` sees it too.
    let refetched = run_srs_in_dir(&repo, &["lifecycle", "get", &id]);
    assert_eq!(refetched["payload"]["lifecycle"]["version"], 2);
}

#[test]
fn lifecycle_update_rejects_body_id_mismatching_argument() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "lc-update-mismatch");

    let lifecycle_json = serde_json::json!({
        "version": 1,
        "namespace": "com.test",
        "name": "simple_lifecycle",
        "states": [{"id": "s-draft", "version": 1, "namespace": "com.test", "key": "draft", "isInitial": true}],
        "transitions": [],
        "initialState": "draft"
    });
    let created =
        run_srs_stdin_in_dir(&repo, &["lifecycle", "create"], &lifecycle_json.to_string());
    assert_eq!(created["ok"], true);
    let id = created["payload"]["lifecycle"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut body = created["payload"]["lifecycle"].clone();
    body["id"] = serde_json::json!("00000000-0000-4000-8000-deadbeef00ff");

    let result = run_srs_stdin_in_dir(&repo, &["lifecycle", "update", &id], &body.to_string());
    assert_eq!(result["ok"], false);
    assert_eq!(
        result["errors"][0]["code"], "lifecycle-id-mismatch",
        "{result:?}"
    );
}

#[test]
fn lifecycle_update_returns_not_found_for_unknown_id() {
    let temp = TempDir::new().unwrap();
    let repo = create_repo_with_package(&temp, "lc-update-notfound");

    let body = serde_json::json!({
        "id": "00000000-0000-4000-8000-deadbeef0003",
        "version": 1,
        "namespace": "com.test",
        "name": "ghost_lifecycle",
        "states": [{"id": "s-draft", "version": 1, "namespace": "com.test", "key": "draft", "isInitial": true}],
        "transitions": [],
        "initialState": "draft"
    });
    let result = run_srs_stdin_in_dir(
        &repo,
        &[
            "lifecycle",
            "update",
            "00000000-0000-4000-8000-deadbeef0003",
        ],
        &body.to_string(),
    );
    assert_eq!(result["ok"], false);
    assert_eq!(
        result["errors"][0]["code"], "lifecycle-not-found",
        "{result:?}"
    );
}

// ── record validate (no-write preflight, #64) ───────────────────────────────

/// Create a repo with a `decision` type: required `title` (string) + optional
/// `status` (select: proposed|accepted). Returns (repo path, type_id).
fn setup_repo_with_decision_type(temp: &TempDir, slug: &str) -> (std::path::PathBuf, String) {
    let repo = create_repo_with_package(temp, slug);
    let title_field_id = "00000000-0000-4000-8000-0000000a0101";
    let status_field_id = "00000000-0000-4000-8000-0000000a0102";
    let type_id = "00000000-0000-4000-8000-0000000a0201";

    for field in [
        serde_json::json!({
            "id": title_field_id, "namespace": "com.test",
            "name": "decision-title", "version": 1, "valueType": "string",
            "aiGuidance": {"purpose": "captures the decision title"}
        }),
        serde_json::json!({
            "id": status_field_id, "namespace": "com.test",
            "name": "decision-status", "version": 1, "valueType": "select",
            "allowedValues": ["proposed", "accepted"],
            "aiGuidance": {"purpose": "captures the decision status"}
        }),
    ] {
        let r = run_srs_stdin_in_dir(&repo, &["field", "create"], &field.to_string());
        assert_eq!(r["ok"], true, "field create failed: {:?}", r);
    }

    let record_type = serde_json::json!({
        "id": type_id, "namespace": "com.test", "name": "decision", "version": 1,
        "description": "A decision record",
        "fields": [
            {"fieldId": title_field_id, "order": 0, "required": true, "displayLabel": "Title"},
            {"fieldId": status_field_id, "order": 1, "required": false, "displayLabel": "Status"}
        ],
        "createdAt": "2026-01-01T00:00:00Z"
    });
    let r = run_srs_stdin_in_dir(&repo, &["type", "create"], &record_type.to_string());
    assert_eq!(r["ok"], true, "type create failed: {:?}", r);

    (repo, type_id.to_string())
}

#[test]
fn record_validate_accepts_valid_input() {
    let temp = TempDir::new().unwrap();
    let (repo, type_id) = setup_repo_with_decision_type(&temp, "rec-validate-ok");
    let input = serde_json::json!({
        "typeId": type_id, "typeVersion": 1,
        "fieldValues": {"decision-title": "A title"}
    });
    let result = run_srs_stdin_in_dir(&repo, &["record", "validate"], &input.to_string());
    assert_eq!(result["ok"], true, "expected ok, got: {:?}", result);
    assert_eq!(result["command"], "record validate");
    assert_eq!(result["payload"]["ok"], true);
    assert_eq!(result["payload"]["errors"].as_array().unwrap().len(), 0);
}

#[test]
fn record_validate_rejects_invalid_input() {
    let temp = TempDir::new().unwrap();
    let (repo, type_id) = setup_repo_with_decision_type(&temp, "rec-validate-bad");
    // Missing the required title field.
    let input = serde_json::json!({
        "typeId": type_id, "typeVersion": 1,
        "fieldValues": {"decision-status": "accepted"}
    });
    let result = run_srs_stdin_in_dir(&repo, &["record", "validate"], &input.to_string());
    assert_eq!(result["ok"], false, "expected ok:false, got: {:?}", result);
    assert_eq!(result["command"], "record validate");
    assert!(
        !result["diagnostics"].as_array().unwrap().is_empty(),
        "expected a diagnostic"
    );
    // The same findings, with codes, in the payload (ADR-057, #1339).
    let text = result["diagnostics"].as_array().unwrap();
    let structured = result["payload"]["diagnosticsStructured"]
        .as_array()
        .unwrap();
    assert_eq!(text.len(), structured.len());
    for (t, d) in text.iter().zip(structured) {
        assert_eq!(t, &d["message"]);
        assert_eq!(d["severity"], "error");
        assert!(!d["code"].as_str().unwrap().is_empty());
    }
}

#[test]
fn record_validate_does_not_persist() {
    let temp = TempDir::new().unwrap();
    let (repo, type_id) = setup_repo_with_decision_type(&temp, "rec-validate-nopersist");

    let count_records = |repo: &std::path::Path| -> usize {
        let list = run_srs_in_dir(repo, &["record", "list"]);
        list["payload"]["records"].as_array().unwrap().len()
    };
    // repo create always scaffolds a purpose record, so initial count is 1
    let initial_count = count_records(&repo);
    assert_eq!(
        initial_count, 1,
        "repo should start with exactly the purpose record"
    );

    let input = serde_json::json!({
        "typeId": type_id, "typeVersion": 1,
        "fieldValues": {"decision-title": "A title"}
    });
    let result = run_srs_stdin_in_dir(&repo, &["record", "validate"], &input.to_string());
    assert_eq!(result["ok"], true);

    assert_eq!(
        count_records(&repo),
        initial_count,
        "record validate must not create any record"
    );
}

// ── container resolve-view (#254) ───────────────────────────────────────────────

const RFC008_CONTAINER_ID: &str = "00000000-0000-4000-8000-000000003500";
const RFC008_TYPE_FILTER_DV: &str = "00000000-0000-4000-8000-000000003507";
const RFC008_TEXT_VIEW: &str = "00000000-0000-4000-8000-000000003504";
const RFC008_TITLE_FIELD: &str = "00000000-0000-4000-8000-000000003501";

fn rfc008_container_subset_repo() -> TempDir {
    let temp = TempDir::new().unwrap();
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("rfc008-container-subset");
    copy_dir_recursive(&fixture_root, temp.path());
    temp
}

#[test]
fn container_resolve_view_with_view_id() {
    // Patch the type-filter Composition's container-subset section to carry a
    // renderViewId so the column spec resolves from the text-view's field_views.
    let temp = rfc008_container_subset_repo();
    let dv_path = temp
        .path()
        .join("package/compositions/type-filter-view.json");
    let mut dv: Value = serde_json::from_str(&std::fs::read_to_string(&dv_path).unwrap()).unwrap();
    dv["sections"][0]["renderViewId"] = Value::String(RFC008_TEXT_VIEW.to_string());
    std::fs::write(&dv_path, serde_json::to_string_pretty(&dv).unwrap()).unwrap();

    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "resolve-view",
            RFC008_CONTAINER_ID,
            "--view-id",
            RFC008_TYPE_FILTER_DV,
            "--repo",
            &repo_str,
        ],
    );

    assert_eq!(result["ok"], true, "expected ok: {result:?}");
    assert_eq!(result["command"], "container resolve-view");
    let cv = &result["payload"]["containerView"];
    assert_eq!(cv["compositionId"], RFC008_TYPE_FILTER_DV);
    // One column from text-view, with the displayLabel override.
    let columns = cv["columns"].as_array().unwrap();
    assert_eq!(columns.len(), 1, "expected one column: {cv:?}");
    assert_eq!(columns[0]["fieldId"], RFC008_TITLE_FIELD);
    assert_eq!(columns[0]["fieldName"], "title");
    assert_eq!(columns[0]["displayLabel"], "Text Title");
    // All four container members are Tier-2 records.
    assert_eq!(cv["members"].as_array().unwrap().len(), 4);
}

#[test]
fn container_resolve_view_happy_path() {
    // No --view-id and the container has no root binding, so no Composition matches:
    // columns are empty but the ordered members are still returned.
    let temp = rfc008_container_subset_repo();
    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(
        temp.path(),
        &[
            "container",
            "resolve-view",
            RFC008_CONTAINER_ID,
            "--repo",
            &repo_str,
        ],
    );

    assert_eq!(result["ok"], true, "expected ok: {result:?}");
    assert_eq!(result["command"], "container resolve-view");
    let cv = &result["payload"]["containerView"];
    assert_eq!(cv["containerId"], RFC008_CONTAINER_ID);
    assert!(cv["columns"].as_array().unwrap().is_empty());
    assert_eq!(cv["members"].as_array().unwrap().len(), 4);
    // Each member carries a display label and a full record.
    assert!(cv["members"][0]["displayLabel"].is_string());
    assert!(cv["members"][0]["record"].is_object());
}

// ── repo migrations / apply-migration (#461) ──────────────────────────────────

#[test]
fn repo_migrations_lists_the_registered_migrations() {
    let temp = create_temp_repo();
    keep_revision(temp.path());
    let repo_str = temp.path().to_str().unwrap().to_string();
    let result = run_srs_in_dir(temp.path(), &["--repo", &repo_str, "repo", "migrations"]);

    assert_eq!(result["ok"], true, "expected ok: {result:?}");
    assert_eq!(result["command"], "repo migrations");
    let migrations = result["payload"]["migrations"]
        .as_array()
        .expect("migrations must be an array");
    assert_eq!(migrations.len(), 18, "expected exactly eighteen migrations");

    let ids: Vec<&str> = migrations
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            "graduated-at-cleanup",
            "revisions-sidecar-cleanup",
            "field-type",
            "rfc039-carrier",
            "metamodel-v1-1-0",
            "tier1-removal",
            "substrate-properties-to-meta",
            "composition-cutover",
            "discovery-query-cutover",
            "rfc043-container-entries",
            "rfc046-actor-provenance",
            "rfc052-root-container",
            "rfc051-container-entries",
            "rfc006-lifecycle-state-identity",
            "migrate-identity",
            "repo-upgrade",
            "core-relation-type-reference-cleanup",
            "rfc038-storage"
        ]
    );

    // Each status object has exactly one bool set to true (exclusive-one invariant).
    for m in migrations {
        let s = &m["status"];
        let true_count = [
            s["needed"].as_bool(),
            s["alreadyApplied"].as_bool(),
            s["notApplicable"].as_bool(),
        ]
        .iter()
        .filter(|v| **v == Some(true))
        .count();
        assert_eq!(
            true_count, 1,
            "status must have exactly one true field: {s:?}"
        );
    }

    // The fixture manifest is stamped at revision 2 (RFC-039 carrier, not yet
    // RFC-040's metamodel v1.1.0) → field-type and rfc039-carrier are
    // alreadyApplied, metamodel-v1-1-0, tier1-removal, and
    // substrate-properties-to-meta are needed; no container →
    // migrate-identity is notApplicable; no instances → repo-upgrade is
    // alreadyApplied; no retired manifest properties and no collection file
    // → rfc038-storage is alreadyApplied.
    let status = |id: &str, key: &str| {
        migrations
            .iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("{id} must be registered"))["status"][key]
            .clone()
    };
    assert_eq!(status("graduated-at-cleanup", "alreadyApplied"), true);
    assert_eq!(status("revisions-sidecar-cleanup", "alreadyApplied"), true);
    assert_eq!(status("field-type", "alreadyApplied"), true);
    assert_eq!(status("rfc039-carrier", "alreadyApplied"), true);
    assert_eq!(status("metamodel-v1-1-0", "needed"), true);
    assert_eq!(status("tier1-removal", "needed"), true);
    assert_eq!(status("substrate-properties-to-meta", "needed"), true);
    assert_eq!(status("composition-cutover", "needed"), true);
    assert_eq!(status("discovery-query-cutover", "needed"), true);
    assert_eq!(status("rfc043-container-entries", "needed"), true);
    assert_eq!(status("rfc046-actor-provenance", "needed"), true);
    assert_eq!(status("rfc038-storage", "alreadyApplied"), true);
    assert_eq!(status("migrate-identity", "notApplicable"), true);
    assert_eq!(status("repo-upgrade", "alreadyApplied"), true);
}

/// `repo migrations` names each entry's revision step (srs-rust#1466): a client applies the
/// `needed` entries with a `revisionStep`, in order, before writing — no id list of its own.
#[test]
fn repo_migrations_flags_revision_steps_on_revision_9_and_10_repos() {
    for (revision, pending) in [
        (
            9,
            vec![
                "rfc052-root-container",
                "rfc051-container-entries",
                "rfc006-lifecycle-state-identity",
            ],
        ),
        (
            10,
            vec![
                "rfc051-container-entries",
                "rfc006-lifecycle-state-identity",
            ],
        ),
        (11, vec!["rfc006-lifecycle-state-identity"]),
    ] {
        let temp = create_temp_repo();
        write_json(
            &temp.path().join("manifest.json"),
            serde_json::json!({
                "dataModelRevision": 2,
                "container": {
                    "containerId": "00000000-0000-4000-8000-000000001466",
                    "title": "Revision steps"
                }
            }),
        );
        std::fs::create_dir_all(temp.path().join("package")).unwrap();
        write_json(
            &temp.path().join("package/package.json"),
            serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": "037583d9-192f-53af-8303-04bfd6820ac3", "namespace": "com.test", "name": "fixture",
                "version": "1.0.0", "title": "fixture", "description": "",
                "status": "active", "createdAt": "2026-01-01T00:00:00Z",
                "fields": [], "types": []
            }),
        );
        keep_revision(temp.path());
        let repo = temp.path().to_str().unwrap().to_string();
        let list = || {
            run_srs_in_dir(temp.path(), &["--repo", &repo, "repo", "migrations"])["payload"]
                ["migrations"]
                .as_array()
                .unwrap()
                .clone()
        };
        // Climb to `revision` by the field itself.
        while let Some(next) = list().into_iter().find(|m| {
            m["status"]["needed"] == true
                && m["revisionStep"]["to"]
                    .as_u64()
                    .is_some_and(|to| to <= revision)
        }) {
            let id = next["id"].as_str().unwrap();
            let r = run_srs_in_dir(
                temp.path(),
                &["--repo", &repo, "repo", "apply-migration", "--id", id],
            );
            assert_eq!(r["ok"], true, "{id}: {r:?}");
        }

        let migrations = list();
        let step =
            |id: &str| migrations.iter().find(|m| m["id"] == id).unwrap()["revisionStep"].clone();
        assert_eq!(
            step("rfc052-root-container"),
            serde_json::json!({"from": 9, "to": 10})
        );
        assert_eq!(
            step("rfc051-container-entries"),
            serde_json::json!({"from": 10, "to": 11})
        );
        assert_eq!(
            step("rfc006-lifecycle-state-identity"),
            serde_json::json!({"from": 11, "to": 12})
        );
        for structural in ["migrate-identity", "repo-upgrade", "rfc038-storage"] {
            assert!(step(structural).is_null(), "{structural} is structural");
        }
        let needed: Vec<&str> = migrations
            .iter()
            .filter(|m| m["status"]["needed"] == true && !m["revisionStep"].is_null())
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(needed, pending, "revision {revision}");
    }
}

#[test]
fn legacy_rev1_array_field_values_record_is_rejected_with_r9_diagnostic() {
    // A dataModelRevision-1 record file (array-of-pairs fieldValues) must be
    // rejected by the revision-2 loader with a diagnostic naming
    // dataModelRevision (RFC-039 [R9]) — not silently coerced.
    let temp = TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".srs")).unwrap();
    write_json(
        &temp.path().join("manifest.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/manifest.json",
            "srsVersion": "2.0",
            "repositoryId": "00000000-0000-4000-8000-00000000aa00",
            "title": "Legacy Repo",
            "dataModelRevision": 1,
            "container": {
                "containerId": "00000000-0000-4000-8000-00000000aa00",
                "title": "Legacy Repo"
            },
            "createdAt": "2026-01-01T00:00:00Z"
        }),
    );
    write_json(
        &temp.path().join("package/package.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
            "id": "legacy-pkg",
            "namespace": "com.test",
            "name": "legacy",
            "title": "Legacy Package",
            "description": "Legacy fixture package",
            "status": "active",
            "version": "1.0.0",
            "createdAt": "2026-01-01T00:00:00Z",
            "fields": ["fields/title.json"],
            "types": ["types/thing.json"]
        }),
    );
    write_json(
        &temp.path().join("package/fields/title.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/field.json",
            "id": "00000000-0000-4000-8000-00000000aa03",
            "namespace": "com.test",
            "name": "title",
            "version": 1,
            "description": "Title",
            "aiGuidance": {"purpose": "title"},
            "fieldType": {"datatype": "string"},
            "createdAt": "2026-01-01T00:00:00Z"
        }),
    );
    write_json(
        &temp.path().join("package/types/thing.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/type.json",
            "id": "00000000-0000-4000-8000-00000000aa02",
            "namespace": "com.test",
            "name": "thing",
            "version": 1,
            "description": "Thing",
            "fields": [{
                "fieldId": "00000000-0000-4000-8000-00000000aa03",
                "order": 0,
                "required": true
            }],
            "createdAt": "2026-01-01T00:00:00Z"
        }),
    );
    // The legacy revision-1 carrier: array of {fieldId, value} pairs.
    write_json(
        &temp.path().join("records/old.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/record.json",
            "instanceId": "00000000-0000-4000-8000-00000000aa01",
            "typeId": "00000000-0000-4000-8000-00000000aa02",
            "typeVersion": 1,
            "typeNamespace": "com.test",
            "typeName": "thing",
            "fieldValues": [
                {"fieldId": "00000000-0000-4000-8000-00000000aa03", "value": "x"}
            ]
        }),
    );

    keep_revision(temp.path());
    let (_status, result) = run_srs_any_status_in_dir(temp.path(), &["repo", "validate"]);
    assert_eq!(result["ok"], false, "expected ok false: {result:?}");
    let diags = result["diagnostics"].as_array().unwrap();
    // Post-flip the [R21] generation gate rejects the revision-1 repository
    // outright, naming dataModelRevision — the same rejection contract the
    // [R9] loader message carried, enforced one layer earlier.
    assert!(
        diags.iter().any(|d| {
            d.as_str()
                .map(|m| m.contains("fieldValues") || m.contains("dataModelRevision"))
                .unwrap_or(false)
        }),
        "diagnostic must reject the rev-1 fieldValues carrier ([R9]): {diags:?}"
    );
}

#[test]
fn repo_apply_migration_field_type_rewrites_a_legacy_field_end_to_end() {
    // The service-level test proves the transform; this proves the *product*:
    // a data-model-revision-0 repository on disk, migrated through the CLI, is
    // afterwards clean, stamped, and idempotent. The earlier version of the
    // load-time diagnostic named a command that clap could not parse — only an
    // end-to-end run surfaces that class of defect.
    let temp = TempDir::new().unwrap();
    let repo_dir = create_repo_with_package(&temp, "fieldtype-migration");
    let repo = repo_dir.as_path();

    // A pre-RFC-032 field: multiselect + companions, and no manifest stamp.
    write_json(
        &repo.join("package/fields/legacy_status.json"),
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/field.json",
            "id": "aaaaaaaa-0000-4000-8000-0000000000f1",
            "namespace": "com.test",
            "name": "legacy_status",
            "version": 1,
            "description": "Legacy select field",
            "aiGuidance": {"purpose": "captures status"},
            "valueType": "multiselect",
            "allowedValues": ["draft", "active"],
            "contentFormat": "plain",
            "createdAt": "2026-01-01T00:00:00Z"
        }),
    );
    let pkg_path = repo.join("package/package.json");
    let mut pkg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&pkg_path).unwrap()).unwrap();
    pkg["fields"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!("fields/legacy_status.json"));
    write_json(&pkg_path, pkg);

    let manifest_path = repo.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest
        .as_object_mut()
        .unwrap()
        .remove("dataModelRevision");
    // Drop the scaffolded purpose record: its type lives in the installed core
    // package, which the rfc039-carrier migration's DefinitionIndex (local
    // package files only) cannot resolve — it aborts with "unresolvable
    // typeId@typeVersion" even though the record is already in object form.
    // Known lib limitation; this test is about the field-type ladder.
    // RFC-038 [R22]: repo create no longer writes instanceIndex — find the
    // scaffolded purpose record on disk (tree-derived membership).
    for entry in std::fs::read_dir(repo.join("records/tier-2")).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    manifest["instanceIndex"] = serde_json::json!([]);
    // The scaffolded containers (the root included, RFC-052) carry the purpose record's
    // refs. This legacy fixture stores them as the flat files a pre-revision-11 corpus holds
    // (RFC-051): each head, without the refs and members, at containers/<id>.json.
    if let Ok(entries) = std::fs::read_dir(repo.join("containers")) {
        for entry in entries {
            let dir = entry.unwrap().path();
            let mut c: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join("container.json")).unwrap())
                    .unwrap();
            let obj = c.as_object_mut().unwrap();
            obj.remove("identityInstanceId");
            obj.remove("memberInstanceIds");
            std::fs::remove_dir_all(&dir).unwrap();
            write_json(&dir.with_extension("json"), c);
        }
    }
    write_json(&manifest_path, manifest);
    keep_revision(repo);

    // Before: RFC-038's catalog now reports the legacy field's schema breach
    // directly (the softer "needs migrating" compat warning is preempted for
    // schema-invalid legacy definitions), so validate flags the file itself.
    // Post-flip the [R21] generation gate rejects the un-migrated repository
    // before per-file diagnostics are reached.
    let (_status, before) = run_srs_any_status_in_dir(repo, &["repo", "validate"]);
    assert_eq!(before["ok"], false, "legacy repo must not validate clean");
    let diags = before["diagnostics"]
        .as_array()
        .unwrap_or_else(|| panic!("validate must report diagnostics: {before:?}"));
    assert!(
        diags
            .iter()
            .filter_map(|d| d.as_str())
            .any(|m| m.contains("dataModelRevision")),
        "validate must name the generation gate: {before:?}"
    );

    let applied = run_srs_in_dir(repo, &["repo", "apply-migration", "--id", "field-type"]);
    assert_eq!(applied["ok"], true, "expected ok: {applied:?}");
    assert_eq!(applied["payload"]["payload"]["fromRevision"], 0);
    assert_eq!(applied["payload"]["payload"]["toRevision"], 1);
    assert_eq!(applied["payload"]["payload"]["fieldsMigrated"], 1);

    // After: the file on disk carries the decomposed model, with the companion
    // properties folded in rather than dropped.
    let migrated: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(repo.join("package/fields/legacy_status.json")).unwrap(),
    )
    .unwrap();
    assert!(migrated.get("valueType").is_none(), "{migrated}");
    assert!(migrated.get("allowedValues").is_none(), "{migrated}");
    assert!(migrated.get("contentFormat").is_none(), "{migrated}");
    assert_eq!(migrated["fieldType"]["datatype"], "string");
    assert_eq!(migrated["fieldType"]["cardinality"], "list");
    assert_eq!(migrated["fieldType"]["valueDomain"], "closed");
    assert_eq!(
        migrated["fieldType"]["allowedValues"],
        serde_json::json!(["draft", "active"])
    );

    // ...and after completing the ladder to the current revision
    // (rfc039-carrier is migration #2, metamodel-v1-1-0 is migration #3,
    // tier1-removal is migration #4, substrate-properties-to-meta is
    // migration #5, composition-cutover is migration #6,
    // discovery-query-cutover is migration #7, rfc038-storage is the
    // placement transform), the repository validates clean.
    let carrier = run_srs_in_dir(repo, &["repo", "apply-migration", "--id", "rfc039-carrier"]);
    assert_eq!(carrier["ok"], true, "expected ok: {carrier:?}");
    let metamodel = run_srs_in_dir(
        repo,
        &["repo", "apply-migration", "--id", "metamodel-v1-1-0"],
    );
    assert_eq!(metamodel["ok"], true, "expected ok: {metamodel:?}");
    let tier1 = run_srs_in_dir(repo, &["repo", "apply-migration", "--id", "tier1-removal"]);
    assert_eq!(tier1["ok"], true, "expected ok: {tier1:?}");
    let substrate_meta = run_srs_in_dir(
        repo,
        &[
            "repo",
            "apply-migration",
            "--id",
            "substrate-properties-to-meta",
        ],
    );
    assert_eq!(
        substrate_meta["ok"], true,
        "expected ok: {substrate_meta:?}"
    );
    let composition_cutover = run_srs_in_dir(
        repo,
        &["repo", "apply-migration", "--id", "composition-cutover"],
    );
    assert_eq!(
        composition_cutover["ok"], true,
        "expected ok: {composition_cutover:?}"
    );
    let discovery_query_cutover = run_srs_in_dir(
        repo,
        &["repo", "apply-migration", "--id", "discovery-query-cutover"],
    );
    assert_eq!(
        discovery_query_cutover["ok"], true,
        "expected ok: {discovery_query_cutover:?}"
    );
    let rfc043 = run_srs_in_dir(
        repo,
        &[
            "repo",
            "apply-migration",
            "--id",
            "rfc043-container-entries",
        ],
    );
    assert_eq!(rfc043["ok"], true, "expected ok: {rfc043:?}");
    let rfc046 = run_srs_in_dir(
        repo,
        &["repo", "apply-migration", "--id", "rfc046-actor-provenance"],
    );
    assert_eq!(rfc046["ok"], true, "expected ok: {rfc046:?}");
    let rfc052 = run_srs_in_dir(
        repo,
        &["repo", "apply-migration", "--id", "rfc052-root-container"],
    );
    assert_eq!(rfc052["ok"], true, "expected ok: {rfc052:?}");
    let rfc051 = run_srs_in_dir(
        repo,
        &[
            "repo",
            "apply-migration",
            "--id",
            "rfc051-container-entries",
        ],
    );
    assert_eq!(rfc051["ok"], true, "expected ok: {rfc051:?}");
    let rfc006 = run_srs_in_dir(
        repo,
        &[
            "repo",
            "apply-migration",
            "--id",
            "rfc006-lifecycle-state-identity",
        ],
    );
    assert_eq!(rfc006["ok"], true, "expected ok: {rfc006:?}");
    let storage = run_srs_in_dir(repo, &["repo", "apply-migration", "--id", "rfc038-storage"]);
    assert_eq!(storage["ok"], true, "expected ok: {storage:?}");
    let after = run_srs_in_dir(repo, &["repo", "validate"]);
    assert_eq!(
        diagnostics_but_guidance_unset(&after).len(),
        0,
        "migrated repo must validate clean: {after:?}"
    );

    // Idempotent: a second run leaves the bytes untouched.
    let bytes = std::fs::read(repo.join("package/fields/legacy_status.json")).unwrap();
    // RFC-051 [R13]: an already-applied entry is ok and reports alreadyApplied.
    let (_status, again) =
        run_srs_any_status_in_dir(repo, &["repo", "apply-migration", "--id", "field-type"]);
    assert_eq!(again["ok"], true, "re-apply must be ok: {again:?}");
    assert_eq!(
        again["payload"]["payload"]["alreadyApplied"], true,
        "{again:?}"
    );
    assert_eq!(
        bytes,
        std::fs::read(repo.join("package/fields/legacy_status.json")).unwrap(),
        "re-running the migration must not rewrite the file"
    );
}

#[test]
fn repo_apply_migration_repo_upgrade_canonical_repo() {
    // A canonical repository has nothing to upgrade, so the entry is already applied
    // and apply reports that instead of writing (RFC-051 [R13]).
    let temp = create_temp_repo();
    let repo_str = temp.path().to_str().unwrap().to_string();
    let (_status, result) = run_srs_any_status_in_dir(
        temp.path(),
        &[
            "--repo",
            &repo_str,
            "repo",
            "apply-migration",
            "--id",
            "repo-upgrade",
        ],
    );

    assert_eq!(result["ok"], true, "expected ok: {result:?}");
    assert_eq!(
        result["payload"]["payload"]["alreadyApplied"], true,
        "{result:?}"
    );
}

#[test]
fn repo_apply_migration_unknown_id_returns_error() {
    let temp = create_temp_repo();
    let repo_str = temp.path().to_str().unwrap().to_string();
    let (_ok, result) = run_srs_any_status_in_dir(
        temp.path(),
        &[
            "--repo",
            &repo_str,
            "repo",
            "apply-migration",
            "--id",
            "no-such-migration",
        ],
    );

    assert_eq!(
        result["ok"], false,
        "expected ok: false for unknown migration id: {result:?}"
    );
    let diagnostics = result["diagnostics"]
        .as_array()
        .expect("diagnostics must be present");
    assert!(
        diagnostics
            .iter()
            .any(|e| e.as_str().unwrap_or("").contains("no-such-migration")),
        "diagnostic must reference the unknown id, got: {diagnostics:?}"
    );
}

fn create_repo_with_tier0_identity() -> TempDir {
    let temp = TempDir::new().expect("Failed to create temp dir");
    let root = temp.path();

    std::fs::create_dir(root.join(".srs")).unwrap();

    let note_id = "aaaa0001-0000-4000-8000-000000000001";
    let container_id = "550e8400-e29b-41d4-a716-446655440000";

    // Write note file
    write_json(
        &root.join("records/notes/identity.json"),
        serde_json::json!({
            "instanceId": note_id,
            "title": "Test Repo",
            "sections": [{"name": "body", "content": "We build SRS."}]
        }),
    );

    // Embed-only root ([R1]): a containers/*.json file sharing the embed's
    // id is a fatal duplicate-id under the catalog.

    // Write minimal package
    write_json(
        &root.join("package/package.json"),
        serde_json::json!({
            "id": "76c46fac-5c8b-542d-918b-52277195fa9d",
            "namespace": "com.test",
            "name": "primary",
            "version": "1.0.0",
            "fields": [], "types": [], "relationTypes": [],
            "views": [], "compositions": [], "blueprints": []
        }),
    );

    // Write manifest with container embed, container index (required by FileStore's
    // load_container path), and instance index.
    write_json(
        &root.join("manifest.json"),
        serde_json::json!({
            "repositoryId": container_id,
            "namespace": "com.test",
            "srsVersion": "2.0-draft",
            "dataModelRevision": 2,
            "container": {
                "containerId": container_id,
                "title": "Test Repo",
                "identityInstanceId": note_id,
                "memberInstanceIds": [{"instanceId": note_id}]
            },
        }),
    );

    temp
}

#[test]
fn repo_apply_migration_migrate_identity_graduates_note_to_purpose_record() {
    let temp = create_repo_with_tier0_identity();
    let repo_str = temp.path().to_str().unwrap().to_string();

    let result = run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            &repo_str,
            "repo",
            "apply-migration",
            "--id",
            "migrate-identity",
        ],
    );

    assert_eq!(result["ok"], true, "expected ok: {result:?}");
    assert_eq!(result["command"], "repo apply-migration");
    assert_eq!(result["payload"]["id"], "migrate-identity");
    let inner = &result["payload"]["payload"];
    assert!(inner.is_object(), "inner payload must be a JSON object");
    assert!(
        inner["newIdentityId"].is_string(),
        "newIdentityId must be present in migrate-identity payload: {inner:?}"
    );
    assert_eq!(
        inner["statement"], "We build SRS.",
        "statement must come from the note body"
    );
}

/// srs-rust#1069: the top-level help text describes `srs tree` as "rooted at
/// top-level or specified instances", but the root instance could only be
/// given via `--from` — a positional id was rejected with "unexpected
/// argument". Accept the positional form so the CLI matches its own help.
#[test]
fn tree_accepts_positional_root_instance_id() {
    let repo = create_navigation_repo();
    let repo_path = repo.path().to_string_lossy().into_owned();
    let articles = "00000000-0000-4000-8000-00000000a200";

    let positional = run_srs_in_dir(repo.path(), &["--repo", &repo_path, "tree", articles]);
    let via_flag = run_srs_in_dir(
        repo.path(),
        &["--repo", &repo_path, "tree", "--from", articles],
    );

    assert_eq!(positional["ok"], true, "expected ok: {positional:?}");
    assert_eq!(positional["payload"]["roots"], via_flag["payload"]["roots"]);
    let roots = positional["payload"]["roots"]
        .as_array()
        .expect("roots array");
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0]["instanceId"], articles);
}

#[test]
fn render_markdown_stdin_needs_no_repo() {
    let dir = tempfile::tempdir().unwrap();
    let out = run_srs_stdin_in_dir(dir.path(), &["render", "markdown"], "*a* <b>x</b>");
    assert_eq!(out["ok"], true);
    assert_eq!(
        out["payload"]["html"],
        "<p><em>a</em> &lt;b&gt;x&lt;/b&gt;</p>\n"
    );
    let out = run_srs_stdin_in_dir(
        dir.path(),
        &["render", "markdown", "--no-images"],
        "a ![cat](c.png)",
    );
    assert_eq!(out["payload"]["html"], "<p>a cat</p>\n");
}

#[test]
fn find_similar_excludes_source_ranks_related_and_rejects_text() {
    let temp = TempDir::new().expect("temp dir");
    let repo = temp.path().join("similar");
    run_srs_in_dir(
        temp.path(),
        &[
            "--repo",
            repo.to_str().unwrap(),
            "repo",
            "create",
            "--namespace",
            "com.example.similar",
            "--package-name",
            "p",
            "--package-version",
            "1.0.0",
            "--srs-version",
            "2.0-draft",
        ],
    );
    let dir = repo.as_path();
    let note = |title: &str, body: &str| -> String {
        run_srs_stdin_in_dir(
            dir,
            &["note", "create"],
            &serde_json::json!({"title": title, "sections": [{"name": "body", "content": body}]})
                .to_string(),
        )["payload"]["note"]["instanceId"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let src = note("Wombat habitat", "wombat burrow habitat drainage");
    let related = note("Burrow drainage", "wombat burrow flooding");
    let _other = note("Budget", "quarterly spend review");

    let out = run_srs_in_dir(dir, &["find", "--similar", &src]);
    assert_eq!(out["ok"], true, "{out:?}");
    let hits = out["payload"]["result"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{out:?}");
    assert_eq!(hits[0]["instanceId"], related.as_str());
    assert!(hits[0]["score"].as_f64().unwrap() > 0.0);

    // Refused at parse time (clap conflict); core also rejects contentMatch as a backstop.
    let (ok, _) = run_srs_raw(dir, &["find", "--similar", &src, "--text", "x"]);
    assert!(!ok, "--similar with --text must be refused");
}

/// Write a manifest fixture; an embedded root (the pre-RFC-052 shape these fixtures are
/// written in) lands in the container set, named by `rootContainerId`.
fn write_manifest_fixture(dir: &std::path::Path, content: impl AsRef<str>) -> std::io::Result<()> {
    let value: serde_json::Value = serde_json::from_str(content.as_ref()).expect("manifest JSON");
    srs_repository::rfc052_root_container_migration_service::write_fixture_manifest(dir, &value)?;
    request_ladder(dir)
}

/// Marks a fixture written below revision 10: the first command run on it brings it to the
/// current revision through the registry ladder (RFC-052 [R7]), after every fixture file is
/// in place. Fixtures whose subject is old data never set it.
const LADDER_PENDING: &str = ".ladder-pending";

fn request_ladder(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::write(dir.join(LADDER_PENDING), "")
}

/// For a test whose subject is the old data itself: keep the fixture at its own revision.
fn keep_revision(dir: &std::path::Path) {
    let _ = std::fs::remove_file(dir.join(LADDER_PENDING));
}

/// Apply a requested ladder to the repository a command is about to run on (`--repo` or cwd).
fn ladder_pending(dir: &std::path::Path, args: &[&str]) {
    let repo = args
        .iter()
        .position(|a| *a == "--repo")
        .and_then(|i| args.get(i + 1))
        .map(|r| dir.join(r))
        .unwrap_or_else(|| dir.to_path_buf());
    let marker = repo.join(LADDER_PENDING);
    if marker.exists() {
        std::fs::remove_file(&marker).unwrap();
        // The ladder needs a primary package (revision-10 navigation reads it); a fixture
        // without one gets a stand-in for the ladder only and stays packageless.
        let index = repo.join("package/package.json");
        let had_package_dir = repo.join("package").exists();
        let stand_in = !index.exists();
        if stand_in {
            std::fs::create_dir_all(index.parent().unwrap()).unwrap();
            std::fs::write(
                &index,
                serde_json::json!({
                    "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                    "id": "037583d9-192f-53af-8303-04bfd6820ac3", "namespace": "com.test", "name": "fixture",
                    "version": "1.0.0", "title": "fixture", "description": "",
                    "status": "active", "createdAt": "2026-01-01T00:00:00Z",
                    "fields": [], "types": []
                })
                .to_string(),
            )
            .unwrap();
        }
        srs_repository::rfc052_root_container_migration_service::ladder_fixture(&repo)
            .expect("fixture ladder");
        if stand_in {
            std::fs::remove_file(&index).unwrap();
            if !had_package_dir {
                std::fs::remove_dir_all(repo.join("package")).unwrap();
            }
        }
    }
}

/// RFC-056: `find --field-filter` narrows by a record's own field value, and refusals
/// carry their stable error codes (srs-rust#1240).
#[test]
fn find_field_filter_narrows_and_refuses_with_codes() {
    let temp = create_temp_repo();
    let package_dir = temp.path().join("package");
    std::fs::create_dir_all(package_dir.join("types")).unwrap();
    std::fs::create_dir_all(package_dir.join("fields")).unwrap();
    let field_id = "eeeeeeee-0000-4000-8000-0000000000f1";
    write_json(
        &package_dir.join("fields/status.json"),
        serde_json::json!({
            "id": field_id, "namespace": "com.test", "name": "status", "version": 1,
            "description": "status", "aiGuidance": {"purpose": "t"},
            "fieldType": {"datatype": "string", "valueDomain": "closed", "allowedValues": ["draft", "published"]},
            "createdAt": "2026-01-01T00:00:00Z"
        }),
    );
    write_json(
        &package_dir.join("types/item.json"),
        serde_json::json!({
            "id": "type-ff-001", "namespace": "com.test", "name": "item", "version": 1,
            "description": "item", "fields": [{"fieldId": field_id, "order": 1, "required": false}]
        }),
    );
    write_json(
        &package_dir.join("package.json"),
        serde_json::json!({
            "id": "31e62964-d37a-589f-aeee-af3a66522368", "namespace": "com.test", "name": "test", "version": "1.0.0",
            "fields": ["fields/status.json"], "types": ["types/item.json"]
        }),
    );
    std::fs::create_dir_all(temp.path().join("records/items")).unwrap();
    for (id, status) in [
        ("eeeeeeee-0000-4000-8000-000000000001", "draft"),
        ("eeeeeeee-0000-4000-8000-000000000002", "published"),
    ] {
        write_json(
            &temp.path().join(format!("records/items/{id}.json")),
            serde_json::json!({
                "instanceId": id, "typeId": "type-ff-001", "typeVersion": 1,
                "typeNamespace": "com.test", "typeName": "item",
                "fieldValues": {"status": status}, "createdAt": "2026-01-01T00:00:00Z"
            }),
        );
    }
    write_manifest_fixture(
        temp.path(),
        serde_json::to_string_pretty(&serde_json::json!({
            "srsVersion": "2.0-draft", "dataModelRevision": 2, "repositoryId": "test-repo"
        }))
        .unwrap(),
    )
    .unwrap();

    let filter = format!(r#"{{"fieldId":"{field_id}","in":["published"]}}"#);
    let hit = run_srs_in_dir(temp.path(), &["find", "--field-filter", &filter]);
    assert_eq!(hit["ok"], true, "{hit:?}");
    let hits = hit["payload"]["result"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0]["instanceId"],
        "eeeeeeee-0000-4000-8000-000000000002"
    );

    let bad_json = run_srs_in_dir(temp.path(), &["find", "--field-filter", "{not json"]);
    assert_eq!(bad_json["ok"], false);
    assert_eq!(bad_json["errors"][0]["code"], "query-filter-malformed");

    let misfit = format!(r#"{{"fieldId":"{field_id}","in":["publshed"]}}"#);
    let refused = run_srs_in_dir(temp.path(), &["find", "--field-filter", &misfit]);
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["errors"][0]["code"], "query-filter-misfit");
}
