//! A repository at a `dataModelRevision` above the one this build reads is refused at load
//! with `data-model-revision-too-new`, so nothing is read and nothing is written
//! (srs-rust#1736, C-011). The manifest schema's `dataModelRevision` description, RFC-046
//! [R10] and RFC-052 [R7] each require the refusal.

use serde_json::{json, Value};
use srs_core::types::note::Note;
use srs_repository::error::RepositoryError;
use srs_repository::field_type_migration_service::CURRENT_DATA_MODEL_REVISION;
use srs_repository::repository_lifecycle::{
    create_repository, InitializeRepositoryInput, PrimaryPackageMetadata, RepositoryMetadata,
};
use srs_repository::store::{FileStore, RepositoryStore};
use srs_repository::tree_session::open_tree;
use std::collections::BTreeMap;
use tempfile::TempDir;

const CODE: &str = "data-model-revision-too-new";

fn repo() -> (TempDir, FileStore) {
    let tmp = TempDir::new().unwrap();
    let store = FileStore::new(tmp.path());
    create_repository(
        &store,
        &InitializeRepositoryInput {
            repository: RepositoryMetadata {
                repository_id: "17360000-0000-4000-8000-000000000001".into(),
                namespace: "com.test.newer".into(),
                srs_version: "2.0-draft".into(),
                title: None,
                description: None,
            },
            primary_package: PrimaryPackageMetadata {
                id: "17360000-0000-4000-8000-000000000002".into(),
                namespace: "com.test.newer".into(),
                name: "primary".into(),
                version: "1.0.0".into(),
            },
        },
    )
    .unwrap();
    (tmp, store)
}

fn stamp(tmp: &TempDir, revision: u64) {
    let path = tmp.path().join("manifest.json");
    let mut m: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    m["dataModelRevision"] = json!(revision);
    std::fs::write(&path, serde_json::to_vec_pretty(&m).unwrap()).unwrap();
}

fn note() -> Note {
    serde_json::from_value(json!({
        "instanceId": "17360000-0000-4000-8000-0000000000aa",
        "title": "n",
        "sections": [{"name": "body", "content": "text"}]
    }))
    .unwrap()
}

fn files(tmp: &TempDir) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().to_string();
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(tmp.path(), tmp.path(), &mut out);
    out
}

fn assert_too_new(err: RepositoryError) {
    assert_eq!(err.code(), CODE, "{err}");
    match err {
        RepositoryError::DataModelRevisionTooNew { declared } => {
            assert_eq!(declared, CURRENT_DATA_MODEL_REVISION + 1)
        }
        other => panic!("expected DataModelRevisionTooNew, got {other}"),
    }
}

#[test]
fn the_current_revision_loads() {
    let (_tmp, store) = repo();
    store.load_manifest().unwrap();
    store.catalog().unwrap();
}

#[test]
fn a_newer_repository_is_refused_at_load_and_nothing_is_written() {
    let (tmp, store) = repo();
    stamp(&tmp, CURRENT_DATA_MODEL_REVISION + 1);
    let before = files(&tmp);

    assert_too_new(store.load_manifest().unwrap_err());
    // The catalog carries the typed refusal, not a folded `manifest-invalid` diagnostic.
    assert_too_new(store.catalog().err().unwrap());
    // Validation is refused too: it is a read of content this build may not know.
    assert_too_new(srs_repository::validation::validate_repository(&store).unwrap_err());
    // A write is refused with the same code and leaves every file as it was.
    assert_too_new(
        srs_repository::services::create_note(&store, note())
            .err()
            .unwrap(),
    );
    assert_eq!(files(&tmp), before, "a refused load must write nothing");
}

/// The migration surface's exemption covers a corpus older than the build. It does not
/// reach a newer one: there is no registry entry that could bring it anywhere.
#[test]
fn the_migration_exemption_does_not_admit_a_newer_repository() {
    use srs_repository::migration_registry_service::{apply_migration, list_migrations};
    let (tmp, _) = repo();
    let exempt = FileStore::new(tmp.path()).with_rfc038_exemption();
    let ids: Vec<String> = list_migrations(&exempt)
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert!(ids.len() > 10, "the registry lists its entries: {ids:?}");

    stamp(&tmp, CURRENT_DATA_MODEL_REVISION + 1);
    let before = files(&tmp);
    assert_too_new(exempt.load_manifest().unwrap_err());
    assert_too_new(list_migrations(&exempt).err().unwrap());
    // Every entry, the ones that read the manifest as raw text included: none may restamp
    // or rewrite a corpus it does not know.
    for id in &ids {
        match apply_migration(&exempt, id) {
            Err(e) => assert_too_new(e),
            Ok(_) => panic!("migration '{id}' ran on a newer repository"),
        }
    }
    assert_eq!(
        files(&tmp),
        before,
        "no migration may write to a newer corpus"
    );
}

/// The in-memory tree session (the WASM path) is the same `FileStore`, so it refuses alike.
#[test]
fn a_newer_tree_session_is_refused() {
    let (tmp, _) = repo();
    let mut tree = files(&tmp);
    let mut m: Value = serde_json::from_slice(&tree["manifest.json"]).unwrap();
    m["dataModelRevision"] = json!(CURRENT_DATA_MODEL_REVISION + 1);
    tree.insert("manifest.json".into(), serde_json::to_vec(&m).unwrap());
    let err = match open_tree(tree) {
        Err(e) => e,
        Ok(session) => session.load_manifest().unwrap_err(),
    };
    assert_too_new(err);
}
