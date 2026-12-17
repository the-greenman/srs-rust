//! Full MCP surface through the raw JSON-RPC dispatcher over a real store:
//! the same path the browser session drives (no rmcp, no transport).

use serde_json::{json, Value};
use srs_core::types::blueprint::{Blueprint, TypeRef};
use srs_mcp_core::{McpDispatcher, SrsMcpApplication, MCP_PROTOCOL_VERSION};
use srs_repository::blueprint_service::create_blueprint;
use srs_repository::repository_lifecycle::{
    create_repository, InitializeRepositoryInput, PrimaryPackageMetadata, RepositoryMetadata,
};
use srs_repository::store::{FileStore, RepositoryStore};

const REPO_ID: &str = "00000000-0000-4000-8000-00000051ed0a";

fn setup() -> (
    tempfile::TempDir,
    McpDispatcher<SrsMcpApplication<FileStore>>,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    create_repository(
        &store,
        &InitializeRepositoryInput {
            repository: RepositoryMetadata {
                repository_id: REPO_ID.into(),
                namespace: "com.example.surface".into(),
                srs_version: "2.0".into(),
                title: Some("Surface fixture".into()),
                description: None,
            },
            primary_package: PrimaryPackageMetadata {
                id: "a7c8f92b-d119-5b1d-b7c0-c09033941a93".into(),
                namespace: "com.example.surface".into(),
                name: "fixture".into(),
                version: "1.0.0".into(),
            },
        },
    )
    .unwrap();
    let mut dispatcher = McpDispatcher::new(SrsMcpApplication::open(store).unwrap());
    let init = rpc(
        &mut dispatcher,
        "initialize",
        json!({ "protocolVersion": MCP_PROTOCOL_VERSION }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "srs-mcp");
    (dir, dispatcher)
}

fn rpc(d: &mut McpDispatcher<SrsMcpApplication<FileStore>>, method: &str, params: Value) -> Value {
    d.dispatch(json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
        .unwrap()
}

fn tool(d: &mut McpDispatcher<SrsMcpApplication<FileStore>>, name: &str, args: Value) -> Value {
    rpc(d, "tools/call", json!({ "name": name, "arguments": args }))
}

#[test]
fn application_reads_repository_id_from_manifest() {
    let (_dir, d) = setup();
    assert_eq!(d.application().repository_id(), REPO_ID);
}

#[test]
fn tool_catalogue_has_all_forty_seven_tools_and_core_owns_the_schemas() {
    let (_dir, mut d) = setup();
    let listed = rpc(&mut d, "tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 47);
    assert!(tools
        .iter()
        .all(|t| t["description"].is_string() && t["inputSchema"]["type"] == "object"));
}

#[test]
fn repo_doctor_reports_without_fixing_and_is_in_the_read_profile() {
    use srs_mcp_core::tools::ToolProfile;
    let (_dir, mut d) = setup();
    let r = tool(&mut d, "repo_doctor", json!({}));
    assert_eq!(r["result"]["isError"], false, "{r}");
    let report = &r["result"]["structuredContent"];
    assert_eq!(report["fixApplied"], false, "{r}");
    assert_eq!(report["findings"].as_array().unwrap().len(), 0, "{r}");
    // No `fix` argument exists: the tool cannot be asked to write.
    let refused = tool(&mut d, "repo_doctor", json!({ "fix": true }));
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    d.application_mut().set_tool_profile(ToolProfile::Read);
    let r = tool(&mut d, "repo_doctor", json!({}));
    assert_eq!(r["result"]["isError"], false, "{r}");
}

#[test]
fn tool_profile_filters_the_catalogue_and_refuses_the_rest() {
    use srs_mcp_core::tools::ToolProfile;
    let (_dir, mut d) = setup();
    d.application_mut().set_tool_profile(ToolProfile::Context);
    let listed = rpc(&mut d, "tools/list", json!({}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 13);
    assert!(names.contains(&"repo_validate"));
    assert!(names.contains(&"find") && names.contains(&"read") && names.contains(&"note_create"));
    assert!(!names.contains(&"container_copy"));
    assert!(!names.contains(&"attachment_add") && !names.contains(&"attachment_link"));
    // Advertised tools still work, including `read` (routed outside call_tool).
    let found = tool(&mut d, "find", json!({ "limit": 0 }));
    assert_eq!(found["result"]["isError"], false);
    let read = tool(
        &mut d,
        "read",
        json!({ "uri": format!("srs://{REPO_ID}/map") }),
    );
    assert_eq!(read["result"]["isError"], false, "{read}");
    // A tool outside the profile is refused like an unknown tool, and writes nothing.
    let refused = tool(&mut d, "container_copy", json!({}));
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    assert!(refused["error"]["message"]
        .as_str()
        .unwrap()
        .contains("'context' tool profile"));
    // Read profile: no write tool is callable.
    d.application_mut().set_tool_profile(ToolProfile::Read);
    let refused = tool(&mut d, "note_create", json!({ "sections": [] }));
    assert_eq!(refused["error"]["code"], -32602);
    let refused = tool(
        &mut d,
        "attachment_add",
        json!({ "fileName": "a", "content": "x" }),
    );
    assert_eq!(refused["error"]["code"], -32602);
}

#[test]
fn package_dependency_tools_use_the_core_service() {
    let (_dir, mut d) = setup();
    // The core package is always installed (RFC-044 Change D item 4).
    let core = "3a000001-0000-4000-a000-000000000001";
    let set = tool(
        &mut d,
        "package_dependency_set",
        json!({ "packageId": core, "version": "1.0.0" }),
    );
    let r = &set["result"]["structuredContent"];
    assert_eq!(r["action"], "added", "{set}");
    assert_eq!(r["dependencies"][0]["namespace"], "com.semanticops.core");
    assert_eq!(r["dependencies"][0]["satisfied"], true);
    // Labels are never guessed: an uninstalled id is a tool error.
    let refused = tool(
        &mut d,
        "package_dependency_set",
        json!({ "packageId": "e0000007-0000-4000-a000-000000000007", "version": "1.0.0" }),
    );
    assert_eq!(refused["result"]["isError"], true);
    let listed = tool(&mut d, "package_dependency_list", json!({}));
    assert_eq!(
        listed["result"]["structuredContent"]["dependencies"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let removed = tool(
        &mut d,
        "package_dependency_remove",
        json!({ "packageId": core }),
    );
    assert_eq!(removed["result"]["structuredContent"]["action"], "removed");
}

/// `package_upgrade` calls the core service: a dry-run plan writes nothing, the real run applies it.
#[test]
fn package_upgrade_tool_uses_the_core_service() {
    let (dir, mut d) = setup();
    let bundle = |version: &str, fields: Value| {
        json!({
            "schemaVersion": "2.0-draft", "packageId": "9a1b0c2d-2222-4aaa-8bbb-000000000009",
            "packageNamespace": "com.example.up", "packageName": "up", "packageVersion": version,
            "dataModelRevision": 9, "publishedAt": "2026-10-03T00:00:00Z", "mode": "bundled",
            "fields": fields, "types": [], "relationTypes": [], "views": [],
            "dependencyRefs": [], "packageDependencies": []
        })
        .to_string()
    };
    let field = |id: &str, name: &str| {
        json!({"id": id, "namespace": "com.example.up", "name": name, "version": 1,
            "description": "d.", "fieldType": {"datatype": "string"},
            "aiGuidance": {"purpose": "p."}, "createdAt": "2026-01-01T00:00:00Z"})
    };
    let (f1, f2) = (
        "9a1b0c2d-0001-4aaa-8bbb-0000000000a1",
        "9a1b0c2d-0001-4aaa-8bbb-0000000000a2",
    );
    let old = bundle("1.0.0", json!([field(f1, "one")]));
    let needs = json!([{"packageId": "e0000007-0000-4000-a000-000000000007",
        "namespace": "com.example.other", "name": "other", "version": "1.0.0"}]);
    let new = bundle("1.1.0", json!([field(f1, "one"), field(f2, "two")]));

    // Not installed: a tool error, nothing written.
    let refused = tool(&mut d, "package_upgrade", json!({ "bundle": new }));
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(
        refused["result"]["structuredContent"]["code"], "invalid-repository-initialization",
        "{refused}"
    );

    srs_repository::package_install_service::install_package_bundle_bytes(
        &FileStore::new(dir.path()),
        old.as_bytes(),
        Default::default(),
    )
    .unwrap();
    let dry = tool(
        &mut d,
        "package_upgrade",
        json!({ "bundle": new, "dryRun": true }),
    );
    let r = &dry["result"]["structuredContent"];
    assert_eq!(r["dryRun"], true, "{dry}");
    assert_eq!(r["added"][0]["name"], "two");
    assert_eq!(r["previousVersion"], "1.0.0");
    // dependencyWarnings items are flat (the one shape every adapter emits).
    let mut with_dep: Value = serde_json::from_str(&new).unwrap();
    with_dep["packageDependencies"] = needs;
    let warned = tool(
        &mut d,
        "package_upgrade",
        json!({ "bundle": with_dep.to_string(), "dryRun": true }),
    );
    let w = &warned["result"]["structuredContent"]["dependencyWarnings"][0];
    assert_eq!(w["reason"], "missing", "{warned}");
    for k in [
        "packageId",
        "namespace",
        "name",
        "version",
        "satisfied",
        "candidateVersions",
        "mismatchedLabels",
    ] {
        assert!(w.get(k).is_some(), "{k} in {w}");
    }
    assert!(w.get("entry").is_none());
    let real = tool(&mut d, "package_upgrade", json!({ "bundle": new }));
    let r = &real["result"]["structuredContent"];
    assert_eq!(r["dryRun"], false, "{real}");
    assert_eq!(r["added"][0]["name"], "two");
    assert_eq!(r["upgraded"], true);
    let again = tool(&mut d, "package_upgrade", json!({ "bundle": new }));
    assert_eq!(
        again["result"]["structuredContent"]["added"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn validated_write_then_read_resource_and_find() {
    let (_dir, mut d) = setup();
    let created = tool(
        &mut d,
        "note_create",
        json!({ "title": "Browser note", "sections": [{ "name": "body", "content": "hello" }] }),
    );
    assert_eq!(created["result"]["isError"], false, "{created}");
    let id = created["result"]["structuredContent"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    let map = rpc(
        &mut d,
        "resources/read",
        json!({ "uri": format!("srs://{REPO_ID}/map") }),
    );
    let content = &map["result"]["contents"][0];
    assert_eq!(content["mimeType"], "application/json");
    assert!(serde_json::from_str::<Value>(content["text"].as_str().unwrap()).is_ok());

    let tree = rpc(
        &mut d,
        "resources/read",
        json!({ "uri": format!("srs://{REPO_ID}/tree/{id}") }),
    );
    assert!(tree["result"]["contents"][0]["text"].is_string(), "{tree}");

    let validate = tool(&mut d, "repo_validate", json!({}));
    assert_eq!(validate["result"]["isError"], false);
}

#[test]
fn changes_reports_unsaved_writes_until_the_host_marks_saved() {
    let (_dir, mut d) = setup();
    let store = d.application().store().clone();
    let status = |d: &mut McpDispatcher<SrsMcpApplication<FileStore>>| {
        let r = tool(d, "changes", json!({}));
        assert_eq!(r["result"]["isError"], false, "{r}");
        r["result"]["structuredContent"].clone()
    };
    // No save point yet: the host saves nothing for an agent to wait on.
    assert_eq!(status(&mut d)["tracked"], false);

    srs_repository::changes_service::mark_saved(&store, Some("t0".into())).unwrap();
    assert_eq!(status(&mut d)["unsaved"], false);

    let created = tool(
        &mut d,
        "note_create",
        json!({ "title": "Agent note", "sections": [{ "name": "body", "content": "hello" }] }),
    );
    let id = created["result"]["structuredContent"]["instanceId"].clone();
    let s = status(&mut d);
    assert_eq!(s["unsaved"], true);
    assert_eq!(s["savedAt"], "t0");
    assert_eq!(s["instances"][0]["instanceId"], id);
    assert_eq!(s["instances"][0]["change"], "created");
    assert_eq!(s["instances"][0]["title"], "Agent note");

    srs_repository::changes_service::mark_saved(&store, None).unwrap();
    let s = status(&mut d);
    assert_eq!(s["unsaved"], false);
    assert_eq!(s["instances"].as_array().unwrap().len(), 0);

    // A cursor needs a session actor; the error is a tool result.
    let r = tool(&mut d, "changes", json!({ "since": "cursor" }));
    assert_eq!(r["result"]["isError"], true, "{r}");
    let r = tool(&mut d, "changes", json!({ "since": "yesterday" }));
    assert!(r["error"].is_object(), "{r}");
}

#[test]
fn service_rejection_is_a_tool_result_not_a_protocol_error() {
    let (_dir, mut d) = setup();
    let rejected = tool(
        &mut d,
        "record_create",
        json!({ "type": "no.such/type", "fieldValues": {} }),
    );
    assert!(rejected.get("error").is_none(), "{rejected}");
    assert_eq!(rejected["result"]["isError"], true);

    assert_eq!(
        tool(&mut d, "no_such_tool", json!({}))["error"]["code"],
        -32602
    );
    assert_eq!(
        tool(&mut d, "find", json!({ "bogus": 1 }))["error"]["code"],
        -32602,
        "unknown argument keys are invalid params"
    );
    assert_eq!(
        rpc(&mut d, "bogus/method", json!({}))["error"]["code"],
        -32601
    );
}

#[test]
fn resource_read_errors_preserve_mcp_codes() {
    let (_dir, mut d) = setup();
    let missing = rpc(
        &mut d,
        "resources/read",
        json!({ "uri": format!("srs://{REPO_ID}/record/missing") }),
    );
    assert_eq!(missing["error"]["code"], -32002);
    let foreign = rpc(
        &mut d,
        "resources/read",
        json!({ "uri": "srs://other/map" }),
    );
    // RFC-049 [R5]/[R8]: a repository outside the boundary is `not-in-boundary`.
    assert_eq!(foreign["error"]["data"]["code"], "not-in-boundary");
    let own_upper = rpc(
        &mut d,
        "resources/read",
        json!({ "uri": format!("srs://{}/map", REPO_ID.to_uppercase()) }),
    );
    assert!(
        own_upper.get("error").is_none(),
        "ids compare without regard to case"
    );
    assert_eq!(
        rpc(&mut d, "resources/read", json!({}))["error"]["code"],
        -32602
    );
}

#[test]
fn attachment_resource_reads_text_notes_binary_and_misses_cleanly() {
    let (dir, mut d) = setup();
    let read = |d: &mut McpDispatcher<SrsMcpApplication<FileStore>>, id: &str| {
        rpc(
            d,
            "resources/read",
            json!({ "uri": format!("srs://{REPO_ID}/attachment/{id}") }),
        )
    };
    let add = |d: &mut McpDispatcher<SrsMcpApplication<FileStore>>, args: Value| {
        let r = tool(d, "attachment_add", args);
        assert_eq!(r["result"]["isError"], false, "{r}");
        r["result"]["structuredContent"]["documentId"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let text = add(
        &mut d,
        json!({ "fileName": "call.txt", "content": "Funding call\nline two" }),
    );
    let r = read(&mut d, &text);
    assert_eq!(r["result"]["contents"][0]["mimeType"], "text/plain", "{r}");
    assert_eq!(r["result"]["contents"][0]["text"], "Funding call\nline two");
    assert_eq!(
        r["result"]["contents"][0]["_meta"]["documentId"],
        text.as_str()
    );
    assert_eq!(
        r["result"]["contents"][0]["_meta"]["contentPath"],
        "call.txt"
    );
    // The `read` tool (clients without resources) gives the same text.
    let via = tool(
        &mut d,
        "read",
        json!({ "uri": format!("srs://{REPO_ID}/attachment/{text}") }),
    );
    assert_eq!(
        via["result"]["content"][0]["text"], "Funding call\nline two",
        "{via}"
    );

    // 0xFF 0xFE is not UTF-8: a JSON note, never the bytes.
    let bin = add(
        &mut d,
        json!({ "fileName": "b.bin", "contentBase64": "//4=" }),
    );
    let r = read(&mut d, &bin);
    assert_eq!(
        r["result"]["contents"][0]["mimeType"], "application/json",
        "{r}"
    );
    let note: Value =
        serde_json::from_str(r["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(note["binary"], true);
    assert_eq!(note["size"], 2);
    assert_eq!(note["documentId"], bin.as_str());

    assert_eq!(read(&mut d, "nope")["error"]["code"], -32002);
    // A tombstone (content file gone, sidecar kept) is not found too.
    std::fs::remove_file(dir.path().join("source-documents/call.txt")).unwrap();
    assert_eq!(read(&mut d, &text)["error"]["code"], -32002);

    let templates = rpc(&mut d, "resources/templates/list", json!({}));
    assert!(
        templates["result"]["resourceTemplates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["uriTemplate"] == format!("srs://{REPO_ID}/attachment/{{documentId}}")),
        "{templates}"
    );
}

fn blueprint(name: &str) -> Blueprint {
    Blueprint {
        schema: None,
        id: String::new(),
        namespace: "test.ns".into(),
        name: name.into(),
        version: 1,
        description: format!("{name} description"),
        root_types: vec![TypeRef {
            type_id: "3e689e8f-a5ab-5f9d-aa4f-4fbf5a5967ec".into(),
            type_version: Some(1),
        }],
        structure: vec![],
        required_types: vec![],
        ai_guidance: None,
        tags: None,
        created_at: "2026-01-01T00:00:00Z".into(),
        lineage: None,
        provenance: None,
    }
}

#[test]
fn prompts_list_and_get_one_per_blueprint() {
    let (dir, mut d) = setup();
    let created = create_blueprint(&FileStore::new(dir.path()), blueprint("my-bp"), None).unwrap();
    let id = created.blueprint.id;

    let listed = rpc(&mut d, "prompts/list", json!({}));
    let prompts = listed["result"]["prompts"].as_array().unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["name"], id);
    assert!(prompts[0]["description"]
        .as_str()
        .unwrap()
        .contains("test.ns/my-bp"));

    let got = rpc(&mut d, "prompts/get", json!({ "name": id }));
    let message = &got["result"]["messages"][0];
    assert_eq!(message["role"], "user");
    assert_eq!(message["content"]["type"], "text");
    assert!(message["content"]["text"]
        .as_str()
        .unwrap()
        .contains("my-bp"));
}

#[test]
fn prompt_errors_use_invalid_params() {
    let (_dir, mut d) = setup();
    let unknown = rpc(&mut d, "prompts/get", json!({ "name": "no-such-id" }));
    assert_eq!(unknown["error"]["code"], -32602);
    assert!(unknown["error"]["message"]
        .as_str()
        .unwrap()
        .contains("prompt not found"));
    let with_args = rpc(
        &mut d,
        "prompts/get",
        json!({ "name": "x", "arguments": { "foo": "bar" } }),
    );
    assert_eq!(with_args["error"]["code"], -32602);
}

#[test]
fn container_create_accepts_the_complete_field_set_and_rejects_unknown_keys() {
    let (_dir, mut d) = setup();
    let listed = rpc(&mut d, "tools/list", json!({}));
    let schema = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "container_create")
        .unwrap()["inputSchema"]
        .clone();
    for key in [
        "childContainerIds",
        "meta",
        "namespace",
        "name",
        "createdAt",
    ] {
        assert!(schema["properties"][key].is_object(), "schema lacks {key}");
    }

    let child = tool(&mut d, "container_create", json!({ "title": "Child" }));
    let child_id = child["result"]["structuredContent"]["containerId"].clone();
    let parent = tool(
        &mut d,
        "container_create",
        json!({ "title": "Parent", "childContainerIds": [child_id], "meta": { "x": 1 } }),
    );
    assert_eq!(parent["result"]["isError"], false, "{parent}");
    let c = &parent["result"]["structuredContent"];
    assert_eq!(c["childContainerIds"], json!([child_id]));
    assert_eq!(c["meta"], json!({ "x": 1 }));

    assert_eq!(
        tool(
            &mut d,
            "container_create",
            json!({ "title": "x", "bogus": 1 })
        )["error"]["code"],
        -32602
    );
}

#[test]
fn container_update_is_a_partial_patch_that_keeps_omitted_fields() {
    let (_dir, mut d) = setup();
    let c = tool(
        &mut d,
        "container_create",
        json!({ "title": "Old", "description": "keep me" }),
    );
    let id = c["result"]["structuredContent"]["containerId"].clone();
    let u = tool(
        &mut d,
        "container_update",
        json!({ "containerId": id, "patch": { "title": "New" } }),
    );
    assert_eq!(u["result"]["isError"], false, "{u}");
    let got = &u["result"]["structuredContent"]["container"];
    assert_eq!(got["title"], "New");
    assert_eq!(got["description"], "keep me");
    for bad in [json!({ "bogus": 1 }), json!({ "description": null })] {
        assert_eq!(
            tool(
                &mut d,
                "container_update",
                json!({ "containerId": id, "patch": bad })
            )["error"]["code"],
            -32602
        );
    }
}

#[test]
fn container_update_null_clears_pointers_and_reports_dropped_members() {
    let (_dir, mut d) = setup();
    let n = tool(
        &mut d,
        "note_create",
        json!({ "title": "n", "sections": [{ "name": "body", "content": "b" }] }),
    );
    let nid = n["result"]["structuredContent"]["instanceId"].clone();
    let c = tool(
        &mut d,
        "container_create",
        json!({ "title": "C", "memberInstanceIds": [{ "instanceId": nid }],
                "anchorInstanceId": nid, "identityInstanceId": nid }),
    );
    assert_eq!(c["result"]["isError"], false, "{c}");
    let id = c["result"]["structuredContent"]["containerId"].clone();
    let u = tool(
        &mut d,
        "container_update",
        json!({ "containerId": id, "patch": {
            "identityInstanceId": null, "anchorInstanceId": null, "memberInstanceIds": [] } }),
    );
    assert_eq!(u["result"]["isError"], false, "{u}");
    let r = &u["result"]["structuredContent"];
    assert!(r["container"]["identityInstanceId"].is_null(), "{u}");
    assert!(r["container"]["anchorInstanceId"].is_null(), "{u}");
    assert_eq!(r["diagnostics"].as_array().unwrap().len(), 1, "{u}");
}

// ── Session write guard (srs-rust#1165) ──────────────────────────────────────

mod write_guard {
    use super::*;
    use srs_core::types::field::{AiGuidance, Field, FieldType};
    use srs_core::types::record_type::{FieldAssignment, RecordType};
    use srs_mcp_core::guard::WriteGuard;
    use srs_repository::package_service;

    const NS: &str = "com.example.surface";
    type D = McpDispatcher<SrsMcpApplication<FileStore>>;

    /// A deterministic UUID for a fixture definition (`format: uuid` is asserted, srs-rust#1536).
    fn guard_uuid(kind: &str, key: &str) -> String {
        let h = format!("{kind}:{key}")
            .bytes()
            .fold(0xcbf29ce484222325u64, |a, b| (a ^ b as u64).wrapping_mul(0x100000001b3));
        format!("00000000-0000-4000-8000-{:012x}", h & 0xffff_ffff_ffff)
    }

    fn field(name: &str) -> Field {
        Field {
            schema: None,
            id: guard_uuid("field", name),
            namespace: NS.into(),
            name: name.into(),
            version: 1,
            field_type: FieldType::string(),
            description: String::new(),
            instructions: None,
            ai_guidance: Some(AiGuidance {
                purpose: "test".into(),
                ..Default::default()
            }),
            editor_hint: None,
            tags: None,
            lineage: None,
            provenance: None,
            created_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    fn paragraph_type(fields: &[&str]) -> RecordType {
        RecordType {
            schema: None,
            ai_guidance: None,
            tags: None,
            id: guard_uuid("type", &fields.len().to_string()),
            namespace: NS.into(),
            name: format!("para{}", fields.len()),
            version: 1,
            description: String::new(),
            fields: fields
                .iter()
                .enumerate()
                .map(|(i, f)| FieldAssignment {
                    field_id: guard_uuid("field", f),
                    order: i as u32,
                    required: false,
                    display_label: None,
                    description: None,
                })
                .collect(),
            extends_type_id: None,
            extends_type_version: None,
            field_order: None,
            field_assignment_overrides: None,
            identity_field_id: None,
            lifecycle: None,
            lifecycle_ref: None,
            validation_rules: None,
            created_at: "2026-01-01T00:00:00Z".into(),
            lineage: None,
            provenance: None,
        }
    }

    fn guarded() -> (tempfile::TempDir, D) {
        let (dir, d) = setup();
        let s = d.application().store();
        package_service::create_field(s, field("body")).unwrap();
        package_service::create_field(s, field("paragraph_title")).unwrap();
        package_service::create_type(s, paragraph_type(&["body", "paragraph_title"])).unwrap();
        // Same Fields minus the fill-only one: effectively locked.
        package_service::create_type(s, paragraph_type(&["body"])).unwrap();
        (dir, d)
    }

    fn create(d: &mut D, ty: &str, fv: Value, container: Option<&str>) -> String {
        let r = tool(
            d,
            "record_create",
            json!({ "type": ty, "fieldValues": fv, "containerId": container }),
        );
        assert_eq!(r["result"]["isError"], false, "{r}");
        r["result"]["structuredContent"]["instanceId"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn guard(d: &mut D, g: Value) {
        let g: WriteGuard = serde_json::from_value(g).unwrap();
        d.application_mut().set_write_guard(Some(g));
    }

    fn epoch(d: &D) -> u64 {
        d.application().store().write_epoch()
    }

    /// The call is a tool error naming the guard and the epoch did not move.
    fn assert_rejected(d: &mut D, name: &str, args: Value) {
        let before = epoch(d);
        let r = tool(d, name, args);
        assert!(
            r.get("error").is_none(),
            "must not be a protocol error: {r}"
        );
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert_eq!(
            r["result"]["structuredContent"]["code"], "write-guard-rejected",
            "{r}"
        );
        assert_eq!(epoch(d), before, "rejection must not advance write_epoch");
    }

    fn assert_ok(d: &mut D, name: &str, args: Value) {
        let r = tool(d, name, args);
        assert_eq!(r["result"]["isError"], false, "{r}");
    }

    #[test]
    fn attachment_add_rejected_by_policy_writes_nothing() {
        let (dir, mut d) = guarded();
        // Install the base repo_settings policy shape through the same service writes.
        let s = d.application().store();
        let mut f = field("max_per_file_bytes");
        f.namespace = "com.semanticops.base".into();
        f.field_type = srs_core::types::field::FieldType::number();
        package_service::create_field(s, f).unwrap();
        let mut t = paragraph_type(&["max_per_file_bytes"]);
        t.id = guard_uuid("type", "policy");
        t.namespace = "com.semanticops.base".into();
        t.name = "repo_settings".into();
        t.fields[0].field_id = guard_uuid("field", "max_per_file_bytes");
        package_service::create_type(s, t).unwrap();
        create(
            &mut d,
            "com.semanticops.base/repo_settings",
            json!({ "max_per_file_bytes": 3 }),
            None,
        );
        let r = tool(
            &mut d,
            "attachment_add",
            json!({ "fileName": "big.txt", "content": "hello" }),
        );
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert!(r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("max_per_file_bytes"));
        assert!(!dir.path().join("source-documents/big.txt").exists());
        assert_ok(
            &mut d,
            "attachment_add",
            json!({ "fileName": "ok.txt", "content": "hi" }),
        );
    }

    #[test]
    fn attachment_add_refuses_unsafe_svg_with_code_and_writes_nothing() {
        let (dir, mut d) = guarded();
        let r = tool(
            &mut d,
            "attachment_add",
            json!({
                "fileName": "x.svg",
                "content": "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>"
            }),
        );
        assert_eq!(r["result"]["isError"], true, "{r}");
        let err = &r["result"]["structuredContent"];
        assert_eq!(err["code"], "svg-unsafe", "{r}");
        assert_eq!(err["details"]["rule"], "script-element", "{r}");
        assert!(!dir.path().join("source-documents/x.svg").exists());
    }

    #[test]
    fn attachment_unlink_and_remove_round_trip() {
        let (dir, mut d) = guarded();
        let id = create(
            &mut d,
            "com.example.surface/para1",
            json!({ "body": "t" }),
            None,
        );
        let a = tool(
            &mut d,
            "attachment_add",
            json!({ "fileName": "a.txt", "content": "hello" }),
        );
        let doc = a["result"]["structuredContent"]["documentId"]
            .as_str()
            .unwrap()
            .to_string();
        let link = json!({ "instanceId": id, "documentId": doc });
        let docs = dir.path().join("source-documents");
        assert_ok(&mut d, "attachment_link", link.clone());
        // In use: refused with the stable code, nothing deleted.
        let r = tool(&mut d, "attachment_remove", json!({ "documentId": doc }));
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert_eq!(
            r["result"]["structuredContent"]["code"], "cannot-delete-in-use",
            "{r}"
        );
        assert!(docs.join("a.txt").exists());
        // Unlink keeps the file; a second unlink is a no-op.
        assert_ok(&mut d, "attachment_unlink", link.clone());
        assert!(docs.join("a.txt").exists());
        let again = tool(&mut d, "attachment_unlink", link.clone());
        assert_eq!(again["result"]["isError"], false, "{again}");
        assert_eq!(
            again["result"]["structuredContent"]["alreadyUnlinked"], true,
            "{again}"
        );
        // Update: title changes, documentId stays; a path leaving the directory is refused.
        let u = tool(
            &mut d,
            "attachment_update",
            json!({ "documentId": doc, "title": "Renamed" }),
        );
        assert_eq!(u["result"]["isError"], false, "{u}");
        assert_eq!(u["result"]["structuredContent"]["documentId"], doc, "{u}");
        let bad = tool(
            &mut d,
            "attachment_update",
            json!({ "documentId": doc, "contentPath": "../a.txt" }),
        );
        assert_eq!(bad["result"]["isError"], true, "{bad}");
        assert_eq!(
            bad["result"]["structuredContent"]["code"], "invalid-input",
            "{bad}"
        );
        // Unreferenced: removed, content and sidecar.
        assert_ok(&mut d, "attachment_remove", json!({ "documentId": doc }));
        assert!(!docs.join("a.txt").exists());
        assert!(!docs.join("a.txt.meta.json").exists());
        let gone = tool(&mut d, "attachment_remove", json!({ "documentId": doc }));
        assert_eq!(gone["result"]["isError"], true, "{gone}");
        // Force removes the reference in the same call.
        let b = tool(
            &mut d,
            "attachment_add",
            json!({ "fileName": "b.txt", "content": "x" }),
        );
        let doc_b = b["result"]["structuredContent"]["documentId"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ok(
            &mut d,
            "attachment_link",
            json!({ "instanceId": id, "documentId": doc_b }),
        );
        let f = tool(
            &mut d,
            "attachment_remove",
            json!({ "documentId": doc_b, "force": true }),
        );
        assert_eq!(f["result"]["isError"], false, "{f}");
        assert_eq!(f["result"]["structuredContent"]["refsRemoved"], 1, "{f}");
        assert!(!docs.join("b.txt").exists());
    }

    #[test]
    fn attachment_add_and_link_round_trip_and_guard() {
        let (dir, mut d) = guarded();
        let id = create(
            &mut d,
            "com.example.surface/para1",
            json!({ "body": "t" }),
            None,
        );
        // Text and base64 store identical bytes.
        let a = tool(
            &mut d,
            "attachment_add",
            json!({ "fileName": "a.txt", "content": "hello", "title": "A" }),
        );
        assert_eq!(a["result"]["isError"], false, "{a}");
        let b = tool(
            &mut d,
            "attachment_add",
            json!({ "fileName": "b.txt", "contentBase64": "aGVsbG8=" }),
        );
        assert_eq!(b["result"]["isError"], false, "{b}");
        let docs = dir.path().join("source-documents");
        assert_eq!(std::fs::read(docs.join("a.txt")).unwrap(), b"hello");
        assert_eq!(std::fs::read(docs.join("b.txt")).unwrap(), b"hello");
        // Exactly one content source; bad base64 is an invalid-params protocol error.
        for bad in [
            json!({ "fileName": "c.txt" }),
            json!({ "fileName": "c.txt", "content": "x", "contentBase64": "eA==" }),
            json!({ "fileName": "c.txt", "contentBase64": "!!" }),
        ] {
            assert!(tool(&mut d, "attachment_add", bad).get("error").is_some());
        }
        assert!(!docs.join("c.txt").exists());
        // Link, then a duplicate is a no-op and an unknown document is a tool error.
        let doc = a["result"]["structuredContent"]["documentId"]
            .as_str()
            .unwrap();
        let link = json!({ "instanceId": id, "documentId": doc });
        assert_ok(&mut d, "attachment_link", link.clone());
        let dup = tool(&mut d, "attachment_link", link.clone());
        assert_eq!(dup["result"]["isError"], false, "{dup}");
        assert_eq!(dup["result"]["structuredContent"]["alreadyLinked"], true);
        let unknown = tool(
            &mut d,
            "attachment_link",
            json!({ "instanceId": id, "documentId": "nope" }),
        );
        assert_eq!(unknown["result"]["isError"], true, "{unknown}");
        // A guarded record rejects linking; adding a document is still allowed.
        guard(&mut d, json!({ "instanceIds": [id] }));
        let other = b["result"]["structuredContent"]["documentId"]
            .as_str()
            .unwrap();
        assert_rejected(
            &mut d,
            "attachment_link",
            json!({ "instanceId": id, "documentId": other }),
        );
        assert_ok(
            &mut d,
            "attachment_add",
            json!({ "fileName": "d.txt", "content": "x" }),
        );
    }

    #[test]
    fn guard_rejection_is_coded() {
        let (_dir, mut d) = guarded();
        let id = create(
            &mut d,
            "com.example.surface/para2",
            json!({ "body": "text" }),
            None,
        );
        guard(&mut d, json!({ "instanceIds": [id] }));
        let r = tool(
            &mut d,
            "record_update",
            json!({ "instanceId": id, "fieldValues": { "body": "x" } }),
        );
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert_eq!(
            r["result"]["structuredContent"]["code"],
            "write-guard-rejected"
        );
        assert_eq!(
            r["result"]["content"][0]["text"],
            r["result"]["structuredContent"]["message"]
        );
    }

    #[test]
    fn fill_only_field_writable_once_other_fields_never() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let id = create(&mut d, ty, json!({ "body": "text" }), None);
        guard(
            &mut d,
            json!({ "instanceIds": [id], "fillOnlyFields": ["paragraph_title"] }),
        );
        let upd = |fv: Value| json!({ "instanceId": id, "fieldValues": fv });
        // Changing text, or dropping it, is rejected.
        assert_rejected(&mut d, "record_update", upd(json!({ "body": "edited" })));
        assert_rejected(
            &mut d,
            "record_update",
            upd(json!({ "paragraph_title": "T" })),
        );
        assert_rejected(
            &mut d,
            "record_update",
            json!({ "instanceId": id, "fieldValues": { "body": "text" }, "tags": ["x"] }),
        );
        // Unchanged body plus a first title is allowed...
        assert_ok(
            &mut d,
            "record_update",
            upd(json!({ "body": "text", "paragraph_title": "Intro" })),
        );
        // ...writing the current value back is not a change...
        assert_ok(
            &mut d,
            "record_update",
            upd(json!({ "body": "text", "paragraph_title": "Intro" })),
        );
        // ...but once set it cannot be changed.
        assert_rejected(
            &mut d,
            "record_update",
            upd(json!({ "body": "text", "paragraph_title": "Other" })),
        );
    }

    /// srs-rust#847: the guard judges a merge-mode update by its merged result.
    #[test]
    fn fill_only_field_writable_by_merge_update() {
        let (_dir, mut d) = guarded();
        let id = create(
            &mut d,
            "com.example.surface/para2",
            json!({ "body": "text" }),
            None,
        );
        guard(
            &mut d,
            json!({ "instanceIds": [id], "fillOnlyFields": ["paragraph_title"] }),
        );
        let merge =
            |fv: Value| json!({ "instanceId": id, "fieldValuesMode": "merge", "fieldValues": fv });
        assert_rejected(&mut d, "record_update", merge(json!({ "body": null })));
        assert_ok(
            &mut d,
            "record_update",
            merge(json!({ "paragraph_title": "Intro" })),
        );
        assert_rejected(
            &mut d,
            "record_update",
            merge(json!({ "paragraph_title": "Other" })),
        );
    }

    #[test]
    fn empty_string_and_null_count_as_unset() {
        let (_dir, mut d) = guarded();
        let id = create(
            &mut d,
            "com.example.surface/para2",
            json!({ "body": "t", "paragraph_title": "" }),
            None,
        );
        guard(
            &mut d,
            json!({ "instanceIds": [id], "fillOnlyFields": ["paragraph_title"] }),
        );
        assert_ok(
            &mut d,
            "record_update",
            json!({ "instanceId": id, "fieldValues": { "body": "t", "paragraph_title": "Filled" } }),
        );
    }

    #[test]
    fn locked_record_and_lifecycle_tools() {
        let (_dir, mut d) = guarded();
        let id = create(
            &mut d,
            "com.example.surface/para1",
            json!({ "body": "t" }),
            None,
        );
        guard(
            &mut d,
            json!({ "instanceIds": [id], "fillOnlyFields": ["paragraph_title"] }),
        );
        // Type has no fill-only field: nothing on it can change.
        assert_rejected(
            &mut d,
            "record_update",
            json!({ "instanceId": id, "fieldValues": { "body": "edited" } }),
        );
        assert_rejected(
            &mut d,
            "record_transition",
            json!({ "instanceId": id, "to": "active" }),
        );
        assert_rejected(
            &mut d,
            "record_successor",
            json!({ "predecessorId": id, "relationType": "supersedes", "fieldValues": { "body": "n" } }),
        );
    }

    #[test]
    fn container_membership_is_resolved_at_write_time_and_container_writes_rejected() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let c = tool(&mut d, "container_create", json!({ "title": "Essay" }));
        let cid = c["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        let early = create(&mut d, ty, json!({ "body": "a" }), Some(&cid));
        guard(
            &mut d,
            json!({ "containerIds": [cid], "fillOnlyFields": ["paragraph_title"] }),
        );
        assert_rejected(
            &mut d,
            "record_update",
            json!({ "instanceId": early, "fieldValues": { "body": "x" } }),
        );
        // Added to the container after the guard was set: still covered.
        let loose = create(&mut d, ty, json!({ "body": "b" }), None);
        let before = epoch(&d);
        // (adding is a container write, so do it directly on the store, as the human UI would)
        srs_repository::container_service::add_member(
            d.application().store(),
            &cid,
            &loose,
            None,
            None,
        )
        .unwrap();
        assert!(epoch(&d) > before);
        assert_rejected(
            &mut d,
            "record_update",
            json!({ "instanceId": loose, "fieldValues": { "body": "x" } }),
        );
        // Container structure writes.
        let other = create(&mut d, ty, json!({ "body": "c" }), None);
        assert_rejected(
            &mut d,
            "container_update",
            json!({ "containerId": cid, "patch": { "title": "x" } }),
        );
        assert_rejected(
            &mut d,
            "container_member_add",
            json!({ "containerId": cid, "instanceId": other }),
        );
        assert_rejected(
            &mut d,
            "container_member_remove",
            json!({ "containerId": cid, "instanceId": early }),
        );
        assert_rejected(
            &mut d,
            "container_member_move",
            json!({ "containerId": cid, "instanceId": early, "position": 0 }),
        );
        assert_rejected(
            &mut d,
            "container_member_repair",
            json!({ "containerId": cid }),
        );
        assert_rejected(
            &mut d,
            "record_create",
            json!({ "type": ty, "fieldValues": {}, "containerId": cid }),
        );
        // A guarded record may join an unguarded container: it is not modified.
        let c2 = tool(&mut d, "container_create", json!({ "title": "Other" }));
        let c2id = c2["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ok(
            &mut d,
            "container_member_add",
            json!({ "containerId": c2id, "instanceId": early }),
        );
    }

    #[test]
    fn relations_and_new_instances_are_allowed_and_clear_lifts_the_guard() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let a = create(&mut d, ty, json!({ "body": "a" }), None);
        let b = create(&mut d, ty, json!({ "body": "b" }), None);
        guard(&mut d, json!({ "instanceIds": [a, b] }));
        assert_ok(
            &mut d,
            "relation_create",
            json!({ "relationType": "refines", "sourceInstanceId": a, "targetInstanceId": b }),
        );
        assert_ok(
            &mut d,
            "record_create",
            json!({ "type": ty, "fieldValues": { "body": "comment" } }),
        );
        assert_ok(
            &mut d,
            "note_create",
            json!({ "title": "feedback", "sections": [{ "name": "body", "content": "hi" }] }),
        );
        assert_rejected(
            &mut d,
            "record_update",
            json!({ "instanceId": a, "fieldValues": { "body": "x" } }),
        );
        d.application_mut().set_write_guard(None);
        assert_ok(
            &mut d,
            "record_update",
            json!({ "instanceId": a, "fieldValues": { "body": "x" } }),
        );
    }

    #[test]
    fn duplicate_respects_the_guard_and_leaves_the_source() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let c = tool(&mut d, "container_create", json!({ "title": "Essay" }));
        let cid = c["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        let p = create(&mut d, ty, json!({ "body": "a" }), Some(&cid));
        let c2 = tool(&mut d, "container_create", json!({ "title": "Other" }));
        let cid2 = c2["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        guard(&mut d, json!({ "containerIds": [cid] }));
        // Adding the copy to the guarded container is rejected; to the unguarded one it is not.
        assert_rejected(
            &mut d,
            "record_duplicate",
            json!({ "instanceId": p, "targetContainerId": cid }),
        );
        assert_ok(
            &mut d,
            "record_duplicate",
            json!({ "instanceId": p, "targetContainerId": cid2 }),
        );
        let m2 = srs_repository::container_service::list_members(d.application().store(), &cid2)
            .unwrap();
        assert_eq!(m2.len(), 1);
        assert_ne!(m2[0], p);
        let m1 =
            srs_repository::container_service::list_members(d.application().store(), &cid).unwrap();
        assert_eq!(m1, vec![p.clone()], "the source keeps its place");
        let s = d.application_mut().take_write_summary().unwrap();
        assert_eq!(s.tool, "record_duplicate");
    }

    #[test]
    fn fork_and_copy_respect_the_guard() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let c = tool(&mut d, "container_create", json!({ "title": "Essay" }));
        let cid = c["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        let p = create(&mut d, ty, json!({ "body": "a" }), Some(&cid));
        // A second, unguarded container shares the paragraph.
        let c2 = tool(&mut d, "container_create", json!({ "title": "Other" }));
        let cid2 = c2["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        srs_repository::container_service::add_member(
            d.application().store(),
            &cid2,
            &p,
            None,
            None,
        )
        .unwrap();
        guard(&mut d, json!({ "containerIds": [cid] }));
        // Fork inside the guarded container: rejected. Inside the unguarded one: allowed.
        assert_rejected(
            &mut d,
            "record_fork",
            json!({ "containerId": cid, "instanceId": p }),
        );
        // (p is a member of the guarded container, so even the unguarded container's fork
        // creates only a NEW record; the original is untouched.)
        assert_ok(
            &mut d,
            "record_fork",
            json!({ "containerId": cid2, "instanceId": p }),
        );
        let m2 = srs_repository::container_service::list_members(d.application().store(), &cid2)
            .unwrap();
        assert_ne!(m2, vec![p.clone()]);
        let m1 =
            srs_repository::container_service::list_members(d.application().store(), &cid).unwrap();
        assert_eq!(m1, vec![p.clone()]);
        // Copy of a guarded source is allowed; copy onto a guarded id is rejected.
        let r = tool(
            &mut d,
            "container_copy",
            json!({ "sourceContainerId": cid }),
        );
        assert_eq!(r["result"]["isError"], false, "{r}");
        assert_rejected(
            &mut d,
            "container_copy",
            json!({ "sourceContainerId": cid, "containerId": cid }),
        );
    }

    /// #1246: a guarded session retracts only relations it created; unguarded is unrestricted.
    #[test]
    fn relation_delete_is_own_only_when_guarded() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let a = create(&mut d, ty, json!({ "body": "a" }), None);
        let b = create(&mut d, ty, json!({ "body": "b" }), None);
        // One distinct edge per relation: an existing edge is returned, not rewritten (#1680).
        let c = create(&mut d, ty, json!({ "body": "c" }), None);
        let e = create(&mut d, ty, json!({ "body": "e" }), None);
        let rel = |d: &mut D, target: &String| -> String {
            let r = tool(
                d,
                "relation_create",
                json!({ "relationType": "refines", "sourceInstanceId": a, "targetInstanceId": target, "createdAt": "2026-10-04T00:00:00Z" }),
            );
            assert_eq!(r["result"]["isError"], false, "{r}");
            r["result"]["structuredContent"]["relationId"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let actor = |d: &D, id: &str| {
            d.application()
                .set_session_actor(Some(json!({ "kind": "ai", "id": id })))
        };
        let bare = rel(&mut d, &b); // no session actor: no createdBy
                                    // createdAt is stamped when the caller omits it (#1246).
        let r = tool(
            &mut d,
            "relation_create",
            json!({ "relationType": "refines", "sourceInstanceId": b, "targetInstanceId": a }),
        );
        assert!(
            r["result"]["structuredContent"]["createdAt"].is_string(),
            "{r}"
        );
        let stamped = r["result"]["structuredContent"]["relationId"]
            .as_str()
            .unwrap()
            .to_string();
        actor(&d, "agent-1");
        let mine = rel(&mut d, &c);
        actor(&d, "agent-2");
        let theirs = rel(&mut d, &e);
        actor(&d, "agent-1");
        guard(&mut d, json!({ "instanceIds": [a] }));

        // The context read carries provenance.
        let ctx = srs_repository::context_query_service::get_record_context(
            d.application().store(),
            srs_repository::context_query_service::RecordContextQuery {
                record_id: a.clone(),
                container_id: None,
                exclude_relation_categories: vec![],
                projection: Default::default(),
            },
        )
        .unwrap();
        let by = |id: &str| {
            let r = ctx
                .relations
                .iter()
                .find(|r| r.relation.relation_id == id)
                .unwrap();
            (
                r.created_at.is_some(),
                r.created_by.as_ref().map(|c| c.id.clone()),
            )
        };
        assert_eq!(by(&mine), (true, Some("agent-1".into())));
        assert_eq!(by(&theirs).1, Some("agent-2".into()));
        assert_eq!(by(&bare).1, None);
        assert!(by(&stamped).0);

        assert_rejected(&mut d, "relation_delete", json!({ "relationId": theirs }));
        assert_rejected(&mut d, "relation_delete", json!({ "relationId": bare }));
        d.application_mut().take_write_summary();
        assert_ok(&mut d, "relation_delete", json!({ "relationId": mine }));
        let s = d.application_mut().take_write_summary().unwrap();
        assert_eq!(s.tool, "relation_delete");
        let e = &s.changed[0];
        assert_eq!(e.id, mine);
        assert_eq!(e.kind, srs_repository::ChangeKind::Deleted);
        assert_eq!(e.source_instance_id.as_deref(), Some(a.as_str()));
        assert_eq!(e.target_instance_id.as_deref(), Some(c.as_str()));

        d.application_mut().set_write_guard(None);
        assert_ok(&mut d, "relation_delete", json!({ "relationId": theirs }));
        assert_ok(&mut d, "relation_delete", json!({ "relationId": bare }));
    }

    /// ADR-049: the summary lists every entity record_create / record_fork /
    /// container_copy wrote, and matches write_epoch movement.
    #[test]
    fn write_summary_covers_create_fork_and_copy() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let c = tool(&mut d, "container_create", json!({ "title": "Essay" }));
        let cid = c["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        d.application_mut().take_write_summary();
        let p = create(&mut d, ty, json!({ "body": "a" }), Some(&cid));
        let s = d.application_mut().take_write_summary().unwrap();
        assert_eq!(s.tool, "record_create");
        let has = |s: &srs_mcp_core::WriteSummary, t: &str, id: &str, k: &str| {
            let v = serde_json::to_value(&s.changed).unwrap();
            v.as_array()
                .unwrap()
                .iter()
                .any(|c| c["target"] == t && c["kind"] == k && (id.is_empty() || c["id"] == id))
        };
        assert!(has(&s, "instance", &p, "created"), "{s:?}");
        assert!(has(&s, "container", &cid, "updated"), "{s:?}");

        let before = epoch(&d);
        assert_ok(
            &mut d,
            "record_fork",
            json!({ "containerId": cid, "instanceId": p }),
        );
        assert!(epoch(&d) > before);
        let s = d.application_mut().take_write_summary().unwrap();
        assert_eq!(s.tool, "record_fork");
        assert!(has(&s, "instance", "", "created"), "{s:?}");

        assert_ok(
            &mut d,
            "container_copy",
            json!({ "sourceContainerId": cid }),
        );
        let s = d.application_mut().take_write_summary().unwrap();
        assert_eq!(s.tool, "container_copy");
        // an anchor-less copy creates the container only (members are shared); see write_summary_covers_anchored_container_copy
        assert!(has(&s, "container", "", "created"), "{s:?}");
        assert!(!has(&s, "instance", "", "created"), "{s:?}");

        // a rejected write leaves no summary
        guard(&mut d, json!({ "containerIds": [cid] }));
        assert_rejected(
            &mut d,
            "record_fork",
            json!({ "containerId": cid, "instanceId": p }),
        );
        assert!(d.application_mut().take_write_summary().is_none());
    }

    /// ADR-049 / #1136: copying a container WITH an anchor forks the anchor
    /// (new record + derived-from relation); the summary must report both.
    #[test]
    fn write_summary_covers_anchored_container_copy() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let anchor = create(&mut d, ty, json!({ "body": "a" }), None);
        let c = tool(
            &mut d,
            "container_create",
            json!({ "title": "Essay", "anchorInstanceId": anchor,
                    "memberInstanceIds": [{ "instanceId": anchor }] }),
        );
        assert_eq!(c["result"]["isError"], false, "{c}");
        let cid = c["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        d.application_mut().take_write_summary();
        let r = tool(
            &mut d,
            "container_copy",
            json!({ "sourceContainerId": cid }),
        );
        assert_eq!(r["result"]["isError"], false, "{r}");
        let s = d.application_mut().take_write_summary().unwrap();
        let v = serde_json::to_value(&s.changed).unwrap();
        let created = |t: &str| {
            v.as_array()
                .unwrap()
                .iter()
                .filter(|c| c["target"] == t && c["kind"] == "created")
                .count()
        };
        assert_eq!(created("container"), 1, "{s:?}");
        assert_eq!(created("instance"), 1, "forked anchor: {s:?}");
        assert_eq!(created("relation"), 1, "derived-from: {s:?}");
        assert_eq!(s.changed.len(), 3, "{s:?}");
    }

    #[test]
    fn container_create_cannot_overwrite_a_guarded_container() {
        let (_dir, mut d) = guarded();
        let c = tool(&mut d, "container_create", json!({ "title": "Essay" }));
        let cid = c["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        let p = create(
            &mut d,
            "com.example.surface/para2",
            json!({ "body": "a" }),
            Some(&cid),
        );
        guard(&mut d, json!({ "containerIds": [cid] }));
        let before = epoch(&d);
        let r = tool(
            &mut d,
            "container_create",
            json!({ "containerId": cid, "title": "Empty" }),
        );
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert_eq!(epoch(&d), before);
        let members =
            srs_repository::container_service::list_members(d.application().store(), &cid).unwrap();
        assert_eq!(members, vec![p]);
    }

    #[test]
    fn add_only_container_accepts_members_and_nothing_else() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let c = tool(&mut d, "container_create", json!({ "title": "Comments" }));
        let cid = c["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        let first = create(&mut d, ty, json!({ "body": "a" }), Some(&cid));
        guard(&mut d, json!({ "addOnlyContainerIds": [cid] }));
        // Adding is allowed, by member_add and by filing a new record into it.
        let other = create(&mut d, ty, json!({ "body": "b" }), None);
        assert_ok(
            &mut d,
            "container_member_add",
            json!({ "containerId": cid, "instanceId": other }),
        );
        let filed = create(&mut d, ty, json!({ "body": "c" }), Some(&cid));
        // Nothing else is.
        assert_rejected(
            &mut d,
            "container_update",
            json!({ "containerId": cid, "patch": { "title": "x" } }),
        );
        assert_rejected(
            &mut d,
            "container_member_remove",
            json!({ "containerId": cid, "instanceId": first }),
        );
        assert_rejected(
            &mut d,
            "container_member_move",
            json!({ "containerId": cid, "instanceId": first, "position": 1 }),
        );
        assert_rejected(
            &mut d,
            "container_member_repair",
            json!({ "containerId": cid }),
        );
        assert_rejected(
            &mut d,
            "container_create",
            json!({ "containerId": cid, "title": "Empty" }),
        );
        // A fork swaps the copy in for the original, so it removes a member.
        assert_rejected(
            &mut d,
            "record_fork",
            json!({ "containerId": cid, "instanceId": first }),
        );
        // The members themselves are not protected.
        assert_ok(
            &mut d,
            "record_update",
            json!({ "instanceId": filed, "fieldValues": { "body": "edited" } }),
        );
        let members =
            srs_repository::container_service::list_members(d.application().store(), &cid).unwrap();
        assert_eq!(members, vec![first, other, filed]);
    }

    /// srs-rust#1721: a guarded parent whose child closure holds an add-only
    /// container (the essay's comments) and a plain child (its draft).
    fn parent_with_add_only_child(d: &mut D) -> (String, String, String, String, String) {
        let ty = "com.example.surface/para2";
        let make = |d: &mut D, title: &str, children: Value| {
            let c = tool(
                d,
                "container_create",
                json!({ "title": title, "childContainerIds": children }),
            );
            c["result"]["structuredContent"]["containerId"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let comments = make(d, "Comments", json!([]));
        let draft = make(d, "Draft", json!([]));
        let parent = make(d, "Essay", json!([comments, draft]));
        let in_comments = create(d, ty, json!({ "body": "c" }), Some(&comments));
        let in_draft = create(d, ty, json!({ "body": "d" }), Some(&draft));
        (parent, comments, draft, in_comments, in_draft)
    }

    #[test]
    fn add_only_child_of_a_guarded_container_stays_open_to_adds() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let (parent, comments, _draft, in_comments, _) = parent_with_add_only_child(&mut d);
        guard(
            &mut d,
            json!({ "containerIds": [parent], "addOnlyContainerIds": [comments] }),
        );
        // Filing into the add-only child is allowed, by create and by member_add.
        let filed = create(&mut d, ty, json!({ "body": "new" }), Some(&comments));
        let other = create(&mut d, ty, json!({ "body": "o" }), None);
        assert_ok(
            &mut d,
            "container_member_add",
            json!({ "containerId": comments, "instanceId": other }),
        );
        // Its members stay writable, as in any add-only container.
        assert_ok(
            &mut d,
            "record_update",
            json!({ "instanceId": filed, "fieldValues": { "body": "edited" } }),
        );
        assert_ok(
            &mut d,
            "record_update",
            json!({ "instanceId": in_comments, "fieldValues": { "body": "edited" } }),
        );
    }

    #[test]
    fn add_only_child_of_a_guarded_container_refuses_everything_but_adds() {
        let (_dir, mut d) = guarded();
        let (parent, comments, _draft, in_comments, _) = parent_with_add_only_child(&mut d);
        guard(
            &mut d,
            json!({ "containerIds": [parent], "addOnlyContainerIds": [comments] }),
        );
        assert_rejected(
            &mut d,
            "container_member_remove",
            json!({ "containerId": comments, "instanceId": in_comments }),
        );
        assert_rejected(
            &mut d,
            "container_member_move",
            json!({ "containerId": comments, "instanceId": in_comments, "position": 0 }),
        );
        assert_rejected(
            &mut d,
            "container_update",
            json!({ "containerId": comments, "patch": { "title": "x" } }),
        );
    }

    #[test]
    fn guarded_parent_and_its_other_children_stay_protected() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let (parent, comments, draft, _, in_draft) = parent_with_add_only_child(&mut d);
        guard(
            &mut d,
            json!({ "containerIds": [parent], "addOnlyContainerIds": [comments] }),
        );
        let outside = create(&mut d, ty, json!({ "body": "o" }), None);
        for c in [&parent, &draft] {
            assert_rejected(
                &mut d,
                "container_member_add",
                json!({ "containerId": c, "instanceId": outside }),
            );
            assert_rejected(
                &mut d,
                "record_create",
                json!({ "type": ty, "fieldValues": { "body": "x" }, "containerId": c }),
            );
        }
        assert_rejected(
            &mut d,
            "record_update",
            json!({ "instanceId": in_draft, "fieldValues": { "body": "x" } }),
        );
    }

    #[test]
    fn container_in_both_lists_stays_fully_protected() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let (parent, comments, _draft, in_comments, _) = parent_with_add_only_child(&mut d);
        guard(
            &mut d,
            json!({
                "containerIds": [parent, comments],
                "addOnlyContainerIds": [comments]
            }),
        );
        assert_rejected(
            &mut d,
            "record_create",
            json!({ "type": ty, "fieldValues": { "body": "x" }, "containerId": comments }),
        );
        assert_rejected(
            &mut d,
            "record_update",
            json!({ "instanceId": in_comments, "fieldValues": { "body": "x" } }),
        );
    }

    #[test]
    fn child_containers_of_a_guarded_container_are_guarded() {
        let (_dir, mut d) = guarded();
        let ty = "com.example.surface/para2";
        let child = tool(&mut d, "container_create", json!({ "title": "Child" }));
        let child = child["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        let p = create(&mut d, ty, json!({ "body": "a" }), Some(&child));
        let parent = tool(
            &mut d,
            "container_create",
            json!({ "title": "Parent", "childContainerIds": [child] }),
        );
        let parent = parent["result"]["structuredContent"]["containerId"]
            .as_str()
            .unwrap()
            .to_string();
        guard(&mut d, json!({ "containerIds": [parent] }));
        assert_rejected(
            &mut d,
            "container_member_remove",
            json!({ "containerId": child, "instanceId": p }),
        );
        assert_rejected(
            &mut d,
            "container_member_move",
            json!({ "containerId": child, "instanceId": p, "position": 0 }),
        );
        assert_rejected(
            &mut d,
            "record_update",
            json!({ "instanceId": p, "fieldValues": { "body": "x" } }),
        );
    }

    #[test]
    fn field_meta_meta_tags_and_type_version_cannot_be_rewritten() {
        let (_dir, mut d) = guarded();
        let r = tool(
            &mut d,
            "record_create",
            json!({ "type": "com.example.surface/para2", "fieldValues": { "body": "a" },
                    "fieldMeta": { "body": { "source": "human" } } }),
        );
        let id = r["result"]["structuredContent"]["instanceId"]
            .as_str()
            .unwrap()
            .to_string();
        guard(
            &mut d,
            json!({ "instanceIds": [id], "fillOnlyFields": ["paragraph_title"] }),
        );
        let base = |extra: Value| {
            let mut a = json!({ "instanceId": id, "fieldValues": { "body": "a" } });
            a.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            a
        };
        assert_rejected(&mut d, "record_update", base(json!({ "fieldMeta": {} })));
        assert_rejected(&mut d, "record_update", base(json!({ "tags": ["x"] })));
        assert_rejected(&mut d, "record_update", base(json!({ "meta": { "k": 1 } })));
        assert_rejected(&mut d, "record_update", base(json!({ "typeVersion": 1 })));
    }

    #[test]
    fn record_successor_of_a_guarded_record_is_rejected() {
        let (_dir, mut d) = guarded();
        let id = create(
            &mut d,
            "com.example.surface/para2",
            json!({ "body": "a" }),
            None,
        );
        guard(&mut d, json!({ "instanceIds": [id] }));
        assert_rejected(
            &mut d,
            "record_successor",
            json!({ "predecessorId": id, "relationType": "supersedes", "fieldValues": { "body": "n" } }),
        );
    }
}

mod read_tool {
    use super::*;

    fn uri(path: &str) -> String {
        format!("srs://{REPO_ID}/{path}")
    }

    #[test]
    fn read_equals_resources_read_and_errors_as_there() {
        let (_dir, mut d) = setup();
        for path in [
            "map",
            "navigation",
            "agent-index",
            "tree",
            "protocol",
            "relation-types",
        ] {
            let direct = rpc(&mut d, "resources/read", json!({ "uri": uri(path) }));
            let via = tool(&mut d, "read", json!({ "uri": uri(path) }));
            assert_eq!(
                via["result"]["content"][0]["text"], direct["result"]["contents"][0]["text"],
                "{path}"
            );
            assert_eq!(via["result"]["structuredContent"]["truncated"], false);
            assert_eq!(
                via["result"]["structuredContent"]["text"],
                via["result"]["content"][0]["text"]
            );
            assert_eq!(
                via["result"]["structuredContent"]["mimeType"],
                direct["result"]["contents"][0]["mimeType"]
            );
        }
        let missing = uri("record/00000000-0000-4000-8000-000000000000");
        let direct = rpc(&mut d, "resources/read", json!({ "uri": missing }));
        let via = tool(&mut d, "read", json!({ "uri": missing }));
        assert_eq!(via["error"], direct["error"]);
        let wrong = tool(&mut d, "read", json!({ "uri": "srs://other/map" }));
        assert_eq!(wrong["error"]["data"]["code"], "not-in-boundary");
    }

    #[test]
    fn service_failure_keeps_error_report_in_data() {
        // ADR-053: a resource/read service failure is -32603 carrying the ErrorReport.
        let e = srs_mcp_core::McpApplicationError::from_report(
            srs_repository::error::RepositoryError::InstanceNotFound { id: "x".into() }.report(),
        );
        assert_eq!(e.code, -32603);
        assert_eq!(e.data.as_ref().unwrap()["code"], "instance-not-found");
        assert_eq!(e.data.as_ref().unwrap()["details"]["id"], "x");
    }

    #[test]
    fn read_is_not_blocked_by_the_write_guard() {
        let (_dir, mut d) = setup();
        d.application_mut()
            .set_write_guard(Some(srs_mcp_core::guard::WriteGuard {
                container_ids: vec!["x".into()],
                ..Default::default()
            }));
        let via = tool(&mut d, "read", json!({ "uri": uri("map") }));
        assert_eq!(via["result"]["isError"], false, "{via}");
    }

    #[test]
    fn oversize_is_cut_on_a_char_boundary_with_a_notice() {
        let (_dir, d) = setup();
        let args = json!({ "uri": uri("map") });
        let args = args.as_object().cloned();
        // 1 lands inside a multi-byte char only if the map has one; any cap must stay valid UTF-8.
        for cap in [1usize, 7, 100] {
            let via = srs_mcp_core::tools::read_tool_capped(
                d.application().store(),
                REPO_ID,
                args.clone(),
                cap,
            )
            .unwrap();
            let sc = &via["structuredContent"];
            assert_eq!(sc["truncated"], true);
            assert!(sc["totalBytes"].as_u64().unwrap() > cap as u64);
            assert!(sc["shownBytes"].as_u64().unwrap() <= cap as u64);
            let text = via["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("[truncated: showing"));
            assert_eq!(sc["text"], via["content"][0]["text"]);
        }
    }
}

/// `package_upgrade` priorBundles / adopt (#1325): a real no-reference-copy conflict is adopted.
#[test]
fn package_upgrade_tool_adopts_a_no_reference_copy_conflict() {
    let (dir, mut d) = setup();
    let f1 = "9a1b0c2d-0001-4aaa-8bbb-0000000000b1";
    let bundle = |version: &str, desc: &str| {
        json!({
            "schemaVersion": "2.0-draft", "packageId": "9a1b0c2d-2222-4aaa-8bbb-00000000000a",
            "packageNamespace": "com.example.ad", "packageName": "ad", "packageVersion": version,
            "dataModelRevision": 9, "publishedAt": "2026-10-03T00:00:00Z", "mode": "bundled",
            "fields": [{"id": f1, "namespace": "com.example.ad", "name": "one", "version": 1,
                "description": desc, "fieldType": {"datatype": "string"},
                "aiGuidance": {"purpose": "p."}, "createdAt": "2026-01-01T00:00:00Z"}],
            "types": [], "relationTypes": [], "views": [],
            "dependencyRefs": [], "packageDependencies": []
        })
        .to_string()
    };
    let (old, new) = (bundle("1.0.0", "d."), bundle("1.1.0", "Changed."));
    srs_repository::package_install_service::install_package_bundle_bytes(
        &FileStore::new(dir.path()),
        old.as_bytes(),
        Default::default(),
    )
    .unwrap();
    std::fs::remove_dir_all(dir.path().join("packages/ad/.srs-import/refs")).unwrap();
    let bare = tool(
        &mut d,
        "package_upgrade",
        json!({ "bundle": new, "dryRun": true }),
    );
    let r = &bare["result"]["structuredContent"];
    assert_eq!(
        r["conflicts"][0]["conflictKind"], "no-reference-copy",
        "{bare}"
    );
    let proven = tool(
        &mut d,
        "package_upgrade",
        json!({ "bundle": new, "dryRun": true, "priorBundles": [old] }),
    );
    assert_eq!(
        proven["result"]["structuredContent"]["updated"][0]["provenBy"], "1.0.0",
        "{proven}"
    );
    let adopted = tool(
        &mut d,
        "package_upgrade",
        json!({ "bundle": new, "adopt": [f1] }),
    );
    let r = &adopted["result"]["structuredContent"];
    assert_eq!(r["adopted"][0]["id"], f1, "{adopted}");
    assert_eq!(r["conflicts"].as_array().unwrap().len(), 0);
}

/// `package_move` calls the core service: a dry run writes nothing, the real run moves the
/// definition, and a refusal is a tool error with its code (srs-rust#1639).
#[test]
fn package_move_tool_uses_the_core_service() {
    let (dir, mut d) = setup();
    let store = FileStore::new(dir.path());
    srs_repository::package_service::create_package(
        &store,
        srs_repository::package_service::CreatePackageInput {
            id: "9a1b0c2d-3333-4aaa-8bbb-0000000000b0".into(),
            namespace: "com.example.site".into(),
            name: "site".into(),
            version: "0.1.0".into(),
            boundary_path: Some("packages/site".into()),
        },
    )
    .unwrap();
    let rt = "9a1b0c2d-3333-4aaa-8bbb-0000000000b1";
    srs_repository::package_service::create_relation_type_normalized(
        &store,
        json!({"id": rt, "version": 1, "key": "uses", "namespace": "com.example",
            "label": "Uses", "category": "association"}),
        None,
    )
    .unwrap();

    let dry = tool(
        &mut d,
        "package_move",
        json!({ "id": rt, "to": "packages/site", "dryRun": true }),
    );
    let r = &dry["result"]["structuredContent"];
    assert_eq!(r["dryRun"], true, "{dry}");
    assert_eq!(r["moved"][0]["to"], "packages/site");
    assert_eq!(
        store
            .resolve_definition_owner(
                rt,
                srs_repository::package_types::DefinitionKind::RelationType
            )
            .unwrap(),
        None,
        "a dry run leaves it in the primary package"
    );

    let done = tool(
        &mut d,
        "package_move",
        json!({ "id": rt, "to": "packages/site" }),
    );
    assert_eq!(
        done["result"]["structuredContent"]["dryRun"], false,
        "{done}"
    );
    assert_eq!(
        store
            .resolve_definition_owner(
                rt,
                srs_repository::package_types::DefinitionKind::RelationType
            )
            .unwrap(),
        Some("packages/site".to_string())
    );

    let again = tool(
        &mut d,
        "package_move",
        json!({ "id": rt, "to": "packages/site" }),
    );
    assert_eq!(again["result"]["isError"], true, "{again}");
    assert_eq!(
        again["result"]["structuredContent"]["code"],
        "move-same-boundary"
    );
}

/// srs-rust#1668: the browser dispatcher's `initialize` carries the repository's own
/// aiGuidance too (the path a claude.ai connector reaches through the relay).
#[test]
fn initialize_instructions_carry_the_repositorys_ai_guidance() {
    use srs_repository::agent_index_service::{set_ai_guidance, AiGuidance};
    let (_dir, mut d) = setup();
    let init = |d: &mut McpDispatcher<SrsMcpApplication<FileStore>>| {
        rpc(
            d,
            "initialize",
            json!({ "protocolVersion": MCP_PROTOCOL_VERSION }),
        )["result"]["instructions"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let generic = srs_mcp_core::srs_metadata::initialize_result()["instructions"].clone();
    assert_eq!(json!(init(&mut d)), generic);
    set_ai_guidance(
        d.application().store(),
        AiGuidance {
            summary: Some("Read the guide first.".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let instructions = init(&mut d);
    assert!(
        instructions.contains("## Repository guidance: \"Surface fixture\""),
        "{instructions}"
    );
    assert!(
        instructions.ends_with("Read the guide first."),
        "{instructions}"
    );
}

// srs-rust#1685: three reads that answered a common mistake with nothing now name the next step.

#[test]
fn find_all_words_sentence_with_no_hits_suggests_match_any() {
    let (_dir, mut d) = setup();
    tool(
        &mut d,
        "note_create",
        json!({ "title": "Alpha", "sections": [{ "name": "body", "content": "hello" }] }),
    );
    let codes = |r: &Value| -> Vec<String> {
        r["result"]["structuredContent"]["diagnosticsStructured"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|d| d["code"].as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let sentence = "where does the zebra quartz keep its marmalade";
    let all = tool(&mut d, "find", json!({ "contentMatch": sentence }));
    assert_eq!(all["result"]["isError"], false, "{all}");
    assert_eq!(all["result"]["structuredContent"]["total"], 0);
    assert_eq!(codes(&all), vec!["find-try-match-any"], "{all}");
    let info = &all["result"]["structuredContent"]["diagnosticsStructured"][0];
    assert_eq!(info["severity"], "info");
    assert!(info["message"].as_str().unwrap().contains("match: \"any\""));

    // Short queries and an explicit mode stay silent.
    let short = tool(&mut d, "find", json!({ "contentMatch": "zebra quartz" }));
    assert!(codes(&short).is_empty(), "{short}");
    let any = tool(
        &mut d,
        "find",
        json!({ "contentMatch": sentence, "match": "any" }),
    );
    assert!(codes(&any).is_empty(), "{any}");
}

#[test]
fn container_outline_on_an_instance_id_names_the_containers_it_belongs_to() {
    let (_dir, mut d) = setup();
    let note = tool(
        &mut d,
        "note_create",
        json!({ "title": "Member", "sections": [{ "name": "body", "content": "x" }] }),
    );
    let note_id = note["result"]["structuredContent"]["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    let c = tool(&mut d, "container_create", json!({ "title": "Holder" }));
    let container_id = c["result"]["structuredContent"]["containerId"]
        .as_str()
        .unwrap()
        .to_string();
    let added = tool(
        &mut d,
        "container_member_add",
        json!({ "containerId": container_id, "instanceId": note_id }),
    );
    assert_eq!(added["result"]["isError"], false, "{added}");

    let r = tool(
        &mut d,
        "container_outline",
        json!({ "containerId": note_id }),
    );
    assert_eq!(r["result"]["isError"], true, "{r}");
    let e = &r["result"]["structuredContent"];
    assert_eq!(e["code"], "container-not-found");
    assert_eq!(e["details"]["instanceId"], note_id.as_str());
    assert_eq!(e["details"]["memberOfContainerIds"], json!([container_id]));
    assert_eq!(e["details"]["anchorsContainerIds"], json!([]));
    assert_eq!(e["details"]["containerId"], note_id.as_str());

    // A id that is nothing at all keeps the plain error.
    let none = tool(
        &mut d,
        "container_outline",
        json!({ "containerId": "00000000-0000-4000-8000-0000000000ff" }),
    );
    assert_eq!(
        none["result"]["structuredContent"]["code"],
        "container-not-found"
    );
    assert!(
        none["result"]["structuredContent"]["details"].is_null()
            || none["result"]["structuredContent"]["details"]
                .get("instanceId")
                .is_none()
    );
}

#[test]
fn unknown_repository_in_a_resource_uri_lists_the_served_id() {
    let (_dir, mut d) = setup();
    let r = rpc(
        &mut d,
        "resources/read",
        json!({ "uri": "srs://default/map" }),
    );
    assert_eq!(r["error"]["data"]["code"], "not-in-boundary");
    let msg = r["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_string()
        + &r["error"]["data"].to_string();
    assert!(msg.contains(REPO_ID), "{r}");
}

/// srs-rust#1686: `repo_guidance_set` writes only `manifest.aiGuidance` through the core
/// service, round-trips through the next `initialize`, and an empty object removes it.
#[test]
fn repo_guidance_set_round_trips_through_initialize() {
    let (dir, mut d) = setup();
    // Unset: validate advises, without an error.
    let before = tool(&mut d, "repo_validate", json!({}));
    let diags = before["result"]["structuredContent"]["diagnostics"]
        .as_array()
        .unwrap();
    assert!(
        diags.iter().any(|x| x["code"] == "guidance-unset"),
        "{before}"
    );
    let set = tool(
        &mut d,
        "repo_guidance_set",
        json!({ "summary": "Start at the map.", "navigationHints": "Types first." }),
    );
    assert_eq!(set["result"]["isError"], false, "{set}");
    assert_eq!(
        set["result"]["structuredContent"]["summary"], "Start at the map.",
        "{set}"
    );
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["aiGuidance"]["summary"], "Start at the map.");
    let init = rpc(&mut d, "initialize", json!({}));
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("Start at the map."),
        "{init}"
    );
    // An unknown key and an unresolvable entry point are refused, writing nothing.
    let bad = tool(&mut d, "repo_guidance_set", json!({ "audience": "agents" }));
    assert_eq!(bad["error"]["code"], -32602, "{bad}");
    let missing = tool(
        &mut d,
        "repo_guidance_set",
        json!({ "suggestedEntryPoints": ["no/such/instance"] }),
    );
    assert_eq!(missing["result"]["isError"], true, "{missing}");
    let cleared = tool(&mut d, "repo_guidance_set", json!({}));
    assert_eq!(cleared["result"]["isError"], false, "{cleared}");
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("manifest.json")).unwrap())
            .unwrap();
    assert!(manifest.get("aiGuidance").is_none());
}

/// srs-rust#1686: a read-only profile refuses `repo_guidance_set` and writes nothing.
#[test]
fn repo_guidance_set_is_refused_on_the_read_profile() {
    use srs_mcp_core::tools::ToolProfile;
    let (dir, mut d) = setup();
    d.application_mut().set_tool_profile(ToolProfile::Read);
    let refused = tool(&mut d, "repo_guidance_set", json!({ "summary": "S" }));
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    let manifest = std::fs::read_to_string(dir.path().join("manifest.json")).unwrap();
    assert!(!manifest.contains("aiGuidance"));
}
