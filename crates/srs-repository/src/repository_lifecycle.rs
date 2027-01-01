use crate::core_purpose;
use crate::error::RepositoryError;
use crate::record_store::{delete_record, write_new_record};
use crate::store::{RecordTier, RepositoryStore};
use crate::writer::new_instance_id;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use srs_core::types::container::Container;

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryMetadata {
    pub repository_id: String,
    pub namespace: String,
    pub srs_version: String,
    pub title: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrimaryPackageMetadata {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeRepositoryInput {
    pub repository: RepositoryMetadata,
    pub primary_package: PrimaryPackageMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRepositoryResult {
    pub repo_root: PathBuf,
    pub repository_id: String,
    pub package_id: String,
    pub identity_instance_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryStatus {
    pub exists: bool,
}

// Purpose-type constants are in crate::core_purpose (shared with migrate_identity_service).

/// Build the initial container for a newly created repository.
/// Business rule: containerId = repositoryId, title = the repository's effective title.
pub(crate) fn default_repository_container(container_id: &str, title: &str) -> Container {
    Container {
        container_id: container_id.to_string(),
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
        extra: std::collections::BTreeMap::new(),
    }
}

pub fn create_repository(
    store: &dyn RepositoryStore,
    input: &InitializeRepositoryInput,
) -> Result<CreateRepositoryResult, RepositoryError> {
    validate_initialize_input(input)?;

    if store.repository_exists()? {
        return Err(RepositoryError::RepositoryAlreadyExists {
            path: store.repository_root(),
        });
    }

    // Normalize title: if not provided, fall back to namespace (business rule, not adapter concern).
    let mut resolved = input.clone();
    if resolved.repository.title.is_none() {
        resolved.repository.title = Some(input.repository.namespace.clone());
    }
    let result = store.initialize_repository(&resolved)?;

    // A repository created by this build is, by construction, at this build's
    // data-model generation (RFC-033 [R6]). Stamping it here is what makes an
    // *absent* stamp mean "authored before migration #1" rather than "we never
    // got around to writing one".
    crate::field_type_migration_service::stamp_data_model_revision(
        store,
        crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION,
    )?;

    Ok(result)
}

/// Writes the root purpose record and sets it as the root container's identity.
///
/// Writes the root container's file (RFC-052) and then, when the manifest names no root
/// yet, `manifest.rootContainerId`. If either write fails the record is removed via
/// `delete_record` (best-effort, errors swallowed). Not crash-safe — a process kill between
/// writes bypasses this handler. See ADR-024.
fn scaffold_purpose_record(
    store: &dyn RepositoryStore,
    repository_id: &str,
    container_title: &str,
    record_title: Option<&str>,
    description: Option<&str>,
    created_by: Option<srs_core::types::actor::Actor>,
) -> Result<String, RepositoryError> {
    let instance_id = new_instance_id();
    let now = Utc::now().to_rfc3339();
    let mut record = core_purpose::build_purpose_record(
        &instance_id,
        description.unwrap_or(""),
        record_title,
        &now,
    );

    record.created_by = created_by;
    write_new_record(store, &record, store.record_tier_dir(RecordTier::Tier2))?;

    // Membership comes from the tree ([R1]); the root container is an
    // ordinary member of the container set (RFC-052), written at its file and
    // then named by `manifest.rootContainerId` when the manifest names none.
    let mut manifest = store.load_manifest()?;
    let mut container = match crate::container_service::resolve_root_container(store, &manifest)? {
        Some(c) => c,
        None => default_repository_container(repository_id, container_title),
    };
    container.identity_instance_id = Some(instance_id.clone());
    container
        .member_instance_ids
        .get_or_insert_with(Vec::new)
        .push(srs_core::types::container::ContainerEntry::new(
            instance_id.clone(),
        ));

    let written = crate::store::save_root_container(store, &container).and_then(|()| {
        if manifest.root_container_id() == Some(container.container_id.as_str()) {
            return Ok(());
        }
        manifest.set_root_container_id(Some(container.container_id.clone()));
        store.save_manifest(&manifest)
    });
    if let Err(e) = written {
        // Best-effort rollback of the record this same call just wrote —
        // the srs-rust#1025 inbound-relations gate is for a caller's
        // intentional delete, not our own half-finished scaffold.
        let _ = delete_record(store, &instance_id, true);
        return Err(e);
    }

    Ok(instance_id)
}

pub fn create_repository_with_intent(
    store: &dyn RepositoryStore,
    input: &InitializeRepositoryInput,
) -> Result<CreateRepositoryResult, RepositoryError> {
    // The root container takes the repository id as its containerId, which
    // must be a UUID — refuse up front rather than write an unloadable repo.
    if uuid::Uuid::parse_str(input.repository.repository_id.trim()).is_err() {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "repository.repository_id must be a UUID".to_string(),
        });
    }
    // RFC-046 [R3]/[R12]: the scaffolded purpose record is a creation — stamp it, and refuse an
    // invalid session actor before anything is written. No revision check: the corpus is
    // born at the current revision.
    let created_by = crate::actor_service::validated_session_actor(store)?;
    let mut result = create_repository(store, input)?;

    // Effective title matches the normalization applied in create_repository.
    let effective_title = input
        .repository
        .title
        .as_deref()
        .unwrap_or(input.repository.namespace.as_str());
    let identity_instance_id = scaffold_purpose_record(
        store,
        &result.repository_id,
        effective_title,
        input.repository.title.as_deref(),
        input.repository.description.as_deref(),
        created_by,
    )?;
    result.identity_instance_id = Some(identity_instance_id);

    Ok(result)
}

/// Derive a default namespace from a repository title.
///
/// Produces `"com.example.<slug>"` where `<slug>` is the title lowercased,
/// stripped of non-alphanumeric-non-space characters, with spaces replaced
/// by hyphens (e.g. `"My Org"` → `"com.example.my-org"`).
///
/// `"com.example."` is an intentional placeholder prefix. Callers that require
/// a different organisational prefix should supply an explicit `namespace` instead
/// of relying on the derived default.
pub(crate) fn derive_namespace_from_title(title: &str) -> String {
    let slug = title
        .to_lowercase()
        .split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    format!("com.example.{slug}")
}

/// The one `repo create` request every adapter (CLI, WASM) sends: only
/// `namespace` or `title` is required (an omitted namespace is derived from
/// the title, #1265); every other knob is defaulted here, once —
/// fresh UUIDs for the repository and primary package, srs `2.0-draft`,
/// package `primary` 1.0.0 in the repository namespace, title = namespace.
/// `description` becomes the purpose (identity) record's description.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateBlankRepositoryInput {
    pub namespace: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub repository_id: Option<String>,
    pub srs_version: Option<String>,
    pub package_id: Option<String>,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub package_namespace: Option<String>,
}

const DEFAULT_SRS_VERSION: &str = "2.0-draft";
const DEFAULT_PACKAGE_NAME: &str = "primary";
const DEFAULT_PACKAGE_VERSION: &str = "1.0.0";

/// `create_repository_with_intent` with the defaults filled in. Works on any
/// store, incl. a tree session.
pub fn create_blank_repository(
    store: &dyn RepositoryStore,
    input: CreateBlankRepositoryInput,
) -> Result<CreateRepositoryResult, RepositoryError> {
    let mint = || uuid::Uuid::new_v4().to_string();
    let namespace = match input.namespace {
        Some(ns) => ns,
        None => match input.title.as_deref() {
            Some(t) if t.chars().any(char::is_alphanumeric) => derive_namespace_from_title(t),
            _ => {
                return Err(RepositoryError::InvalidInput {
                    message: "namespace or title is required".into(),
                })
            }
        },
    };
    create_repository_with_intent(
        store,
        &InitializeRepositoryInput {
            repository: RepositoryMetadata {
                repository_id: input.repository_id.unwrap_or_else(mint),
                namespace: namespace.clone(),
                srs_version: input
                    .srs_version
                    .unwrap_or_else(|| DEFAULT_SRS_VERSION.to_string()),
                title: input.title,
                description: input.description,
            },
            primary_package: PrimaryPackageMetadata {
                id: input.package_id.unwrap_or_else(mint),
                namespace: input.package_namespace.unwrap_or(namespace),
                name: input
                    .package_name
                    .unwrap_or_else(|| DEFAULT_PACKAGE_NAME.to_string()),
                version: input
                    .package_version
                    .unwrap_or_else(|| DEFAULT_PACKAGE_VERSION.to_string()),
            },
        },
    )
}

pub fn get_repository_status(
    store: &dyn RepositoryStore,
) -> Result<RepositoryStatus, RepositoryError> {
    Ok(RepositoryStatus {
        exists: store.repository_exists()?,
    })
}

/// Input for re-stamping a seed repository's identity.
///
/// # ID generation
/// `repository_id: None` triggers UUID v4 auto-mint inside the service, so
/// WASM and other non-CLI callers benefit without needing UUID generation logic
/// of their own. This intentionally differs from `create_repository`, which
/// requires the caller to pre-mint an ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitNewRepositoryInput {
    pub repository_id: Option<String>,
    pub namespace: String,
    pub title: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitNewRepositoryResult {
    pub repository_id: String,
    pub namespace: String,
    pub package_id: String,
    pub package_version: String,
}

/// Re-stamp a seed repository's identity and update `installedAt` on its upstream package.
///
/// The store must already contain a manifest with an `upstreamPackage` object at either
/// the RFC-014 top-level location or the pre-RFC-014 `meta.upstreamPackage` location.
/// The top-level location is tried first (RFC-014-migrated stores); `meta.upstreamPackage`
/// is the fallback for pre-RFC-014 seeds. All other `upstreamPackage` fields are preserved.
pub fn init_new_repository(
    store: &dyn RepositoryStore,
    input: InitNewRepositoryInput,
) -> Result<InitNewRepositoryResult, RepositoryError> {
    if input.namespace.trim().is_empty() {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "namespace must not be empty".to_string(),
        });
    }
    if input.title.trim().is_empty() {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "title must not be empty".to_string(),
        });
    }

    let repository_id = input
        .repository_id
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    let mut manifest = store.load_manifest()?;

    let seed_id = crate::resource_uri::repository_id(&manifest)
        .unwrap_or_default()
        .to_string();
    manifest.extra.insert(
        "repositoryId".to_string(),
        Value::String(repository_id.clone()),
    );
    manifest.extra.insert(
        "namespace".to_string(),
        Value::String(input.namespace.clone()),
    );
    manifest
        .extra
        .insert("title".to_string(), Value::String(input.title));
    if let Some(d) = input.description {
        manifest
            .extra
            .insert("description".to_string(), Value::String(d));
    }

    // Stamp installedAt on the typed upstream_package field (normalised by load_manifest migration).
    if let Some(ref mut up) = manifest.upstream_package {
        up.installed_at = Utc::now().to_rfc3339();
    } else {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "upstreamPackage is absent — store must be a seed with upstream provenance"
                .to_string(),
        });
    }

    // RFC-062 [R8]: a seed gets a new repository id here, so a relation naming the seed's own
    // id names the new repository from now on: written as absent.
    for mut relation in store.list_relations()? {
        let stored = relation.clone();
        relation.clear_repository_id(&seed_id);
        if relation != stored {
            store.save_relation(&relation)?;
        }
    }

    store.save_manifest(&manifest)?;

    let pkg = store.load_package()?;
    Ok(InitNewRepositoryResult {
        repository_id,
        namespace: input.namespace,
        package_id: pkg.id,
        package_version: pkg.version,
    })
}

fn validate_initialize_input(input: &InitializeRepositoryInput) -> Result<(), RepositoryError> {
    let checks = [
        (
            "repository.repository_id",
            input.repository.repository_id.trim(),
        ),
        ("repository.namespace", input.repository.namespace.trim()),
        (
            "repository.srs_version",
            input.repository.srs_version.trim(),
        ),
        ("primary_package.id", input.primary_package.id.trim()),
        (
            "primary_package.namespace",
            input.primary_package.namespace.trim(),
        ),
        ("primary_package.name", input.primary_package.name.trim()),
        (
            "primary_package.version",
            input.primary_package.version.trim(),
        ),
    ];
    if matches!(&input.repository.title, Some(t) if t.trim().is_empty()) {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "repository.title must not be empty when given".to_string(),
        });
    }
    for (field, value) in checks {
        if value.is_empty() {
            return Err(RepositoryError::InvalidRepositoryInitialization {
                message: format!("{field} must not be empty"),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_purpose;
    use crate::store::memory::MemoryStore;
    use crate::store::{FileStore, RepositoryStore};
    use srs_core::extensions::import_tracking::UpstreamPackage;
    use tempfile::TempDir;

    fn input() -> InitializeRepositoryInput {
        InitializeRepositoryInput {
            repository: RepositoryMetadata {
                repository_id: "c0000001-0000-4000-8000-000000000001".to_string(),
                namespace: "com.semanticops.test".to_string(),
                srs_version: "2.0-draft".to_string(),
                title: None,
                description: None,
            },
            primary_package: PrimaryPackageMetadata {
                id: "pkg-1".to_string(),
                namespace: "com.semanticops.test".to_string(),
                name: "primary".to_string(),
                version: "1.0.0".to_string(),
            },
        }
    }

    #[test]
    fn create_repository_service_initializes_memory_store() {
        let store = MemoryStore::uninitialized();
        let result = create_repository(&store, &input()).unwrap();
        assert_eq!(result.repo_root, std::path::PathBuf::from("/memory"));

        let package = store.load_package().unwrap();
        assert_eq!(package.id, "pkg-1");
    }

    #[test]
    fn create_blank_repository_owns_the_defaults() {
        let store = MemoryStore::uninitialized();
        let result = create_blank_repository(
            &store,
            CreateBlankRepositoryInput {
                namespace: Some("com.t.blank".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(uuid::Uuid::parse_str(&result.repository_id).is_ok());
        assert!(uuid::Uuid::parse_str(&result.package_id).is_ok());
        let package = store.load_package().unwrap();
        assert_eq!(
            (package.name.as_str(), package.version.as_str()),
            ("primary", "1.0.0")
        );
        assert_eq!(package.namespace, "com.t.blank");
        let m = store.load_manifest().unwrap();
        assert_eq!(m.extra["srsVersion"], "2.0-draft");
        assert_eq!(m.extra["title"], "com.t.blank");
        assert_eq!(
            m.extra["dataModelRevision"],
            crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION
        );
        let c = crate::container_service::resolve_root_container(&store, &m)
            .unwrap()
            .unwrap();
        assert_eq!(c.identity_instance_id, result.identity_instance_id);
        assert!(
            c.anchor_instance_id.is_none(),
            "blank repo has no typed anchor"
        );

        let blank_title = CreateBlankRepositoryInput {
            namespace: Some("com.t.x".into()),
            title: Some("  ".into()),
            ..Default::default()
        };
        assert!(create_blank_repository(&MemoryStore::uninitialized(), blank_title).is_err());
        let bad_id = CreateBlankRepositoryInput {
            namespace: Some("com.t.x".into()),
            repository_id: Some("not-a-uuid".into()),
            ..Default::default()
        };
        assert!(create_blank_repository(&MemoryStore::uninitialized(), bad_id).is_err());
    }

    #[test]
    fn create_blank_repository_derives_namespace_from_title() {
        let store = MemoryStore::uninitialized();
        let input = CreateBlankRepositoryInput {
            title: Some("My Essays".into()),
            ..Default::default()
        };
        create_blank_repository(&store, input).unwrap();
        let ns = derive_namespace_from_title("My Essays");
        assert_eq!(ns, "com.example.my-essays");
        assert_eq!(store.load_package().unwrap().namespace, ns);
        assert_eq!(store.load_manifest().unwrap().extra["namespace"], ns);
    }

    #[test]
    fn create_blank_repository_needs_namespace_or_title() {
        for title in [None, Some("".to_string()), Some("  !! ".to_string())] {
            let input = CreateBlankRepositoryInput {
                title,
                ..Default::default()
            };
            let err = create_blank_repository(&MemoryStore::uninitialized(), input).unwrap_err();
            assert_eq!(err.code(), "invalid-input"); // generic bucket code: the message check below is the discriminator
            assert!(err.to_string().contains("namespace or title is required"));
        }
    }

    #[test]
    fn create_repository_service_initializes_filestore() {
        let tmp = TempDir::new().unwrap();
        let store = FileStore::new(tmp.path());

        create_repository(&store, &input()).unwrap();
        assert!(tmp.path().join(".srs").is_dir());
        assert!(tmp.path().join("manifest.json").is_file());
        assert!(tmp.path().join("package/package.json").is_file());

        let package = store.load_package().unwrap();
        assert_eq!(package.id, "pkg-1");
        assert!(package
            .fields
            .iter()
            .any(|f| f.namespace == "com.semanticops.core"));
    }

    #[test]
    fn create_repository_service_filestore_marker_survives_empty_dir_pruning() {
        // Git does not track empty directories — a `.srs/` with zero regular
        // files inside it would be dropped on first commit and the parent
        // stops being detectable as an SRS repository (srs-rust#959). Assert
        // the directory actually holds a regular file, not just that it
        // exists as a directory in this process's temp filesystem.
        let tmp = TempDir::new().unwrap();
        let store = FileStore::new(tmp.path());
        create_repository(&store, &input()).unwrap();

        let marker = tmp.path().join(".srs");
        let has_regular_file = std::fs::read_dir(&marker)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_type().map(|t| t.is_file()).unwrap_or(false));
        assert!(
            has_regular_file,
            ".srs/ must hold at least one regular file (CC-54) or it does not \
             survive a git commit of the newly created repository"
        );
    }

    #[test]
    fn create_repository_service_rejects_duplicate() {
        let store = MemoryStore::uninitialized();
        create_repository(&store, &input()).unwrap();

        let second = create_repository(&store, &input());
        assert!(matches!(
            second,
            Err(RepositoryError::RepositoryAlreadyExists { .. })
        ));
    }

    #[test]
    fn create_repository_service_rejects_invalid_metadata() {
        let store = MemoryStore::uninitialized();
        let mut bad = input();
        bad.repository.namespace = " ".to_string();

        let result = create_repository(&store, &bad);
        assert!(matches!(
            result,
            Err(RepositoryError::InvalidRepositoryInitialization { .. })
        ));
    }

    // ── init_new_repository tests ─────────────────────────────────────────────

    /// Build an empty MemoryStore and stamp upstream_package into its manifest.
    fn seed_memory_store() -> MemoryStore {
        let store = MemoryStore::empty();
        let mut manifest = store.load_manifest().unwrap();
        manifest.extra.insert(
            "repositoryId".to_string(),
            serde_json::json!("seed-repo-id"),
        );
        manifest.extra.insert(
            "namespace".to_string(),
            serde_json::json!("com.mudemocracy.governance"),
        );
        manifest
            .extra
            .insert("title".to_string(), serde_json::json!("Seed"));
        manifest.upstream_package = Some(UpstreamPackage {
            package_id: "pkg-upstream-001".to_string(),
            namespace: "com.mudemocracy.governance".to_string(),
            name: "Governance".to_string(),
            version: "1.0.0".to_string(),
            installed_at: String::new(),
        });
        store.save_manifest(&manifest).unwrap();
        store
    }

    fn seed_srsj() -> String {
        serde_json::json!({
            "srsj": "2",
            "manifest": {
                "repositoryId": "seed-repo-id",
                "srsVersion": "2.0-draft",
                "namespace": "com.mudemocracy.governance",
                "dataModelRevision": 2,
                "packageRef": {"mode": "local", "path": "package"},
                "meta": {
                    "upstreamPackage": {
                        "packageId": "pkg-upstream-001",
                        "namespace": "com.mudemocracy.governance",
                        "name": "Governance",
                        "version": "1.0.0",
                        "installedAt": ""
                    }
                }
            },
            "data": {
                "package/package.json": {
                    "id": "pkg-upstream-001",
                    "namespace": "com.mudemocracy.governance",
                    "name": "Governance",
                    "version": "1.0.0",
                    "fields": [], "types": [], "relationTypes": [],
                    "views": [], "compositions": []
                }
            }
        })
        .to_string()
    }

    /// RFC-014 format: `upstreamPackage` at top level (not under `meta`).
    fn seed_rfc014_srsj() -> String {
        serde_json::json!({
            "srsj": "2",
            "manifest": {
                "repositoryId": "seed-repo-id",
                "srsVersion": "2.0-draft",
                "namespace": "com.mudemocracy.governance",
                "dataModelRevision": 2,
                "packageRef": {"mode": "local", "path": "package"},
                "upstreamPackage": {
                    "packageId": "pkg-upstream-001",
                    "namespace": "com.mudemocracy.governance",
                    "name": "Governance",
                    "version": "1.0.0",
                    "installedAt": ""
                }
            },
            "data": {
                "package/package.json": {
                    "id": "pkg-upstream-001",
                    "namespace": "com.mudemocracy.governance",
                    "name": "Governance",
                    "version": "1.0.0",
                    "fields": [], "types": [], "relationTypes": [],
                    "views": [], "compositions": []
                }
            }
        })
        .to_string()
    }

    #[test]
    fn init_new_repository_updates_identity_on_memory_store() {
        let store = seed_memory_store();
        let input = super::InitNewRepositoryInput {
            repository_id: None,
            namespace: "com.example.test".to_string(),
            title: "Test Repo".to_string(),
            description: Some("A test description".to_string()),
        };

        let result = super::init_new_repository(&store, input).unwrap();

        assert_ne!(result.repository_id, "seed-repo-id", "should have a new ID");
        assert_eq!(result.namespace, "com.example.test");

        let manifest = store.load_manifest().unwrap();
        let up = manifest.upstream_package.as_ref().unwrap();
        assert!(!up.installed_at.is_empty(), "installedAt should be set");
        assert!(
            up.installed_at.contains('T'),
            "installedAt should be ISO-8601"
        );

        // Other upstreamPackage fields unchanged
        assert_eq!(up.package_id, "pkg-upstream-001");
        assert_eq!(up.namespace, "com.mudemocracy.governance");

        // Description persisted
        assert_eq!(
            manifest.extra["description"].as_str().unwrap(),
            "A test description"
        );
    }

    #[test]
    fn init_new_repository_roundtrips_via_json_store() {
        let store = crate::srsj::open_srsj(
            &crate::rfc052_root_container_migration_service::ladder_srsj_fixture(&seed_srsj())
                .unwrap(),
        )
        .unwrap();
        let input = super::InitNewRepositoryInput {
            repository_id: Some("new-fixed-uuid".to_string()),
            namespace: "com.example.roundtrip".to_string(),
            title: "Roundtrip Test".to_string(),
            description: None,
        };

        let result = super::init_new_repository(&store, input).unwrap();
        assert_eq!(result.repository_id, "new-fixed-uuid");
        assert_eq!(result.package_id, "pkg-upstream-001");
        assert_eq!(result.package_version, "1.0.0");

        let serialized = crate::srsj::to_srsj_string(&store).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();

        assert_eq!(
            parsed["manifest"]["repositoryId"].as_str().unwrap(),
            "new-fixed-uuid"
        );
        assert_eq!(
            parsed["manifest"]["namespace"].as_str().unwrap(),
            "com.example.roundtrip"
        );
        assert_eq!(
            parsed["manifest"]["title"].as_str().unwrap(),
            "Roundtrip Test"
        );

        // Provenance preserved at top-level upstreamPackage (migration lifts from meta)
        assert_eq!(
            parsed["manifest"]["upstreamPackage"]["packageId"]
                .as_str()
                .unwrap(),
            "pkg-upstream-001"
        );
        let installed_at = parsed["manifest"]["upstreamPackage"]["installedAt"]
            .as_str()
            .unwrap();
        assert!(
            !installed_at.is_empty(),
            "installedAt should be set after init"
        );
    }

    #[test]
    fn init_new_repository_rejects_missing_upstream_package() {
        // MemoryStore::empty() has an empty manifest — no meta.upstreamPackage
        let store = MemoryStore::empty();
        let input = super::InitNewRepositoryInput {
            repository_id: None,
            namespace: "com.example".to_string(),
            title: "Test".to_string(),
            description: None,
        };

        let err = super::init_new_repository(&store, input).unwrap_err();
        assert!(
            matches!(err, RepositoryError::InvalidRepositoryInitialization { .. }),
            "expected InvalidRepositoryInitialization, got {:?}",
            err
        );
    }

    #[test]
    fn init_new_repository_rejects_empty_namespace() {
        let store = seed_memory_store();
        let input = super::InitNewRepositoryInput {
            repository_id: None,
            namespace: " ".to_string(),
            title: "Test".to_string(),
            description: None,
        };

        let err = super::init_new_repository(&store, input).unwrap_err();
        assert!(
            matches!(err, RepositoryError::InvalidRepositoryInitialization { .. }),
            "expected InvalidRepositoryInitialization, got {:?}",
            err
        );
    }

    #[test]
    fn init_new_repository_rejects_empty_title() {
        let store = seed_memory_store();
        let input = super::InitNewRepositoryInput {
            repository_id: None,
            namespace: "com.example".to_string(),
            title: " ".to_string(),
            description: None,
        };

        let err = super::init_new_repository(&store, input).unwrap_err();
        assert!(
            matches!(err, RepositoryError::InvalidRepositoryInitialization { .. }),
            "expected InvalidRepositoryInitialization, got {:?}",
            err
        );
    }

    #[test]
    fn init_new_repository_rejects_meta_without_upstream_package() {
        let store = MemoryStore::empty();
        let mut manifest = store.load_manifest().unwrap();
        manifest
            .extra
            .insert("meta".to_string(), serde_json::json!({}));
        store.save_manifest(&manifest).unwrap();

        let input = super::InitNewRepositoryInput {
            repository_id: None,
            namespace: "com.example".to_string(),
            title: "Test".to_string(),
            description: None,
        };

        let err = super::init_new_repository(&store, input).unwrap_err();
        assert!(
            matches!(err, RepositoryError::InvalidRepositoryInitialization { .. }),
            "expected InvalidRepositoryInitialization, got {:?}",
            err
        );
    }

    #[test]
    fn init_new_repository_rejects_upstream_package_non_object() {
        let store = MemoryStore::empty();
        let mut manifest = store.load_manifest().unwrap();
        manifest.extra.insert(
            "meta".to_string(),
            serde_json::json!({"upstreamPackage": "not-an-object"}),
        );
        store.save_manifest(&manifest).unwrap();

        let input = super::InitNewRepositoryInput {
            repository_id: None,
            namespace: "com.example".to_string(),
            title: "Test".to_string(),
            description: None,
        };

        let err = super::init_new_repository(&store, input).unwrap_err();
        assert!(
            matches!(err, RepositoryError::InvalidRepositoryInitialization { .. }),
            "expected InvalidRepositoryInitialization, got {:?}",
            err
        );
    }

    #[test]
    fn init_new_repository_handles_rfc014_top_level_upstream_package() {
        // Post-RFC-014 store: upstreamPackage typed field set directly.
        let store = MemoryStore::empty();
        let mut manifest = store.load_manifest().unwrap();
        manifest.extra.insert(
            "repositoryId".to_string(),
            serde_json::json!("seed-repo-id"),
        );
        manifest.extra.insert(
            "namespace".to_string(),
            serde_json::json!("com.mudemocracy.governance"),
        );
        manifest
            .extra
            .insert("title".to_string(), serde_json::json!("Seed"));
        manifest.upstream_package = Some(UpstreamPackage {
            package_id: "pkg-upstream-001".to_string(),
            namespace: "com.mudemocracy.governance".to_string(),
            name: "governance".to_string(),
            version: "1.0.0".to_string(),
            installed_at: String::new(),
        });
        store.save_manifest(&manifest).unwrap();

        let result = super::init_new_repository(
            &store,
            super::InitNewRepositoryInput {
                repository_id: None,
                namespace: "com.example.test".to_string(),
                title: "Test Repo".to_string(),
                description: None,
            },
        )
        .unwrap();

        assert_ne!(result.repository_id, "seed-repo-id", "should have a new ID");
        assert_eq!(result.namespace, "com.example.test");

        let manifest = store.load_manifest().unwrap();
        let up = manifest.upstream_package.as_ref().unwrap();
        assert!(!up.installed_at.is_empty(), "installedAt should be set");
        assert!(
            up.installed_at.contains('T'),
            "installedAt should be ISO-8601"
        );
        assert_eq!(up.package_id, "pkg-upstream-001");
        assert_eq!(up.namespace, "com.mudemocracy.governance");
    }

    // ── create_repository_with_intent / scaffold_purpose_record tests ────────

    #[test]
    fn create_repository_with_intent_returns_identity_instance_id() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        assert!(
            result.identity_instance_id.is_some(),
            "identity_instance_id must always be set"
        );
    }

    #[test]
    fn create_repository_with_intent_creates_purpose_record_in_index() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let id = result.identity_instance_id.unwrap();

        // RFC-038 [R22]: discoverability comes from the catalog.
        let discoverable = store.find_instance(&id).unwrap().is_some();
        assert!(discoverable, "purpose record must be discoverable");
    }

    #[test]
    fn create_repository_with_intent_sets_container_identity_instance_id() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let id = result.identity_instance_id.unwrap();

        let manifest = store.load_manifest().unwrap();
        let container_id = crate::container_service::resolve_root_container(&store, &manifest)
            .unwrap()
            .and_then(|c| c.identity_instance_id);
        assert_eq!(
            container_id.as_deref(),
            Some(id.as_str()),
            "container.identityInstanceId must match the purpose record"
        );
    }

    #[test]
    fn create_repository_with_intent_adds_to_member_instance_ids() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let id = result.identity_instance_id.unwrap();

        let manifest = store.load_manifest().unwrap();
        let members = crate::container_service::resolve_root_container(&store, &manifest)
            .unwrap()
            .and_then(|c| c.member_instance_ids)
            .expect("member_instance_ids must be set");
        assert!(
            members.iter().any(|e| e.instance_id == id),
            "purpose record must be in member_instance_ids"
        );
    }

    #[test]
    fn create_repository_with_intent_record_has_correct_type() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let id = result.identity_instance_id.unwrap();

        // RFC-038 [R22]: discoverability comes from the catalog, not
        // manifest.instance_index.
        let cat = store.catalog().unwrap();
        let entry = cat.instances.iter().find(|e| e.id == id).unwrap();
        let record: srs_core::types::record::Record = serde_json::from_value(
            store
                .load_instance_json(entry.locator.as_deref().unwrap())
                .unwrap(),
        )
        .unwrap();

        assert_eq!(record.type_id, core_purpose::PURPOSE_TYPE_ID);
        assert_eq!(record.type_namespace, core_purpose::PURPOSE_TYPE_NAMESPACE);
        assert_eq!(record.type_name, core_purpose::PURPOSE_TYPE_NAME);
    }

    #[test]
    fn create_repository_with_intent_record_has_statement_field() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let id = result.identity_instance_id.unwrap();

        // RFC-038 [R22]: discoverability comes from the catalog, not
        // manifest.instance_index.
        let cat = store.catalog().unwrap();
        let entry = cat.instances.iter().find(|e| e.id == id).unwrap();
        let record: srs_core::types::record::Record = serde_json::from_value(
            store
                .load_instance_json(entry.locator.as_deref().unwrap())
                .unwrap(),
        )
        .unwrap();

        assert!(
            record.field_values.contains_key("statement"),
            "purpose record must have statement field"
        );
    }

    #[test]
    fn create_repository_with_intent_with_title_has_title_field() {
        let store = MemoryStore::uninitialized();
        let mut titled = input();
        titled.repository.title = Some("My Project".to_string());
        let result = create_repository_with_intent(&store, &titled).unwrap();
        let id = result.identity_instance_id.unwrap();

        // RFC-038 [R22]: discoverability comes from the catalog, not
        // manifest.instance_index.
        let cat = store.catalog().unwrap();
        let entry = cat.instances.iter().find(|e| e.id == id).unwrap();
        let record: srs_core::types::record::Record = serde_json::from_value(
            store
                .load_instance_json(entry.locator.as_deref().unwrap())
                .unwrap(),
        )
        .unwrap();

        assert_eq!(
            record.value_str("title"),
            Some("My Project"),
            "title field must be present when title given"
        );
    }

    #[test]
    fn create_repository_with_intent_without_title_no_title_field() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let id = result.identity_instance_id.unwrap();

        // RFC-038 [R22]: discoverability comes from the catalog, not
        // manifest.instance_index.
        let cat = store.catalog().unwrap();
        let entry = cat.instances.iter().find(|e| e.id == id).unwrap();
        let record: srs_core::types::record::Record = serde_json::from_value(
            store
                .load_instance_json(entry.locator.as_deref().unwrap())
                .unwrap(),
        )
        .unwrap();

        assert!(
            !record.field_values.contains_key("title"),
            "title field must be absent when no title given"
        );
    }

    #[test]
    fn create_repository_with_intent_record_path_uses_type_name_and_id8() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let id = result.identity_instance_id.unwrap();

        // RFC-038 [R22]: locator comes from the catalog.
        let cat = store.catalog().unwrap();
        let entry = cat.instances.iter().find(|e| e.id == id).unwrap();
        let path = entry.locator.as_deref().unwrap();
        assert!(
            path.contains("purpose-"),
            "record path must use type_name-id8 convention, got: {path}"
        );
        assert!(
            path.contains(&id[..8]),
            "record path must include first 8 chars of instance_id, got: {path}"
        );
    }

    #[test]
    fn create_repository_with_intent_container_title_uses_namespace_fallback() {
        // When no title is provided, the container title should be the namespace,
        // not an empty string — consistent with what FileStore computes.
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        assert!(result.identity_instance_id.is_some());

        let manifest = store.load_manifest().unwrap();
        let container = crate::container_service::resolve_root_container(&store, &manifest)
            .unwrap()
            .expect("container must be set");
        assert_eq!(
            container.title, "com.semanticops.test",
            "container title must fall back to namespace when no title given"
        );
    }

    #[test]
    fn create_repository_with_intent_record_has_created_at() {
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let id = result.identity_instance_id.unwrap();

        // RFC-038 [R22]: discoverability comes from the catalog, not
        // manifest.instance_index.
        let cat = store.catalog().unwrap();
        let entry = cat.instances.iter().find(|e| e.id == id).unwrap();
        let record: srs_core::types::record::Record = serde_json::from_value(
            store
                .load_instance_json(entry.locator.as_deref().unwrap())
                .unwrap(),
        )
        .unwrap();

        assert!(
            record.created_at.is_some(),
            "purpose record must have created_at timestamp"
        );
        assert!(
            record.updated_at.is_some(),
            "purpose record must have updated_at timestamp"
        );
    }

    #[test]
    fn create_repository_with_intent_roundtrips_via_file_store() {
        let tmp = TempDir::new().unwrap();
        let store = FileStore::new(tmp.path());

        let mut titled = input();
        titled.repository.title = Some("FileStore Project".to_string());
        titled.repository.description = Some("Testing roundtrip.".to_string());

        let result = create_repository_with_intent(&store, &titled).unwrap();
        let id = result.identity_instance_id.unwrap();

        // Reload from disk to verify persistence
        let store2 = FileStore::new(tmp.path());
        let manifest = store2.load_manifest().unwrap();

        // RFC-038 [R22]: discoverability comes from the catalog.
        let cat = store2.catalog().unwrap();
        let entry = cat
            .instances
            .iter()
            .find(|e| e.id == id)
            .expect("purpose record must be discoverable after file roundtrip");

        let record: srs_core::types::record::Record = serde_json::from_value(
            store2
                .load_instance_json(entry.locator.as_deref().unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(record.instance_id, id);
        assert_eq!(record.type_id, core_purpose::PURPOSE_TYPE_ID);

        let container_id = crate::container_service::resolve_root_container(&store, &manifest)
            .unwrap()
            .and_then(|c| c.identity_instance_id);
        assert_eq!(
            container_id.as_deref(),
            Some(id.as_str()),
            "container.identityInstanceId must survive file roundtrip"
        );
    }

    #[test]
    fn init_new_repository_rfc014_roundtrips_via_json_store() {
        let store = crate::srsj::open_srsj(
            &crate::rfc052_root_container_migration_service::ladder_srsj_fixture(
                &seed_rfc014_srsj(),
            )
            .unwrap(),
        )
        .unwrap();
        let input = super::InitNewRepositoryInput {
            repository_id: Some("new-fixed-uuid-rfc014".to_string()),
            namespace: "com.example.roundtrip-rfc014".to_string(),
            title: "RFC-014 Roundtrip Test".to_string(),
            description: None,
        };

        let result = super::init_new_repository(&store, input).unwrap();
        assert_eq!(result.repository_id, "new-fixed-uuid-rfc014");
        assert_eq!(result.package_id, "pkg-upstream-001");
        assert_eq!(result.package_version, "1.0.0");

        let serialized = crate::srsj::to_srsj_string(&store).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();

        assert_eq!(
            parsed["manifest"]["repositoryId"].as_str().unwrap(),
            "new-fixed-uuid-rfc014"
        );
        assert_eq!(
            parsed["manifest"]["namespace"].as_str().unwrap(),
            "com.example.roundtrip-rfc014"
        );
        assert_eq!(
            parsed["manifest"]["title"].as_str().unwrap(),
            "RFC-014 Roundtrip Test"
        );

        // upstreamPackage at top level (RFC-014), not under meta
        assert!(
            parsed["manifest"].get("meta").is_none()
                || parsed["manifest"]["meta"].get("upstreamPackage").is_none(),
            "upstreamPackage should not be under meta for RFC-014 seeds"
        );
        let installed_at = parsed["manifest"]["upstreamPackage"]["installedAt"]
            .as_str()
            .unwrap();
        assert!(
            !installed_at.is_empty(),
            "installedAt should be set after init"
        );
        assert!(installed_at.contains('T'), "installedAt should be ISO-8601");

        // Other upstreamPackage fields preserved
        assert_eq!(
            parsed["manifest"]["upstreamPackage"]["packageId"]
                .as_str()
                .unwrap(),
            "pkg-upstream-001"
        );
    }

    #[test]
    fn create_repository_with_intent_container_resolvable_from_memory_store() {
        // RFC-038 [R1]: the root container is embed-only (manifest.container);
        // it resolves via container_service's embed fallback, not a
        // containers/*.json file (store.load_container is file-backed only).
        let store = MemoryStore::uninitialized();
        let result = create_repository_with_intent(&store, &input()).unwrap();
        let repo_id = result.repository_id;
        let c = crate::container_service::get_container(&store, &repo_id).unwrap_or_else(|e| {
            panic!("root container must resolve on MemoryStore after create_repository_with_intent, got: {e:?}")
        });
        assert_eq!(c.container_id, repo_id);
    }

    #[test]
    fn create_repository_with_intent_container_resolvable_from_file_store() {
        let tmp = TempDir::new().unwrap();
        let store = FileStore::new(tmp.path());

        let result = create_repository_with_intent(&store, &input()).unwrap();
        let repo_id = result.repository_id;

        let c = crate::container_service::get_container(&store, &repo_id).unwrap_or_else(|e| {
            panic!("root container must resolve after create_repository_with_intent, got: {e:?}")
        });
        assert_eq!(c.container_id, repo_id);
    }

    #[test]
    fn create_repository_with_intent_root_container_in_catalog() {
        // RFC-038 [R2]: manifest.containerIndex is retired; the root container
        // is discovered by the catalog at its manifest embed locator.
        let tmp = TempDir::new().unwrap();
        let store = FileStore::new(tmp.path());

        let result = create_repository_with_intent(&store, &input()).unwrap();
        let repo_id = result.repository_id;

        let cat = store.catalog().unwrap();
        assert!(
            cat.containers.iter().any(|e| e.id == repo_id),
            "root container must appear in the catalog's container set"
        );
    }
}
