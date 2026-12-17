//! Integration test for the WASM `list_blueprints` binding.
//!
//! Native Rust test (not `#[wasm_bindgen_test]`) — runs with `cargo test -p srs-bindings`
//! without a browser or wasm-pack build. Follows the same pattern as the other binding tests:
//! exercise the underlying service directly via `srs_repository::srsj::open_srsj`, since `to_js()` calls
//! `js_sys::JSON::parse` which panics off-wasm. The wasm-pack build proves the `#[wasm_bindgen]`
//! export compiles.
//!
//! The gallery fixture carries `blueprints: []`, so the populated case uses a small inline
//! `.srsj` fixture (same approach as `blueprint_schema.rs`); the gallery exercises the
//! empty-envelope path.

use srs_repository::blueprint_service;
use srs_repository::FileStore;

/// Minimal `.srsj` with one blueprint registered in the package boundary.
fn blueprint_srsj() -> String {
    serde_json::json!({
        "srsj": "2",
        "manifest": {
            "repositoryId": "test-repo-blueprint-list",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "dataModelRevision": 2,
            "packageRef": {"mode": "local", "path": "package"}
        },
        "data": {
            "package/package.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": "pkg-blueprint-list-001",
                "title": "Test Package",
                "description": "",
                "status": "active",
                "createdAt": "2026-01-01T00:00:00Z",
                "namespace": "com.test",
                "name": "test-package",
                "version": "1.0.0",
                "fields": ["fields/title.json"],
                "types": ["types/guide.json", "types/section.json"],
                "relationTypes": [],
                "views": [],
                "compositions": [],
                "blueprints": ["blueprints/guide.json"]
            },
            "package/fields/title.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/field.json",
                "id": "9c5aeef2-1bdf-54f7-bcce-3b56e8bd092c",
                "namespace": "com.test",
                "name": "title",
                "version": 1,
                "fieldType": {"datatype": "string"},
                "description": "Title field",
                "aiGuidance": {"purpose": "Test guidance"},
                "createdAt": "2026-01-01T00:00:00Z"
            },
            "package/types/guide.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/type.json",
                "id": "type-guide-001",
                "namespace": "com.test",
                "name": "guide",
                "version": 1,
                "description": "A guide root",
                "fields": [
                    {"fieldId": "9c5aeef2-1bdf-54f7-bcce-3b56e8bd092c", "order": 0, "required": true}
                ],
                "createdAt": "2026-01-01T00:00:00Z"
            },
            "package/types/section.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/type.json",
                "id": "type-section-001",
                "namespace": "com.test",
                "name": "section",
                "version": 1,
                "description": "A guide section",
                "fields": [
                    {"fieldId": "9c5aeef2-1bdf-54f7-bcce-3b56e8bd092c", "order": 0, "required": true}
                ],
                "createdAt": "2026-01-01T00:00:00Z"
            },
            "package/blueprints/guide.json": {
                "id": "bp-guide-001",
                "namespace": "com.test",
                "name": "guide-blueprint",
                "version": 1,
                "description": "A guide containing an ordered sequence of sections",
                "rootTypes": [{"typeId": "type-guide-001", "typeVersion": 1}],
                "structure": [
                    {
                        "relationType": "contains",
                        "sourceType": {"typeId": "type-guide-001"},
                        "targetType": {"typeId": "type-section-001"},
                        "cardinality": "1..*",
                        "required": true
                    }
                ],
                "requiredTypes": [],
                "createdAt": "2026-01-01T00:00:00Z"
            }
        }
    })
    .to_string()
}

fn gallery_store() -> FileStore {
    let srsj = include_str!("../../srs-repository/tests/fixtures/gallery.srsj");
    ladder_open(srsj).expect("gallery srsj must load")
}

/// A repo with one registered blueprint returns a single summary carrying its identity and
/// root-type count — the shape the web client lists in a blueprint picker.
#[test]
fn list_blueprints_returns_summaries() {
    let store = ladder_open(&blueprint_srsj()).expect("blueprint srsj must load");
    let result =
        blueprint_service::list_blueprints_summary(&store).expect("list_blueprints must succeed");

    assert_eq!(result.summaries.len(), 1, "one blueprint registered");
    let bp = &result.summaries[0];
    assert_eq!(bp.id, "bp-guide-001");
    assert_eq!(bp.namespace, "com.test");
    assert_eq!(bp.name, "guide-blueprint");
    assert_eq!(bp.root_type_count, 1, "one root type");
    assert!(
        result.diagnostics.is_empty(),
        "expected no provenance diagnostics: {:?}",
        result.diagnostics
    );
}

/// The gallery has no blueprints — the binding returns an empty `{ summaries: [], diagnostics: [] }`
/// envelope rather than erroring.
#[test]
fn list_blueprints_empty_on_gallery() {
    let store = gallery_store();
    let result =
        blueprint_service::list_blueprints_summary(&store).expect("list_blueprints must succeed");
    assert!(
        result.summaries.is_empty(),
        "gallery declares no blueprints"
    );
    assert!(
        result.diagnostics.is_empty(),
        "no provenance diagnostics expected: {:?}",
        result.diagnostics
    );
}

/// Fixtures authored below revision 10 are brought to it through the registry ladder
/// (RFC-052 [R7]) before they are opened.
fn ladder_open(
    srsj: &str,
) -> Result<srs_repository::FileStore, srs_repository::error::RepositoryError> {
    srs_repository::srsj::open_srsj(
        &srs_repository::rfc052_root_container_migration_service::ladder_srsj_fixture(srsj)?,
    )
}
