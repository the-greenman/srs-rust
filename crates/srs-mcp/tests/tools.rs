//! Phase 3 integration tests: tools, exercised through a real rmcp client
//! over an in-process duplex transport. Fixture repos are built inline per
//! test with `srs-repository` writer services.

use rmcp::model::{CallToolRequestParams, ContentBlock};
use rmcp::ServiceExt;
use srs_core::types::container::Container;
use srs_mcp::SrsMcpServer;
use srs_repository::container_service;
use srs_repository::discovery_service::{self, DiscoveryQuery, FindPage};
use srs_repository::package_service::{create_field_normalized, create_type_normalized};
use srs_repository::record_store::list_records_by_type;
use srs_repository::repository_lifecycle::{
    create_repository_with_intent, InitializeRepositoryInput, PrimaryPackageMetadata,
    RepositoryMetadata,
};
use srs_repository::store::FileStore;

const NS: &str = "com.example.mcptest";

struct Fixture {
    dir: tempfile::TempDir,
    title_field_id: String,
    type_id: String,
}

/// Repo with one type `com.example.mcptest/decision`:
/// title (string, required) + body (text, optional).
fn make_fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    create_repository_with_intent(
        &store,
        &InitializeRepositoryInput {
            repository: RepositoryMetadata {
                repository_id: uuid::Uuid::new_v4().to_string(),
                namespace: NS.into(),
                srs_version: "2.0-draft".into(),
                title: Some("MCP Tools Test Repo".into()),
                description: Some("Fixture repository for srs-mcp tool tests".into()),
            },
            primary_package: PrimaryPackageMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                namespace: NS.into(),
                name: "fixture".into(),
                version: "1.0.0".into(),
            },
        },
    )
    .unwrap();
    // A clean fixture carries repository guidance (srs-rust#1686 advises when it is unset).
    srs_repository::agent_index_service::set_ai_guidance(
        &store,
        srs_repository::agent_index_service::AiGuidance {
            summary: Some("Fixture repository for srs-mcp tool tests.".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let title_field_id = uuid::Uuid::new_v4().to_string();
    let body_field_id = uuid::Uuid::new_v4().to_string();
    for (id, name, value_type) in [
        (&title_field_id, "title", "string"),
        (&body_field_id, "body", "text"),
    ] {
        create_field_normalized(
            &store,
            serde_json::json!({
                "id": id,
                "namespace": NS,
                "name": name,
                "version": 1,
                "valueType": value_type,
                "aiGuidance": {"purpose": format!("captures the {name}")}
            }),
            None,
        )
        .unwrap();
    }

    let type_id = uuid::Uuid::new_v4().to_string();
    create_type_normalized(
        &store,
        serde_json::json!({
            "id": type_id,
            "namespace": NS,
            "name": "decision",
            "version": 1,
            "fields": [
                { "fieldId": title_field_id, "order": 1, "required": true },
                { "fieldId": body_field_id, "order": 2, "required": false }
            ]
        }),
        None,
    )
    .unwrap();

    // `depends-on` is no longer created explicitly here: the implicit core
    // merge (ADR-025) has carried the seven canonical relation types,
    // `depends-on` included, since srs-rust#685. A local redeclaration under
    // this fixture's own test namespace would differ from the governing
    // core definition (different id/namespace/content) and now draws the
    // `relation-type-core-key-shadow` warning (RFC-048 [R11] / ruling 8,
    // srs-rust#1341) — exactly the silent-shadow bug that fix exists to
    // surface. Core's `depends-on` resolves with zero repo configuration.

    Fixture {
        dir,
        title_field_id,
        type_id,
    }
}

/// Extended fixture: base fixture + a lifecycle-enabled type + supersedes/refines
/// relation types + a container. Used by second-wave integration tests.
struct LifecycleFixture {
    base: Fixture,
    /// A pre-created container for membership tests.
    container_id: String,
}

fn make_lifecycle_fixture() -> LifecycleFixture {
    let base = make_fixture();
    let store = FileStore::new(base.dir.path());

    // Type with inline lifecycle (draft → active → archived)
    let lifecycle_type_id = uuid::Uuid::new_v4().to_string();
    create_type_normalized(
        &store,
        serde_json::json!({
            "id": lifecycle_type_id,
            "namespace": NS,
            "name": "proposal",
            "version": 1,
            "fields": [
                { "fieldId": base.title_field_id, "order": 1, "required": true }
            ],
            "lifecycle": {
                "states": [
                    {"id": "c0000001-0000-4000-8000-000000000001", "version": 1, "namespace": NS, "key": "draft", "isInitial": true},
                    {"id": "c0000001-0000-4000-8000-000000000002", "version": 1, "namespace": NS, "key": "active"},
                    {"id": "c0000001-0000-4000-8000-000000000003", "version": 1, "namespace": NS, "key": "archived", "isFinal": true}
                ],
                "transitions": [
                    {"name": "promote", "from": "draft", "to": "active"},
                    {"name": "archive", "from": "active", "to": "archived"}
                ],
                "initialState": "draft"
            }
        }),
        None,
    )
    .unwrap();

    // Type whose lifecycle declares a hard relational `superseded` state (RFC-022),
    // for successor-relation derivation (srs-rust#1238).
    create_type_normalized(
        &store,
        serde_json::json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "namespace": NS,
            "name": "governed",
            "version": 1,
            "fields": [
                { "fieldId": base.title_field_id, "order": 1, "required": true }
            ],
            "lifecycle": {
                "states": [
                    {"id": "c0000001-0000-4000-8000-000000000004", "version": 1, "namespace": NS, "key": "draft", "isInitial": true},
                    {"id": "c0000001-0000-4000-8000-000000000005", "version": 1, "namespace": NS, "key": "closed", "isFinal": true},
                    {"id": "c0000001-0000-4000-8000-000000000006", "version": 1, "namespace": NS, "key": "superseded", "isFinal": true,
                     "requiresRelation": {"relationType": ["supersedes"]}}
                ],
                "transitions": [
                    {"name": "close", "from": "draft", "to": "closed"},
                    {"name": "supersede", "from": "draft", "to": "superseded"}
                ],
                "initialState": "draft"
            }
        }),
        None,
    )
    .unwrap();

    // `supersedes`/`refines` are not declared locally for the same reason
    // `depends-on` no longer is in `make_fixture` (above): the implicit core
    // merge (ADR-025) already provides all seven canonical relation types,
    // and a local redeclaration under this fixture's test namespace would
    // now draw `relation-type-core-key-shadow` (RFC-048 [R11], srs-rust#1341)
    // instead of the silent shadow this fixture used to rely on. Core's
    // `supersedes`/`refines` resolve with zero repo configuration.

    // Create a container for membership tests
    let container_id = uuid::Uuid::new_v4().to_string();
    container_service::create_container(
        &store,
        Container {
            container_id: container_id.clone(),
            title: "MCP Test Container".to_string(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            anchor_instance_id: None,
            member_instance_ids: None,
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        },
    )
    .unwrap();

    LifecycleFixture { base, container_id }
}

async fn connect(fixture: &Fixture) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let (client_stream, server_stream) = tokio::io::duplex(1 << 20);
    let server = SrsMcpServer::new(fixture.dir.path().to_path_buf()).unwrap();
    tokio::spawn(async move {
        if let Ok(service) = server.serve(server_stream).await {
            let _ = service.waiting().await;
        }
    });
    ().serve(client_stream).await.unwrap()
}

fn args(value: serde_json::Value) -> rmcp::model::JsonObject {
    match value {
        serde_json::Value::Object(map) => map,
        _ => panic!("args must be an object"),
    }
}

async fn call(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &'static str,
    arguments: serde_json::Value,
) -> rmcp::model::CallToolResult {
    client
        .call_tool(CallToolRequestParams::new(name).with_arguments(args(arguments)))
        .await
        .unwrap()
}

fn text_of(result: &rmcp::model::CallToolResult) -> &str {
    match &result.content[0] {
        ContentBlock::Text(t) => &t.text,
        other => panic!("expected text content, got {other:?}"),
    }
}

#[tokio::test]
async fn tool_repo_validate_clean_fixture_zero_diagnostics() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let result = call(&client, "repo_validate", serde_json::json!({})).await;
    assert_eq!(result.is_error, Some(false));
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(
        structured["diagnostics"].as_array().unwrap().len(),
        0,
        "clean fixture should have zero diagnostics: {structured}"
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_repo_validate_warning_only_fixture_is_consistent_but_not_clean() {
    let fx = make_fixture();
    let npm_package_dir = fx.dir.path().join("vendor/example");
    std::fs::create_dir_all(&npm_package_dir).unwrap();
    std::fs::write(npm_package_dir.join("package.json"), "{not valid json").unwrap();
    let client = connect(&fx).await;

    let result = call(&client, "repo_validate", serde_json::json!({})).await;
    assert_eq!(result.is_error, Some(false));
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(
        structured["summary"]["errors"], 0,
        "warnings must not make the repository inconsistent: {structured}"
    );
    assert!(
        structured["summary"]["warnings"].as_u64().unwrap() > 0,
        "fixture should produce at least one warning: {structured}"
    );
    let diagnostics = structured["diagnostics"].as_array().unwrap();
    assert!(
        !diagnostics.is_empty(),
        "warning-only validation is not completely clean: {structured}"
    );
    assert!(
        diagnostics.iter().all(|d| d["severity"] == "warning"),
        "warning-only fixture must have no error diagnostics: {structured}"
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_record_create_happy_then_validate() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let result = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/decision"),
            "fieldValues": {
                "title": "First decision",
                "body": "Because reasons."
            },
            "tags": ["mcp-test"]
        }),
    )
    .await;
    assert_eq!(result.is_error, Some(false), "create failed: {result:?}");
    let record = result.structured_content.as_ref().unwrap();
    let instance_id = record["instanceId"].as_str().unwrap();

    // The write is real: the service read path sees exactly this record.
    let store = FileStore::new(fx.dir.path());
    let listed = list_records_by_type(&store, NS, "decision").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].instance_id, instance_id);

    // And the repository is still consistent.
    let validate = call(&client, "repo_validate", serde_json::json!({})).await;
    assert_eq!(
        validate.structured_content.as_ref().unwrap()["diagnostics"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_record_create_missing_required_is_error_no_write() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let result = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/decision"),
            "fieldValues": {
                "body": "No title supplied"
            }
        }),
    )
    .await;
    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        result.structured_content.as_ref().unwrap()["code"],
        "record-validation",
        "{}",
        text_of(&result)
    );
    // `record-validation` details carry only the free-text message; it names the field.
    let message = text_of(&result);
    assert!(
        message.contains("title") || message.to_lowercase().contains("required"),
        "diagnostic should name the missing field: {message}"
    );

    // Nothing was written.
    let store = FileStore::new(fx.dir.path());
    assert!(list_records_by_type(&store, NS, "decision")
        .unwrap()
        .is_empty());

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_relation_create_unknown_type_rejected() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    // Create two notes to relate.
    let mut ids = Vec::new();
    for title in ["A", "B"] {
        let result = call(
            &client,
            "note_create",
            serde_json::json!({
                "title": title,
                "sections": [{ "name": "body", "content": "x" }]
            }),
        )
        .await;
        assert_eq!(result.is_error, Some(false));
        ids.push(
            result.structured_content.as_ref().unwrap()["instanceId"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }

    // Unknown relation type → rejected, nothing written (R3 / RFC-005).
    let rejected = call(
        &client,
        "relation_create",
        serde_json::json!({
            "relationType": "com.example/not-installed",
            "sourceInstanceId": ids[0],
            "targetInstanceId": ids[1]
        }),
    )
    .await;
    assert_eq!(rejected.is_error, Some(true));
    assert!(
        text_of(&rejected).contains("not-installed"),
        "error should name the unresolvable type: {}",
        text_of(&rejected)
    );

    // Canonical type from the implicitly-merged core package works.
    let ok = call(
        &client,
        "relation_create",
        serde_json::json!({
            "relationType": "depends-on",
            "sourceInstanceId": ids[0],
            "targetInstanceId": ids[1]
        }),
    )
    .await;
    assert_eq!(ok.is_error, Some(false), "canonical type failed: {ok:?}");
    let relation = ok.structured_content.as_ref().unwrap();
    assert!(!relation["relationId"].as_str().unwrap().is_empty());

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_note_create_and_find_roundtrip() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    // note_create works (Tier 0 capture)...
    let created = call(
        &client,
        "note_create",
        serde_json::json!({
            "title": "Meeting capture",
            "sections": [
                { "name": "body", "content": "We discussed the quarterly budget.", "label": "Body" }
            ],
            "tags": ["meeting"]
        }),
    )
    .await;
    assert_eq!(created.is_error, Some(false));
    let note_id = created.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!note_id.is_empty());

    // ...and discovery spans all three tiers (srs-rust#797), so a Tier-2 record
    // with matching content is found alongside the note.
    let record = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/decision"),
            "fieldValues": {
                "title": "Budget decision",
                "body": "We approved the quarterly budget."
            }
        }),
    )
    .await;
    assert_eq!(record.is_error, Some(false), "create failed: {record:?}");
    let record_id = record.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    let found = call(
        &client,
        "find",
        serde_json::json!({ "contentMatch": "quarterly budget" }),
    )
    .await;
    assert_eq!(found.is_error, Some(false), "find failed: {found:?}");
    let structured = found.structured_content.as_ref().unwrap();

    // Equal to calling the service directly with the same query.
    let store = FileStore::new(fx.dir.path());
    let direct = discovery_service::find(
        &store,
        DiscoveryQuery {
            content_match: Some("quarterly budget".into()),
            ..Default::default()
        },
        // MCP ranks by default (srs-rust#1228).
        FindPage {
            rank: true,
            by_type_limit: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(structured, &serde_json::to_value(&direct).unwrap());
    assert!(direct.hits.iter().all(|h| h.score.is_some()));
    // `rank: false` restores the unranked Layer-1 order.
    let plain = call(
        &client,
        "find",
        serde_json::json!({ "contentMatch": "quarterly budget", "rank": false }),
    )
    .await;
    let plain_hits = plain.structured_content.as_ref().unwrap()["hits"]
        .as_array()
        .unwrap();
    assert!(plain_hits.iter().all(|h| h.get("score").is_none()));
    let hits = structured["hits"].as_array().unwrap();
    assert!(
        hits.iter()
            .any(|h| h["instanceId"].as_str() == Some(record_id.as_str())),
        "created record should be found: {structured}"
    );
    assert!(
        hits.iter()
            .any(|h| h["instanceId"].as_str() == Some(note_id.as_str())),
        "created note should also be found (Tier 0 discovery, srs-rust#797): {structured}"
    );

    // Tier-0 discovery now serves Notes: the same content match, scoped to tier 0,
    // finds only the note.
    let tier0 = call(
        &client,
        "find",
        serde_json::json!({ "contentMatch": "quarterly budget", "tier": 0 }),
    )
    .await;
    let tier0_structured = tier0.structured_content.as_ref().unwrap();
    let tier0_hits = tier0_structured["hits"].as_array().unwrap();
    assert_eq!(
        tier0_hits.len(),
        1,
        "expected exactly the note: {tier0_structured}"
    );
    assert_eq!(tier0_hits[0]["instanceId"].as_str(), Some(note_id.as_str()));
    assert!(tier0_structured["diagnostics"]
        .as_array()
        .unwrap()
        .is_empty());

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_find_defaults_to_25_hits_with_full_total() {
    let fx = make_fixture();
    let client = connect(&fx).await;
    for i in 0..27 {
        let created = call(
            &client,
            "note_create",
            serde_json::json!({
                "title": format!("Note {i}"),
                "sections": [{ "name": "body", "content": "paging needle", "label": "Body" }]
            }),
        )
        .await;
        assert_eq!(created.is_error, Some(false), "{created:?}");
    }
    let count = |args: serde_json::Value| {
        let client = &client;
        async move {
            let r = call(client, "find", args).await;
            let s = r.structured_content.unwrap();
            (
                s["hits"].as_array().unwrap().len(),
                s["total"].as_u64().unwrap(),
            )
        }
    };
    let q = |extra: serde_json::Value| {
        let mut v = serde_json::json!({ "contentMatch": "paging needle" });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    assert_eq!(count(q(serde_json::json!({}))).await, (25, 27));
    assert_eq!(count(q(serde_json::json!({ "offset": 25 }))).await, (2, 27));
    assert_eq!(count(q(serde_json::json!({ "limit": 0 }))).await, (0, 27));
    // limit 0 is the map call: no hits, but facets still count the whole match set.
    let map = call(&client, "find", q(serde_json::json!({ "limit": 0 }))).await;
    assert_eq!(map.structured_content.unwrap()["facets"]["notes"], 27);
    // byTypeLimit is accepted (0 = every type) and facets still count the whole set.
    let all = call(
        &client,
        "find",
        q(serde_json::json!({ "limit": 0, "byTypeLimit": 0 })),
    )
    .await;
    assert_eq!(all.is_error, Some(false), "{all:?}");
    assert_eq!(all.structured_content.unwrap()["facets"]["notes"], 27);
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_call_malformed_args_invalid_params() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    // Unknown field on a deny_unknown_fields input → protocol-level invalid params.
    let err = client
        .call_tool(
            CallToolRequestParams::new("find")
                .with_arguments(args(serde_json::json!({ "noSuchAxis": true }))),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("noSuchAxis"),
        "error should cite the bad field: {err}"
    );

    // Unknown field on record_update (second-wave deny_unknown_fields) → invalid params.
    let err = client
        .call_tool(
            CallToolRequestParams::new("record_update").with_arguments(args(serde_json::json!({
                "instanceId": "some-id",
                "fieldValues": {},
                "unknownExtra": true
            }))),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("unknownExtra"),
        "error should cite the bad field: {err}"
    );

    // Malformed protocol run request: required "stageId" omitted → invalid
    // params, same drift-guard mechanism as the other deny_unknown_fields
    // shadow structs (#977 negative coverage).
    let err = client
        .call_tool(
            CallToolRequestParams::new("protocol_run_advance").with_arguments(args(
                serde_json::json!({ "runId": "some-run", "completeCurrent": false }),
            )),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("stageId") || err.to_string().contains("stage_id"),
        "error should cite the missing required field: {err}"
    );

    // Unknown tool name → invalid params, server keeps serving.
    let err = client
        .call_tool(CallToolRequestParams::new("no_such_tool"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unknown tool"), "got: {err}");

    let still_alive = call(&client, "repo_validate", serde_json::json!({})).await;
    assert_eq!(still_alive.is_error, Some(false));

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_type_schema_happy_and_unknown_id() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let result = call(
        &client,
        "type_schema",
        serde_json::json!({ "typeId": fx.type_id }),
    )
    .await;
    assert_eq!(
        result.is_error,
        Some(false),
        "type_schema failed: {result:?}"
    );
    let structured = result.structured_content.as_ref().unwrap();

    let direct = srs_repository::type_schema_service::type_schema(
        &FileStore::new(fx.dir.path()),
        srs_repository::type_schema_service::TypeSchemaInput {
            type_id: fx.type_id.clone(),
            type_version: None,
        },
    )
    .unwrap();
    assert_eq!(structured, &serde_json::to_value(&direct).unwrap());
    // RFC-039: schema keys are Field.name; RFC-053 [R1]: x-srs-field-id rides beside it.
    assert!(
        structured["schema"]["properties"]["title"].is_object(),
        "schema properties must be keyed by field name: {structured}"
    );
    let text = serde_json::to_string(structured).unwrap();
    assert!(
        text.contains("x-srs-field-id"),
        "x-srs-field-id must be emitted (RFC-053 [R1])"
    );

    // Unknown id → tool-level error, server keeps serving.
    let missing = uuid::Uuid::new_v4().to_string();
    let bad = call(
        &client,
        "type_schema",
        serde_json::json!({ "typeId": missing }),
    )
    .await;
    assert_eq!(bad.is_error, Some(true));
    assert!(
        text_of(&bad).to_lowercase().contains("not found") || text_of(&bad).contains(&missing),
        "expected TypeNotFound text: {}",
        text_of(&bad)
    );
    let alive = call(&client, "repo_validate", serde_json::json!({})).await;
    assert_eq!(alive.is_error, Some(false));

    client.cancel().await.unwrap();
}

// ── Second-wave integration tests (#680) ─────────────────────────────────────

#[tokio::test]
async fn tool_record_update_replaces_field_values() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    // Create a record.
    let create = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/decision"),
            "fieldValues": { "title": "Original Title" }
        }),
    )
    .await;
    assert_eq!(create.is_error, Some(false), "create failed: {create:?}");
    let instance_id = create.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    // Update with new field values (full replace).
    let update = call(
        &client,
        "record_update",
        serde_json::json!({
            "instanceId": instance_id,
            "fieldValues": { "title": "Updated Title" }
        }),
    )
    .await;
    assert_eq!(update.is_error, Some(false), "update failed: {update:?}");
    let updated = update.structured_content.as_ref().unwrap();
    let updated_title = updated["fieldValues"]["title"].as_str();
    assert_eq!(
        updated_title,
        Some("Updated Title"),
        "field value not updated: {updated}"
    );

    // Write confirmed by the service read path.
    let store = FileStore::new(fx.dir.path());
    let loaded = srs_repository::record_store::get_record_by_id(&store, &instance_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded.value_str("title"),
        Some("Updated Title"),
        "direct service read should see updated title"
    );

    // Repository still consistent: no error diagnostics. Non-error
    // diagnostics (e.g. [R9]'s PACKAGE_JSON_UNPARSEABLE warning) are
    // reported without failing validate.
    let validate = call(&client, "repo_validate", serde_json::json!({})).await;
    let errors: Vec<_> = validate.structured_content.as_ref().unwrap()["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["severity"] == "error")
        .collect();
    assert_eq!(errors.len(), 0, "unexpected error diagnostics: {errors:?}");

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_record_allowed_transitions_returns_initial_state() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    // Create a record of the lifecycle type (starts in draft).
    let create = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/proposal"),
            "fieldValues": { "title": "My Proposal" }
        }),
    )
    .await;
    assert_eq!(create.is_error, Some(false), "create failed: {create:?}");
    let instance_id = create.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    // Query allowed transitions from initial state.
    let result = call(
        &client,
        "record_allowed_transitions",
        serde_json::json!({ "instanceId": instance_id }),
    )
    .await;
    assert_eq!(
        result.is_error,
        Some(false),
        "record_allowed_transitions failed: {result:?}"
    );
    let body = result.structured_content.as_ref().unwrap();
    assert_eq!(
        body["currentState"].as_str(),
        Some("draft"),
        "initial state must be draft: {body}"
    );
    let transitions = body["transitions"].as_array().unwrap();
    assert!(
        transitions
            .iter()
            .any(|t| t["name"].as_str() == Some("promote") && t["to"].as_str() == Some("active")),
        "promote→active must be listed: {transitions:?}"
    );
    assert_eq!(body["isImmutable"].as_bool(), Some(false));

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_record_transition_promotes_draft_to_active() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    // Create a record of the lifecycle type.
    let create = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/proposal"),
            "fieldValues": { "title": "My Proposal" }
        }),
    )
    .await;
    assert_eq!(create.is_error, Some(false), "create failed: {create:?}");
    let instance_id = create.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    // Transition via named transition "promote".
    let transition = call(
        &client,
        "record_transition",
        serde_json::json!({
            "instanceId": instance_id,
            "byTransition": "promote"
        }),
    )
    .await;
    assert_eq!(
        transition.is_error,
        Some(false),
        "record_transition failed: {transition:?}"
    );
    let result = transition.structured_content.as_ref().unwrap();
    assert_eq!(
        result["record"]["lifecycleState"].as_str(),
        Some("active"),
        "lifecycle state must be active after promote: {result}"
    );

    // Repository still consistent: no error diagnostics. Non-error
    // diagnostics (e.g. [R9]'s PACKAGE_JSON_UNPARSEABLE warning) are
    // reported without failing validate.
    let validate = call(&client, "repo_validate", serde_json::json!({})).await;
    let errors: Vec<_> = validate.structured_content.as_ref().unwrap()["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["severity"] == "error")
        .collect();
    assert_eq!(errors.len(), 0, "unexpected error diagnostics: {errors:?}");

    client.cancel().await.unwrap();
}

/// srs-rust#1238: omitted `relationType` is derived from the lifecycle for a
/// closed (final, no outgoing transitions) record.
#[tokio::test]
async fn tool_record_successor_omitted_relation_type_derives_supersedes() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;
    let create = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/governed"),
            "fieldValues": { "title": "Closed Decision" }
        }),
    )
    .await;
    let predecessor_id = create.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    let t = call(
        &client,
        "record_transition",
        serde_json::json!({ "instanceId": predecessor_id, "byTransition": "close" }),
    )
    .await;
    assert_eq!(t.is_error, Some(false), "close failed: {t:?}");
    let r = call(
        &client,
        "record_successor",
        serde_json::json!({
            "predecessorId": predecessor_id,
            "fieldValues": { "title": "Replacement" }
        }),
    )
    .await;
    assert_eq!(r.is_error, Some(false), "record_successor failed: {r:?}");
    let result = r.structured_content.as_ref().unwrap();
    assert_eq!(
        result["relation"]["relationType"].as_str(),
        Some("supersedes"),
        "derived relation must be echoed: {result}"
    );
    assert_eq!(
        result["relation"]["targetInstanceId"].as_str(),
        Some(predecessor_id.as_str())
    );
    client.cancel().await.unwrap();
}

/// srs-rust#1238: `relationType` is optional on the tool; omitted against a
/// lifecycle declaring no relational state, the core answers with a structured
/// error naming the problem rather than the schema refusing the call.
#[tokio::test]
async fn tool_record_successor_omitted_relation_type_is_core_error() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;
    let create = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/decision"),
            "fieldValues": { "title": "Original Decision" }
        }),
    )
    .await;
    let predecessor_id = create.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    let r = call(
        &client,
        "record_successor",
        serde_json::json!({
            "predecessorId": predecessor_id,
            "fieldValues": { "title": "Revised" }
        }),
    )
    .await;
    assert_eq!(r.is_error, Some(true), "expected core error: {r:?}");
    assert!(
        format!("{r:?}").contains("pass relationType explicitly"),
        "expected the undetermined message, got: {r:?}"
    );
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_record_successor_creates_linked_pair() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    // Create a predecessor.
    let create = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/decision"),
            "fieldValues": { "title": "Original Decision" }
        }),
    )
    .await;
    assert_eq!(create.is_error, Some(false), "create failed: {create:?}");
    let predecessor_id = create.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    // Create a successor linked by supersedes.
    let successor = call(
        &client,
        "record_successor",
        serde_json::json!({
            "predecessorId": predecessor_id,
            "relationType": "supersedes",
            "fieldValues": { "title": "Revised Decision" }
        }),
    )
    .await;
    assert_eq!(
        successor.is_error,
        Some(false),
        "record_successor failed: {successor:?}"
    );
    let result = successor.structured_content.as_ref().unwrap();
    let successor_id = result["record"]["instanceId"].as_str().unwrap();
    assert!(
        !successor_id.is_empty(),
        "successor instanceId must be non-empty"
    );
    assert_eq!(
        result["relation"]["relationType"].as_str(),
        Some("supersedes"),
        "linking relation must be supersedes: {result}"
    );
    assert_eq!(
        result["relation"]["sourceInstanceId"].as_str(),
        Some(successor_id),
        "relation source is the new successor: {result}"
    );
    assert_eq!(
        result["relation"]["targetInstanceId"].as_str(),
        Some(predecessor_id.as_str()),
        "relation target is the predecessor: {result}"
    );

    // Repository still consistent: no error diagnostics. Non-error
    // diagnostics (e.g. [R9]'s PACKAGE_JSON_UNPARSEABLE warning) are
    // reported without failing validate.
    let validate = call(&client, "repo_validate", serde_json::json!({})).await;
    let errors: Vec<_> = validate.structured_content.as_ref().unwrap()["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["severity"] == "error")
        .collect();
    assert_eq!(errors.len(), 0, "unexpected error diagnostics: {errors:?}");

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_note_graduate_promotes_to_record() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    // Capture a Tier-0 note.
    let note = call(
        &client,
        "note_create",
        serde_json::json!({
            "title": "Meeting Notes",
            "sections": [
                { "name": "body", "content": "Discussed the quarterly review." }
            ]
        }),
    )
    .await;
    assert_eq!(note.is_error, Some(false), "note_create failed: {note:?}");
    let note_id = note.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    // Graduate the note to a typed Record.
    let graduate = call(
        &client,
        "note_graduate",
        serde_json::json!({
            "noteId": note_id,
            "type": format!("{NS}/decision"),
            "fieldValues": { "title": "Decision from meeting" }
        }),
    )
    .await;
    assert_eq!(
        graduate.is_error,
        Some(false),
        "note_graduate failed: {graduate:?}"
    );
    let result = graduate.structured_content.as_ref().unwrap();
    assert!(
        result["note"]["graduatedAt"].is_null(),
        "note.graduatedAt must NOT be stamped — the derived-from relation is the \
         sole graduation-provenance record (srs-rust#779): {result}"
    );
    let record_id = result["record"]["instanceId"].as_str().unwrap();
    assert!(!record_id.is_empty(), "record instanceId must be non-empty");

    // The derived-from lineage edge (record -> note) must be asserted atomically
    // with the record creation — R11's flagship transition (srs-rust#779).
    let store = FileStore::new(fx.dir.path());
    let relations = srs_repository::relation_service::list_relations(
        &store,
        srs_repository::relation_service::ListRelationsFilter {
            source: Some(record_id.to_string()),
            target: Some(note_id.clone()),
            relation_type: Some("derived-from".to_string()),
            container_id: None,
        },
    )
    .unwrap();
    assert_eq!(
        relations.len(),
        1,
        "note_graduate must assert exactly one derived-from edge (record -> note)"
    );

    // Repository still consistent: no error diagnostics. Non-error
    // diagnostics (e.g. [R9]'s PACKAGE_JSON_UNPARSEABLE warning) are
    // reported without failing validate.
    let validate = call(&client, "repo_validate", serde_json::json!({})).await;
    let errors: Vec<_> = validate.structured_content.as_ref().unwrap()["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["severity"] == "error")
        .collect();
    assert_eq!(errors.len(), 0, "unexpected error diagnostics: {errors:?}");

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_container_relative_moves_and_outline() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;
    let mut ids = Vec::new();
    for title in ["One", "Two", "Three"] {
        let c = call(
            &client,
            "record_create",
            serde_json::json!({ "type": format!("{NS}/decision"), "fieldValues": { "title": title } }),
        )
        .await;
        assert_eq!(c.is_error, Some(false), "{c:?}");
        let id = c.structured_content.as_ref().unwrap()["instanceId"]
            .as_str()
            .unwrap()
            .to_string();
        let a = call(
            &client,
            "container_member_add",
            serde_json::json!({ "containerId": fx.container_id, "instanceId": id }),
        )
        .await;
        assert_eq!(a.is_error, Some(false), "{a:?}");
        ids.push(id);
    }
    let mv = |args: serde_json::Value| {
        let client = &client;
        let cid = fx.container_id.clone();
        async move {
            let mut a = args;
            a["containerId"] = cid.into();
            call(client, "container_member_move", a).await
        }
    };
    // into: Three becomes a child of Two
    let r =
        mv(serde_json::json!({ "instanceId": ids[2], "relativeTo": ids[1], "placement": "into" }))
            .await;
    assert_eq!(r.is_error, Some(false), "{r:?}");
    let o = call(
        &client,
        "container_outline",
        serde_json::json!({ "containerId": fx.container_id }),
    )
    .await;
    assert_eq!(o.is_error, Some(false), "{o:?}");
    let entries = o.structured_content.as_ref().unwrap()["entries"]
        .as_array()
        .unwrap()
        .clone();
    let three = entries
        .iter()
        .find(|e| e["instanceId"] == ids[2].as_str())
        .unwrap();
    assert_eq!(three["parentInstanceId"], ids[1].as_str());
    assert_eq!(three["depth"], 1);
    // outdent + step up, then an illegal mix and an illegal self-target are rejected
    let r = mv(serde_json::json!({ "instanceId": ids[2], "shift": "outdent" })).await;
    assert_eq!(r.is_error, Some(false), "{r:?}");
    let r = mv(serde_json::json!({ "instanceId": ids[2], "shift": "up" })).await;
    assert_eq!(r.is_error, Some(false), "{r:?}");
    let members = r.structured_content.as_ref().unwrap()["members"]
        .as_array()
        .unwrap()
        .clone();
    let order: Vec<&str> = members
        .iter()
        .map(|m| m["instanceId"].as_str().unwrap())
        .collect();
    let pos = |i: &String| order.iter().position(|x| x == i).unwrap();
    assert!(pos(&ids[2]) < pos(&ids[1]), "{order:?}");
    let r =
        mv(serde_json::json!({ "instanceId": ids[0], "relativeTo": ids[0], "placement": "into" }))
            .await;
    assert_eq!(r.is_error, Some(true), "{r:?}");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_container_member_add_then_remove() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    // Create a record to manage as a container member.
    let create = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/decision"),
            "fieldValues": { "title": "Container Member" }
        }),
    )
    .await;
    assert_eq!(create.is_error, Some(false));
    let instance_id = create.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();

    // Add to container.
    let add = call(
        &client,
        "container_member_add",
        serde_json::json!({
            "containerId": fx.container_id,
            "instanceId": instance_id
        }),
    )
    .await;
    assert_eq!(
        add.is_error,
        Some(false),
        "container_member_add failed: {add:?}"
    );
    let members = add.structured_content.as_ref().unwrap()["members"]
        .as_array()
        .unwrap();
    assert!(
        members
            .iter()
            .any(|m| m["instanceId"].as_str() == Some(instance_id.as_str())),
        "added instance must appear in the arrangement: {members:?}"
    );

    // Idempotent add — no error.
    let add2 = call(
        &client,
        "container_member_add",
        serde_json::json!({
            "containerId": fx.container_id,
            "instanceId": instance_id
        }),
    )
    .await;
    assert_eq!(add2.is_error, Some(false), "idempotent add must succeed");

    // Remove from container.
    let remove = call(
        &client,
        "container_member_remove",
        serde_json::json!({
            "containerId": fx.container_id,
            "instanceId": instance_id
        }),
    )
    .await;
    assert_eq!(
        remove.is_error,
        Some(false),
        "container_member_remove failed: {remove:?}"
    );
    let members_after = remove.structured_content.as_ref().unwrap()["members"]
        .as_array()
        .unwrap();
    assert!(
        !members_after
            .iter()
            .any(|m| m["instanceId"].as_str() == Some(instance_id.as_str())),
        "removed instance must not appear in the arrangement: {members_after:?}"
    );

    // Repository still consistent: no error diagnostics. Non-error
    // diagnostics (e.g. [R9]'s PACKAGE_JSON_UNPARSEABLE warning) are
    // reported without failing validate.
    let validate = call(&client, "repo_validate", serde_json::json!({})).await;
    let errors: Vec<_> = validate.structured_content.as_ref().unwrap()["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["severity"] == "error")
        .collect();
    assert_eq!(errors.len(), 0, "unexpected error diagnostics: {errors:?}");

    client.cancel().await.unwrap();
}

// ── Protocol run execution tools (#977 — follow-up to #955) ───────────────────

#[tokio::test]
async fn tool_protocol_run_create_then_get() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    let created = call(
        &client,
        "protocol_run_create",
        serde_json::json!({
            "protocolId": "proto-1",
            "protocolVersion": 1,
            "containerId": fx.container_id,
            "initialStageId": "stage-a"
        }),
    )
    .await;
    assert_eq!(created.is_error, Some(false), "create failed: {created:?}");
    let run = created.structured_content.as_ref().unwrap();
    assert_eq!(run["protocolId"], "proto-1");
    assert_eq!(run["status"], "Active");
    assert_eq!(run["stageStates"][0]["stageId"], "stage-a");
    let run_id = run["runId"].as_str().unwrap().to_string();

    let fetched = call(
        &client,
        "protocol_run_get",
        serde_json::json!({ "runId": run_id }),
    )
    .await;
    assert_eq!(fetched.is_error, Some(false), "get failed: {fetched:?}");
    assert_eq!(
        fetched.structured_content.as_ref().unwrap()["runId"],
        run_id
    );

    client.cancel().await.unwrap();
}

/// ADR-053: a tool error carries the stable `code` in `structuredContent`, through rmcp.
#[tokio::test]
async fn tool_error_carries_structured_code() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;
    let create = call(
        &client,
        "record_create",
        serde_json::json!({
            "type": format!("{NS}/decision"),
            "fieldValues": { "title": "No lifecycle" }
        }),
    )
    .await;
    let id = create.structured_content.as_ref().unwrap()["instanceId"]
        .as_str()
        .unwrap()
        .to_string();
    let r = call(
        &client,
        "record_transition",
        serde_json::json!({ "instanceId": id, "byTransition": "close" }),
    )
    .await;
    assert_eq!(r.is_error, Some(true), "{r:?}");
    let sc = r.structured_content.as_ref().unwrap();
    assert_eq!(sc["code"], "lifecycle-not-defined", "{sc}");
    assert_eq!(sc["message"].as_str().unwrap(), text_of(&r));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_protocol_run_get_unknown_id_is_tool_error() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    let result = call(
        &client,
        "protocol_run_get",
        serde_json::json!({ "runId": "no-such-run" }),
    )
    .await;
    assert_eq!(result.is_error, Some(true));
    assert!(text_of(&result).contains("no-such-run"));

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_protocol_run_advance_then_complete() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    let created = call(
        &client,
        "protocol_run_create",
        serde_json::json!({
            "protocolId": "proto-1",
            "protocolVersion": 1,
            "containerId": fx.container_id,
            "initialStageId": "stage-a"
        }),
    )
    .await;
    let run_id = created.structured_content.as_ref().unwrap()["runId"]
        .as_str()
        .unwrap()
        .to_string();

    let advanced = call(
        &client,
        "protocol_run_advance",
        serde_json::json!({
            "runId": run_id,
            "stageId": "stage-b",
            "completeCurrent": true
        }),
    )
    .await;
    assert_eq!(
        advanced.is_error,
        Some(false),
        "advance failed: {advanced:?}"
    );
    let stage_states = advanced.structured_content.as_ref().unwrap()["stageStates"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(stage_states.len(), 2);
    assert_eq!(stage_states[0]["status"], "Completed");
    assert_eq!(stage_states[1]["stageId"], "stage-b");
    assert_eq!(stage_states[1]["status"], "Active");

    let completed = call(
        &client,
        "protocol_run_complete",
        serde_json::json!({ "runId": run_id }),
    )
    .await;
    assert_eq!(
        completed.is_error,
        Some(false),
        "complete failed: {completed:?}"
    );
    assert_eq!(
        completed.structured_content.as_ref().unwrap()["status"],
        "Completed"
    );

    // A Completed run cannot be advanced or completed again — the
    // service-level state-machine guard, proven red here on purpose.
    let re_advance = call(
        &client,
        "protocol_run_advance",
        serde_json::json!({ "runId": run_id, "stageId": "stage-c", "completeCurrent": false }),
    )
    .await;
    assert_eq!(
        re_advance.is_error,
        Some(true),
        "advancing a Completed run must be rejected"
    );

    let re_complete = call(
        &client,
        "protocol_run_complete",
        serde_json::json!({ "runId": run_id }),
    )
    .await;
    assert_eq!(
        re_complete.is_error,
        Some(true),
        "completing an already-Completed run must be rejected"
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_protocol_run_abandon_then_reject_reabandon() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    let created = call(
        &client,
        "protocol_run_create",
        serde_json::json!({
            "protocolId": "proto-1",
            "protocolVersion": 1,
            "containerId": fx.container_id
        }),
    )
    .await;
    let run_id = created.structured_content.as_ref().unwrap()["runId"]
        .as_str()
        .unwrap()
        .to_string();

    let abandoned = call(
        &client,
        "protocol_run_abandon",
        serde_json::json!({ "runId": run_id }),
    )
    .await;
    assert_eq!(
        abandoned.is_error,
        Some(false),
        "abandon failed: {abandoned:?}"
    );
    assert_eq!(
        abandoned.structured_content.as_ref().unwrap()["status"],
        "Abandoned"
    );

    let re_abandon = call(
        &client,
        "protocol_run_abandon",
        serde_json::json!({ "runId": run_id }),
    )
    .await;
    assert_eq!(
        re_abandon.is_error,
        Some(true),
        "abandoning an already-Abandoned run must be rejected"
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_protocol_run_list_filters_by_status_and_protocol() {
    let fx = make_lifecycle_fixture();
    let client = connect(&fx.base).await;

    let active = call(
        &client,
        "protocol_run_create",
        serde_json::json!({
            "protocolId": "proto-active",
            "protocolVersion": 1,
            "containerId": fx.container_id
        }),
    )
    .await;
    let active_id = active.structured_content.as_ref().unwrap()["runId"]
        .as_str()
        .unwrap()
        .to_string();

    let completed = call(
        &client,
        "protocol_run_create",
        serde_json::json!({
            "protocolId": "proto-completed",
            "protocolVersion": 1,
            "containerId": fx.container_id
        }),
    )
    .await;
    let completed_id = completed.structured_content.as_ref().unwrap()["runId"]
        .as_str()
        .unwrap()
        .to_string();
    call(
        &client,
        "protocol_run_complete",
        serde_json::json!({ "runId": completed_id }),
    )
    .await;

    let all = call(&client, "protocol_run_list", serde_json::json!({})).await;
    assert_eq!(all.is_error, Some(false));
    assert_eq!(
        all.structured_content.as_ref().unwrap()["runs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let active_only = call(
        &client,
        "protocol_run_list",
        serde_json::json!({ "status": "Active" }),
    )
    .await;
    let runs = active_only.structured_content.as_ref().unwrap()["runs"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["runId"], active_id);

    let by_protocol = call(
        &client,
        "protocol_run_list",
        serde_json::json!({ "protocolId": "proto-completed" }),
    )
    .await;
    let runs = by_protocol.structured_content.as_ref().unwrap()["runs"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["runId"], completed_id);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_reach_walks_hops_and_matches_service() {
    let fx = make_fixture();
    let client = connect(&fx).await;
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|t| t.name == "reach"));
    let mut ids = vec![];
    for i in 0..3 {
        let created = call(
            &client,
            "note_create",
            serde_json::json!({
                "title": format!("Note {i}"),
                "sections": [{ "name": "body", "content": "x", "label": "Body" }]
            }),
        )
        .await;
        ids.push(
            created.structured_content.unwrap()["instanceId"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    for (s, t) in [(0, 1), (1, 2)] {
        let r = call(
            &client,
            "relation_create",
            serde_json::json!({
                "relationType": "depends-on",
                "sourceInstanceId": ids[s],
                "targetInstanceId": ids[t]
            }),
        )
        .await;
        assert_eq!(r.is_error, Some(false), "{r:?}");
    }
    let two = call(
        &client,
        "reach",
        serde_json::json!({ "startIds": [ids[0]], "maxHops": 2, "direction": "out" }),
    )
    .await;
    assert_eq!(two.is_error, Some(false), "{two:?}");
    let s = two.structured_content.as_ref().unwrap();
    assert_eq!(s["totalReached"], 2);
    assert_eq!(s["reached"][1]["neighbour"]["instanceId"], ids[2]);
    assert_eq!(s["reached"][1]["via"]["from"], ids[1]);
    // The tool is the core service, serialised, with the adapter's limit cap of 50.
    let store = FileStore::new(fx.dir.path());
    let direct = srs_repository::context_query_service::reach(
        &store,
        srs_repository::context_query_service::ReachQuery {
            start_ids: vec![ids[0].clone()],
            max_hops: Some(2),
            direction: Some(srs_repository::context_query_service::EdgeDirection::Out),
            limit: Some(50),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(s, &serde_json::to_value(&direct).unwrap());
    let empty = call(&client, "reach", serde_json::json!({ "startIds": [] })).await;
    assert_eq!(empty.is_error, Some(true));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_neighbours_pages_filters_and_matches_service() {
    let fx = make_fixture();
    let client = connect(&fx).await;
    let mut ids = vec![];
    for i in 0..4 {
        let created = call(
            &client,
            "note_create",
            serde_json::json!({
                "title": format!("Note {i}"),
                "sections": [{ "name": "body", "content": "x", "label": "Body" }]
            }),
        )
        .await;
        ids.push(
            created.structured_content.unwrap()["instanceId"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    // ids[0] is the hub: one outbound edge, two inbound.
    for (s, t) in [(0, 1), (2, 0), (3, 0)] {
        let r = call(
            &client,
            "relation_create",
            serde_json::json!({
                "relationType": "depends-on",
                "sourceInstanceId": ids[s],
                "targetInstanceId": ids[t]
            }),
        )
        .await;
        assert_eq!(r.is_error, Some(false), "{r:?}");
    }
    let n = |extra: serde_json::Value| {
        let client = &client;
        let mut v = serde_json::json!({ "instanceId": ids[0] });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        async move { call(client, "neighbours", v).await }
    };

    let all = n(serde_json::json!({})).await;
    let s = all.structured_content.as_ref().unwrap();
    assert_eq!(s["total"], 3);
    assert_eq!(s["neighbours"].as_array().unwrap().len(), 3);
    // The tool is the core service, serialised.
    let store = FileStore::new(fx.dir.path());
    let direct = srs_repository::context_query_service::list_neighbours(
        &store,
        srs_repository::context_query_service::NeighboursQuery {
            instance_id: ids[0].clone(),
            relation_type: None,
            direction: None,
        },
        srs_repository::context_query_service::NeighboursPage {
            limit: Some(25),
            offset: 0,
        },
    )
    .unwrap();
    assert_eq!(s, &serde_json::to_value(&direct).unwrap());
    // Neighbours carry id/label, never the record.
    assert!(s["neighbours"][0]["neighbour"]["label"].is_string());
    assert!(s["neighbours"][0]["neighbour"].get("sections").is_none());

    let page = n(serde_json::json!({ "limit": 1, "offset": 2 })).await;
    let p = page.structured_content.unwrap();
    assert_eq!(
        (
            p["total"].as_u64(),
            p["neighbours"].as_array().unwrap().len()
        ),
        (Some(3), 1)
    );
    let beyond = n(serde_json::json!({ "offset": 99 })).await;
    assert_eq!(
        beyond.structured_content.unwrap()["neighbours"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    let out = n(serde_json::json!({ "direction": "out" })).await;
    let o = out.structured_content.unwrap();
    assert_eq!(o["total"], 1);
    assert_eq!(o["neighbours"][0]["neighbour"]["instanceId"], ids[1]);
    let none = n(serde_json::json!({ "relationType": "refines" })).await;
    assert_eq!(none.structured_content.unwrap()["total"], 0);

    let missing = call(
        &client,
        "neighbours",
        serde_json::json!({ "instanceId": "nope" }),
    )
    .await;
    assert_eq!(missing.is_error, Some(true));
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn tool_similar_matches_service_and_excludes_source() {
    let fx = make_fixture();
    let client = connect(&fx).await;
    let mut ids = vec![];
    for (title, body) in [
        ("Wombat habitat", "wombat burrow habitat drainage"),
        ("Burrow drainage", "wombat burrow flooding"),
        ("Budget", "quarterly spend review"),
    ] {
        let created = call(
            &client,
            "note_create",
            serde_json::json!({ "title": title, "sections": [{ "name": "body", "content": body, "label": "Body" }] }),
        )
        .await;
        ids.push(
            created.structured_content.unwrap()["instanceId"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    let r = call(
        &client,
        "similar",
        serde_json::json!({ "instanceId": ids[0] }),
    )
    .await;
    assert_eq!(r.is_error, Some(false), "{r:?}");
    let store = FileStore::new(fx.dir.path());
    let direct = discovery_service::similar(
        &store,
        &ids[0],
        DiscoveryQuery::default(),
        FindPage {
            limit: Some(25),
            rank: true,
            by_type_limit: None,
            ..Default::default()
        },
    )
    .unwrap();
    // (f32 scores re-serialise at slightly different f64 digits, so compare the shape, not bytes.)
    let got = r.structured_content.as_ref().unwrap();
    assert_eq!(got["total"], direct.total);
    assert_eq!(
        got["hits"][0]["instanceId"],
        direct.hits[0].instance_id.as_str()
    );
    let hits = direct
        .hits
        .iter()
        .map(|h| h.instance_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(hits, vec![ids[1].as_str()]);
}

/// RFC-056 (srs-rust#1240): `find` takes `fieldFilters`; a malformed filter is a tool
/// error with its stable code, and an unknown fieldId selects nothing with a warning.
#[tokio::test]
async fn tool_find_field_filters_refuse_and_warn() {
    let fx = make_fixture();
    let client = connect(&fx).await;
    let tools = client.list_tools(None).await.unwrap().tools;
    for name in ["find", "similar"] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        assert!(
            tool.input_schema
                .get("properties")
                .and_then(|p| p.get("fieldFilters"))
                .is_some(),
            "{name} exposes fieldFilters"
        );
    }
    let malformed = call(
        &client,
        "find",
        serde_json::json!({ "fieldFilters": [{ "in": ["x"] }] }),
    )
    .await;
    assert_eq!(malformed.is_error, Some(true), "{malformed:?}");
    assert_eq!(
        malformed.structured_content.as_ref().unwrap()["code"],
        "query-filter-malformed"
    );
    let unknown = call(
        &client,
        "find",
        serde_json::json!({ "fieldFilters": [{ "fieldId": "00000000-0000-4000-8000-00000000dead", "missing": true }] }),
    )
    .await;
    assert_eq!(unknown.is_error, Some(false), "{unknown:?}");
    let sc = unknown.structured_content.as_ref().unwrap();
    assert_eq!(sc["total"], 0, "{sc}");
    assert!(
        sc["diagnostics"].to_string().contains("names no Field"),
        "{sc}"
    );
    client.cancel().await.unwrap();
}
