//! Integration test for the WASM `compositions_for_container` binding.
//!
//! Native Rust test (not `#[wasm_bindgen_test]`) — runs with `cargo test -p srs-bindings`
//! without a browser or wasm-pack build. Follows the same pattern as the other binding tests:
//! exercise the underlying service directly via `srs_repository::srsj::open_srsj`, since `to_js()` calls
//! `js_sys::JSON::parse` which panics off-wasm. The wasm-pack build proves the `#[wasm_bindgen]`
//! export compiles.
//!
//! The service joins a container's root-instance Type to a Composition's `rootTypeRefs`
//! (RFC-009). The gallery's views carry no `rootTypeRefs`, so the populated case uses a small
//! inline `.srsj` fixture; the gallery exercises the empty (unbound) path.

use srs_repository::view_service;
use srs_repository::FileStore;

const TYPE_ID: &str = "11111111-1111-4111-8111-111111111111";
const CONTAINER_ID: &str = "22222222-2222-4222-8222-222222222222";
const ROOT_ID: &str = "33333333-3333-4333-8333-333333333333";
const VIEW_ID: &str = "44444444-4444-4444-8444-444444444444";

/// Minimal `.srsj`: a container whose root record binds `TYPE_ID` v1, and a Composition whose
/// `rootTypeRefs` anchors that exact type binding.
fn bound_view_srsj() -> String {
    serde_json::json!({
        "srsj": "2",
        "manifest": {
            "dataModelRevision": 2,
            "repositoryId": "test-repo-docviews",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "packageRef": {"mode": "local", "path": "package"}
        },
        "data": {
            "package/package.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": "ef7657d1-97ad-520a-8d60-a062d54504a3",
                "title": "Test Package",
                "description": "",
                "status": "active",
                "createdAt": "2026-01-01T00:00:00Z",
                "namespace": "com.test",
                "name": "test-package",
                "version": "1.0.0",
                "fields": [],
                "types": [],
                "relationTypes": [],
                "views": [],
                "compositions": ["compositions/bound.json"],
                "blueprints": []
            },
            "package/compositions/bound.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/composition.json",
                "id": VIEW_ID,
                "namespace": "com.test",
                "name": "bound-view",
                "version": 1,
                "description": "A document view anchored to TYPE_ID v1",
                "rootTypeRefs": [{"typeId": TYPE_ID, "typeVersion": 1}],
                "sections": [
                    {
                        "sectionId": "body",
                        "title": "Body",
                        "order": 0,
                        "source": {"type": "container-subset", "containerId": CONTAINER_ID},
                        "emptyBehavior": "hide"
                    }
                ],
                "exportConfig": {"format": "markdown"},
                "createdAt": "2026-01-01T00:00:00Z"
            },
            "containers/22222222-2222-4222-8222-222222222222.json": {
                "containerId": CONTAINER_ID,
                "containerType": "document",

                "memberInstanceIds": [{"instanceId": ROOT_ID}],
                "title": "Bound document",
                "createdAt": "2026-01-01T00:00:00Z", "anchorInstanceId": ROOT_ID},
            "records/tier-2/33333333-3333-4333-8333-333333333333.json": {
                "instanceId": ROOT_ID,
                "typeId": TYPE_ID,
                "typeVersion": 1,
                "typeNamespace": "com.test",
                "typeName": "decision",
                "fieldValues": {}
            }
        }
    })
    .to_string()
}

fn gallery_store() -> FileStore {
    let srsj = include_str!("../../srs-repository/tests/fixtures/gallery.srsj");
    ladder_open(srsj).expect("gallery srsj must load")
}

/// A container whose root Type matches a view's `rootTypeRefs` returns that view — the join the
/// web client uses to pick which document view renders a selected container.
#[test]
fn compositions_for_container_returns_matching() {
    let store = ladder_open(&bound_view_srsj()).expect("bound-view srsj must load");
    let views = view_service::compositions_for_container(&store, CONTAINER_ID)
        .expect("lookup must succeed");
    assert_eq!(
        views.len(),
        1,
        "exactly one view binds this container's root type"
    );
    assert_eq!(views[0].id, VIEW_ID);
}

/// Gallery containers have typed roots but no view carries `rootTypeRefs`, so the join yields
/// an empty list (not an error).
#[test]
#[ignore = "srs-rust#783 Phase 3: the committed gallery .srsj fixture carries pre-RFC-038 definitions (no $schema, empty aiGuidance) that the fatal catalog now rejects — fixture regeneration is corpus-side follow-up work"]
fn compositions_for_container_empty_when_unbound() {
    let store = gallery_store();
    let views =
        view_service::compositions_for_container(&store, "138e2fac-6a8a-4a06-9511-5aefd99ceae9")
            .expect("lookup must succeed");
    assert!(
        views.is_empty(),
        "gallery views declare no rootTypeRefs, so nothing matches"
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

/// `bound_view_srsj` with the Composition's `rootTypeRefs` removed: only its fixed
/// `container-subset` section ties it to the container.
fn fixed_container_srsj() -> String {
    let mut v: serde_json::Value = serde_json::from_str(&bound_view_srsj()).unwrap();
    v["data"]["package/compositions/bound.json"]
        .as_object_mut()
        .unwrap()
        .remove("rootTypeRefs");
    v.to_string()
}

/// A fixed-container section with no `rootTypeRefs` is invisible to
/// `compositions_for_container` but is found by `compositions_showing`, for the container
/// itself and for an instance it lists, with no render call.
#[test]
fn compositions_showing_resolves_fixed_container_sections() {
    let store = ladder_open(&fixed_container_srsj()).expect("fixed-container srsj must load");
    assert!(
        view_service::compositions_for_container(&store, CONTAINER_ID)
            .unwrap()
            .is_empty()
    );

    let by_container = view_service::compositions_showing(&store, CONTAINER_ID).unwrap();
    assert_eq!(by_container.target_kind, "container");
    assert_eq!(by_container.compositions.len(), 1);
    assert_eq!(by_container.compositions[0].id, VIEW_ID);

    let by_instance = view_service::compositions_showing(&store, ROOT_ID).unwrap();
    assert_eq!(by_instance.target_kind, "instance");
    assert_eq!(by_instance.compositions.len(), 1);
    assert_eq!(by_instance.compositions[0].id, VIEW_ID);
}

/// A Composition that matches both ways is listed once; an unrelated instance has none.
#[test]
fn compositions_showing_dedupes_and_excludes_unrelated() {
    let store = ladder_open(&bound_view_srsj()).expect("bound-view srsj must load");
    let shown = view_service::compositions_showing(&store, CONTAINER_ID).unwrap();
    assert_eq!(shown.compositions.len(), 1);
    let none =
        view_service::compositions_showing(&store, "99999999-9999-4999-8999-999999999999").unwrap();
    assert!(none.compositions.is_empty());
}

/// `get_composition_by_id` (behind the WASM `get_composition`) returns the sections.
#[test]
fn get_composition_returns_sections() {
    let store = ladder_open(&bound_view_srsj()).expect("bound-view srsj must load");
    match view_service::get_composition_by_id(&store, VIEW_ID).unwrap() {
        view_service::GetCompositionResult::Found(c) => assert_eq!(c.sections.len(), 1),
        view_service::GetCompositionResult::NotFound => panic!("composition must be found"),
    }
}
