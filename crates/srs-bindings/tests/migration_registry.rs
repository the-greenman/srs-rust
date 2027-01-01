//! Smoke tests for the WASM `available_migrations` and `apply_migration` bindings (#461).
//!
//! Native Rust tests — run with `cargo test -p srs-bindings`. Exercises the underlying
//! service directly via `srs_repository::srsj::open_srsj`, since `to_js()` calls `js_sys::JSON::parse`
//! which panics off-wasm. The wasm-pack build proves the `#[wasm_bindgen]` exports compile.

use srs_repository::migration_registry_service::{self, MigrationStatus};

/// `.srsj` fixtures here are written below revision 10; they are brought to it through the
/// registry ladder (RFC-052 [R7]) before they are opened.
fn open_srsj(
    text: &str,
) -> Result<srs_repository::store::FileStore, srs_repository::error::RepositoryError> {
    srs_repository::srsj::open_srsj(
        &srs_repository::rfc052_root_container_migration_service::ladder_srsj_fixture(text)?,
    )
}

// A deliberately PRE-migration document: unstamped manifest still carrying
// `instanceIndex`. Read through the [R21] migrator exemption, as the WASM
// upgrade flow does (`SrsRepository::load_for_migration`).
fn minimal_srsj() -> String {
    serde_json::json!({
        "srsj": "2",
        "manifest": {
            "repositoryId": "test-migration-registry",
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "instanceIndex": [],
            "packageRef": {"mode": "local", "path": "package"}
        },
        "data": {
            "package/package.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": "pkg-migration-test",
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
                "compositions": [],
                "blueprints": []
            }
        }
    })
    .to_string()
}

#[test]
fn available_migrations_lists_the_registered_migrations_with_status() {
    let store =
        srs_repository::srsj::open_srsj_for_migration(&minimal_srsj()).expect("fixture must load");

    let migrations =
        migration_registry_service::list_migrations(&store).expect("list_migrations must succeed");

    assert_eq!(migrations.len(), 19, "expected exactly nineteen migrations");
    assert_eq!(migrations[0].id, "graduated-at-cleanup");
    assert_eq!(migrations[1].id, "revisions-sidecar-cleanup");
    assert_eq!(migrations[2].id, "field-type");
    assert_eq!(migrations[3].id, "rfc039-carrier");
    assert_eq!(migrations[4].id, "metamodel-v1-1-0");
    assert_eq!(migrations[5].id, "tier1-removal");
    assert_eq!(migrations[6].id, "substrate-properties-to-meta");
    assert_eq!(migrations[7].id, "composition-cutover");
    assert_eq!(migrations[8].id, "discovery-query-cutover");
    assert_eq!(migrations[9].id, "rfc043-container-entries");
    assert_eq!(migrations[10].id, "rfc046-actor-provenance");
    assert_eq!(migrations[11].id, "rfc052-root-container");
    assert_eq!(migrations[12].id, "rfc051-container-entries");
    assert_eq!(migrations[13].id, "rfc006-lifecycle-state-identity");
    assert_eq!(migrations[14].id, "rfc062-cross-repository-relations");
    assert_eq!(migrations[15].id, "migrate-identity");
    assert_eq!(migrations[16].id, "repo-upgrade");
    assert_eq!(migrations[17].id, "core-relation-type-reference-cleanup");
    assert_eq!(migrations[18].id, "rfc038-storage");

    // No legacy graduatedAt Notes → graduated-at-cleanup AlreadyApplied; no
    // .revisions.json sidecars → revisions-sidecar-cleanup AlreadyApplied;
    // unstamped manifest → field-type, rfc039-carrier, metamodel-v1-1-0,
    // tier1-removal, substrate-properties-to-meta, composition-cutover, and
    // discovery-query-cutover (and rfc043, rfc046, rfc052, rfc051) are all Needed; no container → migrate-identity
    // is NotApplicable; no instances → repo-upgrade is AlreadyApplied; the
    // manifest still carries `instanceIndex` → rfc038-storage is Needed
    // (truthful status; its apply refuses until srs-rust#828); the fixture
    // package declares no relationTypes at all → nothing to clean up.
    assert_eq!(migrations[0].status, MigrationStatus::AlreadyApplied);
    assert_eq!(migrations[1].status, MigrationStatus::AlreadyApplied);
    assert_eq!(migrations[2].status, MigrationStatus::Needed);
    assert_eq!(migrations[3].status, MigrationStatus::Needed);
    assert_eq!(migrations[4].status, MigrationStatus::Needed);
    assert_eq!(migrations[5].status, MigrationStatus::Needed);
    assert_eq!(migrations[6].status, MigrationStatus::Needed);
    assert_eq!(migrations[7].status, MigrationStatus::Needed);
    assert_eq!(migrations[8].status, MigrationStatus::Needed);
    assert_eq!(migrations[9].status, MigrationStatus::Needed);
    assert_eq!(migrations[10].status, MigrationStatus::Needed);
    assert_eq!(migrations[11].status, MigrationStatus::Needed);
    assert_eq!(migrations[12].status, MigrationStatus::Needed);
    assert_eq!(migrations[13].status, MigrationStatus::Needed);
    assert_eq!(migrations[14].status, MigrationStatus::Needed);
    assert_eq!(migrations[15].status, MigrationStatus::NotApplicable);
    assert_eq!(migrations[16].status, MigrationStatus::AlreadyApplied);
    assert_eq!(migrations[17].status, MigrationStatus::AlreadyApplied);
    assert_eq!(migrations[18].status, MigrationStatus::Needed);

    // Result serialises in camelCase for to_js.
    let json = serde_json::to_value(&migrations[0]).expect("must serialise");
    assert!(json["id"].is_string());
    assert!(json["title"].is_string());
    assert!(json["description"].is_string());
    assert!(json["status"].is_string());
}

#[test]
fn apply_migration_repo_upgrade_on_canonical_repo() {
    let store =
        srs_repository::srsj::open_srsj_for_migration(&minimal_srsj()).expect("fixture must load");

    // Nothing to upgrade: the entry is already applied, so apply is ok and says so (RFC-051 [R13]).
    let r = migration_registry_service::apply_migration(&store, "repo-upgrade")
        .expect("an already-applied entry reports alreadyApplied");
    assert_eq!(r.payload["alreadyApplied"], true);
}

#[test]
fn apply_migration_unknown_id_returns_error() {
    let store =
        srs_repository::srsj::open_srsj_for_migration(&minimal_srsj()).expect("fixture must load");

    let err = migration_registry_service::apply_migration(&store, "nonexistent-migration")
        .expect_err("unknown migration ID must return an error");

    assert_eq!(err.code(), "invalid-input");
    // generic bucket code: the message names the unknown id.
    let msg = err.to_string();
    assert!(
        msg.contains("nonexistent-migration"),
        "error must name the unknown ID, got: {msg}"
    );
}

#[test]
fn apply_migration_via_registry_migrate_identity() {
    let container_id = "550e8400-e29b-41d4-a716-446655440000";
    let note_id = "bbbb0001-0000-4000-8000-000000000001";

    // Build the fixture as a FileStore via SRSJ so MemoryStore (test-only) is not needed.
    let srsj = serde_json::json!({
        "srsj": "2",
        "manifest": {
            "dataModelRevision": 2,
            "repositoryId": container_id,
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "container": {
                "containerId": container_id,
                "title": "Test Repo",
                "identityInstanceId": note_id,
                "memberInstanceIds": [{"instanceId": note_id}]
            },
            "packageRef": {"mode": "local", "path": "package"}
        },
        "data": {
            "package/package.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": "pkg-migration-test",
                "title": "Test Package",
                "description": "",
                "status": "active",
                "createdAt": "2026-01-01T00:00:00Z",
                "namespace": "com.test",
                "name": "primary",
                "version": "1.0.0",
                "fields": [], "types": [], "relationTypes": [],
                "views": [], "compositions": [], "blueprints": []
            },
            // Embed-only root ([R1]) — a containers/*.json file sharing the
            // embed's id is a fatal duplicate-id.
            "records/notes/identity.json": {
                "instanceId": note_id,
                "title": "Test Repo",
                "sections": [{"name": "body", "content": "We build SRS."}]
            }
        }
    })
    .to_string();

    let store = open_srsj(&srsj).expect("fixture must load");

    // Before apply: migrate-identity should be Needed.
    let before = migration_registry_service::list_migrations(&store).unwrap();
    let id_before = before.iter().find(|m| m.id == "migrate-identity").unwrap();
    assert_eq!(id_before.status, MigrationStatus::Needed);

    // Apply via the registry.
    let result = migration_registry_service::apply_migration(&store, "migrate-identity")
        .expect("apply_migration must succeed");
    assert_eq!(result.id, "migrate-identity");
    assert!(
        result.payload["newIdentityId"].is_string(),
        "payload must contain newIdentityId"
    );
    assert_eq!(result.payload["statement"], "We build SRS.");

    // After apply: migrate-identity should be AlreadyApplied.
    let after = migration_registry_service::list_migrations(&store).unwrap();
    let id_after = after.iter().find(|m| m.id == "migrate-identity").unwrap();
    assert_eq!(id_after.status, MigrationStatus::AlreadyApplied);
}

// ── Revision steps in the listing (srs-rust#1466) ─────────────────────────────

/// A repository with a Tier-0 identity note, brought through the registry to `revision`
/// (and no further) and returned as the file tree `load_tree` receives.
fn tree_at_revision(revision: u64) -> std::collections::BTreeMap<String, Vec<u8>> {
    let container_id = "550e8400-e29b-41d4-a716-446655441466";
    let note_id = "bbbb1466-0000-4000-8000-000000000001";
    let srsj = serde_json::json!({
        "srsj": "2",
        "manifest": {
            "dataModelRevision": 2,
            "repositoryId": container_id,
            "srsVersion": "2.0-draft",
            "namespace": "com.test",
            "container": {
                "containerId": container_id,
                "title": "Test Repo",
                "identityInstanceId": note_id,
                "memberInstanceIds": [{"instanceId": note_id}]
            },
            "packageRef": {"mode": "local", "path": "package"}
        },
        "data": {
            "package/package.json": {
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": "pkg-migration-test", "title": "Test Package", "description": "",
                "status": "active", "createdAt": "2026-01-01T00:00:00Z",
                "namespace": "com.test", "name": "primary", "version": "1.0.0",
                "fields": [], "types": [], "relationTypes": [],
                "views": [], "compositions": [], "blueprints": []
            },
            "records/notes/test-repo-bbbb1466.json": {
                "instanceId": note_id,
                "title": "Test Repo",
                "sections": [{"name": "body", "content": "We build SRS."}]
            }
        }
    })
    .to_string();
    let store = srs_repository::srsj::open_srsj_for_migration(&srsj).unwrap();
    while let Some(next) = migration_registry_service::list_migrations(&store)
        .unwrap()
        .into_iter()
        .find(|m| {
            m.status == MigrationStatus::Needed
                && m.revision_step.as_ref().is_some_and(|s| s.to <= revision)
        })
    {
        migration_registry_service::apply_migration(&store, &next.id).unwrap();
    }
    srs_repository::export_tree(&store).unwrap()
}

/// One listing entry: id, status and revision step `(from, to)`.
type Row = (String, MigrationStatus, Option<(u64, u64)>);

fn statuses(store: &srs_repository::store::FileStore) -> Vec<Row> {
    migration_registry_service::list_migrations(store)
        .unwrap()
        .into_iter()
        .map(|m| (m.id, m.status, m.revision_step.map(|s| (s.from, s.to))))
        .collect()
}

fn needed_revision_steps(rows: &[Row]) -> Vec<&str> {
    rows.iter()
        .filter(|(_, s, step)| *s == MigrationStatus::Needed && step.is_some())
        .map(|(id, ..)| id.as_str())
        .collect()
}

#[test]
fn available_migrations_flags_revision_steps_on_revision_9_and_10_trees() {
    for (revision, pending) in [
        (
            9,
            vec![
                "rfc052-root-container",
                "rfc051-container-entries",
                "rfc006-lifecycle-state-identity",
                "rfc062-cross-repository-relations",
            ],
        ),
        (
            10,
            vec![
                "rfc051-container-entries",
                "rfc006-lifecycle-state-identity",
                "rfc062-cross-repository-relations",
            ],
        ),
        (
            11,
            vec![
                "rfc006-lifecycle-state-identity",
                "rfc062-cross-repository-relations",
            ],
        ),
        (12, vec!["rfc062-cross-repository-relations"]),
    ] {
        // `available_migrations` lists from the migrator view of the `load_tree` handle.
        let wasm = srs_repository::open_tree(tree_at_revision(revision))
            .unwrap()
            .with_rfc038_exemption();
        let rows = statuses(&wasm);

        // Revision-keyed entries carry their step; structural ones carry none.
        let step = |id: &str| rows.iter().find(|r| r.0 == id).unwrap().2;
        assert_eq!(step("field-type"), Some((0, 1)));
        assert_eq!(step("rfc052-root-container"), Some((9, 10)));
        assert_eq!(step("rfc051-container-entries"), Some((10, 11)));
        assert_eq!(step("rfc006-lifecycle-state-identity"), Some((11, 12)));
        assert_eq!(step("rfc062-cross-repository-relations"), Some((12, 13)));
        for structural in [
            "graduated-at-cleanup",
            "revisions-sidecar-cleanup",
            "migrate-identity",
            "repo-upgrade",
            "core-relation-type-reference-cleanup",
            "rfc038-storage",
        ] {
            assert_eq!(step(structural), None, "{structural} is structural");
        }
        assert_eq!(needed_revision_steps(&rows), pending, "revision {revision}");

        // Serialised as `revisionStep: {from, to} | null` for `to_js`.
        let json =
            serde_json::to_value(migration_registry_service::list_migrations(&wasm).unwrap())
                .unwrap();
        let by_id = |id: &str| {
            json.as_array()
                .unwrap()
                .iter()
                .find(|m| m["id"] == id)
                .unwrap()["revisionStep"]
                .clone()
        };
        assert_eq!(
            by_id("rfc051-container-entries"),
            serde_json::json!({"from": 10, "to": 11})
        );
        assert!(by_id("migrate-identity").is_null());

        // The same tree on disk, as `srs repo migrations` reads it: every status agrees.
        let dir = tempfile::TempDir::new().unwrap();
        for (path, bytes) in tree_at_revision(revision) {
            let p = dir.path().join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        }
        let cli = srs_repository::store::FileStore::new(dir.path()).with_rfc038_exemption();
        assert_eq!(
            statuses(&cli),
            rows,
            "CLI and WASM disagree at revision {revision}"
        );
    }
}

/// The reported mismatch (srs-rust#1466): through the gated `load_tree` handle the revision
/// gate refuses the structural probes, which `list_migrations` reports as a conservative
/// `needed`. The migrator view runs them: the identity note really needs `migrate-identity`
/// (structural, so not a load-gate entry), and `repo-upgrade` has nothing to do.
#[test]
fn a_gated_tree_handle_would_misreport_structural_probes_as_needed() {
    let tree = tree_at_revision(10);
    let status = |rows: &[Row], id: &str| rows.iter().find(|r| r.0 == id).unwrap().1.clone();

    let gated = statuses(&srs_repository::open_tree(tree.clone()).unwrap());
    assert_eq!(status(&gated, "repo-upgrade"), MigrationStatus::Needed);

    let view = statuses(
        &srs_repository::open_tree(tree)
            .unwrap()
            .with_rfc038_exemption(),
    );
    assert_eq!(
        status(&view, "repo-upgrade"),
        MigrationStatus::AlreadyApplied
    );
    assert_eq!(status(&view, "migrate-identity"), MigrationStatus::Needed);
}
