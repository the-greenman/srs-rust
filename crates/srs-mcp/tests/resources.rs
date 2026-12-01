//! Phase 2 integration tests: the read surface, exercised through a real
//! rmcp client over an in-process duplex transport.
//!
//! Fixture repos are created inline per test with `srs-repository` writer
//! services in a tempdir — one fixture per test for isolation.

use rmcp::model::ReadResourceRequestParams;
use rmcp::ServiceExt;
use srs_mcp::SrsMcpServer;
use srs_mcp_core::srs_resources;
use srs_repository::agent_index_service::build_agent_index;
use srs_repository::analysis::build_repo_map;
use srs_repository::container_view_service::{resolve_container_view, ResolveContainerViewInput};
use srs_repository::package_service::{
    create_field_normalized, create_relation_type_normalized, create_type_normalized,
    list_relation_types_filtered, RelationTypeListFilter,
};
use srs_repository::protocol_service::{create_protocol, list_protocol_stages, list_protocols};
use srs_repository::record_store::get_record_by_id;
use srs_repository::render_service::{render_composition, RenderCompositionOptions};
use srs_repository::repository_lifecycle::{
    create_repository_with_intent, InitializeRepositoryInput, PrimaryPackageMetadata,
    RepositoryMetadata,
};
use srs_repository::repository_navigation_service::repository_navigation;
use srs_repository::store::FileStore;
use srs_repository::tree_service::{build_tree, TreeOptions};
use srs_repository::type_schema_service::{type_schema, TypeSchemaInput};
use srs_repository::view_service::create_composition_normalized;

struct Fixture {
    #[allow(dead_code)]
    dir: tempfile::TempDir,
    repo_id: String,
    identity_id: String,
    view_id: String,
    container_id: String,
    type_id: String,
    protocol_id: String,
}

fn make_fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let result = create_repository_with_intent(
        &store,
        &InitializeRepositoryInput {
            repository: RepositoryMetadata {
                repository_id: uuid::Uuid::new_v4().to_string(),
                namespace: "com.example.mcptest".into(),
                srs_version: "2.0-draft".into(),
                title: Some("MCP Test Repo".into()),
                description: Some("Fixture repository for srs-mcp tests".into()),
            },
            primary_package: PrimaryPackageMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                namespace: "com.example.mcptest".into(),
                name: "fixture".into(),
                version: "1.0.0".into(),
            },
        },
    )
    .unwrap();

    // SectionSource::FixedInstances is retired (srs decision 4f1e12e5's P6
    // small-surface removals, srs#444) — container-subset over the scaffolded
    // root container (which already carries the identity instance as a
    // member, RFC-013) is the equivalent, still-valid source.
    let root_container_id = srs_repository::store::RepositoryStore::load_manifest(&store)
        .unwrap()
        .root_container_id()
        .unwrap()
        .to_string();

    let view_id = uuid::Uuid::new_v4().to_string();
    create_composition_normalized(
        &store,
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/composition.json",
            "id": view_id,
            "namespace": "com.example.mcptest",
            "name": "test-view",
            "version": 1,
            "sections": [{
                "sectionId": "s1",
                "title": "Identity",
                "order": 1,
                "source": {
                    "type": "container-subset",
                    "containerId": root_container_id
                }
            }]
        }),
        None,
    )
    .unwrap();

    // One authored type with a guidance-carrying required field, so the
    // type-discovery resources have something real to enumerate and read.
    let field_id = uuid::Uuid::new_v4().to_string();
    create_field_normalized(
        &store,
        serde_json::json!({
            "id": field_id,
            "namespace": "com.example.mcptest",
            "name": "title",
            "version": 1,
            "valueType": "string",
            "aiGuidance": {
                "purpose": "A short, specific title for the decision.",
                "negativeGuidance": "Avoid generic phrasing."
            }
        }),
        None,
    )
    .unwrap();
    let type_id = uuid::Uuid::new_v4().to_string();
    create_type_normalized(
        &store,
        serde_json::json!({
            "id": type_id,
            "namespace": "com.example.mcptest",
            "name": "decision",
            "version": 1,
            "fields": [{ "fieldId": field_id, "order": 1, "required": true }]
        }),
        None,
    )
    .unwrap();

    // One Protocol targeting that type, with a dependsOn chain authored out
    // of order so the definition resource's stage sort is observable (#955).
    let protocol_id = uuid::Uuid::new_v4().to_string();
    create_protocol(
        &store,
        serde_json::json!({
            "id": protocol_id,
            "namespace": "com.example.mcptest",
            "name": "decision-walk",
            "version": 1,
            "targetType": type_id,
            "stages": [
                { "stageId": "s2", "name": "Decide", "order": 2, "dependsOn": ["s1"] },
                { "stageId": "s1", "name": "Frame", "order": 1, "dependsOn": [] }
            ]
        }),
        None,
    )
    .unwrap();

    let manifest = srs_repository::store::RepositoryStore::load_manifest(&store).unwrap();
    let container_id = manifest.root_container_id().unwrap().to_string();

    Fixture {
        dir,
        repo_id: result.repository_id,
        identity_id: result.identity_instance_id.expect("identity scaffolded"),
        view_id,
        container_id,
        type_id,
        protocol_id,
    }
}

/// Start the server over one end of a duplex pipe; return a connected client.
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

fn store_for(fixture: &Fixture) -> FileStore {
    FileStore::new(fixture.dir.path())
}

#[tokio::test]
async fn list_resources_enumerates_containers_and_views() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let listed = client.list_resources(None).await.unwrap().resources;
    let uris: Vec<&str> = listed.iter().map(|r| r.uri.as_str()).collect();

    assert!(uris.contains(&format!("srs://{}/map", fx.repo_id).as_str()));
    assert!(uris.contains(&format!("srs://{}/navigation", fx.repo_id).as_str()));
    assert!(uris.contains(&format!("srs://{}/tree", fx.repo_id).as_str()));
    assert!(uris.contains(&format!("srs://{}/agent-index", fx.repo_id).as_str()));
    assert!(uris.contains(&format!("srs://{}/container/{}", fx.repo_id, fx.container_id).as_str()));
    assert!(uris.contains(&format!("srs://{}/composition/{}", fx.repo_id, fx.view_id).as_str()));

    // Container resource is named by its title; view by namespace-qualified name.
    let container = listed
        .iter()
        .find(|r| r.uri.ends_with(&fx.container_id))
        .unwrap();
    assert_eq!(container.name, "MCP Test Repo");
    let view = listed
        .iter()
        .find(|r| r.uri.ends_with(&fx.view_id))
        .unwrap();
    assert_eq!(view.name, "com.example.mcptest/test-view");

    // Records are exposed via template, not enumerated; types get both a
    // template and concrete enumeration.
    let templates = client
        .list_resource_templates(None)
        .await
        .unwrap()
        .resource_templates;
    assert_eq!(templates.len(), 6);
    let tmpl_uris: Vec<&str> = templates.iter().map(|t| t.uri_template.as_str()).collect();
    assert!(tmpl_uris.contains(&format!("srs://{}/record/{{instanceId}}", fx.repo_id).as_str()));
    assert!(tmpl_uris.contains(&format!("srs://{}/type/{{typeId}}", fx.repo_id).as_str()));
    assert!(tmpl_uris.contains(&format!("srs://{}/protocol/{{protocolId}}", fx.repo_id).as_str()));
    assert!(tmpl_uris.contains(&format!("srs://{}/attachment/{{documentId}}", fx.repo_id).as_str()));
    assert!(tmpl_uris.contains(
        &format!(
            "srs://{}/tree/{{instanceId}}{{?maxDepth,relationType,typeFilter}}",
            fx.repo_id
        )
        .as_str()
    ));
    assert!(tmpl_uris.contains(
        &format!(
            "srs://{}/context/{{containerId}}/{{instanceId}}{{?excludeRelationCategories,projection,format}}",
            fx.repo_id
        )
        .as_str()
    ));

    // Protocols: one list resource plus one concrete resource per definition.
    assert!(uris.contains(&format!("srs://{}/protocol", fx.repo_id).as_str()));
    let proto = listed
        .iter()
        .find(|r| r.uri.ends_with(&fx.protocol_id))
        .unwrap();
    assert_eq!(proto.name, "com.example.mcptest/decision-walk");

    client.cancel().await.unwrap();
}

/// The native rmcp model must carry the core's JSON catalogue losslessly: the
/// stdio server serves exactly what the browser dispatcher serves.
#[test]
fn core_resource_catalogue_round_trips_through_rmcp_models() {
    let fx = make_fixture();
    let store = store_for(&fx);
    let core = srs_resources::list_resources(&store, &fx.repo_id).unwrap();
    let native: rmcp::model::ListResourcesResult = serde_json::from_value(core.clone()).unwrap();
    assert_eq!(serde_json::to_value(native).unwrap(), core);
}

async fn read_text(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    uri: String,
) -> (Option<String>, String) {
    let result = client
        .read_resource(ReadResourceRequestParams::new(uri.clone()))
        .await
        .unwrap();
    match &result.contents[0] {
        rmcp::model::ResourceContents::TextResourceContents {
            uri: u,
            mime_type,
            text,
            ..
        } => {
            assert_eq!(u, &uri);
            (mime_type.clone(), text.clone())
        }
        other => panic!("expected text contents, got {other:?}"),
    }
}

#[tokio::test]
async fn read_record_resolves_a_tier0_note() {
    let fx = make_fixture();
    std::fs::create_dir_all(fx.dir.path().join("records/notes")).unwrap();
    let note_id = uuid::Uuid::new_v4().to_string();
    std::fs::write(
        fx.dir.path().join(format!("records/notes/{note_id}.json")),
        serde_json::json!({
            "instanceId": note_id,
            "title": "A note",
            "sections": [{"name": "body", "content": "hello"}]
        })
        .to_string(),
    )
    .unwrap();
    let client = connect(&fx).await;
    let (_, text) = read_text(&client, format!("srs://{}/record/{}", fx.repo_id, note_id)).await;
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["instanceId"], note_id.as_str());
    assert_eq!(v["title"], "A note");
    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_record_matches_service_output() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let (mime, text) = read_text(
        &client,
        format!("srs://{}/record/{}", fx.repo_id, fx.identity_id),
    )
    .await;
    assert_eq!(mime.as_deref(), Some("application/json"));

    let record = get_record_by_id(&store_for(&fx), &fx.identity_id)
        .unwrap()
        .expect("identity record exists");
    assert_eq!(text, serde_json::to_string(&record).unwrap());

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_context_exclude_categories_matches_service_and_rejects_unknown() {
    use srs_core::types::relation_type_definition::RelationTypeCategory::{Composition, Sequence};
    use srs_repository::context_query_service::{get_record_context, RecordContextQuery};
    let fx = make_fixture();
    let client = connect(&fx).await;

    let (_, text) = read_text(
        &client,
        format!(
            "srs://{}/context/{}?excludeRelationCategories=composition,sequence",
            fx.repo_id, fx.identity_id
        ),
    )
    .await;
    let expected = get_record_context(
        &store_for(&fx),
        RecordContextQuery {
            record_id: fx.identity_id.clone(),
            container_id: None,
            exclude_relation_categories: vec![Composition, Sequence],
            projection: Default::default(),
        },
    )
    .unwrap();
    assert_eq!(text, serde_json::to_string(&expected).unwrap());

    let err = client
        .read_resource(ReadResourceRequestParams::new(format!(
            "srs://{}/context/{}?excludeRelationCategories=nope",
            fx.repo_id, fx.identity_id
        )))
        .await;
    assert!(err.is_err());

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_context_projection_and_markdown_match_service() {
    use srs_repository::context_query_service::{
        get_record_context, render_record_context_markdown, ContextProjection, RecordContextQuery,
    };
    let fx = make_fixture();
    let client = connect(&fx).await;
    let q = |projection| RecordContextQuery {
        record_id: fx.identity_id.clone(),
        container_id: None,
        exclude_relation_categories: vec![],
        projection,
    };

    let (mime, text) = read_text(
        &client,
        format!(
            "srs://{}/context/{}?projection=card",
            fx.repo_id, fx.identity_id
        ),
    )
    .await;
    assert_eq!(mime.as_deref(), Some("application/json"));
    let expected = get_record_context(&store_for(&fx), q(ContextProjection::Card)).unwrap();
    assert_eq!(text, serde_json::to_string(&expected).unwrap());

    let (mime, md) = read_text(
        &client,
        format!(
            "srs://{}/context/{}?format=markdown",
            fx.repo_id, fx.identity_id
        ),
    )
    .await;
    assert_eq!(mime.as_deref(), Some("text/markdown"));
    let expected = render_record_context_markdown(&store_for(&fx), q(ContextProjection::Full));
    assert_eq!(md, expected.unwrap());

    let err = client
        .read_resource(ReadResourceRequestParams::new(format!(
            "srs://{}/context/{}?projection=compact",
            fx.repo_id, fx.identity_id
        )))
        .await;
    assert!(err.is_err());

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_map_navigation_container_match_service_output() {
    let fx = make_fixture();
    let client = connect(&fx).await;
    let store = store_for(&fx);

    let (mime, text) = read_text(&client, format!("srs://{}/map", fx.repo_id)).await;
    assert_eq!(mime.as_deref(), Some("application/json"));
    assert_eq!(
        text,
        serde_json::to_string(&build_repo_map(&store).unwrap()).unwrap()
    );

    let (_, nav_text) = read_text(&client, format!("srs://{}/navigation", fx.repo_id)).await;
    assert_eq!(
        nav_text,
        serde_json::to_string(&repository_navigation(&store).unwrap()).unwrap()
    );

    let (_, container_text) = read_text(
        &client,
        format!("srs://{}/container/{}", fx.repo_id, fx.container_id),
    )
    .await;
    let expected = resolve_container_view(
        &store,
        ResolveContainerViewInput {
            container_id: fx.container_id.clone(),
            view_id: None,
        },
    )
    .unwrap();
    assert_eq!(container_text, serde_json::to_string(&expected).unwrap());

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_view_renders_markdown() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let (mime, text) = read_text(
        &client,
        format!("srs://{}/composition/{}", fx.repo_id, fx.view_id),
    )
    .await;
    assert_eq!(mime.as_deref(), Some("text/markdown"));

    let expected = render_composition(RenderCompositionOptions {
        store: &store_for(&fx),
        view_id: &fx.view_id,
        format: Some("markdown"),
        theme_variant: None,
        container_id: None,
        instance_id_filter: None,
        exclude_instance_ids: &[],
        section: None,
        emit_ids: false,
    })
    .unwrap();
    assert_eq!(text, expected.rendered);

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_unknown_record_is_mcp_error() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let missing = uuid::Uuid::new_v4().to_string();
    let err = client
        .read_resource(ReadResourceRequestParams::new(format!(
            "srs://{}/record/{}",
            fx.repo_id, missing
        )))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("resource not found"), "got: {msg}");

    // Malformed URI → error, not a crash; server still answers afterwards.
    let err = client
        .read_resource(ReadResourceRequestParams::new(format!(
            "srs://{}/bogus/kind/extra",
            fx.repo_id
        )))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("invalid srs:// uri"), "got: {err}");

    let after = client.list_resources(None).await.unwrap();
    assert!(!after.resources.is_empty());

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn list_resources_enumerates_types() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let listed = client.list_resources(None).await.unwrap().resources;
    let type_res = listed
        .iter()
        .find(|r| r.uri == format!("srs://{}/type/{}", fx.repo_id, fx.type_id))
        .expect("type resource enumerated");
    assert_eq!(type_res.name, "com.example.mcptest/decision");

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_type_schema_matches_service_output() {
    let fx = make_fixture();
    let client = connect(&fx).await;

    let (mime, text) =
        read_text(&client, format!("srs://{}/type/{}", fx.repo_id, fx.type_id)).await;
    assert_eq!(mime.as_deref(), Some("application/json"));

    let expected = type_schema(
        &store_for(&fx),
        TypeSchemaInput {
            type_id: fx.type_id.clone(),
            type_version: None,
        },
    )
    .unwrap();
    // Pretty-printed byte-equality with the service result — not compact.
    assert_eq!(text, serde_json::to_string(&expected).unwrap());
    // RFC-039: schema keys are Field.name; RFC-053 [R1]: x-srs-field-id rides beside it.
    assert!(
        text.contains("x-srs-field-id"),
        "x-srs-field-id must be emitted (RFC-053 [R1])"
    );
    assert!(
        text.contains("\"title\""),
        "schema properties are keyed by field name"
    );
    assert!(
        text.contains("x-srs-ai-guidance") || text.contains("Avoid generic phrasing"),
        "schema must surface the field's aiGuidance"
    );

    // Unknown typeId → MCP error carrying the service's TypeNotFound message.
    let missing = uuid::Uuid::new_v4().to_string();
    let err = client
        .read_resource(ReadResourceRequestParams::new(format!(
            "srs://{}/type/{}",
            fx.repo_id, missing
        )))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.to_lowercase().contains("not found") || msg.contains(&missing),
        "expected TypeNotFound surface, got: {msg}"
    );

    client.cancel().await.unwrap();
}

#[tokio::test]
async fn read_protocol_list_and_definition_match_service_output() {
    let fx = make_fixture();
    let client = connect(&fx).await;
    let store = store_for(&fx);

    let (mime, text) = read_text(&client, format!("srs://{}/protocol", fx.repo_id)).await;
    assert_eq!(mime.as_deref(), Some("application/json"));
    let listed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        listed["protocols"],
        serde_json::to_value(list_protocols(&store).unwrap()).unwrap()
    );
    assert_eq!(listed["protocols"][0]["targetType"], fx.type_id);
    assert_eq!(listed["protocols"][0]["stageCount"], 2);

    let (_, text) = read_text(
        &client,
        format!("srs://{}/protocol/{}", fx.repo_id, fx.protocol_id),
    )
    .await;
    let def: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(def["protocol"]["id"], fx.protocol_id);
    assert_eq!(
        def["stages"],
        serde_json::to_value(list_protocol_stages(&store, &fx.protocol_id).unwrap()).unwrap()
    );
    // Stored out of order; served in `order` so dependsOn resolves forward.
    assert_eq!(def["stages"][0]["stageId"], "s1");
    assert_eq!(def["stages"][1]["dependsOn"][0], "s1");

    let err = client
        .read_resource(ReadResourceRequestParams::new(format!(
            "srs://{}/protocol/{}",
            fx.repo_id,
            uuid::Uuid::new_v4()
        )))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("resource not found"), "got: {err}");

    client.cancel().await.unwrap();
}

/// srs-rust#949: `tree`, `tree/{instanceId}` and `agent-index` serialize the
/// service result verbatim, and a container member that roots a sub-container
/// carries `sectionContainerId` (the descent hook).
#[tokio::test]
async fn read_tree_agent_index_and_descent_hook() {
    let fx = make_fixture();
    let store = store_for(&fx);

    // A sub-container rooted at the identity record, which is itself a member
    // of the scaffolded root container — the shape an agent descends through.
    let sub = srs_repository::container_service::create_container(
        &store,
        srs_core::types::container::Container {
            container_id: uuid::Uuid::new_v4().to_string(),
            title: "Sub".into(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            anchor_instance_id: Some(fx.identity_id.clone()),
            member_instance_ids: Some(srs_core::types::container::entries([fx
                .identity_id
                .clone()])),
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        },
    )
    .unwrap();

    let client = connect(&fx).await;

    let (mime, text) = read_text(&client, format!("srs://{}/tree", fx.repo_id)).await;
    assert_eq!(mime.as_deref(), Some("application/json"));
    let expected = build_tree(&store, TreeOptions::default()).unwrap();
    assert_eq!(text, serde_json::to_string(&expected).unwrap());
    assert!(text.contains("\"cyclePruned\""), "camelCase keys: {text}");

    let (_, sub_text) = read_text(
        &client,
        format!("srs://{}/tree/{}", fx.repo_id, fx.identity_id),
    )
    .await;
    let expected = build_tree(
        &store,
        TreeOptions {
            root_ids: Some(vec![fx.identity_id.clone()]),
            ..TreeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(sub_text, serde_json::to_string(&expected).unwrap());
    let parsed: serde_json::Value = serde_json::from_str(&sub_text).unwrap();
    assert_eq!(parsed["roots"][0]["instanceId"], fx.identity_id);

    // #1229: query params reach `build_tree`; a bad query is refused.
    let (_, bounded) = read_text(
        &client,
        format!(
            "srs://{}/tree?maxDepth=0&relationType=depends-on",
            fx.repo_id
        ),
    )
    .await;
    let expected = build_tree(
        &store,
        TreeOptions {
            max_depth: Some(0),
            relation_type: "depends-on".into(),
            ..TreeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(bounded, serde_json::to_string(&expected).unwrap());
    assert!(client
        .read_resource(rmcp::model::ReadResourceRequestParams::new(format!(
            "srs://{}/tree?maxDepth=x",
            fx.repo_id
        )))
        .await
        .is_err());

    let (_, idx_text) = read_text(&client, format!("srs://{}/agent-index", fx.repo_id)).await;
    assert_eq!(
        idx_text,
        serde_json::to_string(&build_agent_index(&store).unwrap()).unwrap()
    );

    // srs-rust#1275: the query maps to `build_agent_index_with`; bad queries are refused.
    let (_, trimmed_text) = read_text(
        &client,
        format!(
            "srs://{}/agent-index?excludeCoreTypes=true&noCounts=true",
            fx.repo_id
        ),
    )
    .await;
    let opts = srs_repository::agent_index_service::AgentIndexOptions {
        exclude_core_types: true,
        no_counts: true,
    };
    assert_eq!(
        trimmed_text,
        serde_json::to_string(
            &srs_repository::agent_index_service::build_agent_index_with(&store, &opts).unwrap()
        )
        .unwrap()
    );
    for bad in ["bogus=1", "noCounts=true&noCounts=true"] {
        assert!(client
            .read_resource(rmcp::model::ReadResourceRequestParams::new(format!(
                "srs://{}/agent-index?{bad}",
                fx.repo_id
            )))
            .await
            .is_err());
    }

    let (_, container_text) = read_text(
        &client,
        format!("srs://{}/container/{}", fx.repo_id, fx.container_id),
    )
    .await;
    let view: serde_json::Value = serde_json::from_str(&container_text).unwrap();
    let member = view["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["instanceId"] == fx.identity_id)
        .expect("identity is a root-container member");
    assert_eq!(member["sectionContainerId"], sub.container_id);

    client.cancel().await.unwrap();
}

/// #1251: the relation-types resource lists every installed type (an unused package type and
/// the core types), equals the service WASM uses, is enumerated, and is named by agent-index.
#[tokio::test]
async fn read_relation_types_lists_installed_unused_and_core_types() {
    let fx = make_fixture();
    let store = store_for(&fx);
    create_relation_type_normalized(
        &store,
        serde_json::json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "version": 1,
            "key": "com.example.mcptest/bears-on",
            "namespace": "com.example.mcptest",
            "label": "Bears on",
            "description": "Never used by any relation",
            "category": "dependency"
        }),
        None,
    )
    .unwrap();
    let client = connect(&fx).await;
    let uri = format!("srs://{}/relation-types", fx.repo_id);

    let listed = client.list_resources(None).await.unwrap().resources;
    assert!(listed.iter().any(|r| r.uri == uri));

    let (_, text) = read_text(&client, uri.clone()).await;
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        body["relationTypes"],
        serde_json::to_value(
            list_relation_types_filtered(&store, RelationTypeListFilter::default()).unwrap()
        )
        .unwrap()
    );
    let keys: Vec<&str> = body["relationTypes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert!(keys.contains(&"com.example.mcptest/bears-on"), "{keys:?}");
    assert!(keys.contains(&"contains"), "core types listed: {keys:?}");

    let (_, idx_text) = read_text(&client, format!("srs://{}/agent-index", fx.repo_id)).await;
    let idx: serde_json::Value = serde_json::from_str(&idx_text).unwrap();
    assert_eq!(idx["relationTypesUri"], uri);

    client.cancel().await.unwrap();
}

/// srs-rust#1255: `composition/{id}?containerId=&excludeInstanceId=` is a pass-through to
/// `render_composition`. Essay shape: container-subset, arranged, no literal containerId,
/// a paragraph view, an anchor record whose type has an identity field.
#[tokio::test]
async fn read_composition_renders_for_container_and_exclude() {
    use srs_repository::container_service::create_container;
    use srs_repository::record_store::create_record;
    use srs_repository::view_service::create_view_normalized;

    let fx = make_fixture();
    let store = store_for(&fx);
    let new_id = || uuid::Uuid::new_v4().to_string();
    let ns = "com.example.mcptest";
    let (f_etitle, f_ptitle, f_body) = (new_id(), new_id(), new_id());
    for (id, name) in [
        (&f_etitle, "etitle"),
        (&f_ptitle, "ptitle"),
        (&f_body, "pbody"),
    ] {
        create_field_normalized(
            &store,
            serde_json::json!({"id": id, "namespace": ns, "name": name, "version": 1, "valueType": "string",
                "aiGuidance": {"purpose": "Fixture text."}}),
            None,
        )
        .unwrap();
    }
    let (t_essay, t_para) = (new_id(), new_id());
    create_type_normalized(
        &store,
        serde_json::json!({"id": t_essay, "namespace": ns, "name": "essay", "version": 1,
            "identityFieldId": f_etitle,
            "fields": [{"fieldId": f_etitle, "order": 1, "required": true}]}),
        None,
    )
    .unwrap();
    create_type_normalized(
        &store,
        serde_json::json!({"id": t_para, "namespace": ns, "name": "paragraph", "version": 1,
            "fields": [{"fieldId": f_ptitle, "order": 1, "required": false},
                       {"fieldId": f_body, "order": 2, "required": true}]}),
        None,
    )
    .unwrap();
    let para_view = new_id();
    create_view_normalized(
        &store,
        serde_json::json!({"$schema": "https://srs.semanticops.com/schema/2.0/view.json", "id": para_view, "namespace": ns, "name": "paragraph-view", "version": 1,
            "compatibleTypes": [format!("{ns}/paragraph")],
            "fieldViews": [
                {"fieldId": f_ptitle, "order": 0, "required": false, "visible": true,
                 "displayHint": "de-emphasised", "labelMode": "none"},
                {"fieldId": f_body, "order": 1, "required": true, "visible": true, "labelMode": "none"}]}),
        None,
    )
    .unwrap();
    let comp_id = new_id();
    create_composition_normalized(
        &store,
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/composition.json",
            "id": comp_id, "namespace": ns, "name": "essay-like", "version": 1,
            "sections": [{"sectionId": "essay", "order": 0,
                "source": {"type": "container-subset"},
                "renderViewId": para_view,
                "ordering": {"source": "arranged"}}]}),
        None,
    )
    .unwrap();

    let fv = |v: serde_json::Value| serde_json::from_value(v).unwrap();
    let anchor = create_record(
        &store,
        &t_essay,
        1,
        fv(serde_json::json!({"etitle": "Anchor Title"})),
        None,
        None,
    )
    .unwrap();
    let p1 = create_record(
        &store,
        &t_para,
        1,
        fv(serde_json::json!({"ptitle": "LeadOne", "pbody": "Body one."})),
        None,
        None,
    )
    .unwrap();
    let p2 = create_record(
        &store,
        &t_para,
        1,
        fv(serde_json::json!({"pbody": "Body two."})),
        None,
        None,
    )
    .unwrap();
    let container_id = new_id();
    create_container(
        &store,
        srs_core::types::container::Container {
            container_id: container_id.clone(),
            title: "Essay Container".into(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            anchor_instance_id: Some(anchor.instance_id.clone()),
            member_instance_ids: Some(srs_core::types::container::entries([
                anchor.instance_id.clone(),
                p1.instance_id.clone(),
                p2.instance_id.clone(),
            ])),
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        },
    )
    .unwrap();

    let client = connect(&fx).await;
    let base = format!("srs://{}/composition/{}", fx.repo_id, comp_id);
    let expected = |container: Option<&str>, exclude: &[String]| {
        render_composition(RenderCompositionOptions {
            store: &store,
            view_id: &comp_id,
            format: Some("markdown"),
            theme_variant: None,
            container_id: container,
            instance_id_filter: None,
            exclude_instance_ids: exclude,
            section: None,
            emit_ids: false,
        })
        .unwrap()
        .rendered
    };

    // No container: heading plus the [R9] diagnostic only, no members.
    let (_, bare) = read_text(&client, base.clone()).await;
    assert_eq!(bare, expected(None, &[]));
    assert!(!bare.contains("Body one."), "{bare}");

    // Container: every member renders, and it is exactly the service's output.
    let (mime, full) = read_text(&client, format!("{base}?containerId={container_id}")).await;
    assert_eq!(mime.as_deref(), Some("text/markdown"));
    assert_eq!(full, expected(Some(&container_id), &[]));
    assert!(full.contains("Essay Container"), "{full}");
    assert!(
        full.contains("Body one.") && full.contains("Body two."),
        "{full}"
    );

    // Repeatable exclude: drops those members only.
    let (_, one) = read_text(
        &client,
        format!(
            "{base}?containerId={container_id}&excludeInstanceId={}&excludeInstanceId={}",
            p1.instance_id, anchor.instance_id
        ),
    )
    .await;
    assert_eq!(
        one,
        expected(
            Some(&container_id),
            &[p1.instance_id.clone(), anchor.instance_id.clone()]
        )
    );
    assert!(
        one.contains("Body two.") && !one.contains("Body one."),
        "{one}"
    );
    assert!(!one.contains("Anchor Title"), "{one}");

    // containerId at most once; unknown keys (including the retired instanceId) refused.
    for bad in [
        format!("?containerId={container_id}&containerId={container_id}"),
        "?bogus=1".to_string(),
        "?instanceId=a".to_string(),
    ] {
        let err = client
            .read_resource(ReadResourceRequestParams::new(format!("{base}{bad}")))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("invalid srs:// uri"),
            "{bad}: {err}"
        );
    }
    client.cancel().await.unwrap();
}
