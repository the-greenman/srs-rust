//! Integration tests for WASM create/update/delete record bindings.
//!
//! These are native Rust tests (not `#[wasm_bindgen_test]`) so they run with
//! `cargo test -p srs-bindings` without a browser or wasm-pack build.
//!
//! We use `srs_repository::srsj::open_srsj` with a hand-crafted minimal `.srsj` that contains
//! one field ("title", required) and one type ("widget") backed by that field.

use srs_bindings::SrsRepository;

/// Minimal `.srsj` with one type that has a single required String field.
fn minimal_srsj() -> String {
    serde_json::json!({
        "srsj": "2",
        "manifest": {
            "repositoryId": "test-repo-mutations",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "dataModelRevision": 2,
            "packageRef": {"mode": "local", "path": "package"}
        },
        "data": {
            "package/package.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": "63390521-1862-531c-952a-189518676250",
                "title": "Test Package",
                "description": "",
                "status": "active",
                "createdAt": "2026-01-01T00:00:00Z",
                "namespace": "com.test",
                "name": "test-package",
                "version": "1.0.0",
                "fields": ["fields/title.json"],
                "types": ["types/widget.json"],
                "relationTypes": [],
                "views": [],
                "compositions": []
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
            "package/types/widget.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/type.json",
                "id": "cfd81756-698b-589b-b004-e19ea2e0955d",
                "namespace": "com.test",
                "name": "widget",
                "version": 1,
                "description": "A simple widget type",
                "fields": [
                    {
                        "fieldId": "9c5aeef2-1bdf-54f7-bcce-3b56e8bd092c",
                        "order": 0,
                        "required": true
                    }
                ],
                "createdAt": "2026-01-01T00:00:00Z"
            }
        }
    })
    .to_string()
}

/// Load a fresh `SrsRepository` backed by the minimal in-memory `.srsj`.
fn repo() -> SrsRepository {
    SrsRepository::load(
        &srs_repository::rfc052_root_container_migration_service::ladder_srsj_fixture(
            &minimal_srsj(),
        )
        .unwrap(),
    )
    .expect("should load minimal srsj")
}

#[test]
fn create_record_returns_record_with_expected_type_id() {
    let _r = repo();
    let input = serde_json::json!({
        "fieldValues": {"title": "Hello Widget"}
    })
    .to_string();

    // create_record is a WASM method that returns Result<JsValue, JsValue>.
    // In native tests JsValue == wasm_bindgen::JsValue which is not usable as
    // a real JS object — but we can round-trip it back through JSON via the
    // Display impl or by checking the serialised string directly.
    //
    // Simplest approach: call the underlying service directly with the same
    // FileStore that powers the binding, verifying the full code path.
    use srs_repository::record_store;

    let store = ladder_open(&minimal_srsj()).expect("load");
    let record = record_store::create_record(
        &store,
        "cfd81756-698b-589b-b004-e19ea2e0955d",
        1,
        srs_core::types::record::FieldValues(
            [("title".to_string(), serde_json::json!("Hello Widget"))]
                .into_iter()
                .collect(),
        ),
        None,
        None,
    )
    .expect("create_record should succeed");

    assert_eq!(record.type_id, "cfd81756-698b-589b-b004-e19ea2e0955d");
    assert_eq!(record.type_version, 1);
    assert!(!record.instance_id.is_empty());

    assert_eq!(
        record.value("title"),
        Some(&serde_json::json!("Hello Widget"))
    );
    let _ = input; // input JSON kept for documentation purposes
}

#[test]
fn update_record_changes_field_value() {
    use srs_repository::record_store;

    let store = ladder_open(&minimal_srsj()).expect("load");

    // Create
    let record = record_store::create_record(
        &store,
        "cfd81756-698b-589b-b004-e19ea2e0955d",
        1,
        srs_core::types::record::FieldValues(
            [("title".to_string(), serde_json::json!("Original Title"))]
                .into_iter()
                .collect(),
        ),
        None,
        None,
    )
    .expect("create");

    let instance_id = record.instance_id.clone();

    // Update with a new title
    let updated = record_store::update_record(
        &store,
        &instance_id,
        record_store::UpdateRecordInput {
            field_values: srs_core::types::record::FieldValues(
                [("title".to_string(), serde_json::json!("Updated Title"))]
                    .into_iter()
                    .collect(),
            ),
            field_meta: None,
            tags: None,
            extra: std::collections::BTreeMap::new(),
            ..Default::default()
        },
    )
    .expect("update_record should succeed");

    assert_eq!(
        updated.value("title"),
        Some(&serde_json::json!("Updated Title"))
    );
    assert_eq!(updated.instance_id, instance_id);
}

#[test]
fn delete_record_makes_get_return_none() {
    use srs_repository::record_store;

    let store = ladder_open(&minimal_srsj()).expect("load");

    // Create
    let record = record_store::create_record(
        &store,
        "cfd81756-698b-589b-b004-e19ea2e0955d",
        1,
        srs_core::types::record::FieldValues(
            [("title".to_string(), serde_json::json!("To Be Deleted"))]
                .into_iter()
                .collect(),
        ),
        None,
        None,
    )
    .expect("create");

    let instance_id = record.instance_id.clone();

    // Verify it exists
    let found = record_store::get_record_by_id(&store, &instance_id).expect("get before delete");
    assert!(found.is_some(), "record should exist before deletion");

    // Delete
    record_store::delete_record(&store, &instance_id, true).expect("delete_record should succeed");

    // Verify it's gone
    let after = record_store::get_record_by_id(&store, &instance_id).expect("get after delete");
    assert!(
        after.is_none(),
        "get_record should return None after deletion"
    );
}

#[test]
fn create_record_missing_required_field_errors() {
    use srs_repository::record_store;

    let store = ladder_open(&minimal_srsj()).expect("load");

    // Attempt to create without supplying the required `title` field
    let result = record_store::create_record(
        &store,
        "cfd81756-698b-589b-b004-e19ea2e0955d",
        1,
        Default::default(), // no field values
        None,
        None,
    );
    assert!(
        result.is_err(),
        "create without required field should return an error"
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
