//! RepositoryStore conformance/parity harness — ADR-041 G9.
//!
//! This is the **admission gate** for any new `RepositoryStore` backend. Every new
//! `impl RepositoryStore` must be wired into this file and pass all tests before
//! its PR can be merged.
//!
//! ## How to admit a new backend
//!
//! 1. Add a factory function `fn init_<name>_store() -> (impl RepositoryStore, ...)`.
//! 2. Add `#[test] fn <name>_store_passes_conformance()` that calls `run_conformance_suite`.
//! 3. Add `<name>` rows to the cross-store portability tests where applicable.
//! 4. Run `cargo test -p srs-repository --test store_conformance` — all green is the gate.
//!
//! ## Coverage
//!
//! `run_conformance_suite` exercises 4 behavioral areas via raw `RepositoryStore` trait methods
//! (not service-layer functions, so failures point to the adapter not the service):
//!   1. Manifest round-trip
//!   2. Container CRUD (typed logical-id — the ADR-041 gold standard)
//!   3. Instance persistence (ADR-042 typed methods: save_record/note, load, delete, find, list)
//!   4. Batch write mode — commit path (ADR-021 / ADR-041 G6)
//!   5. Field definition persistence (ADR-041 G3-G5: typed logical-id save, load, delete)
//!
//! Separate standalone tests cover:
//!   - Cross-store portability via `copy_repository` (ADR-008)
//!   - ADR-007 write-ordering invariants via `FailPoint` (MemoryStore only)
//!   - `abort_batch`'s honest refusal (srs-rust#1015) — neither shipped store can
//!     actually revert a batch, and both now say so via `RepositoryError::BatchSeamUnsupported`
//!     rather than silently no-op'ing (srs-rust#813 tracks building real rollback)

use srs_core::types::container::Container;
use srs_core::types::note::Note;
use srs_core::types::record::{FieldValues, Record};
use srs_repository::error::RepositoryError;
use srs_repository::index::{InstanceQuery, InstanceRef};
use srs_repository::{
    new_tree_session,
    repository_lifecycle::{
        create_repository, InitializeRepositoryInput, PrimaryPackageMetadata, RepositoryMetadata,
    },
    repository_portability::copy_repository,
    srsj::{open_srsj, SrsjSession},
    store::memory::MemoryStore,
    FileStore, RepositoryStore,
};
use std::collections::BTreeMap;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Store factories
// ---------------------------------------------------------------------------

fn init_input() -> InitializeRepositoryInput {
    InitializeRepositoryInput {
        repository: RepositoryMetadata {
            repository_id: "00000000-0000-4000-8000-00000051ed07".to_string(),
            namespace: "com.test.conf".to_string(),
            srs_version: "2.0-draft".to_string(),
            title: None,
            description: None,
        },
        primary_package: PrimaryPackageMetadata {
            id: "ee4ed58e-18c7-5832-964a-ccb5021e9ae6".to_string(),
            namespace: "com.test.conf".to_string(),
            name: "primary".to_string(),
            version: "1.0.0".to_string(),
        },
    }
}

/// FileStore factory — calls `create_repository` via the G1 service seam, not raw fs.
/// The `TempDir` must be kept alive for the duration of the test.
fn init_file_store() -> (FileStore, TempDir) {
    let tmp = TempDir::new().unwrap();
    let store = FileStore::new(tmp.path());
    create_repository(&store, &init_input())
        .expect("init_file_store: create_repository must succeed");
    (store, tmp)
}

/// `.srsj` codec factory — build a session, project it to a file, then reopen
/// it *through the codec*, so this matrix arm exercises the real encode/decode
/// round-trip rather than a second in-memory tree (RFC-038 acceptance test 3).
fn init_json_store() -> (FileStore, TempDir) {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("repo.srsj");
    let mut session = SrsjSession::create(&path).expect("init_json_store: create must succeed");
    create_repository(session.store(), &init_input())
        .expect("init_json_store: create_repository must succeed");
    session
        .flush()
        .expect("init_json_store: flush must succeed");
    let raw = std::fs::read_to_string(&path).expect("init_json_store: session file must exist");
    let store = open_srsj(&raw).expect("init_json_store: the projected document must reopen");
    (store, tmp)
}

/// MemoryStore factory — `MemoryStore::empty()` constructs a valid manifest/package in memory;
/// `create_repository` is not required (already has a valid default state).
fn init_memory_store() -> MemoryStore {
    MemoryStore::empty()
}

// ---------------------------------------------------------------------------
// Entity builders
// ---------------------------------------------------------------------------

fn make_container(id: &str, title: &str) -> Container {
    Container {
        container_id: id.to_string(),
        title: title.to_string(),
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
        extra: BTreeMap::new(),
    }
}

fn make_record(id: &str, type_name: &str, tags: Option<Vec<String>>) -> Record {
    Record {
        created_by: None,
        field_meta: None,
        instance_id: id.to_string(),
        type_id: "00000000-0000-4000-8000-000000000001".to_string(),
        type_version: 1,
        type_namespace: "com.test.conf".to_string(),
        type_name: type_name.to_string(),
        field_values: FieldValues::new(),
        lifecycle_state: None,
        tags,
        created_at: None,
        updated_at: None,
        extra: BTreeMap::new(),
    }
}

fn make_note(id: &str, title: &str, tags: Option<Vec<String>>) -> Note {
    Note {
        created_by: None,
        instance_id: id.to_string(),
        title: Some(title.to_string()),
        tags,
        sections: vec![],
        graduated_at: None,
        source_refs: None,
        created_at: None,
        updated_at: None,
        meta: None,
        extra: Default::default(),
    }
}

// ---------------------------------------------------------------------------
// Conformance suite — 4 behavioral areas
// ---------------------------------------------------------------------------

/// Runs the shared conformance suite against any `RepositoryStore`.
///
/// Uses raw trait methods (not service-layer functions) so failures point to
/// the adapter under test. ADR-007 FailPoint tests are separate MemoryStore-only
/// functions; `abort_batch` rollback is a separate FileStore-only test.
fn run_conformance_suite(store: &dyn RepositoryStore) {
    suite_manifest_roundtrip(store);
    suite_container_crud(store);
    suite_instance_persistence(store);
    suite_batch_commit(store);
    suite_field_definitions(store);
    suite_type_definitions(store);
    suite_view_definitions(store);
    suite_smaller_definitions(store);
    suite_definition_name_collisions(store);
}

// --- Area 1: Manifest round-trip ---

fn suite_manifest_roundtrip(store: &dyn RepositoryStore) {
    let mut manifest = store
        .load_manifest()
        .expect("load_manifest must succeed on an initialized store");
    let original_namespace = manifest.extra.get("namespace").cloned();
    // Add a sentinel to extra to prove the round-trip is identity.
    manifest.extra.insert(
        "x-conformance-sentinel".to_string(),
        serde_json::json!("harness-v1"),
    );
    store
        .save_manifest(&manifest)
        .expect("save_manifest must succeed");
    let reloaded = store
        .load_manifest()
        .expect("load_manifest after save must succeed");
    assert_eq!(
        reloaded.extra.get("x-conformance-sentinel"),
        Some(&serde_json::json!("harness-v1")),
        "save_manifest → load_manifest must preserve extra fields (manifest round-trip)"
    );
    // Namespace preserved (not silently dropped).
    if let Some(ns) = original_namespace {
        assert_eq!(reloaded.extra.get("namespace"), Some(&ns));
    }
}

// --- Area 2: Container CRUD (typed logical-id — ADR-041 gold standard) ---

fn suite_container_crud(store: &dyn RepositoryStore) {
    let id_a = "cc0faaaa-0001-4000-8000-000000000001";
    let id_b = "cc0fbbbb-0002-4000-8000-000000000002";
    let ca = make_container(id_a, "Container Alpha");
    let cb = make_container(id_b, "Container Beta");

    // Save and load by id.
    store
        .save_container(&ca)
        .expect("save_container must succeed");
    let loaded = store
        .load_container(id_a)
        .expect("load_container must return saved container");
    assert_eq!(loaded.container_id, id_a, "container_id must round-trip");
    assert_eq!(loaded.title, "Container Alpha", "title must round-trip");

    // Two containers coexist.
    store
        .save_container(&cb)
        .expect("save second container must succeed");
    let summaries = store
        .list_container_summaries()
        .expect("list_container_summaries must succeed");
    let ids: Vec<_> = summaries.iter().map(|(id, _)| id.as_str()).collect();
    assert!(ids.contains(&id_a), "list must include first container");
    assert!(ids.contains(&id_b), "list must include second container");

    // Delete removes from index; subsequent load returns an error.
    store
        .delete_container(id_a)
        .expect("delete_container must succeed");
    let after_delete = store.load_container(id_a);
    assert!(
        after_delete.is_err(),
        "load_container after delete must return an error (got {:?})",
        after_delete
    );
    let remaining = store
        .list_container_summaries()
        .expect("list_container_summaries must succeed after delete");
    let remaining_ids: Vec<_> = remaining.iter().map(|(id, _)| id.as_str()).collect();
    assert!(
        !remaining_ids.contains(&id_a),
        "deleted container must not appear in list"
    );
    assert!(
        remaining_ids.contains(&id_b),
        "non-deleted container must still appear in list"
    );
}

// --- Area 3: Instance persistence (ADR-042 typed methods) ---

fn suite_instance_persistence(store: &dyn RepositoryStore) {
    let rec_id = "0c0f0001-0000-4000-8000-aabbccddeeff";
    let note_id = "0c0f0002-0000-4000-8000-aabbccddeeff";
    let rec2_id = "0c0f0003-0000-4000-8000-aabbccddeeff";

    // save_record → load_record_by_id round-trip.
    let rec = make_record(rec_id, "Decision", Some(vec!["alpha".to_string()]));
    store.save_record(&rec).expect("save_record must succeed");
    let loaded_rec = store
        .load_record_by_id(rec_id)
        .expect("load_record_by_id must succeed after save");
    assert_eq!(
        loaded_rec.instance_id, rec_id,
        "record instance_id must round-trip"
    );
    assert_eq!(
        loaded_rec.type_name, "Decision",
        "record type_name must round-trip"
    );
    assert_eq!(
        loaded_rec.tags.as_deref(),
        Some(&["alpha".to_string()][..]),
        "record tags must round-trip"
    );

    // save_note → load_note_by_id round-trip; find_instance reports tier 0.
    let note = make_note(note_id, "My Conformance Note", None);
    store.save_note(&note).expect("save_note must succeed");
    let loaded_note = store
        .load_note_by_id(note_id)
        .expect("load_note_by_id must succeed after save");
    assert_eq!(
        loaded_note.instance_id, note_id,
        "note instance_id must round-trip"
    );
    assert_eq!(
        loaded_note.title.as_deref(),
        Some("My Conformance Note"),
        "note title must round-trip"
    );
    let note_ref = store
        .find_instance(note_id)
        .expect("find_instance must not error for saved note")
        .expect("find_instance must return Some for saved note");
    assert_eq!(note_ref.tier, 0, "saved note must have tier 0");

    // find_instance returns None for unknown id.
    let missing = store
        .find_instance("does-not-exist-0000-4000-8000-000000000000")
        .expect("find_instance must not error for unknown id");
    assert!(
        missing.is_none(),
        "find_instance must return None for unknown id"
    );

    // delete_instance → find_instance returns None; load_record_by_id errors.
    store
        .delete_instance(rec_id)
        .expect("delete_instance must succeed");
    let after_delete = store
        .find_instance(rec_id)
        .expect("find_instance must not error after delete");
    assert!(
        after_delete.is_none(),
        "find_instance must return None after delete"
    );
    assert!(
        store.load_record_by_id(rec_id).is_err(),
        "load_record_by_id must error after delete"
    );

    // list_instances by tier: a second record + saved note → tier-2 query returns only records.
    let rec2 = make_record(rec2_id, "Action", Some(vec!["beta".to_string()]));
    store
        .save_record(&rec2)
        .expect("save second record must succeed");
    let tier2_refs = store
        .list_instances(&InstanceQuery {
            tier: Some(2),
            tag: None,
        })
        .expect("list_instances by tier must succeed");
    let tier2_ids: Vec<_> = tier2_refs
        .iter()
        .map(|r: &InstanceRef| r.instance_id.as_str())
        .collect();
    assert!(
        tier2_ids.contains(&rec2_id),
        "list_instances tier=2 must include saved record"
    );
    assert!(
        !tier2_ids.contains(&note_id),
        "list_instances tier=2 must not include note (tier 0)"
    );

    // Existing-id update: second save_record on same id updates content and index tags.
    let mut updated_rec2 = rec2.clone();
    updated_rec2.type_name = "UpdatedAction".to_string();
    updated_rec2.tags = Some(vec!["beta".to_string(), "updated".to_string()]);
    store
        .save_record(&updated_rec2)
        .expect("save_record existing id must succeed");
    let after_update = store
        .load_record_by_id(rec2_id)
        .expect("load_record_by_id after update must succeed");
    assert_eq!(
        after_update.type_name, "UpdatedAction",
        "existing-id save must update content"
    );
    let updated_ref = store
        .find_instance(rec2_id)
        .expect("find_instance must succeed after update")
        .expect("find_instance must return Some after update");
    assert!(
        updated_ref.tags.contains(&"updated".to_string()),
        "index tags must be refreshed from entity on update"
    );
}

// --- Area 4: Batch write mode — commit path (ADR-021 / ADR-041 G6) ---

fn suite_batch_commit(store: &dyn RepositoryStore) {
    let note_id = "aba7c000-0001-4000-8000-aabbccddee01";
    let note = make_note(note_id, "Batch Commit Note", None);

    store.begin_batch();
    store
        .save_note(&note)
        .expect("save_note during batch must succeed");
    store.commit_batch().expect("commit_batch must succeed");

    let loaded = store
        .load_note_by_id(note_id)
        .expect("load_note_by_id must succeed after commit_batch");
    assert_eq!(
        loaded.title.as_deref(),
        Some("Batch Commit Note"),
        "data saved in batch must be visible after commit_batch"
    );
}

// --- Area 5: Field definitions (ADR-041 G3-G5, srs-rust#728) ---

fn make_field(
    id: &str,
    name: &str,
    version: u32,
    description: &str,
) -> srs_core::types::field::Field {
    srs_core::types::field::Field {
        schema: None,
        id: id.to_string(),
        namespace: "com.test.conf".to_string(),
        name: name.to_string(),
        version,
        field_type: srs_core::types::field::FieldType::string(),
        description: description.to_string(),
        instructions: None,
        ai_guidance: Some(srs_core::types::field::AiGuidance {
            purpose: "Conformance".to_string(),
            ..Default::default()
        }),
        editor_hint: None,
        tags: None,
        lineage: None,
        provenance: None,
        created_at: "2026-01-01T00:00:00Z".to_string(),
    }
}

/// Every store returns the same Field set after save, rewrite in place, a second
/// version, and delete — keyed by logical id, never by path.
fn suite_field_definitions(store: &dyn RepositoryStore) {
    let id = "f1e1d000-0001-4000-8000-aabbccddee01";
    assert!(store.load_field_by_id(id, None).unwrap().is_none());

    store
        .save_field(&None, &make_field(id, "conf-field", 1, "first"))
        .expect("save_field must succeed");
    let (loaded, owner) = store
        .load_field_by_id(id, Some(1))
        .unwrap()
        .expect("saved field loads");
    assert_eq!(loaded.description, "first");
    assert_eq!(owner, None, "the primary package owns it");

    // Same id and version: rewritten in place, still one field.
    store
        .save_field(&None, &make_field(id, "conf-field", 1, "second"))
        .unwrap();
    assert_eq!(
        store
            .load_field_by_id(id, Some(1))
            .unwrap()
            .unwrap()
            .0
            .description,
        "second"
    );
    // The boundary index is the shared view: both stores keep it.
    let count = |s: &dyn RepositoryStore| s.load_package_boundary(&None).unwrap().field_paths.len();
    assert_eq!(count(store), 1, "an in-place rewrite must not add a field");

    // A new version sits beside the first.
    store
        .save_field(&None, &make_field(id, "conf-field", 2, "v2"))
        .unwrap();
    assert_eq!(count(store), 2);
    assert_eq!(
        store
            .load_field_by_id(id, Some(2))
            .unwrap()
            .unwrap()
            .0
            .description,
        "v2"
    );

    // Delete by id and version drops only that version from the store and its index.
    store.delete_field(id, Some(2)).unwrap();
    assert!(store.load_field_by_id(id, Some(2)).unwrap().is_none());
    assert_eq!(count(store), 1);
    store.delete_field(id, None).unwrap();
    assert!(store.load_field_by_id(id, None).unwrap().is_none());
    assert_eq!(count(store), 0);
    assert!(matches!(
        store.delete_field(id, None),
        Err(RepositoryError::FieldNotFound { .. })
    ));
}

// --- Area 6: Type definitions (ADR-041 G3-G5, srs-rust#729) ---

fn make_type(
    id: &str,
    name: &str,
    version: u32,
    description: &str,
) -> srs_core::types::record_type::RecordType {
    srs_core::types::record_type::RecordType {
        schema: None,
        id: id.to_string(),
        namespace: "com.test.conf".to_string(),
        name: name.to_string(),
        version,
        description: description.to_string(),
        fields: vec![],
        extends_type_id: None,
        extends_type_version: None,
        field_order: None,
        field_assignment_overrides: None,
        identity_field_id: None,
        lifecycle: None,
        lifecycle_ref: None,
        validation_rules: None,
        ai_guidance: None,
        tags: None,
        lineage: None,
        provenance: None,
        created_at: "2026-01-01T00:00:00Z".to_string(),
    }
}

/// Every store returns the same Type set after save, rewrite in place, a second
/// version, and delete, keyed by logical id, never by path.
fn suite_type_definitions(store: &dyn RepositoryStore) {
    let id = "7e1e0000-0001-4000-8000-aabbccddee01";
    assert!(store.load_type_by_id(id, None).unwrap().is_none());

    store
        .save_type(&None, &make_type(id, "conf-type", 1, "first"))
        .expect("save_type must succeed");
    let (loaded, owner) = store
        .load_type_by_id(id, Some(1))
        .unwrap()
        .expect("saved type loads");
    assert_eq!(loaded.description, "first");
    assert_eq!(owner, None, "the primary package owns it");

    store
        .save_type(&None, &make_type(id, "conf-type", 1, "second"))
        .unwrap();
    assert_eq!(
        store
            .load_type_by_id(id, Some(1))
            .unwrap()
            .unwrap()
            .0
            .description,
        "second"
    );
    let count = |s: &dyn RepositoryStore| s.load_package_boundary(&None).unwrap().type_paths.len();
    let before = count(store);
    store
        .save_type(&None, &make_type(id, "conf-type", 2, "v2"))
        .unwrap();
    assert_eq!(
        count(store),
        before + 1,
        "a new version sits beside the first"
    );
    assert_eq!(
        store
            .load_type_by_id(id, Some(2))
            .unwrap()
            .unwrap()
            .0
            .description,
        "v2"
    );

    store.delete_type(id, 2).unwrap();
    assert!(store.load_type_by_id(id, Some(2)).unwrap().is_none());
    assert_eq!(count(store), before);
    store.delete_type(id, 1).unwrap();
    assert!(store.load_type_by_id(id, None).unwrap().is_none());
    assert_eq!(count(store), before - 1);
    assert!(matches!(
        store.delete_type(id, 1),
        Err(RepositoryError::TypeNotFound { .. })
    ));
}

// --- Area 6: View and Composition definitions (ADR-041 G3-G5, srs-rust#730) ---

fn make_view(id: &str, description: &str) -> srs_core::types::view::View {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "namespace": "com.test.conf",
        "name": "conf-view",
        "version": 1,
        "description": description,
        "fieldViews": [],
        "createdAt": "2026-01-01T00:00:00Z"
    }))
    .expect("view fixture")
}

fn make_composition(id: &str, description: &str) -> srs_core::types::view::Composition {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "namespace": "com.test.conf",
        "name": "conf-composition",
        "version": 1,
        "description": description,
        "sections": [],
        "createdAt": "2026-01-01T00:00:00Z"
    }))
    .expect("composition fixture")
}

/// Every store returns the same View and Composition after save, update and delete,
/// keyed by logical id, never by path; the boundary index follows.
fn suite_view_definitions(store: &dyn RepositoryStore) {
    let vid = "a1e1d000-0001-4000-8000-aabbccddee11";
    let cid = "a1e1d000-0001-4000-8000-aabbccddee12";
    let view_count = |s: &dyn RepositoryStore| {
        s.load_package_json().unwrap()["views"]
            .as_array()
            .map_or(0, Vec::len)
    };
    let comp_count = |s: &dyn RepositoryStore| {
        s.load_package_json().unwrap()["compositions"]
            .as_array()
            .map_or(0, Vec::len)
    };
    let (v0, c0) = (view_count(store), comp_count(store));

    assert!(store.load_view_by_id(vid).unwrap().is_none());
    store.save_view(&None, &make_view(vid, "first")).unwrap();
    let (loaded, owner) = store
        .load_view_by_id(vid)
        .unwrap()
        .expect("saved view loads");
    assert_eq!(loaded.description, "first");
    assert_eq!(owner, None);
    assert_eq!(view_count(store), v0 + 1);

    // Same id and version: rewritten in place, still one view.
    store.save_view(&None, &make_view(vid, "second")).unwrap();
    assert_eq!(view_count(store), v0 + 1);
    store.update_view(&make_view(vid, "third")).unwrap();
    assert_eq!(
        store.load_view_by_id(vid).unwrap().unwrap().0.description,
        "third"
    );
    assert!(matches!(
        store.update_view(&make_view("a1e1d000-0001-4000-8000-aabbccddee99", "x")),
        Err(RepositoryError::ViewNotFound { .. })
    ));

    store.delete_view(vid).unwrap();
    assert!(store.load_view_by_id(vid).unwrap().is_none());
    assert_eq!(view_count(store), v0);
    assert!(matches!(
        store.delete_view(vid),
        Err(RepositoryError::ViewNotFound { .. })
    ));

    store
        .save_composition(&None, &make_composition(cid, "first"))
        .unwrap();
    assert_eq!(
        store
            .load_composition_by_id(cid)
            .unwrap()
            .unwrap()
            .0
            .description,
        "first"
    );
    assert_eq!(comp_count(store), c0 + 1);
    store
        .save_composition(&None, &make_composition(cid, "second"))
        .unwrap();
    assert_eq!(comp_count(store), c0 + 1);
    store
        .update_composition(&make_composition(cid, "third"))
        .unwrap();
    assert_eq!(
        store
            .load_composition_by_id(cid)
            .unwrap()
            .unwrap()
            .0
            .description,
        "third"
    );
    store.delete_composition(cid).unwrap();
    assert!(store.load_composition_by_id(cid).unwrap().is_none());
    assert_eq!(comp_count(store), c0);
    assert!(matches!(
        store.delete_composition(cid),
        Err(RepositoryError::CompositionNotFoundById { .. })
    ));
}

/// Build a definition from JSON: the conformance suite names only the fields a
/// definition must carry, so it stays independent of each struct's optional fields.
fn def_from<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> T {
    serde_json::from_value(value).expect("minimal definition deserializes")
}

fn boundary_count(store: &dyn RepositoryStore, key: &str) -> usize {
    store.load_package_json().unwrap()[key]
        .as_array()
        .map_or(0, Vec::len)
}

// Themes, Blueprints, Vocabularies, Lifecycles and RelationTypeDefinitions
// (ADR-041 G3-G5, srs-rust#731): typed logical-id save, update, load, delete; the
// boundary index follows each write and the same id and version is rewritten in
// place, never duplicated.
fn suite_smaller_definitions(store: &dyn RepositoryStore) {
    use srs_core::types::blueprint::Blueprint;
    use srs_core::types::lifecycle::Lifecycle;
    use srs_core::types::relation_type_definition::RelationTypeDefinition;
    use srs_core::types::theme::Theme;
    use srs_core::types::vocabulary::Vocabulary;

    // --- Theme ---
    let theme = |desc: &str| -> Theme {
        def_from(serde_json::json!({
            "id": "a1e1d000-0731-4000-8000-000000000001",
            "namespace": "com.test", "name": "conf-theme", "version": 1,
            "description": desc, "targets": ["html"], "createdAt": "2026-01-01T00:00:00Z"
        }))
    };
    let id = "a1e1d000-0731-4000-8000-000000000001";
    let n0 = boundary_count(store, "themes");
    assert!(store.load_theme_by_id(id).unwrap().is_none());
    store.save_theme(&None, &theme("first")).unwrap();
    let (loaded, owner) = store.load_theme_by_id(id).unwrap().expect("theme loads");
    assert_eq!((loaded.description.as_str(), owner), ("first", None));
    assert_eq!(boundary_count(store, "themes"), n0 + 1);
    store.save_theme(&None, &theme("second")).unwrap();
    assert_eq!(boundary_count(store, "themes"), n0 + 1);
    store.update_theme(&theme("third")).unwrap();
    assert_eq!(
        store.load_theme_by_id(id).unwrap().unwrap().0.description,
        "third"
    );
    let missing: Theme = def_from(serde_json::json!({
        "id": "a1e1d000-0731-4000-8000-0000000000ff", "namespace": "com.test",
        "name": "x", "version": 1, "description": "", "targets": [],
        "createdAt": "2026-01-01T00:00:00Z"
    }));
    assert!(matches!(
        store.update_theme(&missing),
        Err(RepositoryError::ThemeNotFound { .. })
    ));
    store.delete_theme(id).unwrap();
    assert!(store.load_theme_by_id(id).unwrap().is_none());
    assert_eq!(boundary_count(store, "themes"), n0);
    assert!(matches!(
        store.delete_theme(id),
        Err(RepositoryError::ThemeNotFound { .. })
    ));

    // --- Blueprint ---
    let bid = "a1e1d000-0731-4000-8000-000000000002";
    let blueprint = |desc: &str| -> Blueprint {
        def_from(serde_json::json!({
            "id": bid, "namespace": "com.test", "name": "conf-blueprint", "version": 1,
            "description": desc, "rootTypes": [],
            "createdAt": "2026-01-01T00:00:00Z"
        }))
    };
    let n0 = boundary_count(store, "blueprints");
    store.save_blueprint(&None, &blueprint("first")).unwrap();
    assert_eq!(
        store
            .load_blueprint_by_id(bid)
            .unwrap()
            .unwrap()
            .0
            .description,
        "first"
    );
    assert_eq!(boundary_count(store, "blueprints"), n0 + 1);
    store.save_blueprint(&None, &blueprint("second")).unwrap();
    assert_eq!(boundary_count(store, "blueprints"), n0 + 1);
    store.update_blueprint(&blueprint("third")).unwrap();
    assert_eq!(
        store
            .load_blueprint_by_id(bid)
            .unwrap()
            .unwrap()
            .0
            .description,
        "third"
    );
    store.delete_blueprint(bid).unwrap();
    assert!(store.load_blueprint_by_id(bid).unwrap().is_none());
    assert_eq!(boundary_count(store, "blueprints"), n0);
    assert!(matches!(
        store.delete_blueprint(bid),
        Err(RepositoryError::BlueprintNotFound { .. })
    ));

    // --- Vocabulary (versions coexist, each in its own file) ---
    let vid = "a1e1d000-0731-4000-8000-000000000003";
    let vocabulary = |version: u32, desc: &str| -> Vocabulary {
        def_from(serde_json::json!({
            "id": vid, "namespace": "com.test", "name": "conf-vocab", "version": version,
            "description": desc, "mode": "open", "terms": [],
            "createdAt": "2026-01-01T00:00:00Z"
        }))
    };
    let n0 = boundary_count(store, "vocabularies");
    store.save_vocabulary(&None, &vocabulary(1, "v1")).unwrap();
    assert_eq!(
        store
            .load_vocabulary_by_id(vid)
            .unwrap()
            .unwrap()
            .0
            .description
            .as_deref(),
        Some("v1")
    );
    store.save_vocabulary(&None, &vocabulary(1, "v1b")).unwrap();
    assert_eq!(boundary_count(store, "vocabularies"), n0 + 1);
    store.save_vocabulary(&None, &vocabulary(2, "v2")).unwrap();
    assert_eq!(boundary_count(store, "vocabularies"), n0 + 2);
    store.update_vocabulary(&vocabulary(2, "v2b")).unwrap();
    assert_eq!(boundary_count(store, "vocabularies"), n0 + 2);
    assert!(matches!(
        store.update_vocabulary(&vocabulary(9, "none")),
        Err(RepositoryError::NotFound { .. })
    ));

    // --- Lifecycle ---
    let lid = "a1e1d000-0731-4000-8000-000000000004";
    let lifecycle = |desc: &str| -> Lifecycle {
        def_from(serde_json::json!({
            "id": lid, "namespace": "com.test", "name": "conf-lifecycle", "version": 1,
            "description": desc, "states": [], "transitions": [], "initialState": "draft",
            "createdAt": "2026-01-01T00:00:00Z"
        }))
    };
    let n0 = boundary_count(store, "lifecycles");
    store.save_lifecycle(&None, &lifecycle("first")).unwrap();
    assert_eq!(
        store
            .load_lifecycle_by_id(lid)
            .unwrap()
            .unwrap()
            .0
            .description,
        Some("first".to_string())
    );
    store.save_lifecycle(&None, &lifecycle("second")).unwrap();
    assert_eq!(boundary_count(store, "lifecycles"), n0 + 1);
    store.update_lifecycle(&lifecycle("third")).unwrap();
    assert_eq!(
        store
            .load_lifecycle_by_id(lid)
            .unwrap()
            .unwrap()
            .0
            .description,
        Some("third".to_string())
    );

    // --- RelationTypeDefinition ---
    let rid = "a1e1d000-0731-4000-8000-000000000005";
    let relation_type = |label: &str| -> RelationTypeDefinition {
        def_from(serde_json::json!({
            "id": rid, "version": 1, "key": "conf-key", "namespace": "com.test",
            "label": label, "description": "d", "category": "association",
            "createdAt": "2026-01-01T00:00:00Z"
        }))
    };
    let n0 = boundary_count(store, "relationTypes");
    store
        .save_relation_type_definition(&None, &relation_type("first"))
        .unwrap();
    assert_eq!(
        store
            .load_relation_type_definition_by_id(rid)
            .unwrap()
            .unwrap()
            .0
            .label,
        "first"
    );
    store
        .save_relation_type_definition(&None, &relation_type("second"))
        .unwrap();
    assert_eq!(boundary_count(store, "relationTypes"), n0 + 1);
    store
        .update_relation_type_definition(&relation_type("third"))
        .unwrap();
    assert_eq!(
        store
            .load_relation_type_definition_by_id(rid)
            .unwrap()
            .unwrap()
            .0
            .label,
        "third"
    );
    store.delete_relation_type_definition(rid).unwrap();
    assert!(store
        .load_relation_type_definition_by_id(rid)
        .unwrap()
        .is_none());
    assert_eq!(boundary_count(store, "relationTypes"), n0);
    assert!(matches!(
        store.delete_relation_type_definition(rid),
        Err(RepositoryError::DefinitionNotFound { .. })
    ));
}

// ---------------------------------------------------------------------------
// Admission-gate tests (one per backend)
// ---------------------------------------------------------------------------

#[test]
fn file_store_passes_conformance() {
    let (store, _tmp) = init_file_store();
    run_conformance_suite(&store);
}

#[test]
fn json_store_passes_conformance() {
    let (store, _tmp) = init_json_store();
    run_conformance_suite(&store);
}

#[test]
fn memory_store_passes_conformance() {
    let store = init_memory_store();
    run_conformance_suite(&store);
}

// ---------------------------------------------------------------------------
// Cross-store portability tests (ADR-008)
// ---------------------------------------------------------------------------

#[test]
fn copy_repository_memory_to_file_preserves_instances() {
    let src = init_memory_store();
    let rec_id = "e0027f01-0001-4000-8000-aabbccddeeff";
    let note_id = "a0027f02-0002-4000-8000-aabbccddeeff";
    src.save_record(&make_record(rec_id, "Portability", None))
        .unwrap();
    src.save_note(&make_note(note_id, "Port Note", None))
        .unwrap();

    let tmp = TempDir::new().unwrap();
    let file = FileStore::new(tmp.path());
    copy_repository(&src, &file).expect("copy_repository memory→file must succeed");

    let loaded_rec = file
        .load_record_by_id(rec_id)
        .expect("load_record_by_id after memory→file copy must succeed");
    assert_eq!(loaded_rec.instance_id, rec_id);
    assert_eq!(loaded_rec.type_name, "Portability");

    let loaded_note = file
        .load_note_by_id(note_id)
        .expect("load_note_by_id after memory→file copy must succeed");
    assert_eq!(loaded_note.title.as_deref(), Some("Port Note"));
}

#[test]
fn copy_repository_memory_to_json_preserves_instances() {
    let src = init_memory_store();
    let rec_id = "e0027101-0001-4000-8000-aabbccddeeff";
    let note_id = "a0027102-0002-4000-8000-aabbccddeeff";
    src.save_record(&make_record(rec_id, "JsonPort", None))
        .unwrap();
    src.save_note(&make_note(note_id, "Json Port Note", None))
        .unwrap();

    let json = new_tree_session();
    copy_repository(&src, &json).expect("copy_repository memory→json must succeed");

    let loaded_rec = json
        .load_record_by_id(rec_id)
        .expect("load_record_by_id after memory→json copy must succeed");
    assert_eq!(loaded_rec.type_name, "JsonPort");

    let loaded_note = json
        .load_note_by_id(note_id)
        .expect("load_note_by_id after memory→json copy must succeed");
    assert_eq!(loaded_note.title.as_deref(), Some("Json Port Note"));
}

#[test]
fn copy_repository_full_chain_memory_json_file_memory() {
    // memory → json → file → fresh memory; verify instance ids and count preserved.
    let src_mem = init_memory_store();
    let ids = [
        ("0cba1001-0001-4000-8000-aabbccddeeff", "ChainRec1"),
        ("0cba1002-0002-4000-8000-aabbccddeeff", "ChainRec2"),
    ];
    for (id, name) in &ids {
        src_mem.save_record(&make_record(id, name, None)).unwrap();
    }

    // hop 1: memory → json
    let json = new_tree_session();
    copy_repository(&src_mem, &json).expect("memory→json hop must succeed");

    // hop 2: json → file
    let tmp2 = TempDir::new().unwrap();
    let file = FileStore::new(tmp2.path());
    copy_repository(&json, &file).expect("json→file hop must succeed");

    // hop 3: file → fresh memory (must start uninitialized — copy_repository initializes it)
    let dst_mem = MemoryStore::uninitialized();
    copy_repository(&file, &dst_mem).expect("file→memory hop must succeed");

    // Verify all ids survive the full chain.
    for (id, name) in &ids {
        let r = dst_mem
            .load_record_by_id(id)
            .unwrap_or_else(|e| panic!("load_record_by_id({id}) after full chain: {e}"));
        assert_eq!(&r.type_name, name, "type_name must survive full chain");
    }

    // Instance count must match — use list_instances (ADR-042 query surface) not the raw index.
    let dst_refs = dst_mem
        .list_instances(&InstanceQuery {
            tier: None,
            tag: None,
        })
        .expect("list_instances on copy destination must succeed");
    let src_refs = json
        .list_instances(&InstanceQuery {
            tier: None,
            tag: None,
        })
        .expect("list_instances on copy source must succeed");
    assert_eq!(
        dst_refs.len(),
        src_refs.len(),
        "instance count must be preserved across the full portability chain"
    );
}

// ---------------------------------------------------------------------------
// ADR-007 write-ordering tests — retired by RFC-038 Phase 3 (srs-rust#783):
// instance/container saves write only the entity file, so there is no
// entity-vs-index ordering left to test. The `SaveInstanceIndex` /
// `SaveContainerIndex` fail points were removed with the index writes.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// FileStore-only: abort_batch's honest refusal (srs-rust#1015 / #813)
// ---------------------------------------------------------------------------

#[test]
fn abort_batch_refuses_rather_than_pretending_to_roll_back() {
    // FileStore writes land immediately, so abort_batch has nothing to
    // revert. Pre-#1015 it silently no-op'd, letting migrate_carrier's own
    // comment claim a rollback guarantee the store never kept (srs-rust#813,
    // the srs#242 unit-3 incident: an aborted run left minted definitions on
    // disk). Post-#1015 it refuses with a named error instead of a quiet lie.
    let (store, _tmp) = init_json_store();
    let note_id = "aab0f001-0001-4000-8000-aabbccddeeff";
    let note = make_note(note_id, "Aborted Note", None);

    store.begin_batch();
    store
        .save_note(&note)
        .expect("save_note during batch must succeed");
    let err = store
        .abort_batch()
        .expect_err("abort_batch must refuse rather than claim a revert it cannot perform");
    assert!(
        matches!(err, RepositoryError::BatchSeamUnsupported { .. }),
        "abort_batch must report BatchSeamUnsupported, got: {err:?}"
    );

    // The write already landed on disk — abort_batch neither undoes it nor
    // claims to; that is exactly the honesty this fix adds.
    let result = store
        .find_instance(note_id)
        .expect("find_instance must not error after abort");
    assert!(
        result.is_some(),
        "FileStore writes land immediately; abort_batch cannot revert them (srs-rust#813)"
    );
}

// ---------------------------------------------------------------------------
// Area 5: catalog equality across the store matrix (RFC-038 acceptance test 3)
// ---------------------------------------------------------------------------
//
// FileStore(Disk) = FileStore(MemVfs `.srsj` session) = MemoryStore: the same
// logical content produces the same catalog — same ids, kinds and tiers, in
// the same [R14] order — and equivalent (here: empty) diagnostics. The
// database-shaped store is excluded (srs-rust#706).

fn make_relation(id: &str, source: &str, target: &str) -> srs_core::types::relation::Relation {
    serde_json::from_value(serde_json::json!({
        "relationId": id,
        "relationType": "precedes",
        "sourceInstanceId": source,
        "targetInstanceId": target,
        "createdAt": "2026-01-01T00:00:00Z"
    }))
    .expect("relation fixture must deserialize")
}

/// Write one logical content set through the trait surface.
fn populate_matrix_content(store: &dyn RepositoryStore) {
    let rec_a = "0a000001-0000-4000-8000-000000000001";
    let rec_b = "0a000002-0000-4000-8000-000000000002";
    let note_c = "0a000003-0000-4000-8000-000000000003";
    store
        .save_record(&make_record(rec_a, "MatrixA", Some(vec!["m".into()])))
        .unwrap();
    store
        .save_record(&make_record(rec_b, "MatrixB", None))
        .unwrap();
    store
        .save_note(&make_note(note_c, "Matrix Note", None))
        .unwrap();
    store
        .save_container(&make_container(
            "0c000001-0000-4000-8000-000000000001",
            "Matrix Container",
        ))
        .unwrap();
    store
        .save_relation(&make_relation(
            "0d000001-0000-4000-8000-000000000001",
            rec_a,
            rec_b,
        ))
        .unwrap();
}

/// The identity projection compared across backends: `(kind, id, tier)` per
/// set, in enumeration order. Locators are deliberately excluded — [R23]: a
/// locator is not semantic identity, and the backends may place files
/// differently.
fn catalog_identity(store: &dyn RepositoryStore) -> Vec<(String, String, Option<u8>)> {
    let cat = store.catalog().expect("catalog must build");
    assert!(
        cat.diagnostics.is_empty(),
        "matrix content must be diagnostic-free: {:?}",
        cat.diagnostics
    );
    let mut out = Vec::new();
    for (label, set) in [
        ("instance", &cat.instances),
        ("relation", &cat.relations),
        ("container", &cat.containers),
        ("source-document", &cat.source_documents),
    ] {
        for e in set {
            out.push((label.to_string(), e.id.clone(), e.tier));
        }
    }
    out
}

#[test]
fn store_matrix_produces_identical_catalogs() {
    // MemoryStore arm — initialized with the same repository metadata as the
    // file-backed arms, so the root-container embed matches too.
    let mem = MemoryStore::uninitialized();
    mem.initialize_repository(&init_input()).unwrap();
    populate_matrix_content(&mem);
    let mem_identity = catalog_identity(&mem);
    assert!(
        !mem_identity.is_empty(),
        "the matrix content must enumerate — an empty baseline proves nothing"
    );

    // FileStore(Disk) arm.
    let (disk, _tmp) = init_file_store();
    populate_matrix_content(&disk);
    let disk_identity = catalog_identity(&disk);

    // FileStore(MemVfs) arm, through the real `.srsj` codec round-trip.
    let (json, _tmp2) = init_json_store();
    populate_matrix_content(&json);
    let json_identity = catalog_identity(&json);

    assert_eq!(
        mem_identity, disk_identity,
        "MemoryStore vs FileStore(Disk)"
    );
    assert_eq!(
        disk_identity, json_identity,
        "FileStore(Disk) vs .srsj codec"
    );

    // The `.srsj` projection of the populated disk store reopens to the same
    // catalog — codec encode/decode changes nothing ([R17]/[R19]).
    let projected = srs_repository::srsj::to_srsj_string(&disk).expect("project to .srsj");
    let reopened = open_srsj(&projected).expect("projected document must reopen");
    assert_eq!(
        disk_identity,
        catalog_identity(&reopened),
        "a .srsj round-trip must preserve the catalog identity"
    );
}

// --- Area 8: two definitions sharing a name and an 8-hex id prefix (srs-rust#1621, I-137) ---

/// Two different definitions with the same slug and the same first eight hex digits of
/// their ids must both survive: a create never overwrites another definition's file.
fn suite_definition_name_collisions(store: &dyn RepositoryStore) {
    use srs_core::types::lifecycle::Lifecycle;
    use srs_core::types::relation_type_definition::RelationTypeDefinition;
    use srs_core::types::vocabulary::Vocabulary;

    let a = "cafef00d-0000-4000-8000-000000000001";
    let b = "cafef00d-0000-4000-8000-000000000002";

    // Field
    store
        .save_field(&None, &make_field(a, "clash", 1, "A"))
        .unwrap();
    store
        .save_field(&None, &make_field(b, "clash", 1, "B"))
        .unwrap();
    assert_eq!(
        store
            .load_field_by_id(a, None)
            .unwrap()
            .unwrap()
            .0
            .description,
        "A"
    );
    assert_eq!(
        store
            .load_field_by_id(b, None)
            .unwrap()
            .unwrap()
            .0
            .description,
        "B"
    );
    // Rewriting the first in place still finds its own file.
    store
        .save_field(&None, &make_field(a, "clash", 1, "A2"))
        .unwrap();
    assert_eq!(
        store
            .load_field_by_id(a, None)
            .unwrap()
            .unwrap()
            .0
            .description,
        "A2"
    );
    assert_eq!(
        store
            .load_field_by_id(b, None)
            .unwrap()
            .unwrap()
            .0
            .description,
        "B"
    );

    // Type
    store
        .save_type(&None, &make_type(a, "clash", 1, "A"))
        .unwrap();
    store
        .save_type(&None, &make_type(b, "clash", 1, "B"))
        .unwrap();
    assert_eq!(
        store
            .load_type_by_id(a, None)
            .unwrap()
            .unwrap()
            .0
            .description,
        "A"
    );
    assert_eq!(
        store
            .load_type_by_id(b, None)
            .unwrap()
            .unwrap()
            .0
            .description,
        "B"
    );

    // Vocabulary
    let vocab = |id: &str, desc: &str| -> Vocabulary {
        def_from(serde_json::json!({
            "id": id, "namespace": "com.test", "name": "clash", "version": 1,
            "description": desc, "mode": "open", "terms": [],
            "createdAt": "2026-01-01T00:00:00Z"
        }))
    };
    store.save_vocabulary(&None, &vocab(a, "A")).unwrap();
    store.save_vocabulary(&None, &vocab(b, "B")).unwrap();
    assert_eq!(
        store
            .load_vocabulary_by_id(a)
            .unwrap()
            .unwrap()
            .0
            .description,
        Some("A".to_string())
    );
    assert_eq!(
        store
            .load_vocabulary_by_id(b)
            .unwrap()
            .unwrap()
            .0
            .description,
        Some("B".to_string())
    );

    // Lifecycle
    let lifecycle = |id: &str, desc: &str| -> Lifecycle {
        def_from(serde_json::json!({
            "id": id, "namespace": "com.test", "name": "clash", "version": 1,
            "description": desc, "states": [], "transitions": [], "initialState": "draft",
            "createdAt": "2026-01-01T00:00:00Z"
        }))
    };
    store.save_lifecycle(&None, &lifecycle(a, "A")).unwrap();
    store.save_lifecycle(&None, &lifecycle(b, "B")).unwrap();
    assert_eq!(
        store
            .load_lifecycle_by_id(a)
            .unwrap()
            .unwrap()
            .0
            .description,
        Some("A".to_string())
    );
    assert_eq!(
        store
            .load_lifecycle_by_id(b)
            .unwrap()
            .unwrap()
            .0
            .description,
        Some("B".to_string())
    );

    // Relation type
    let relation_type = |id: &str, label: &str| -> RelationTypeDefinition {
        def_from(serde_json::json!({
            "id": id, "version": 1, "key": "clash", "namespace": "com.test",
            "label": label, "description": "d", "category": "association",
            "createdAt": "2026-01-01T00:00:00Z"
        }))
    };
    store
        .save_relation_type_definition(&None, &relation_type(a, "A"))
        .unwrap();
    store
        .save_relation_type_definition(&None, &relation_type(b, "B"))
        .unwrap();
    let label = |id: &str| {
        store
            .load_relation_type_definition_by_id(id)
            .unwrap()
            .unwrap()
            .0
            .label
    };
    assert_eq!((label(a).as_str(), label(b).as_str()), ("A", "B"));
}
