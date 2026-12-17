//! srs-rust#1041 (follow-up to #1034/#1031): `update_record`'s `extra`/`meta`
//! merge is proved only against `MemoryStore` in `record_store.rs`'s unit
//! tests. The bug it fixed (`UpdateRecordInput` had no `extra` field to
//! flatten into, so `meta` was silently dropped by serde) is exactly the
//! class of serialization interaction — key collision, actual JSON-on-disk
//! round trip — a `MemoryStore`-only test cannot catch. CLAUDE.md's Storage
//! Boundary Rules require a cross-store roundtrip test for new service
//! behaviour; this is the `FileStore` half.
//!
//! The store is dropped and re-opened from the same directory before the
//! final read, so the assertion exercises an actual disk round trip rather
//! than a value the store instance merely still holds in memory.

use srs_core::types::field::{AiGuidance, Field, FieldType};
use srs_core::types::record::FieldValues;
use srs_core::types::record_type::{FieldAssignment, RecordType};
use srs_repository::{
    package_service,
    record_store::{self, UpdateRecordInput},
    repository_lifecycle::{
        create_repository, InitializeRepositoryInput, PrimaryPackageMetadata, RepositoryMetadata,
    },
    FileStore,
};
use std::collections::BTreeMap;
use tempfile::TempDir;

fn init_input() -> InitializeRepositoryInput {
    InitializeRepositoryInput {
        repository: RepositoryMetadata {
            repository_id: "1041aaaa-0000-4000-8000-000000000001".to_string(),
            namespace: "com.test.metapersist".to_string(),
            srs_version: "2.0-draft".to_string(),
            title: None,
            description: None,
        },
        primary_package: PrimaryPackageMetadata {
            id: "1041bbbb-0000-4000-8000-000000000002".to_string(),
            namespace: "com.test.metapersist".to_string(),
            name: "primary".to_string(),
            version: "1.0.0".to_string(),
        },
    }
}

fn name_field() -> Field {
    Field {
        schema: None,
        id: "25ef2141-8073-5ede-a254-74a25f0435cb".to_string(),
        namespace: "com.test.metapersist".to_string(),
        name: "test-name".to_string(),
        version: 1,
        field_type: FieldType::string(),
        description: "Name field".to_string(),
        instructions: None,
        ai_guidance: Some(AiGuidance {
            purpose: "Test guidance".to_string(),
            ..Default::default()
        }),
        editor_hint: None,
        tags: None,
        lineage: None,
        provenance: None,
        created_at: "2026-01-01T00:00:00Z".to_string(),
    }
}

fn test_type() -> RecordType {
    RecordType {
        schema: None,
        ai_guidance: None,
        tags: None,
        id: "1041type-test-0001".to_string(),
        namespace: "com.test.metapersist".to_string(),
        name: "test-type".to_string(),
        version: 1,
        description: "Test type".to_string(),
        fields: vec![FieldAssignment {
            field_id: "1041field-name-0001".to_string(),
            order: 0,
            required: true,
            display_label: Some("Name".to_string()),
            description: None,
        }],
        extends_type_id: None,
        extends_type_version: None,
        field_order: None,
        field_assignment_overrides: None,
        identity_field_id: None,
        lifecycle: None,
        lifecycle_ref: None,
        validation_rules: None,
        created_at: "2026-01-01T00:00:00Z".to_string(),
        lineage: None,
        provenance: None,
    }
}

/// `record update`'s `extra`/`meta` merge (srs-rust#1031/#1034) must survive
/// an actual `FileStore` round trip, not just a `MemoryStore` one.
#[test]
fn file_store_update_record_persists_meta_round_trip() {
    let tmp = TempDir::new().unwrap();
    let store = FileStore::new(tmp.path());
    create_repository(&store, &init_input()).unwrap();
    package_service::create_field(&store, name_field()).unwrap();
    package_service::create_type(&store, test_type()).unwrap();

    let mut fv = FieldValues::new();
    fv.insert("test-name", serde_json::json!("Initial"));
    let record = record_store::create_record(&store, "1041type-test-0001", 1, fv, None, None)
        .expect("create");
    let id = record.instance_id.clone();

    let mut extra = BTreeMap::new();
    extra.insert(
        "meta".to_string(),
        serde_json::json!({"derivedFrom": "predecessor-id"}),
    );
    let mut fv = FieldValues::new();
    fv.insert("test-name", serde_json::json!("Initial"));
    record_store::update_record(
        &store,
        &id,
        UpdateRecordInput {
            field_values: fv,
            field_meta: None,
            tags: None,
            extra,
            ..Default::default()
        },
    )
    .expect("update");

    // Drop and re-open the store from the same directory: the assertion below
    // must read what actually landed on disk, not a value the original
    // `FileStore` instance still holds some other way.
    drop(store);
    let reopened = FileStore::new(tmp.path());
    let loaded = record_store::get_record_by_id(&reopened, &id)
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded.extra.get("meta"),
        Some(&serde_json::json!({"derivedFrom": "predecessor-id"})),
        "meta must survive an update_record round trip through actual JSON-on-disk storage"
    );
}

/// srs-rust#1478 (rfc-decision-2e0cd70a): `record fork` carries the original's
/// `meta` and tags, proved through an actual `FileStore` round trip.
#[test]
fn file_store_fork_carries_meta_and_tags_round_trip() {
    let tmp = TempDir::new().unwrap();
    let store = FileStore::new(tmp.path());
    create_repository(&store, &init_input()).unwrap();
    package_service::create_field(&store, name_field()).unwrap();
    package_service::create_type(&store, test_type()).unwrap();

    let mut fv = FieldValues::new();
    fv.insert("test-name", serde_json::json!("Original"));
    let record =
        record_store::create_record(&store, "1041type-test-0001", 1, fv.clone(), None, None)
            .expect("create");
    let id = record.instance_id.clone();

    let mut extra = BTreeMap::new();
    extra.insert(
        "meta".to_string(),
        serde_json::json!({"x.example": {"keep": 1}}),
    );
    record_store::update_record(
        &store,
        &id,
        UpdateRecordInput {
            field_values: fv,
            field_meta: None,
            tags: Some(vec!["alpha".to_string()]),
            extra,
            ..Default::default()
        },
    )
    .expect("update");

    let (pairs, _) = srs_repository::fork_service::fork_records(&store, std::slice::from_ref(&id))
        .expect("fork");
    let fork_id = pairs[0].fork_id.clone();

    drop(store);
    let reopened = FileStore::new(tmp.path());
    let fork = record_store::get_record_by_id(&reopened, &fork_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        fork.extra.get("meta"),
        Some(&serde_json::json!({"x.example": {"keep": 1}}))
    );
    assert_eq!(fork.tags, Some(vec!["alpha".to_string()]));
}

/// srs-rust#1484: a `field update` that would invalidate a record is refused and
/// leaves the definition file byte-identical on disk.
#[test]
fn file_store_field_update_breaking_records_is_refused_and_writes_nothing() {
    let tmp = TempDir::new().unwrap();
    let store = FileStore::new(tmp.path());
    create_repository(&store, &init_input()).unwrap();
    package_service::create_field(&store, name_field()).unwrap();
    package_service::create_type(&store, test_type()).unwrap();
    let mut fv = FieldValues::new();
    fv.insert("test-name", serde_json::json!("Initial"));
    record_store::create_record(&store, "1041type-test-0001", 1, fv, None, None).expect("create");

    let snapshot = |dir: &std::path::Path| -> BTreeMap<std::path::PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                // The derived catalog cache (ADR-056) is not part of the corpus.
                if p.ends_with(".srs/cache") {
                    continue;
                }
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.insert(p.clone(), std::fs::read(&p).unwrap());
                }
            }
        }
        out
    };
    let before = snapshot(tmp.path());

    let mut retyped = name_field();
    retyped.field_type = FieldType::integer();
    let err = package_service::update_field(&store, retyped).unwrap_err();
    assert_eq!(err.code(), "definition-change-breaks-records");
    assert_eq!(snapshot(tmp.path()), before, "refusal must write nothing");
}

/// srs-rust#1528 reproduction (probe): `create_record` persists a record whose
/// `fieldMeta.<field>.source` is outside `record.json`'s enum
/// (`human | ai | imported | derived`), and the next catalog load fails
/// `SRS038-R7-SCHEMA-VALIDATION`, which is fatal. The write should refuse.
/// Ignored until the owner rules where the check lives (core [R-series] rule
/// or the schema validator on the write path); remove `ignore` with the fix.
#[test]
fn create_record_refuses_out_of_enum_field_meta_source() {
    let tmp = TempDir::new().unwrap();
    let store = FileStore::new(tmp.path());
    create_repository(&store, &init_input()).unwrap();
    package_service::create_field(&store, name_field()).unwrap();
    package_service::create_type(&store, test_type()).unwrap();

    let mut fv = FieldValues::new();
    fv.insert("test-name", serde_json::json!("Initial"));
    let mut meta = indexmap::IndexMap::new();
    meta.insert(
        "test-name".to_string(),
        srs_core::types::record::FieldMeta {
            source: Some("not-an-enum-value".to_string()),
            ..Default::default()
        },
    );
    let created =
        record_store::create_record(&store, "1041type-test-0001", 1, fv, Some(meta), None);
    assert!(
        created.is_err(),
        "create must refuse an out-of-enum fieldMeta.source"
    );

    // Whatever happened, the repository must still load.
    drop(store);
    let reopened = FileStore::new(tmp.path());
    assert!(
        record_store::list_all_records(&reopened).is_ok(),
        "repository must still load after the refused write"
    );
}

/// RFC-038 Revision 18 [R7] (decision ba478783, srs-rust#1635): an unknown top-level key
/// carried in `Record.extra` is carried through the shared save path, never refused or
/// dropped. An out-of-contract value of a known key stays refused (the #1528 class).
#[test]
fn unknown_top_level_key_is_carried_through_save() {
    use srs_repository::store::RepositoryStore;
    let tmp = TempDir::new().unwrap();
    let file = FileStore::new(tmp.path());
    create_repository(&file, &init_input()).unwrap();
    package_service::create_field(&file, name_field()).unwrap();
    package_service::create_type(&file, test_type()).unwrap();
    let mut fv = FieldValues::new();
    fv.insert("test-name", serde_json::json!("Initial"));
    let created =
        record_store::create_record(&file, "1041type-test-0001", 1, fv, None, None).unwrap();
    let mut rec = file.load_record_by_id(&created.instance_id).unwrap();
    rec.extra
        .insert("x-thirdParty".into(), serde_json::json!(1));
    file.save_record(&rec).unwrap();
    drop(file);
    let reopened = FileStore::new(tmp.path());
    assert!(record_store::list_all_records(&reopened).is_ok());
    let on_disk = reopened.load_record_by_id(&created.instance_id).unwrap();
    assert_eq!(
        on_disk.extra.get("x-thirdParty"),
        Some(&serde_json::json!(1))
    );
}
