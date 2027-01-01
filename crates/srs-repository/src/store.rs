use crate::error::RepositoryError;
use crate::field_json::FieldJson;
use crate::index::{InstanceQuery, InstanceRef};
use crate::manifest::Manifest;
use crate::package::Package;
use crate::package_types::{DefinitionKind, PackageBoundary, PackageSelector};
use crate::repository_lifecycle::{
    default_repository_container, CreateRepositoryResult, InitializeRepositoryInput,
};
use crate::vfs::{vfs_join, DirCheck, DiskVfs, Vfs, SRS_MARKER_DIR};
use serde::de::Error as SerdeDeError;
use srs_core::types::field::Field;
use srs_core::types::lifecycle::Lifecycle;
use srs_core::types::note::Note;
use srs_core::types::record::Record;
use srs_core::types::record_type::RecordType;
use srs_core::types::relation_type_definition::RelationTypeDefinition;
use srs_core::types::theme::Theme;
use srs_core::types::view::{Composition, View};
use srs_core::types::vocabulary::Vocabulary;
use srs_core::validation::relation_type_definition::validate_relation_type_definition;
use srs_core::validation::theme::validate_theme;
use srs_core::validation::view::{validate_composition, validate_view};
use srs_schema::{NOTE_SCHEMA_ID, RECORD_SCHEMA_ID};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

// ---------------------------------------------------------------------------
// RecordTier — logical storage tier for instance records
// ---------------------------------------------------------------------------

/// Identifies the logical storage tier for instance records.
/// Adapters map this to backend-specific paths or keys via `record_tier_dir`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordTier {
    /// Notes (Tier 0): free-text sections — maps to `records/notes`
    Note,
    /// Records (Tier 2): instantiated Type — maps to `records/tier-2`
    /// (Tier 1 / TypedRecord was retired — srs#448/rfc-decision-53635966,
    /// srs-rust#888 — `records/tier-1` is no longer written or read.)
    Tier2,
}

impl RecordTier {
    // RecordTier::Extension (`package/records`) was removed: RFC-038 Revision
    // 12 (srs#296, srs PR #538) retired [R3]'s package-root instance-anchor
    // branch on an owner ruling (2026-09-02) — packages carry definitions,
    // never a nested instance root. Return trigger (verbatim, from the
    // amended revision history): "a package needing to ship records rather
    // than slices or seeds re-opens this with the use case."
    fn dir(self) -> &'static str {
        match self {
            RecordTier::Note => "records/notes",
            RecordTier::Tier2 => "records/tier-2",
        }
    }
}

// ---------------------------------------------------------------------------
// Standalone relation objects (RFC-038 Change E)
// ---------------------------------------------------------------------------

/// Pinned `$schema` for standalone relation objects at `relations/<relationId>.json`
/// (RFC-038 Change E). Mirrored as `srs_schema::RELATION_SCHEMA_ID`; the pin is
/// additionally enforced in code (write always, verify on read).
pub const RELATION_OBJECT_SCHEMA_URL: &str = srs_schema::RELATION_SCHEMA_ID;

/// Derived locator for a relation object: `relations/<relationId>.json`.
/// `relations/` is flat by rule (RFC-038 Change E) — no subfolders.
pub(crate) fn relation_object_path(relation_id: &str) -> String {
    format!("relations/{relation_id}.json")
}

/// Reject any `relationId` that is not a canonical lowercase hyphenated UUID.
///
/// The id is the standalone object's filename component, so an unvalidated id
/// is a path-traversal write primitive (`../manifest` normalizes back inside
/// the root and overwrites `manifest.json`) and an id containing `/` breaks
/// the [R11] filename==id invariant by construction. RFC-038 Change E pins
/// canonical lowercase hyphenated form; uppercase/braced/simple UUID renderings
/// are rejected strictly (the corpus is all lowercase hyphenated).
pub(crate) fn require_canonical_relation_id(relation_id: &str) -> Result<(), RepositoryError> {
    let canonical = uuid::Uuid::try_parse(relation_id)
        .map(|u| u.as_hyphenated().to_string() == relation_id)
        .unwrap_or(false);
    if canonical {
        Ok(())
    } else {
        Err(RepositoryError::InvalidRelationId {
            relation_id: relation_id.to_string(),
        })
    }
}

/// Reject any `instanceId` that is not a canonical lowercase hyphenated UUID.
///
/// `catalog_save_instance`'s collision-safe-filename fallback for a *new* id
/// can fold a caller-supplied `instance_id` straight into a write path
/// (`{tier_dir}/{instance_id}.json`) — an unvalidated id is a path-traversal
/// write primitive, exactly the class of bug `require_canonical_relation_id`
/// guards against for relations. Called once at the top of
/// `catalog_save_instance` so every `save_record`/`save_note` caller is
/// covered regardless of whether it also validates the id itself.
pub(crate) fn require_canonical_instance_id(instance_id: &str) -> Result<(), RepositoryError> {
    let canonical = uuid::Uuid::try_parse(instance_id)
        .map(|u| u.as_hyphenated().to_string() == instance_id)
        .unwrap_or(false);
    if canonical {
        Ok(())
    } else {
        Err(RepositoryError::InvalidInstanceId {
            instance_id: instance_id.to_string(),
        })
    }
}

/// Serialize a relation as a standalone object with the pinned `$schema` first.
fn relation_object_to_value(
    relation: &srs_core::types::relation::Relation,
    path: &str,
) -> Result<serde_json::Value, RepositoryError> {
    let value = serde_json::to_value(relation).map_err(|source| RepositoryError::Serialize {
        path: PathBuf::from(path),
        source,
    })?;
    let mut map = serde_json::Map::new();
    map.insert(
        "$schema".to_string(),
        serde_json::Value::String(RELATION_OBJECT_SCHEMA_URL.to_string()),
    );
    if let serde_json::Value::Object(obj) = value {
        map.extend(obj);
    }
    Ok(serde_json::Value::Object(map))
}

/// Parse a standalone relation object: `$schema` is required and const-pinned
/// (RFC-038 Change E); the remaining properties are exactly the Relation shape
/// (`deny_unknown_fields` enforces `additionalProperties: false`).
pub(crate) fn relation_object_from_value(
    mut value: serde_json::Value,
    path: &str,
) -> Result<srs_core::types::relation::Relation, RepositoryError> {
    match value.as_object_mut().and_then(|o| o.remove("$schema")) {
        Some(schema) if schema.as_str() == Some(RELATION_OBJECT_SCHEMA_URL) => {}
        Some(schema) => {
            return Err(RepositoryError::SchemaValidation {
                path: PathBuf::from(path),
                message: format!(
                    "relation object $schema must be '{RELATION_OBJECT_SCHEMA_URL}', found {schema}"
                ),
            });
        }
        None => {
            return Err(RepositoryError::SchemaValidation {
                path: PathBuf::from(path),
                message: format!(
                    "relation object is missing the required $schema ('{RELATION_OBJECT_SCHEMA_URL}')"
                ),
            });
        }
    }
    serde_json::from_value(value).map_err(|source| RepositoryError::RecordLoad {
        path: PathBuf::from(path),
        source,
    })
}

// ---------------------------------------------------------------------------
// RepositoryStore trait
// ---------------------------------------------------------------------------

/// What kind of stored entity a [`ChangeEntry`] concerns (ADR-049).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangeTarget {
    Instance,
    Relation,
    Container,
}

impl ChangeTarget {
    /// Classify a repo-relative path; package, manifest and source-document paths are not recorded.
    fn from_path(rel: &str) -> Option<Self> {
        if rel.starts_with("records/") {
            Some(Self::Instance)
        } else if rel.starts_with("relations/") {
            Some(Self::Relation)
        } else if rel.starts_with("containers/") {
            Some(Self::Container)
        } else {
            None
        }
    }

    fn id_key(self) -> &'static str {
        match self {
            Self::Instance => "instanceId",
            Self::Relation => "relationId",
            Self::Container => "containerId",
        }
    }
}

/// How a [`ChangeEntry`]'s entity changed (ADR-049). A container member move is `Updated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangeKind {
    Created,
    Updated,
    Deleted,
}

/// One entity written since the last [`RepositoryStore::drain_changes`] (ADR-049).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ChangeEntry {
    pub target: ChangeTarget,
    pub id: String,
    pub kind: ChangeKind,
    /// Relation entries only: the edge's endpoints (srs-rust#1205), so a client can
    /// find the instances a changed relation touches without a read.
    #[serde(flatten)]
    pub ends: ChangedEnds,
}

/// The ends of a changed relation, as stored. A repository id says the instance is that
/// repository's, not a local one with the same id (RFC-062 [R9]).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ChangedEnds {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_repository_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_repository_id: Option<String>,
}

/// Relation endpoints read from a stored relation object's JSON.
fn relation_ends(v: &serde_json::Value) -> Option<ChangedEnds> {
    let get = |k: &str| v.get(k)?.as_str().map(str::to_string);
    Some(ChangedEnds {
        source_instance_id: Some(get("sourceInstanceId")?),
        target_instance_id: Some(get("targetInstanceId")?),
        source_repository_id: get("sourceRepositoryId"),
        target_repository_id: get("targetRepositoryId"),
    })
}

/// A candidate file as read for the catalog build (srs-rust#1197).
pub enum CandidateSource {
    /// Already parsed (stores that hold structured values).
    Parsed(serde_json::Value),
    /// Raw text, parsed later (possibly on another thread). `display_path` is
    /// for error reporting only.
    Text { text: String, display_path: PathBuf },
}

impl CandidateSource {
    /// Parse to a value; the error matches `FileStore::read_json`'s.
    pub fn into_value(self) -> Result<serde_json::Value, RepositoryError> {
        match self {
            CandidateSource::Parsed(v) => Ok(v),
            CandidateSource::Text { text, display_path } => {
                serde_json::from_str(&text).map_err(|e| RepositoryError::Serialize {
                    path: display_path,
                    source: e,
                })
            }
        }
    }
}

/// Abstracts all I/O operations performed by service functions.
///
/// Service functions accept `&dyn RepositoryStore` so the storage backend
/// (filesystem, SQLite, in-memory) can be swapped without touching service logic.
/// All path arguments are *relative* to the repository root so that
/// implementations can resolve them however they choose.
pub trait RepositoryStore {
    // --- Repository lifecycle ---

    fn repository_root(&self) -> PathBuf;
    fn repository_exists(&self) -> Result<bool, RepositoryError>;
    fn initialize_repository(
        &self,
        input: &InitializeRepositoryInput,
    ) -> Result<CreateRepositoryResult, RepositoryError>;

    // --- Manifest ---

    fn load_manifest(&self) -> Result<Manifest, RepositoryError>;
    fn save_manifest(&self, manifest: &Manifest) -> Result<(), RepositoryError>;

    /// RFC-046 session actor: host-supplied raw JSON (CLI env, MCP/WASM host
    /// setter), `None` for an unattributed session. Never read from a request.
    /// Validated only when a creating operation needs it
    /// ([`crate::actor_service::creation_actor`]) so an invalid one yields
    /// `actor-invalid` rather than silently meaning "no actor" ([R12]).
    fn session_actor(&self) -> Option<serde_json::Value> {
        None
    }

    /// Host-only setter for [`RepositoryStore::session_actor`] (adapters call this;
    /// requests never do). A no-op for stores that cannot carry a session actor.
    fn set_session_actor(&self, _actor: Option<serde_json::Value>) {}

    /// The repositories the host serves beside this one (RFC-049 [R8]), so a relation's end
    /// in one of them can be resolved (RFC-062 [R4], [R6]). `None` = this one alone.
    fn boundary(&self) -> Option<Rc<crate::boundary_service::Boundary>> {
        None
    }

    /// Host-only setter for [`RepositoryStore::boundary`]; a no-op for other stores.
    fn set_boundary(&self, _boundary: Rc<crate::boundary_service::Boundary>) {}

    /// In-memory session attention (srs-rust#1344), shared by every clone of the store;
    /// `None` for stores that hold no session state. See [`crate::attention_service`].
    fn attention_board(&self) -> Option<crate::attention_service::AttentionBoard> {
        None
    }

    /// In-memory session baselines (srs-rust#1522), shared by every clone of the store;
    /// `None` for stores that hold no session state. See [`crate::changes_service`].
    fn baseline_board(&self) -> Option<crate::changes_service::BaselineBoard> {
        None
    }

    /// Monotonic write generation (srs-rust#1139); `0` for stores that do not count writes.
    fn write_epoch(&self) -> u64 {
        0
    }

    /// What the pre-load transformer migrated in memory when this store was opened
    /// (srs-rust#1444), `None` when it opened as stored. While it is set, every write is
    /// refused with `migration-required-before-write`, so a document is never saved at
    /// the new revision unasked.
    fn migration_notice(&self) -> Option<MigrationNotice> {
        None
    }

    /// Take the record/relation/container changes written since the last drain
    /// (ADR-049). Session telemetry, never persisted. Stores that do not record
    /// return none.
    fn drain_changes(&self) -> Vec<ChangeEntry> {
        Vec::new()
    }

    /// Opt in to (or out of) change recording (ADR-049). Off by default so paths
    /// that never drain (CLI, bulk import) pay nothing. A no-op for stores that do not record.
    fn set_change_recording(&self, _on: bool) {}

    // --- Batch write mode (ADR-021) ---
    //
    // Opt-in for stores that benefit from deferred flushing during bulk
    // operations (e.g. FileStore during import_repository_snapshot). These
    // are required methods — no default bodies — so every implementor states
    // its own real behavior rather than inheriting one. As of srs-rust#813,
    // no shipped store actually stages writes: `begin_batch`/`commit_batch`
    // succeed trivially because writes land immediately, and `abort_batch`
    // honestly refuses rather than claiming a revert it cannot perform. A
    // caller whose correctness depends on that revert must check
    // `supports_batch_rollback` before calling `begin_batch` and refuse up
    // front — see `rfc039_carrier_migration_service::migrate_carrier`.

    /// Signal that a bulk write operation is starting. Stores that support
    /// batch mode may defer disk writes until `commit_batch` is called; a
    /// store that does not defer writes still implements this as a no-op.
    fn begin_batch(&self);

    /// Flush all deferred writes atomically. Called after a successful bulk
    /// operation. A store that flushes eagerly (writes land as they happen)
    /// implements this as `Ok(())` — there is nothing left to flush.
    fn commit_batch(&self) -> Result<(), RepositoryError>;

    /// Abandon deferred writes. Called when a bulk operation fails.
    ///
    /// This does **not** promise that on-disk state reverts to what it was
    /// before `begin_batch` — only a store whose `supports_batch_rollback`
    /// returns `true` may claim that. A store that writes eagerly (every
    /// shipped store today) returns `Err(RepositoryError::BatchSeamUnsupported)`
    /// here: the writes already happened and nothing is undone.
    fn abort_batch(&self) -> Result<(), RepositoryError>;

    /// Whether `abort_batch` on this store actually reverts writes made since
    /// `begin_batch`. `false` for every store shipped today (srs-rust#813
    /// tracks real write-staging); a caller that needs atomicity across a
    /// multi-phase operation must check this before starting, not after a
    /// failure — by then the writes already landed.
    fn supports_batch_rollback(&self) -> bool;

    // --- Package (read) ---

    fn load_package(&self) -> Result<Package, RepositoryError>;

    // --- Package index (package.json raw) ---

    fn load_package_json(&self) -> Result<serde_json::Value, RepositoryError>;
    fn save_package_json(&self, value: &serde_json::Value) -> Result<(), RepositoryError>;

    // --- Fields ---

    // Typed logical-id methods (ADR-041 G3-G5, ADR-042 template; srs-rust#728). The
    // file locator is adapter-private: the caller names a package boundary and a
    // field id/version, never a path. The defaults below are the shared file-tree
    // adapter over the generic instance primitives; a non-file backend overrides
    // all three and stores rows.

    /// Persist a Field definition in `boundary`. The same id and version already in
    /// that boundary is rewritten in place (existing files are found by their index
    /// and never renamed); otherwise a new file is named by the ADR-050 scheme and
    /// indexed in the boundary.
    fn save_field(&self, boundary: &PackageSelector, field: &Field) -> Result<(), RepositoryError> {
        save_field_impl(self, boundary, field)
    }

    /// Load a Field definition by logical id (`version` `None`: the first version
    /// found) together with the boundary that owns it. `Ok(None)` when no boundary
    /// holds it.
    fn load_field_by_id(
        &self,
        id: &str,
        version: Option<u32>,
    ) -> Result<Option<(Field, PackageSelector)>, RepositoryError> {
        match find_field_file(self, id, version)? {
            None => Ok(None),
            Some(found) => {
                let field: Field = serde_json::from_value(found.value).map_err(|e| {
                    RepositoryError::Serialize {
                        path: PathBuf::from(&found.full_path),
                        source: e,
                    }
                })?;
                Ok(Some((field, found.owner)))
            }
        }
    }

    /// The boundary that owns a Field id (and version), without deserializing it:
    /// a pre-RFC-032 definition a migration is about to rewrite still answers.
    /// `Ok(None)` when no boundary holds it.
    fn field_owner(
        &self,
        id: &str,
        version: Option<u32>,
    ) -> Result<Option<PackageSelector>, RepositoryError> {
        Ok(find_field_file(self, id, version)?.map(|found| found.owner))
    }

    /// Delete a Field definition by logical id (`version` `None`: the first version
    /// found) and drop it from its boundary's index. `FieldNotFound` when absent.
    fn delete_field(&self, id: &str, version: Option<u32>) -> Result<(), RepositoryError> {
        let found =
            find_field_file(self, id, version)?.ok_or_else(|| RepositoryError::FieldNotFound {
                field_id: id.to_string(),
            })?;
        self.delete_instance_file(&found.full_path)?;
        self.remove_definition_from_boundary(&found.owner, DefinitionKind::Field, &found.rel_path)
    }

    // --- Types ---

    // Typed logical-id methods (ADR-041 G3-G5, ADR-042 template; srs-rust#729). The
    // file locator is adapter-private: the caller names a package boundary and a type
    // id/version, never a path. The defaults are the shared file-tree adapter over the
    // generic instance primitives; a non-file backend overrides all three and stores rows.

    /// Persist a Type definition in `boundary`. The same id and version already in that
    /// boundary is rewritten in place (existing files are found by their index and never
    /// renamed); otherwise a new file is named by the ADR-050 scheme and indexed in the
    /// boundary, so versions a record binds to stay on disk (srs-rust#1473).
    fn save_type(
        &self,
        boundary: &PackageSelector,
        record_type: &RecordType,
    ) -> Result<(), RepositoryError> {
        save_type_impl(self, boundary, record_type)
    }

    /// Load a Type definition by logical id (`version` `None`: the first version found)
    /// together with the boundary that owns it. `Ok(None)` when no boundary holds it.
    fn load_type_by_id(
        &self,
        id: &str,
        version: Option<u32>,
    ) -> Result<Option<(RecordType, PackageSelector)>, RepositoryError> {
        match find_type_file(self, id, version)? {
            None => Ok(None),
            Some(found) => {
                let record_type: RecordType = serde_json::from_value(found.value).map_err(|e| {
                    RepositoryError::Serialize {
                        path: PathBuf::from(&found.full_path),
                        source: e,
                    }
                })?;
                Ok(Some((record_type, found.owner)))
            }
        }
    }

    /// Delete one version of a Type definition by logical id and drop it from its
    /// boundary's index. `TypeNotFound` when absent.
    fn delete_type(&self, id: &str, version: u32) -> Result<(), RepositoryError> {
        let found = find_type_file(self, id, Some(version))?.ok_or_else(|| {
            RepositoryError::TypeNotFound {
                type_id: id.to_string(),
                version,
            }
        })?;
        self.delete_instance_file(&found.full_path)?;
        self.remove_definition_from_boundary(&found.owner, DefinitionKind::Type, &found.rel_path)
    }

    // --- Relation type definitions ---

    // Typed logical-id methods (ADR-041 G3-G5, ADR-042 template; srs-rust#731), the
    // same shape as the Field, Type and View methods: the caller names a package
    // boundary and a definition (by value or id), never a path. The defaults are the
    // shared file-tree adapter; a non-file backend overrides them and stores rows.

    /// Persist a RelationTypeDefinition in `boundary`. The same id and version
    /// already in that boundary is rewritten in place; otherwise a new file is named
    /// by the ADR-050 scheme and indexed in the boundary's `relationTypes` array.
    fn save_relation_type_definition(
        &self,
        boundary: &PackageSelector,
        relation_type: &RelationTypeDefinition,
    ) -> Result<(), RepositoryError> {
        let value = definition_value(relation_type, boundary, srs_schema::RELATION_TYPE_SCHEMA_ID)?;
        save_definition_impl(
            self,
            boundary,
            DefinitionKind::RelationType,
            (&relation_type.id, &relation_type.key, relation_type.version),
            &value,
        )
    }

    /// Rewrite an existing RelationTypeDefinition in place (full replace), found by
    /// its id in whichever boundary owns it. `DefinitionNotFound` when none does.
    fn update_relation_type_definition(
        &self,
        relation_type: &RelationTypeDefinition,
    ) -> Result<(), RepositoryError> {
        update_definition_impl(
            self,
            DefinitionKind::RelationType,
            (&relation_type.id, None),
            relation_type,
            Some(srs_schema::RELATION_TYPE_SCHEMA_ID),
            || RepositoryError::DefinitionNotFound {
                id: relation_type.id.clone(),
            },
        )
    }

    /// Load a RelationTypeDefinition by logical id with the boundary that owns it.
    /// `Ok(None)` when no boundary holds it.
    fn load_relation_type_definition_by_id(
        &self,
        id: &str,
    ) -> Result<Option<(RelationTypeDefinition, PackageSelector)>, RepositoryError> {
        load_definition_impl(self, id, DefinitionKind::RelationType)
    }

    /// Delete a RelationTypeDefinition by logical id and drop it from its boundary's
    /// index. `DefinitionNotFound` when absent.
    fn delete_relation_type_definition(&self, id: &str) -> Result<(), RepositoryError> {
        delete_definition_impl(self, DefinitionKind::RelationType, id, None, || {
            RepositoryError::DefinitionNotFound { id: id.to_string() }
        })
    }

    // --- Views (L1) and Document Views (L2) ---

    // Typed logical-id methods (ADR-041 G3-G5, ADR-042 template; srs-rust#730), the
    // same shape as the Field methods above: the caller names a package boundary and
    // a View or Composition (by value or id), never a path. The defaults are the
    // shared file-tree adapter over the generic instance primitives; a non-file
    // backend overrides them and stores rows.

    /// Persist a View in `boundary`. The same id and version already in that
    /// boundary is rewritten in place; otherwise a new file is named by the ADR-050
    /// scheme and indexed in the boundary's `views` array.
    fn save_view(&self, boundary: &PackageSelector, view: &View) -> Result<(), RepositoryError> {
        let value = definition_value(view, boundary, srs_schema::VIEW_SCHEMA_ID)?;
        save_definition_impl(
            self,
            boundary,
            DefinitionKind::View,
            (&view.id, &view.name, view.version),
            &value,
        )
    }

    /// Rewrite an existing View in place (full replace), found by its id in
    /// whichever boundary owns it. `ViewNotFound` when no boundary holds it.
    fn update_view(&self, view: &View) -> Result<(), RepositoryError> {
        let found =
            find_definition_file(self, &view.id, DefinitionKind::View, None)?.ok_or_else(|| {
                RepositoryError::ViewNotFound {
                    view_id: view.id.clone(),
                }
            })?;
        let value = definition_value(view, &found.owner, srs_schema::VIEW_SCHEMA_ID)?;
        self.save_instance_json(&found.full_path, &value)
    }

    /// Load a View by logical id with the boundary that owns it. `Ok(None)` when
    /// no boundary holds it.
    fn load_view_by_id(
        &self,
        id: &str,
    ) -> Result<Option<(View, PackageSelector)>, RepositoryError> {
        load_definition_impl(self, id, DefinitionKind::View)
    }

    /// Delete a View by logical id and drop it from its boundary's index.
    /// `ViewNotFound` when absent.
    fn delete_view(&self, id: &str) -> Result<(), RepositoryError> {
        let found =
            find_definition_file(self, id, DefinitionKind::View, None)?.ok_or_else(|| {
                RepositoryError::ViewNotFound {
                    view_id: id.to_string(),
                }
            })?;
        let _ = self.delete_instance_file(&found.full_path); // best-effort; may already be gone
        self.remove_definition_from_boundary(&found.owner, DefinitionKind::View, &found.rel_path)
    }

    /// Persist a Composition in `boundary` (same rules as [`Self::save_view`]).
    fn save_composition(
        &self,
        boundary: &PackageSelector,
        composition: &Composition,
    ) -> Result<(), RepositoryError> {
        let value = definition_value(composition, boundary, srs_schema::COMPOSITION_SCHEMA_ID)?;
        save_definition_impl(
            self,
            boundary,
            DefinitionKind::Composition,
            (&composition.id, &composition.name, composition.version),
            &value,
        )
    }

    /// Rewrite an existing Composition in place (full replace), found by its id.
    /// `CompositionNotFoundById` when no boundary holds it.
    fn update_composition(&self, composition: &Composition) -> Result<(), RepositoryError> {
        let found = find_definition_file(self, &composition.id, DefinitionKind::Composition, None)?
            .ok_or_else(|| RepositoryError::CompositionNotFoundById {
                composition_id: composition.id.clone(),
            })?;
        let value = definition_value(composition, &found.owner, srs_schema::COMPOSITION_SCHEMA_ID)?;
        self.save_instance_json(&found.full_path, &value)
    }

    /// Load a Composition by logical id with the boundary that owns it.
    fn load_composition_by_id(
        &self,
        id: &str,
    ) -> Result<Option<(Composition, PackageSelector)>, RepositoryError> {
        load_definition_impl(self, id, DefinitionKind::Composition)
    }

    /// Delete a Composition by logical id and drop it from its boundary's index.
    /// `CompositionNotFoundById` when absent.
    fn delete_composition(&self, id: &str) -> Result<(), RepositoryError> {
        let found = find_definition_file(self, id, DefinitionKind::Composition, None)?.ok_or_else(
            || RepositoryError::CompositionNotFoundById {
                composition_id: id.to_string(),
            },
        )?;
        let _ = self.delete_instance_file(&found.full_path); // best-effort; may already be gone
        self.remove_definition_from_boundary(
            &found.owner,
            DefinitionKind::Composition,
            &found.rel_path,
        )
    }

    // --- Themes ---

    /// Persist a Theme in `boundary` (same rules as [`Self::save_relation_type_definition`];
    /// indexed in `themes`).
    fn save_theme(
        &self,
        boundary: &PackageSelector,
        theme: &srs_core::types::theme::Theme,
    ) -> Result<(), RepositoryError> {
        let value = definition_value(theme, boundary, srs_schema::THEME_SCHEMA_ID)?;
        save_definition_impl(
            self,
            boundary,
            DefinitionKind::Theme,
            (&theme.id, &theme.name, theme.version),
            &value,
        )
    }

    /// Rewrite an existing Theme in place (full replace), found by its id.
    /// `ThemeNotFound` when no boundary holds it.
    fn update_theme(&self, theme: &srs_core::types::theme::Theme) -> Result<(), RepositoryError> {
        update_definition_impl(
            self,
            DefinitionKind::Theme,
            (&theme.id, None),
            theme,
            Some(srs_schema::THEME_SCHEMA_ID),
            || RepositoryError::ThemeNotFound {
                theme_id: theme.id.clone(),
            },
        )
    }

    /// Load a Theme by logical id with the boundary that owns it.
    fn load_theme_by_id(
        &self,
        id: &str,
    ) -> Result<Option<(srs_core::types::theme::Theme, PackageSelector)>, RepositoryError> {
        load_definition_impl(self, id, DefinitionKind::Theme)
    }

    /// Delete a Theme by logical id and drop it from its boundary's index.
    /// `ThemeNotFound` when absent.
    fn delete_theme(&self, id: &str) -> Result<(), RepositoryError> {
        delete_definition_impl(self, DefinitionKind::Theme, id, None, || {
            RepositoryError::ThemeNotFound {
                theme_id: id.to_string(),
            }
        })
    }

    // --- Blueprints ---

    /// Persist a Blueprint in `boundary` (indexed in `blueprints`).
    fn save_blueprint(
        &self,
        boundary: &PackageSelector,
        blueprint: &srs_core::types::blueprint::Blueprint,
    ) -> Result<(), RepositoryError> {
        let value = definition_value(blueprint, boundary, None)?;
        save_definition_impl(
            self,
            boundary,
            DefinitionKind::Blueprint,
            (&blueprint.id, &blueprint.name, blueprint.version),
            &value,
        )
    }

    /// Rewrite an existing Blueprint in place (full replace), found by its id.
    /// `BlueprintNotFound` when no boundary holds it.
    fn update_blueprint(
        &self,
        blueprint: &srs_core::types::blueprint::Blueprint,
    ) -> Result<(), RepositoryError> {
        update_definition_impl(
            self,
            DefinitionKind::Blueprint,
            (&blueprint.id, None),
            blueprint,
            None,
            || RepositoryError::BlueprintNotFound {
                blueprint_id: blueprint.id.clone(),
            },
        )
    }

    /// Load a Blueprint by logical id with the boundary that owns it.
    fn load_blueprint_by_id(
        &self,
        id: &str,
    ) -> Result<Option<(srs_core::types::blueprint::Blueprint, PackageSelector)>, RepositoryError>
    {
        load_definition_impl(self, id, DefinitionKind::Blueprint)
    }

    /// Delete a Blueprint by logical id and drop it from its boundary's index.
    /// `BlueprintNotFound` when absent.
    fn delete_blueprint(&self, id: &str) -> Result<(), RepositoryError> {
        delete_definition_impl(self, DefinitionKind::Blueprint, id, None, || {
            RepositoryError::BlueprintNotFound {
                blueprint_id: id.to_string(),
            }
        })
    }

    // --- Vocabularies ---

    /// Persist a Vocabulary in `boundary` (indexed in `vocabularies`). Versions of
    /// one vocabulary coexist, each in its own file (srs-rust#1550).
    fn save_vocabulary(
        &self,
        boundary: &PackageSelector,
        vocabulary: &Vocabulary,
    ) -> Result<(), RepositoryError> {
        let value = definition_value(vocabulary, boundary, None)?;
        save_definition_impl(
            self,
            boundary,
            DefinitionKind::Vocabulary,
            (&vocabulary.id, &vocabulary.name, vocabulary.version),
            &value,
        )
    }

    /// Rewrite an existing Vocabulary in place (full replace), found by its id and
    /// version. `NotFound` when no boundary holds that version.
    fn update_vocabulary(&self, vocabulary: &Vocabulary) -> Result<(), RepositoryError> {
        update_definition_impl(
            self,
            DefinitionKind::Vocabulary,
            (&vocabulary.id, Some(vocabulary.version)),
            vocabulary,
            None,
            || RepositoryError::NotFound {
                path: PathBuf::from(format!("vocabulary file for {}", vocabulary.id)),
            },
        )
    }

    /// Load a Vocabulary by logical id with the boundary that owns it.
    fn load_vocabulary_by_id(
        &self,
        id: &str,
    ) -> Result<Option<(Vocabulary, PackageSelector)>, RepositoryError> {
        load_definition_impl(self, id, DefinitionKind::Vocabulary)
    }

    // --- Lifecycles ---

    /// Persist a Lifecycle in `boundary` (indexed in `lifecycles`).
    fn save_lifecycle(
        &self,
        boundary: &PackageSelector,
        lifecycle: &Lifecycle,
    ) -> Result<(), RepositoryError> {
        let value = definition_value(lifecycle, boundary, None)?;
        save_definition_impl(
            self,
            boundary,
            DefinitionKind::Lifecycle,
            (&lifecycle.id, &lifecycle.name, lifecycle.version),
            &value,
        )
    }

    /// Rewrite an existing Lifecycle in place (full replace), found by its id.
    /// `LifecycleNotFound` when no boundary holds it.
    fn update_lifecycle(&self, lifecycle: &Lifecycle) -> Result<(), RepositoryError> {
        update_definition_impl(
            self,
            DefinitionKind::Lifecycle,
            (&lifecycle.id, None),
            lifecycle,
            None,
            || RepositoryError::LifecycleNotFound {
                id: lifecycle.id.clone(),
            },
        )
    }

    /// Load a Lifecycle by logical id with the boundary that owns it.
    fn load_lifecycle_by_id(
        &self,
        id: &str,
    ) -> Result<Option<(Lifecycle, PackageSelector)>, RepositoryError> {
        load_definition_impl(self, id, DefinitionKind::Lifecycle)
    }

    // --- Instances (Notes, Records) ---

    fn load_instance_json(&self, relative_path: &str)
        -> Result<serde_json::Value, RepositoryError>;

    /// Catalog-build read of a candidate (srs-rust#1197). Stores that hold raw
    /// text return it unparsed so the catalog can parse and validate files in
    /// parallel; the default parses in place. Parse failures must carry the
    /// same `RepositoryError::Serialize` the serial path would produce.
    fn read_candidate_source(
        &self,
        relative_path: &str,
    ) -> Result<CandidateSource, RepositoryError> {
        self.load_instance_json(relative_path)
            .map(CandidateSource::Parsed)
    }

    /// Derived catalog cache seam (ADR-056). A store with no stable file
    /// identity (memory, WASM) keeps the defaults and never caches.
    fn candidate_stamp(&self, _relative_path: &str) -> Option<crate::vfs::FileStamp> {
        None
    }
    fn catalog_cache_read(&self) -> Option<Vec<u8>> {
        None
    }
    fn catalog_cache_write(&self, _bytes: &[u8]) {}

    fn save_instance_json(
        &self,
        relative_path: &str,
        value: &serde_json::Value,
    ) -> Result<(), RepositoryError>;
    fn delete_instance_file(&self, relative_path: &str) -> Result<(), RepositoryError>;
    fn ensure_instance_dir(&self, relative_dir: &str) -> Result<(), RepositoryError>;
    /// Returns relative paths of all JSON files directly under `relative_dir`.
    fn list_instance_files(&self, relative_dir: &str) -> Result<Vec<String>, RepositoryError>;

    /// Returns the relative directory for instance records of the given tier.
    ///
    /// Required — each adapter declares its own layout explicitly.
    fn record_tier_dir(&self, tier: RecordTier) -> &'static str;

    // --- Instances (logical-id + typed; ADR-042, catalog-backed per RFC-038) ---
    //
    // The typed, logical-id-keyed instance surface (ADR-041 G3–G5). These
    // address instances by `instance_id`, never by path. Since RFC-038 Phase 3
    // (srs-rust#783) they are backed by the per-operation `RepositoryCatalog`
    // snapshot — membership comes from the tree, `manifest.instanceIndex` is
    // never consulted or written ([R1]/[R22]). Fatal catalog diagnostics fail
    // the operation ([R24]).
    //
    // Tier is derived from the runtime type: `Note` → Tier 0, `Record` → Tier 2.

    /// Persist a `Record` (Tier 2) by its logical id. An existing id overwrites
    /// the entity **at its existing catalog locator** (path + tier preserved, no
    /// rename); a new id derives a collision-safe filename. Writes only the
    /// entity file — never `manifest.json` ([R22]).
    fn save_record(&self, record: &Record) -> Result<(), RepositoryError> {
        let val = record_to_value(record)?;
        // srs-rust#1528 (decision 0063795a): a write refuses what load would
        // refuse. Every record write shares this save path, so the assembled
        // record is checked against record.json once, before anything is written.
        srs_schema::SchemaRegistry::global()
            .validate_tolerating_unknown_keys(RECORD_SCHEMA_ID, &val)
            .map(|_| ())
            .map_err(|e| RepositoryError::SchemaValidation {
                path: PathBuf::from(format!("records/tier-2/{}", record.instance_id)),
                message: e.to_string(),
            })?;
        let tier_dir = self.record_tier_dir(RecordTier::Tier2);
        catalog_save_instance(self, &record.instance_id, &val, tier_dir, &record.type_name)
    }

    /// Persist a `Note` (Tier 0) by its logical id. Same two-branch shape as
    /// [`save_record`](Self::save_record). Writes only the entity file ([R22]).
    fn save_note(&self, note: &Note) -> Result<(), RepositoryError> {
        let val = note_to_value(note)?;
        let tier_dir = self.record_tier_dir(RecordTier::Note);
        let slug_source = note.title.as_deref().unwrap_or("");
        catalog_save_instance(self, &note.instance_id, &val, tier_dir, slug_source)
    }

    /// Load a `Record` by its logical id. Returns `InstanceNotFound` if the
    /// catalog enumerates no instance with that id, or `RecordLoad` if the
    /// stored bytes fail to parse.
    fn load_record_by_id(&self, instance_id: &str) -> Result<Record, RepositoryError> {
        let path = catalog_require_instance_locator(self, instance_id)?;
        let val = self.load_instance_json(&path)?;
        serde_json::from_value(val).map_err(|source| RepositoryError::RecordLoad {
            path: PathBuf::from(&path),
            source,
        })
    }

    /// Load a `Note` by its logical id. Returns `InstanceNotFound` if the
    /// catalog enumerates no instance with that id.
    fn load_note_by_id(&self, instance_id: &str) -> Result<Note, RepositoryError> {
        let path = catalog_require_instance_locator(self, instance_id)?;
        let val = self.load_instance_json(&path)?;
        // Parity with loader::load_note: parse (NoteLoad) + validate_note (NoteValidation).
        note_from_value(val, &path)
    }

    /// Delete an instance by its logical id — the entity file only, never
    /// `manifest.json` ([R22]). Returns `InstanceNotFound` for an unknown id.
    ///
    /// Distinct from the transitional generic-shim `delete_instance_file(path)` above:
    /// this is keyed by logical id.
    fn delete_instance(&self, instance_id: &str) -> Result<(), RepositoryError> {
        let path = catalog_require_instance_locator(self, instance_id)?;
        self.delete_instance_file(&path)
    }

    /// Look up one instance's summary by id, or `None` if absent. `title`/`tags`
    /// are derived from the entity body via the catalog locator — there are no
    /// index columns any more (RFC-038 Change K).
    fn find_instance(&self, instance_id: &str) -> Result<Option<InstanceRef>, RepositoryError> {
        let cat = self.catalog()?;
        let Some(entry) = cat.instances.iter().find(|e| e.id == instance_id) else {
            return Ok(None);
        };
        Ok(Some(catalog_instance_ref(self, entry)?))
    }

    /// Enumerate instances matching `query` from one catalog snapshot;
    /// `title`/`tags` come from the entity bodies. Order is not guaranteed.
    fn list_instances(&self, query: &InstanceQuery) -> Result<Vec<InstanceRef>, RepositoryError> {
        let cat = self.catalog()?;
        let mut out = Vec::new();
        for entry in &cat.instances {
            if let Some(tier) = query.tier {
                if entry.tier != Some(tier) {
                    continue;
                }
            }
            let r = catalog_instance_ref(self, entry)?;
            if let Some(ref tag) = query.tag {
                if !r.tags.iter().any(|t| t == tag) {
                    continue;
                }
            }
            out.push(r);
        }
        Ok(out)
    }

    // --- Relations ---

    fn load_relations_json(
        &self,
        relative_path: &str,
    ) -> Result<serde_json::Value, RepositoryError>;
    fn save_relations_json(
        &self,
        relative_path: &str,
        value: &serde_json::Value,
    ) -> Result<(), RepositoryError>;
    fn ensure_relations_dir(&self, relative_dir: &str) -> Result<(), RepositoryError>;
    /// Delete one file under `relations/` by relative path. Generic seam consumed
    /// by the typed default methods below; idempotent on a missing file.
    fn delete_relations_json(&self, relative_path: &str) -> Result<(), RepositoryError>;

    // --- Relations (logical-id + typed; RFC-038 Change E, ADR-042 template) ---
    //
    // One standalone object per relation at `relations/<relationId>.json`, with the
    // `$schema` const-pinned to [`RELATION_OBJECT_SCHEMA_URL`]. The filename is a
    // locator, not the identity: the in-file `relationId` is authoritative, and a
    // filename that disagrees with it is an error naming both ([R11]). Enumeration
    // is ascending byte-wise `relationId`; enumeration order carries no meaning —
    // `precedes` is the only ordering semantics.
    //
    // These are default methods over the generic relations-JSON seam so FileStore
    // (Disk and MemVfs — the `.srsj` carrier decodes into the latter) and
    // MemoryStore behave identically.

    /// Persist one relation as a standalone object at `relations/<relationId>.json`.
    /// Writes only that file. Overwrites an existing object with the same id.
    fn save_relation(
        &self,
        relation: &srs_core::types::relation::Relation,
    ) -> Result<(), RepositoryError> {
        require_canonical_relation_id(&relation.relation_id)?;
        let path = relation_object_path(&relation.relation_id);
        let value = relation_object_to_value(relation, &path)?;
        self.ensure_relations_dir("relations")?;
        self.save_relations_json(&path, &value)
    }

    /// Load one relation by its logical id from `relations/<relationId>.json`.
    /// Returns `RelationNotFound` if the object does not exist, and
    /// `RelationFilenameMismatch` if the in-file `relationId` disagrees ([R11]).
    fn load_relation(
        &self,
        relation_id: &str,
    ) -> Result<srs_core::types::relation::Relation, RepositoryError> {
        require_canonical_relation_id(relation_id)?;
        let path = relation_object_path(relation_id);
        let value = self.load_relations_json(&path).map_err(|e| {
            if e.is_not_found() {
                RepositoryError::RelationNotFound {
                    relation_id: relation_id.to_string(),
                }
            } else {
                e
            }
        })?;
        let relation = relation_object_from_value(value, &path)?;
        if relation.relation_id != relation_id {
            return Err(RepositoryError::RelationFilenameMismatch {
                path: PathBuf::from(path),
                file_relation_id: relation.relation_id,
            });
        }
        Ok(relation)
    }

    /// Delete one relation object by its logical id. Touches only its own file.
    /// Returns `RelationNotFound` if the object does not exist.
    fn delete_relation(&self, relation_id: &str) -> Result<(), RepositoryError> {
        require_canonical_relation_id(relation_id)?;
        // Existence check so a missing relation is a typed error.
        self.load_relation(relation_id)?;
        self.delete_relations_json(&relation_object_path(relation_id))
    }

    /// Enumerate all standalone relation objects under `relations/`, ascending by
    /// `relationId` (byte-wise over the id string).
    ///
    /// Transitional (removed at the RFC-038 Phase-6 flip): collection-shaped files
    /// (a top-level `relations` array — `relations.json`, `relations-collection.json`,
    /// or a manifest-declared `relationsPath`) are skipped here; the service-level
    /// dual read in `relation_service` merges them in.
    fn list_relations(&self) -> Result<Vec<srs_core::types::relation::Relation>, RepositoryError> {
        let mut out = Vec::new();
        // phase-3: the catalog classifier enforces [R11] flatness — nested
        // `relations/sub/<id>.json` paths become diagnosable there; here they
        // are parsed like any candidate and fail the filename==id check.
        for path in self.list_files_recursive("relations") {
            if !path.ends_with(".json") {
                continue;
            }
            let value = self.load_relations_json(&path)?;
            if value.get("relations").is_some() {
                continue; // collection form — handled by the transitional dual read
            }
            let relation = relation_object_from_value(value, &path)?;
            require_canonical_relation_id(&relation.relation_id)?;
            let stem = path
                .rsplit('/')
                .next()
                .unwrap_or(&path)
                .trim_end_matches(".json");
            if relation.relation_id != stem {
                return Err(RepositoryError::RelationFilenameMismatch {
                    path: PathBuf::from(&path),
                    file_relation_id: relation.relation_id,
                });
            }
            out.push(relation);
        }
        out.sort_by(|a, b| a.relation_id.cmp(&b.relation_id));
        Ok(out)
    }

    // --- Containers (catalog-backed per RFC-038; RFC-013 [R6]/[R9] as amended
    //     by RFC-038 [R25]: resolution moves from `containerIndex` to the
    //     catalog's container set) ---

    /// Load a container by its logical `container_id` from the catalog's
    /// container set — the root container included (RFC-052: it is stored in
    /// the container set like any other). Returns `ContainerNotFound` if the
    /// set has no container with that ID.
    fn load_container(
        &self,
        container_id: &str,
    ) -> Result<srs_core::types::container::Container, RepositoryError> {
        let memo = self.read_memo();
        if let Some(hit) = memo.and_then(|m| m.borrow().containers.get(container_id).cloned()) {
            return Ok(hit);
        }
        let locator = catalog_file_container_locator(self, container_id)?;
        let container = load_container_at(self, container_id, locator)?;
        if let Some(memo) = memo {
            memo.borrow_mut()
                .containers
                .insert(container_id.to_string(), container.clone());
        }
        Ok(container)
    }

    /// [`load_container`] with the locator resolved from the **unchecked**
    /// catalog builder — the repair seam (ADR-045). Identical in every other
    /// respect; the only difference is that a fatal [R24] diagnostic elsewhere
    /// in the repository does not stop the load.
    fn load_container_unchecked(
        &self,
        container_id: &str,
    ) -> Result<srs_core::types::container::Container, RepositoryError> {
        let locator = unchecked_file_container_locator(self, container_id)?;
        load_container_at(self, container_id, locator)
    }

    /// Persist a container by its logical `container_id`.
    /// An existing container (the root included, RFC-052) overwrites in place
    /// at its catalog locator; a new id derives a collision-safe `containers/`
    /// filename (a new root is written by [`save_root_container`] instead).
    /// Never writes `manifest.json`. No index write.
    fn save_container(
        &self,
        container: &srs_core::types::container::Container,
    ) -> Result<(), RepositoryError> {
        self.save_container_moving(container, None)
    }

    /// [`save_container`] for a move operation: in a stored directory (RFC-051) the entry
    /// `moved` names is written even where its `parent` is unchanged ([R8]).
    fn save_container_moving(
        &self,
        container: &srs_core::types::container::Container,
        moved: Option<&str>,
    ) -> Result<(), RepositoryError> {
        let locator = catalog_file_container_locator(self, &container.container_id)?;
        let keying = crate::container_store::Keying::Op { moved };
        save_container_at(self, container, locator, keying)
    }

    /// [`save_container`] with the locator resolved from the **unchecked**
    /// catalog builder — the repair seam (ADR-045). See
    /// [`load_container_unchecked`](RepositoryStore::load_container_unchecked).
    fn save_container_unchecked(
        &self,
        container: &srs_core::types::container::Container,
    ) -> Result<(), RepositoryError> {
        let locator = unchecked_file_container_locator(self, &container.container_id)?;
        let keying = crate::container_store::Keying::Op { moved: None };
        save_container_at(self, container, locator, keying)
    }

    /// Repair ([R11] step 1) through the unchecked catalog: in a stored directory (RFC-051)
    /// the entries absent from `container` are removed and detached entries re-attached,
    /// keyed as repair keys them. Returns the entry ids written (re-attached or promoted).
    fn repair_container_unchecked(
        &self,
        container: &srs_core::types::container::Container,
    ) -> Result<Vec<String>, RepositoryError> {
        let locator = unchecked_file_container_locator(self, &container.container_id)?;
        if locator
            .as_deref()
            .is_some_and(crate::container_store::is_head)
        {
            let keying = crate::container_store::Keying::Repair;
            return Ok(crate::container_store::save(self, container, keying)?.written);
        }
        let keying = crate::container_store::Keying::Op { moved: None };
        save_container_at(self, container, locator, keying).map(|()| Vec::new())
    }

    /// Delete a container by its logical `container_id` — the container file
    /// only, never `manifest.json`. Returns `ContainerNotFound` for an unknown
    /// id. Store-level: the RFC-052 [R6] root refusal is enforced by
    /// `container_service::delete_container`.
    fn delete_container(&self, container_id: &str) -> Result<(), RepositoryError> {
        let Some(path) = catalog_file_container_locator(self, container_id)? else {
            return Err(RepositoryError::ContainerNotFound {
                container_id: container_id.to_string(),
            });
        };
        if crate::container_store::is_head(&path) {
            // RFC-051 [R1]: delete removes the whole directory.
            return crate::container_store::delete(self, container_id);
        }
        self.delete_instance_file(&path)
    }

    /// List all containers (the root included, RFC-052) as lightweight
    /// summaries `(container_id, title)`, titles read from the container
    /// bodies. Order is not guaranteed.
    fn list_container_summaries(&self) -> Result<Vec<(String, String)>, RepositoryError> {
        let cat = self.catalog()?;
        let mut out = Vec::new();
        for entry in &cat.containers {
            let Some(locator) = entry.locator.as_deref() else {
                continue;
            };
            let title = self
                .load_instance_json(locator)?
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            out.push((entry.id.clone(), title));
        }
        Ok(out)
    }

    // --- Containers (transitional path-based methods — do not use in new service code) ---

    #[deprecated(note = "Use load_container instead")]
    fn load_container_json(
        &self,
        relative_path: &str,
    ) -> Result<serde_json::Value, RepositoryError>;
    #[deprecated(note = "Use save_container instead")]
    fn save_container_json(
        &self,
        relative_path: &str,
        value: &serde_json::Value,
    ) -> Result<(), RepositoryError>;
    #[deprecated(note = "Use delete_container instead")]
    fn delete_container_file(&self, relative_path: &str) -> Result<(), RepositoryError>;
    #[deprecated(note = "No-op in logical container model; remove call sites")]
    fn ensure_containers_dir(&self) -> Result<(), RepositoryError>;

    // --- Package boundaries ---

    /// Return metadata for all package boundaries (primary + all sub-packages).
    fn list_package_boundaries(&self) -> Result<Vec<PackageBoundary>, RepositoryError>;

    /// Return metadata for one boundary. Returns `PackageNotFound` if missing.
    fn load_package_boundary(
        &self,
        selector: &PackageSelector,
    ) -> Result<PackageBoundary, RepositoryError>;

    /// Persist id/namespace/name/version for one boundary.
    /// Creates the boundary's `package.json` if it does not exist.
    fn save_package_boundary_metadata(
        &self,
        boundary: &PackageBoundary,
    ) -> Result<(), RepositoryError>;

    /// Register a boundary in the manifest's packageRefs (no-op for primary).
    /// No-op if already registered.
    fn register_package_boundary(&self, selector: &PackageSelector) -> Result<(), RepositoryError>;

    /// Add a definition path to a boundary's index (e.g. `"fields/foo.json"`).
    fn add_definition_to_boundary(
        &self,
        selector: &PackageSelector,
        kind: DefinitionKind,
        path: &str,
    ) -> Result<(), RepositoryError>;

    /// Remove a definition path from a boundary's index.
    fn remove_definition_from_boundary(
        &self,
        selector: &PackageSelector,
        kind: DefinitionKind,
        path: &str,
    ) -> Result<(), RepositoryError>;

    /// Find which boundary owns a field or type by ID.
    ///
    /// **Implementation note:** This is an O(n×m) linear scan in file-backed
    /// and in-memory stores (walks each boundary, loads each definition file
    /// and compares the `id` field). SQL adapters may maintain an index.
    fn resolve_definition_owner(
        &self,
        id: &str,
        kind: DefinitionKind,
    ) -> Result<PackageSelector, RepositoryError>;

    // --- Sub-package path validation ---

    /// List all files under `relative_dir` recursively, returning relative paths.
    /// Returns an empty Vec if the directory does not exist.
    fn list_files_recursive(&self, relative_dir: &str) -> Vec<String>;

    /// Read a text file at `relative_path` and return its contents.
    fn load_text_file(&self, relative_path: &str) -> Result<String, RepositoryError>;

    /// Write `content` to `relative_path`, creating parent directories as needed.
    fn save_text_file(&self, relative_path: &str, content: &str) -> Result<(), RepositoryError>;

    /// Read raw bytes from `relative_path`.
    fn load_binary_file(&self, relative_path: &str) -> Result<Vec<u8>, RepositoryError>;

    /// Return the byte length of the file at `relative_path` without necessarily
    /// reading the full content. The default reads the file; `FileStore` overrides
    /// with `std::fs::metadata` to avoid loading large binary content during validation.
    fn file_byte_len(&self, relative_path: &str) -> Result<u64, RepositoryError> {
        Ok(self.load_binary_file(relative_path)?.len() as u64)
    }

    /// Write raw bytes to `relative_path`, creating parent directories as needed.
    fn save_binary_file(&self, relative_path: &str, content: &[u8]) -> Result<(), RepositoryError>;

    /// Delete the file at `relative_path` (content or text). `NotFound` when absent.
    /// Used by `attachment_service::remove_attachment` for the content file and sidecar.
    fn delete_source_file(&self, relative_path: &str) -> Result<(), RepositoryError>;

    /// A verbatim snapshot of the store's file tree, when the backend is an
    /// in-memory tree session (ADR-038/038). `None` for every other store.
    fn as_tree_snapshot(&self) -> Option<std::collections::BTreeMap<String, Vec<u8>>> {
        None
    }

    /// True when the store persists files verbatim as a tree (`FileStore` over
    /// any Vfs backend). The native archive unpack writes raw files into such
    /// stores without snapshot re-canonicalization (ADR-039).
    fn is_file_tree_store(&self) -> bool {
        false
    }

    /// True when a component of `relative_path` is a symbolic link on the
    /// backing file system (RFC-045 [R6]). Stores without one answer false.
    fn path_has_symlink(&self, _relative_path: &str) -> bool {
        false
    }

    /// RFC-038 [R21]: is this store an exempt (migration-tooling) reader?
    /// Default `false` — only `FileStore::with_rfc038_exemption` returns true.
    /// The catalog consults this to decide whether legacy relations
    /// collections are enumerated (migration surface) or denied ([R11]).
    fn rfc038_exempt(&self) -> bool {
        false
    }

    /// Verify that `relative_path` (relative to repo root) points to a directory
    /// containing a `package.json`.
    ///
    /// Contract:
    ///   - `FileStore`: resolves against `repo_root`, checks the directory and
    ///     `package.json` exist, returns `PackageRefMissing` if not.
    ///   - `MemoryStore`: returns `Ok(())` unconditionally — path existence is
    ///     not meaningful in memory.
    fn validate_package_ref_path(&self, relative_path: &str) -> Result<(), RepositoryError>;

    fn load_manifest_raw_text(&self) -> Result<String, RepositoryError> {
        self.load_text_file("manifest.json")
    }

    // --- Catalog (RFC-038 Change L / [R23]; srs-rust#783 Phase 1) ---
    //
    // The store enumeration seam: one materialised snapshot of the six
    // authoritative sets, path-free identity, diagnostics carried with the
    // result. [R24] applies: an `error` diagnostic under a reserved location
    // fails the load as a whole (`RepositoryError::CatalogLoad` carries the
    // complete diagnostic list). Object-safe and sync (ADR-041 G1/G7).
    //
    // Defaults return `CatalogUnsupported` so a store outside the contract
    // (#706's database adapter) compiles unchanged; FileStore (over any Vfs)
    // and MemoryStore override with the one shared walker in `crate::catalog`.

    /// Enumerate the repository into a [`crate::catalog::RepositoryCatalog`].
    ///
    /// Returned as the store's shared snapshot (`Rc`): stores that memoize hand out the
    /// memo itself, so a per-id lookup never deep-copies the whole repository.
    fn catalog(&self) -> Result<Rc<crate::catalog::RepositoryCatalog>, RepositoryError> {
        Err(RepositoryError::CatalogUnsupported)
    }

    /// [`catalog`](RepositoryStore::catalog) without [R24] fatality applied —
    /// the repair seam (ADR-045). Every diagnostic travels in the result instead
    /// of failing the call, so an operation that can only *reduce* incoherence
    /// still works on a repository no ordinary command can load.
    fn catalog_unchecked(&self) -> Result<Rc<crate::catalog::RepositoryCatalog>, RepositoryError> {
        Err(RepositoryError::CatalogUnsupported)
    }

    /// [R16] validity token: a content digest over the enumerated id set.
    /// Changes whenever the enumerable id set changes; a cached catalog is
    /// served only while its token matches the store's current one.
    fn catalog_validity_token(&self) -> Result<String, RepositoryError> {
        Err(RepositoryError::CatalogUnsupported)
    }

    /// Store-scoped memo slot for the discovery index (srs-rust#1228), emptied
    /// whenever the store's write epoch moves, like the catalog memo. `None` (the
    /// default) means the store cannot memoize and the index is rebuilt per query.
    fn discovery_index_cache(&self) -> Option<&DiscoveryIndexCache> {
        None
    }

    /// Store-scoped memo of parsed relations, containers, the package and its label index
    /// (srs-rust#1649), emptied whenever the store's write epoch moves. `None` (the
    /// default) means the store cannot memoize and every read parses again.
    fn read_memo(&self) -> Option<&ReadMemoCell> {
        None
    }
}

/// See [`RepositoryStore::discovery_index_cache`].
pub type DiscoveryIndexCache = RefCell<Option<Rc<dyn crate::discovery_index::DiscoveryIndex>>>;

/// Parsed-object memos for the per-call readers (srs-rust#1649): each filtered read
/// (`list_relations`, `containers_for_instance`, `context_record`, a record's label)
/// re-parsed every relation file, every container or the whole package on every call,
/// ~9-17 ms each on a 4,500-relation corpus. `package` serves [`package_snapshot`];
/// `labels` is the package-derived label index (`record_label::build_label_indexes`).
/// Emptied with the catalog memo whenever the store's write epoch moves, so a hit is
/// always current.
#[derive(Debug, Default)]
pub struct ReadMemo {
    package: Option<Rc<Package>>,
    pub(crate) labels: Option<
        Rc<(
            crate::record_label::FieldNameIndex,
            crate::record_label::IdentityFieldIndex,
        )>,
    >,
    /// Every relation, dual-read and duplicate-checked (`relation_service::load_relations`).
    pub(crate) relations: Option<Rc<Vec<srs_core::types::relation::Relation>>>,
    containers: HashMap<String, srs_core::types::container::Container>,
}

/// See [`RepositoryStore::read_memo`].
pub type ReadMemoCell = RefCell<ReadMemo>;

/// [`RepositoryStore::load_package`] through the store's read memo (srs-rust#1649): a
/// per-call reader shares one parsed package per write epoch instead of re-reading every
/// package file (~1.3 ms on muSrs).
pub(crate) fn package_snapshot(
    store: &dyn RepositoryStore,
) -> Result<Rc<Package>, RepositoryError> {
    if let Some(hit) = store.read_memo().and_then(|m| m.borrow().package.clone()) {
        return Ok(hit);
    }
    let package = Rc::new(store.load_package()?);
    if let Some(memo) = store.read_memo() {
        memo.borrow_mut().package = Some(package.clone());
    }
    Ok(package)
}

// ---------------------------------------------------------------------------
// FileStore — file-backed implementation
// ---------------------------------------------------------------------------

/// A document the pre-load transformer migrated in memory (srs-rust#1444): the revision it
/// is stored at, and the registry migrations applied, in order.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationNotice {
    pub source_revision: u64,
    pub migrations: Vec<String>,
}

/// File-backed implementation of [`RepositoryStore`].
///
/// All I/O is funnelled through the [`Vfs`] seam (ADR-038): `DiskVfs` for the
/// CLI's on-disk repositories, `MemVfs` for in-memory tree sessions (WASM).
/// Service functions must not import `std::fs` directly.
#[derive(Debug)]
pub struct FileStore {
    /// Display-only root: feeds `repository_root()` and error paths. All I/O
    /// goes through `vfs`. MemVfs-backed stores use the `"<memory>"` sentinel
    /// (ADR-021 convention).
    repo_root: PathBuf,
    vfs: Rc<dyn Vfs>,
    /// RFC-038 [R21] migrator exemption: skip the [R2]/[R21] manifest checks
    /// for this store instance. See [`FileStore::with_rfc038_exemption`].
    rfc038_exempt: bool,
    /// Store-instance-scoped memoized catalog (srs-rust#1108): `catalog()`
    /// (build_checked) walked and re-parsed the whole corpus on every call,
    /// making per-node lookups (`find_instance` → `catalog()`) O(nodes ×
    /// corpus) — 25s+ for one navigation depth level on a 3276-file corpus.
    /// Safe because a `FileStore` is short-lived (one per CLI command, one
    /// per srs-mcp request via `open_store()`): the cache's lifetime is one
    /// operation, so there is no stale-data window to reason about across
    /// requests. `RefCell` (not `Mutex`) because `FileStore` already holds an
    /// `Rc<dyn Vfs>` and is single-threaded by construction.
    ///
    /// Clones of one store share a write epoch (see `epoch`), so they do see
    /// each other's writes. ponytail: two independently constructed
    /// `FileStore`s over the same directory still do not; out of scope.
    catalog_cache: RefCell<Option<Rc<crate::catalog::RepositoryCatalog>>>,
    /// Separate memo for `catalog_unchecked()` (build) — it returns a
    /// different (unchecked) snapshot than `catalog()` (build_checked) and
    /// must never serve the other's cached value.
    catalog_unchecked_cache: RefCell<Option<Rc<crate::catalog::RepositoryCatalog>>>,
    /// Per-file catalog contributions (srs-rust#1196): a single-file write
    /// patches this and drops only the assembled memos above, so the next
    /// `catalog()` re-runs the set-level checks instead of re-parsing and
    /// re-validating the whole corpus. Dropped (full rebuild) for anything
    /// that is not obviously a single-entity change.
    catalog_state: RefCell<Option<crate::catalog::CatalogState>>,
    /// Discovery index memo (srs-rust#1228); dropped with the catalogs on a write.
    discovery_index_cache: DiscoveryIndexCache,
    /// Parsed relations, containers, package and label index (srs-rust#1649); dropped with the catalogs on a write.
    read_memo: ReadMemoCell,
    /// Write generation shared by every clone of this store (they share one
    /// `Rc<dyn Vfs>`): a write through any clone bumps it, and each handle drops
    /// its memoized catalogs when its own `cache_epoch` is behind (srs-rust#1057:
    /// a browser MCP session and the UI repository handle share one VFS).
    epoch: Rc<Cell<u64>>,
    cache_epoch: Cell<u64>,
    /// RFC-046 session actor (raw, unvalidated JSON) — see
    /// [`RepositoryStore::session_actor`].
    session_actor: RefCell<Option<serde_json::Value>>,
    /// See [`RepositoryStore::boundary`].
    boundary: RefCell<Option<Rc<crate::boundary_service::Boundary>>>,
    /// Session attention (srs-rust#1344): shared by every clone like `epoch`, never persisted.
    attention: crate::attention_service::AttentionBoard,
    /// Session baselines (srs-rust#1522): shared by every clone like `attention`, never persisted.
    baselines: crate::changes_service::BaselineBoard,
    /// Write recorder (ADR-049): shared by every clone like `epoch`; drained by
    /// [`RepositoryStore::drain_changes`]. Coalesced per `(target, id)`, so it is
    /// bounded by the number of distinct entities written.
    changes: Rc<RefCell<Vec<(String, ChangeEntry)>>>,
    /// Opt-in (shared by clones): CLI and bulk paths never drain, so they never record.
    recording: Rc<Cell<bool>>,
    /// Set when the document was migrated in memory on open; shared by clones (a WASM
    /// handle and its MCP sessions) so accepting it once lifts the write refusal for all.
    migration_notice: Rc<RefCell<Option<MigrationNotice>>>,
}

// Manual Clone: `#[derive(Clone)]` would carry the cached `Rc<RepositoryCatalog>`
// straight into the clone. A cloned store is a distinct handle that can be
// mutated independently (it holds its own `Rc<dyn Vfs>` reference), so sharing
// cache contents across the clone boundary risks one instance serving a
// catalog snapshot the other's writes have already invalidated. Simplest
// correct choice: a clone starts with an empty cache.
impl Clone for FileStore {
    fn clone(&self) -> Self {
        Self {
            repo_root: self.repo_root.clone(),
            vfs: self.vfs.clone(),
            rfc038_exempt: self.rfc038_exempt,
            catalog_cache: RefCell::new(None),
            catalog_unchecked_cache: RefCell::new(None),
            catalog_state: RefCell::new(None),
            discovery_index_cache: RefCell::new(None),
            read_memo: RefCell::default(),
            epoch: self.epoch.clone(),
            cache_epoch: Cell::new(self.epoch.get()),
            session_actor: RefCell::new(self.session_actor.borrow().clone()),
            boundary: RefCell::new(self.boundary.borrow().clone()),
            attention: self.attention.clone(),
            baselines: self.baselines.clone(),
            changes: self.changes.clone(),
            recording: self.recording.clone(),
            migration_notice: self.migration_notice.clone(),
        }
    }
}

impl FileStore {
    pub fn new(repo_root: impl Into<PathBuf>) -> Self {
        let repo_root = repo_root.into();
        let vfs = Rc::new(DiskVfs::new(repo_root.clone()));
        Self {
            repo_root,
            vfs,
            rfc038_exempt: false,
            catalog_cache: RefCell::new(None),
            catalog_unchecked_cache: RefCell::new(None),
            catalog_state: RefCell::new(None),
            discovery_index_cache: RefCell::new(None),
            read_memo: RefCell::default(),
            epoch: Rc::new(Cell::new(0)),
            cache_epoch: Cell::new(0),
            session_actor: RefCell::new(None),
            boundary: RefCell::new(None),
            attention: Default::default(),
            baselines: Default::default(),
            changes: Rc::default(),
            recording: Rc::default(),
            migration_notice: Rc::default(),
        }
    }

    /// Construct over an arbitrary [`Vfs`] (e.g. `MemVfs` for tree sessions).
    /// `repository_root()` reports the `"<memory>"` sentinel.
    pub fn from_vfs(vfs: Rc<dyn Vfs>) -> Self {
        Self {
            repo_root: PathBuf::from("<memory>"),
            vfs,
            rfc038_exempt: false,
            catalog_cache: RefCell::new(None),
            catalog_unchecked_cache: RefCell::new(None),
            catalog_state: RefCell::new(None),
            discovery_index_cache: RefCell::new(None),
            read_memo: RefCell::default(),
            epoch: Rc::new(Cell::new(0)),
            cache_epoch: Cell::new(0),
            session_actor: RefCell::new(None),
            boundary: RefCell::new(None),
            attention: Default::default(),
            baselines: Default::default(),
            changes: Rc::default(),
            recording: Rc::default(),
            migration_notice: Rc::default(),
        }
    }

    /// Mark this store as an RFC-038 [R21]-exempt reader: `load_manifest`
    /// skips the [R2] retired-property deny and the [R21] generation gate.
    ///
    /// [R21] permits exactly one class of exempt reader — "a migration tool
    /// operating under an explicit opt-in" — plus the named permanent
    /// exception for external conformance fixture data (RFC-038 resolved
    /// dispositions). The sanctioned call sites are:
    /// - the CLI migration surface (`repo migrations`, `repo apply-migration`),
    ///   which must inspect and transform pre-generation-2 repositories;
    /// - migration-service unit tests exercising that surface;
    /// - `tests/discovery_conformance.rs`, whose fixture repository
    ///   (`srs/conformance/discovery/fixture-repo`) is conformance test data,
    ///   never migrated, and permanently exempt.
    ///
    /// Do not use this anywhere else: every other reader must reject
    /// pre-generation-2 data rather than coerce or partially read it.
    pub fn with_rfc038_exemption(mut self) -> Self {
        self.rfc038_exempt = true;
        self
    }

    /// Tell a tree session where it came from.
    ///
    /// The root is display-only — never used for I/O, which always goes
    /// through the `Vfs` — but `repository_root()` reaches CLI payloads and
    /// error messages, so a file-backed `.srsj` session reports the directory
    /// holding its document rather than the `<memory>` sentinel.
    pub fn rooted_at(mut self, repo_root: impl Into<PathBuf>) -> Self {
        self.repo_root = repo_root.into();
        self
    }

    /// Attach what the pre-load transformer applied (see
    /// [`RepositoryStore::migration_notice`]).
    pub fn with_migration_notice(self, notice: Option<MigrationNotice>) -> Self {
        *self.migration_notice.borrow_mut() = notice;
        self
    }

    /// The explicit act that lets a document migrated in memory be saved at the current
    /// revision: clears the notice for this store and every clone. Returns the notice it
    /// cleared.
    pub fn accept_migration(&self) -> Option<MigrationNotice> {
        self.migration_notice.borrow_mut().take()
    }

    /// Refuse a write while the document is only migrated in memory (srs-rust#1444).
    fn ensure_writable(&self) -> Result<(), RepositoryError> {
        let Some(n) = self.migration_notice.borrow().clone() else {
            return Ok(());
        };
        Err(RepositoryError::MigrationRefused {
            code: "migration-required-before-write",
            message: format!(
                "this document is stored at dataModelRevision {} and was migrated in memory \
                 ({}); writing would save it at revision {} without being asked. Run `srs \
                 repo migrations` and apply them explicitly with `srs repo apply-migration \
                 --id <id>` (or accept the migration in the client), then retry",
                n.source_revision,
                n.migrations.join(", "),
                crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION,
            ),
        })
    }

    pub fn repo_root(&self) -> &std::path::Path {
        &self.repo_root
    }

    pub(crate) fn vfs(&self) -> &dyn Vfs {
        self.vfs.as_ref()
    }

    /// Display path for error reporting only — never used for I/O.
    fn abs(&self, relative_path: &str) -> PathBuf {
        self.repo_root.join(relative_path)
    }

    fn read_json(&self, rel: &str) -> Result<serde_json::Value, RepositoryError> {
        let content = self.vfs.read_to_string(rel)?;
        serde_json::from_str(&content).map_err(|e| RepositoryError::Serialize {
            path: self.abs(rel),
            source: e,
        })
    }

    fn write_json(&self, rel: &str, value: &serde_json::Value) -> Result<(), RepositoryError> {
        let json = serde_json::to_string_pretty(value).map_err(|e| RepositoryError::Serialize {
            path: self.abs(rel),
            source: e,
        })?;
        self.vfs_write(rel, json.as_bytes())
    }

    fn ensure_dir(&self, rel: &str) -> Result<(), RepositoryError> {
        self.vfs_create_dir_all(rel)
    }

    fn delete_file(&self, rel: &str) -> Result<(), RepositoryError> {
        self.vfs_remove(rel)
    }

    // --- Catalog cache invalidation (srs-rust#1108) ---
    //
    // Every FileStore mutation funnels through the Vfs seam's three mutators
    // (write, remove, create_dir_all — vfs.rs). These three wrappers are the
    // ONLY call sites in this file allowed to touch `self.vfs.write`,
    // `self.vfs.remove` or `self.vfs.create_dir_all` directly; every other
    // mutation path in this impl goes through `write_json`/`ensure_dir`/
    // `delete_file` above or these wrappers, so the cache can never see a
    // write it didn't invalidate for.

    /// Monotonic write generation shared by every clone of this store: it
    /// advances iff a mutation reached the underlying VFS (srs-rust#1139).
    pub fn write_epoch(&self) -> u64 {
        self.epoch.get()
    }

    /// Assemble the unchecked catalog from the per-file state, building the
    /// state first if there is none (cold start, or dropped by a full
    /// invalidation).
    fn assemble_catalog(&self) -> Result<crate::catalog::RepositoryCatalog, RepositoryError> {
        if self.catalog_state.borrow().is_none() {
            let state = crate::catalog::CatalogState::build(self, true)?;
            *self.catalog_state.borrow_mut() = Some(state);
        }
        let guard = self.catalog_state.borrow();
        Ok(guard.as_ref().expect("state just built").assemble(self))
    }

    /// Advance the write epoch for a mutation that reached the VFS, then keep
    /// this handle's catalog consistent with it: patch the per-file state for a
    /// single-file change (`change` = path and whether it now exists), or drop
    /// everything. Callers sync the epoch *before* mutating so the state being
    /// patched is never stale.
    fn after_mutation(&self, change: Option<(&str, bool)>) {
        let state = self.catalog_state.borrow_mut().take();
        self.epoch.set(self.epoch.get() + 1);
        self.sync_cache_epoch();
        if let (Some(mut state), Some((path, present))) = (state, change) {
            if state.patch(self, path, present) {
                *self.catalog_state.borrow_mut() = Some(state);
            }
        }
    }

    /// Drop memoized catalogs if any clone of this store has written since
    /// they were built.
    fn sync_cache_epoch(&self) {
        if self.cache_epoch.get() != self.epoch.get() {
            self.cache_epoch.set(self.epoch.get());
            self.catalog_cache.borrow_mut().take();
            self.catalog_unchecked_cache.borrow_mut().take();
            self.catalog_state.borrow_mut().take();
            self.discovery_index_cache.borrow_mut().take();
            self.read_memo.take();
        }
    }

    fn vfs_write(&self, rel: &str, content: &[u8]) -> Result<(), RepositoryError> {
        self.ensure_writable()?;
        let target = ChangeTarget::from_path(rel).filter(|_| self.recording.get());
        // RFC-051: an entry file is part of its container, which exists while its head does.
        let head = entry_head(rel);
        let existed = target.is_some() && self.vfs.exists(head.as_deref().unwrap_or(rel));
        let rel_logged = head.as_deref().unwrap_or(rel);
        self.sync_cache_epoch();
        self.vfs.write(rel, content)?;
        self.after_mutation(Some((rel, true)));
        if let Some(target) = target {
            let json = serde_json::from_slice::<serde_json::Value>(content).ok();
            let id = json
                .as_ref()
                .and_then(|v| v.get(target.id_key())?.as_str().map(str::to_string));
            if let Some(id) = id {
                let ends = json
                    .as_ref()
                    .filter(|_| target == ChangeTarget::Relation)
                    .and_then(relation_ends);
                self.record_change(rel_logged, target, id, false, existed, ends);
            }
        }
        Ok(())
    }

    fn vfs_remove(&self, rel: &str) -> Result<(), RepositoryError> {
        self.ensure_writable()?;
        // Read the id first: after removal only the path is left.
        let found = ChangeTarget::from_path(rel)
            .filter(|_| self.recording.get())
            .and_then(|t| {
                let v: serde_json::Value =
                    serde_json::from_slice(&self.vfs.read_bytes(rel).ok()?).ok()?;
                let ends = (t == ChangeTarget::Relation)
                    .then_some(&v)
                    .and_then(relation_ends);
                Some((t, v.get(t.id_key())?.as_str()?.to_string(), ends))
            });
        self.sync_cache_epoch();
        self.vfs.remove(rel)?;
        self.after_mutation(Some((rel, false)));
        if let Some((target, id, ends)) = found {
            match entry_head(rel) {
                // RFC-051: removing an entry updates its container; once the head is gone
                // (a delete), the container's own removal already says so.
                Some(head) if self.vfs.exists(&head) => {
                    self.record_change(&head, target, id, false, true, ends)
                }
                Some(_) => {}
                None => self.record_change(rel, target, id, true, true, ends),
            }
        }
        Ok(())
    }

    /// Record one write/removal, coalescing per `(target, id)` and tracking the
    /// entity's current path (ADR-049). A path move writes one path and removes
    /// another in either order: a removal at a path other than the entity's
    /// current one is the old copy going away, not a deletion; created then
    /// removed at the same path never existed for the client and is dropped.
    // ponytail: linear scan of the log; it is bounded by distinct ids written between
    // drains (UI bulk imports in a long session are the ceiling). Key by (target,id) if measured slow.
    fn record_change(
        &self,
        path: &str,
        target: ChangeTarget,
        id: String,
        removal: bool,
        existed: bool,
        ends: Option<ChangedEnds>,
    ) {
        let mut log = self.changes.borrow_mut();
        let pos = log
            .iter()
            .position(|(_, c)| c.target == target && c.id == id);
        let Some(i) = pos else {
            let kind = match (removal, existed) {
                (true, _) => ChangeKind::Deleted,
                (false, true) => ChangeKind::Updated,
                (false, false) => ChangeKind::Created,
            };
            log.push((
                path.into(),
                ChangeEntry {
                    target,
                    id,
                    kind,
                    ends: ends.unwrap_or_default(),
                },
            ));
            return;
        };
        let (cur_path, entry) = &mut log[i];
        if let Some(ends) = ends {
            entry.ends = ends;
        }
        if removal {
            if cur_path != path {
                // The old copy going away proves the id existed before: a move.
                if entry.kind == ChangeKind::Created {
                    entry.kind = ChangeKind::Updated;
                }
            } else if entry.kind == ChangeKind::Created {
                log.remove(i);
            } else {
                entry.kind = ChangeKind::Deleted;
            }
        } else {
            *cur_path = path.into();
            if entry.kind == ChangeKind::Deleted {
                entry.kind = ChangeKind::Updated;
            }
        }
    }

    fn vfs_create_dir_all(&self, rel: &str) -> Result<(), RepositoryError> {
        self.ensure_writable()?;
        self.sync_cache_epoch();
        self.vfs.create_dir_all(rel)?;
        // The catalog enumerates files only: an (empty) directory changes
        // nothing it holds. The epoch still advances (srs-rust#1139) so other
        // handles keep their conservative drop; this handle keeps its caches.
        self.epoch.set(self.epoch.get() + 1);
        self.cache_epoch.set(self.epoch.get());
        Ok(())
    }
}

// --- Package loading helpers (private to FileStore) ---

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageMetadata {
    id: String,
    namespace: String,
    name: String,
    version: String,
    #[serde(default)]
    fields: Vec<String>,
    #[serde(default)]
    types: Vec<String>,
    #[serde(default)]
    relation_types: Vec<String>,
    #[serde(default)]
    views: Vec<String>,
    #[serde(default)]
    compositions: Vec<String>,
    #[serde(default)]
    themes: Vec<String>,
    #[serde(default)]
    blueprints: Vec<String>,
    #[serde(default)]
    protocols: Vec<String>,
    #[serde(default, deserialize_with = "crate::package::lenient_dependency_refs")]
    package_dependencies: Vec<crate::package::DependencyRef>,
    #[serde(default)]
    vocabularies: Vec<String>,
    #[serde(default)]
    lifecycles: Vec<String>,
}

/// Who a relation type definition competes with in the loader (RFC-006 V5 step 1): a
/// live definition holds its `key`, so two with one key must coalesce or conflict; a
/// retired one holds nothing and is told apart by its `id`.
type RtHolder = (String, Option<String>);

fn rt_holder(def: &RelationTypeDefinition) -> RtHolder {
    let id = (!def.resolves_for_reads()).then(|| def.id.clone());
    (def.key.clone(), id)
}

#[allow(clippy::type_complexity)]
fn load_package_from_dir(
    vfs: &dyn Vfs,
    prefix: &str,
    err_root: &std::path::Path,
    rt_by_type: &mut HashMap<RtHolder, (RelationTypeDefinition, PathBuf)>,
) -> Result<
    (
        Vec<Field>,
        Vec<RecordType>,
        Vec<View>,
        Vec<Composition>,
        Vec<Theme>,
        Vec<crate::package::LoadedBlueprint>,
        Vec<crate::package::LoadedProtocol>,
        Vec<Lifecycle>,
        Vec<Vocabulary>,
    ),
    RepositoryError,
> {
    let package_json_rel = vfs_join(prefix, "package.json");
    let package_content = vfs.read_to_string(&package_json_rel)?;
    let metadata: PackageMetadata =
        serde_json::from_str(&package_content).map_err(|e| RepositoryError::PackageLoad {
            path: err_root.join(&package_json_rel),
            source: e,
        })?;

    let mut fields = Vec::new();
    for field_path in &metadata.fields {
        let rel = vfs_join(prefix, field_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let fj: FieldJson =
            serde_json::from_str(&content).map_err(|e| RepositoryError::PackageLoad {
                path: full_path.clone(),
                source: e,
            })?;
        fields.push(fj.into_field(&full_path)?);
    }

    let mut record_types = Vec::new();
    for type_path in &metadata.types {
        let rel = vfs_join(prefix, type_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let tj: crate::type_json::TypeJson =
            serde_json::from_str(&content).map_err(|e| RepositoryError::PackageLoad {
                path: full_path.clone(),
                source: e,
            })?;
        record_types.push(tj.into_record_type());
    }

    for rt_path in &metadata.relation_types {
        let rel = vfs_join(prefix, rt_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let def: RelationTypeDefinition =
            serde_json::from_str(&content).map_err(|e| RepositoryError::PackageLoad {
                path: full_path.clone(),
                source: e,
            })?;
        validate_relation_type_definition(&def).map_err(|source| {
            RepositoryError::RelationTypeDefinitionValidation {
                path: full_path.clone(),
                source,
            }
        })?;
        if let Some((existing, existing_path)) = rt_by_type.get(&rt_holder(&def)) {
            if existing != &def {
                return Err(RepositoryError::RelationTypeDefinitionConflict {
                    relation_type: def.key.clone(),
                    path_a: existing_path.clone(),
                    path_b: full_path,
                });
            }
        } else {
            rt_by_type.insert(rt_holder(&def), (def, full_path));
        }
    }

    let mut views = Vec::new();
    for view_path in &metadata.views {
        let rel = vfs_join(prefix, view_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let view: View =
            serde_json::from_str(&content).map_err(|source| RepositoryError::ViewLoad {
                path: full_path.clone(),
                source,
            })?;
        validate_view(&view).map_err(|source| RepositoryError::ViewValidation {
            path: full_path.clone(),
            source,
        })?;
        views.push(view);
    }

    let mut compositions = Vec::new();
    for dv_path in &metadata.compositions {
        let rel = vfs_join(prefix, dv_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let dv: Composition =
            serde_json::from_str(&content).map_err(|source| RepositoryError::CompositionLoad {
                path: full_path.clone(),
                source,
            })?;
        validate_composition(&dv).map_err(|source| RepositoryError::CompositionValidation {
            path: full_path.clone(),
            source,
        })?;
        compositions.push(dv);
    }

    let mut themes = Vec::new();
    for theme_path in &metadata.themes {
        let rel = vfs_join(prefix, theme_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let theme: Theme =
            serde_json::from_str(&content).map_err(|source| RepositoryError::ThemeLoad {
                path: full_path.clone(),
                source,
            })?;
        validate_theme(&theme).map_err(|source| RepositoryError::ThemeValidation {
            path: full_path.clone(),
            source,
        })?;
        themes.push(theme);
    }

    let mut blueprints: Vec<crate::package::LoadedBlueprint> = Vec::new();
    for blueprint_path in &metadata.blueprints {
        let rel = vfs_join(prefix, blueprint_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let blueprint: srs_core::types::blueprint::Blueprint = serde_json::from_str(&content)
            .map_err(|source| RepositoryError::PackageLoad {
                path: full_path.clone(),
                source,
            })?;
        blueprints.push(crate::package::LoadedBlueprint {
            blueprint,
            source_package: None,
        });
    }

    let mut protocols: Vec<crate::package::LoadedProtocol> = Vec::new();
    for protocol_path in &metadata.protocols {
        let rel = vfs_join(prefix, protocol_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let raw: serde_json::Value =
            serde_json::from_str(&content).map_err(|source| RepositoryError::PackageLoad {
                path: full_path.clone(),
                source,
            })?;
        let protocol: srs_core::types::protocol::Protocol = serde_json::from_value(raw.clone())
            .map_err(|source| RepositoryError::PackageLoad {
                path: full_path.clone(),
                source,
            })?;
        protocols.push(crate::package::LoadedProtocol {
            protocol,
            raw,
            source_package: None,
        });
    }

    let mut lifecycles: Vec<Lifecycle> = Vec::new();
    for lc_path in &metadata.lifecycles {
        let rel = vfs_join(prefix, lc_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let lc: Lifecycle =
            serde_json::from_str(&content).map_err(|e| RepositoryError::PackageLoad {
                path: full_path,
                source: e,
            })?;
        lifecycles.push(lc);
    }

    let mut vocabularies: Vec<Vocabulary> = Vec::new();
    for vocab_path in &metadata.vocabularies {
        let rel = vfs_join(prefix, vocab_path);
        let full_path = err_root.join(&rel);
        let content = vfs.read_to_string(&rel)?;
        let vocab: Vocabulary =
            serde_json::from_str(&content).map_err(|e| RepositoryError::PackageLoad {
                path: full_path,
                source: e,
            })?;
        vocabularies.push(vocab);
    }

    Ok((
        fields,
        record_types,
        views,
        compositions,
        themes,
        blueprints,
        protocols,
        lifecycles,
        vocabularies,
    ))
}

impl RepositoryStore for FileStore {
    fn set_change_recording(&self, on: bool) {
        self.recording.set(on);
        if !on {
            self.changes.borrow_mut().clear();
        }
    }

    fn drain_changes(&self) -> Vec<ChangeEntry> {
        std::mem::take(&mut *self.changes.borrow_mut())
            .into_iter()
            .map(|(_, c)| c)
            .collect()
    }

    fn session_actor(&self) -> Option<serde_json::Value> {
        self.session_actor.borrow().clone()
    }

    fn set_session_actor(&self, actor: Option<serde_json::Value>) {
        *self.session_actor.borrow_mut() = actor;
    }

    fn boundary(&self) -> Option<Rc<crate::boundary_service::Boundary>> {
        self.boundary.borrow().clone()
    }

    fn set_boundary(&self, boundary: Rc<crate::boundary_service::Boundary>) {
        *self.boundary.borrow_mut() = Some(boundary);
    }

    fn attention_board(&self) -> Option<crate::attention_service::AttentionBoard> {
        Some(self.attention.clone())
    }

    fn baseline_board(&self) -> Option<crate::changes_service::BaselineBoard> {
        Some(self.baselines.clone())
    }

    fn write_epoch(&self) -> u64 {
        self.epoch.get()
    }

    fn migration_notice(&self) -> Option<MigrationNotice> {
        self.migration_notice.borrow().clone()
    }

    fn rfc038_exempt(&self) -> bool {
        self.rfc038_exempt
    }

    fn begin_batch(&self) {}

    fn commit_batch(&self) -> Result<(), RepositoryError> {
        Ok(())
    }

    fn abort_batch(&self) -> Result<(), RepositoryError> {
        Err(RepositoryError::BatchSeamUnsupported {
            store: "FileStore".to_string(),
        })
    }

    fn supports_batch_rollback(&self) -> bool {
        false
    }

    fn repository_root(&self) -> PathBuf {
        self.repo_root.clone()
    }

    fn repository_exists(&self) -> Result<bool, RepositoryError> {
        Ok(self.vfs.is_dir(SRS_MARKER_DIR)
            && self.vfs.is_file("manifest.json")
            && self.vfs.is_file("package/package.json"))
    }

    fn initialize_repository(
        &self,
        input: &InitializeRepositoryInput,
    ) -> Result<CreateRepositoryResult, RepositoryError> {
        if self.repository_exists()? {
            return Err(RepositoryError::RepositoryAlreadyExists {
                path: self.repo_root.clone(),
            });
        }

        self.ensure_dir(SRS_MARKER_DIR)?;
        // A populated marker directory survives storage round-trips
        // (srs-rust#959) and orients a reader landing in the tree
        // (srs-rust#1066). Same file `tree_session`/`archive` synthesise.
        self.save_binary_file(
            crate::vfs::SRS_MARKER_README_PATH,
            crate::vfs::SRS_MARKER_README.as_bytes(),
        )?;
        self.ensure_dir("package")?;

        let title = input
            .repository
            .title
            .as_deref()
            .unwrap_or_default()
            .to_string();
        let created_at = chrono::Utc::now().to_rfc3339();
        // RFC-052: the root container lives in the container set, at
        // `containers/<containerId>.json`; the manifest names it.
        // RFC-051: at revision 11 it is written as its directory.
        let root = default_repository_container(&input.repository.repository_id, &title);
        if crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION
            >= crate::field_type_migration_service::RFC051_CONTAINER_ENTRIES_REVISION
        {
            let keying = crate::container_store::Keying::Op { moved: None };
            crate::container_store::save(self, &root, keying)?;
        } else {
            self.ensure_dir("containers")?;
            self.write_json(
                &root_container_path(&input.repository.repository_id),
                &serde_json::to_value(root).unwrap_or_default(),
            )?;
        }
        let mut manifest = serde_json::json!({
            "$schema": srs_schema::MANIFEST_SCHEMA_ID,
            // Born at this build's revision: a lower stamp is refused on load (RFC-052 [R7]).
            "dataModelRevision": crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION,
            "srsVersion": input.repository.srs_version,
            "repositoryId": input.repository.repository_id,
            "namespace": input.repository.namespace,
            "title": title,
            "rootContainerId": input.repository.repository_id,
            "createdAt": created_at
        });
        if let Some(desc) = &input.repository.description {
            manifest["description"] = serde_json::Value::String(desc.clone());
        }
        self.write_json("manifest.json", &manifest)?;

        let package = serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
            "id": input.primary_package.id,
            "namespace": input.primary_package.namespace,
            "name": input.primary_package.name,
            "version": input.primary_package.version,
            "title": input.primary_package.name,
            "description": "",
            "status": "active",
            "createdAt": "2026-01-01T00:00:00Z",
            "fields": [],
            "types": [],
            "relationTypes": [],
            "views": [],
            "compositions": [],
            "blueprints": []
        });
        self.write_json("package/package.json", &package)?;

        Ok(CreateRepositoryResult {
            repo_root: self.repo_root.clone(),
            repository_id: input.repository.repository_id.clone(),
            package_id: input.primary_package.id.clone(),
            identity_instance_id: None,
        })
    }

    // --- Manifest ---

    fn load_manifest(&self) -> Result<Manifest, RepositoryError> {
        let manifest_path = self.abs("manifest.json");
        if !self.vfs.is_file("manifest.json") {
            return Err(RepositoryError::ManifestMissing {
                path: manifest_path,
            });
        }
        let content = self.vfs.read_to_string("manifest.json")?;
        let mut raw: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| RepositoryError::ManifestParse {
                path: manifest_path.clone(),
                source: e,
            })?;
        // A corpus newer than this build is refused by every reader, the exempt ones too.
        crate::manifest::check_revision_not_newer(&raw)?;
        // RFC-038 [R21] generation gate + [R2] retired-property deny. Skipped
        // only for the named exempt readers (`with_rfc038_exemption`).
        if !self.rfc038_exempt {
            crate::manifest::rfc038::check_manifest(&raw)?;
        }
        crate::manifest::migrate_upstream_package(&mut raw);
        let mut manifest: Manifest =
            serde_json::from_value(raw).map_err(|e| RepositoryError::ManifestParse {
                path: manifest_path.clone(),
                source: e,
            })?;
        manifest.root = self.repo_root.clone();
        Ok(manifest)
    }

    fn save_manifest(&self, manifest: &Manifest) -> Result<(), RepositoryError> {
        let value = serde_json::to_value(manifest).map_err(|e| RepositoryError::Serialize {
            path: self.abs("manifest.json"),
            source: e,
        })?;
        self.write_json("manifest.json", &value)
    }

    // --- Package ---

    fn load_package(&self) -> Result<Package, RepositoryError> {
        let package_dir = self.repo_root.join("package");

        let package_content = self.vfs.read_to_string("package/package.json")?;
        let metadata: PackageMetadata =
            serde_json::from_str(&package_content).map_err(|e| RepositoryError::PackageLoad {
                path: self.abs("package/package.json"),
                source: e,
            })?;

        let mut rt_by_type: HashMap<RtHolder, (RelationTypeDefinition, PathBuf)> = HashMap::new();
        let (
            mut fields,
            mut record_types,
            mut views,
            mut compositions,
            mut themes,
            mut blueprints,
            mut protocols,
            mut lifecycles,
            mut vocabularies,
        ) = load_package_from_dir(self.vfs(), "package", &self.repo_root, &mut rt_by_type)?;

        // Merge sub-packages from manifest packageRefs (packageRefs wins over
        // the singular packageRef entirely — srs-rust#1225, see
        // `manifest::resolve_package_refs`).
        let manifest = self.load_manifest()?;
        let pkg_refs = crate::manifest::resolve_package_refs(&manifest);
        if !pkg_refs.is_empty() {
            // Fields are keyed by (id, version) like types: a field update installs the new version
            // beside the old one, and both must load (srs-rust#1756).
            let mut field_sources: HashMap<(String, u32), PathBuf> = HashMap::new();
            let mut type_sources: HashMap<(String, u32), PathBuf> = HashMap::new();
            // Views, Compositions and Themes are keyed by (id, version), as types and vocabularies
            // are: a package upgrade installs a new version beside the old one, and both must load so
            // an id-only reference resolves to the newest (srs-rust#1648).
            let mut view_sources: HashMap<(String, u32), PathBuf> = HashMap::new();
            let mut doc_view_sources: HashMap<(String, u32), PathBuf> = HashMap::new();
            let mut theme_sources: HashMap<(String, u32), PathBuf> = HashMap::new();
            let mut blueprint_sources: HashMap<String, PathBuf> = HashMap::new();
            let mut protocol_sources: HashMap<String, PathBuf> = HashMap::new();
            let mut vocab_sources: HashMap<(String, u32), PathBuf> = HashMap::new();
            for f in &fields {
                field_sources.insert((f.id.clone(), f.version), package_dir.clone());
            }
            for rt in &record_types {
                type_sources.insert((rt.id.clone(), rt.version), package_dir.clone());
            }
            for v in &views {
                view_sources.insert((v.id.clone(), v.version), package_dir.clone());
            }
            for dv in &compositions {
                doc_view_sources.insert((dv.id.clone(), dv.version), package_dir.clone());
            }
            for theme in &themes {
                theme_sources.insert((theme.id.clone(), theme.version), package_dir.clone());
            }
            for lb in &blueprints {
                blueprint_sources.insert(lb.blueprint.id.clone(), package_dir.clone());
            }
            for lp in &protocols {
                protocol_sources.insert(lp.protocol.id.clone(), package_dir.clone());
            }
            for vocab in &vocabularies {
                vocab_sources.insert((vocab.id.clone(), vocab.version), package_dir.clone());
            }

            for pkg_ref in pkg_refs {
                let mode = pkg_ref.get("mode").and_then(|m| m.as_str()).unwrap_or("");
                if mode != "local" {
                    continue;
                }
                let rel_path = match pkg_ref.get("path").and_then(|p| p.as_str()) {
                    Some(p) => p,
                    None => continue,
                };
                let sub_dir = self.repo_root.join(rel_path);
                let sub_pkg_json_rel = vfs_join(rel_path, "package.json");
                if !self.vfs.is_file(&sub_pkg_json_rel) {
                    return Err(RepositoryError::PackageRefMissing {
                        path: rel_path.to_string(),
                    });
                }
                // Deduped by resolved package id, matching `installed_set`: a
                // ref that resolves back to the primary (e.g. `{mode: local,
                // path: "package"}`) does not get merged twice (srs-rust#1225).
                if let Ok(sub_pkg_json) = self.read_json(&sub_pkg_json_rel) {
                    if sub_pkg_json.get("id").and_then(|v| v.as_str()) == Some(metadata.id.as_str())
                    {
                        continue;
                    }
                }
                let (
                    sub_fields,
                    sub_types,
                    sub_views,
                    sub_doc_views,
                    sub_themes,
                    sub_blueprints,
                    sub_protocols,
                    sub_lifecycles,
                    sub_vocabularies,
                ) = load_package_from_dir(self.vfs(), rel_path, &self.repo_root, &mut rt_by_type)?;

                for field in sub_fields {
                    let key = (field.id.clone(), field.version);
                    if let Some(first_path) = field_sources.get(&key) {
                        let existing = fields
                            .iter()
                            .find(|f| f.id == field.id && f.version == field.version)
                            .unwrap();
                        if existing.namespace != field.namespace || existing.name != field.name {
                            return Err(RepositoryError::PackageRefConflict {
                                path: rel_path.to_string(),
                                kind: "field".to_string(),
                                id: field.id.clone(),
                                first_path: first_path.clone(),
                                second_path: sub_dir.clone(),
                            });
                        }
                    } else {
                        field_sources.insert(key, sub_dir.clone());
                        fields.push(field);
                    }
                }
                for rt in sub_types {
                    let key = (rt.id.clone(), rt.version);
                    if let Some(first_path) = type_sources.get(&key) {
                        let existing = record_types
                            .iter()
                            .find(|r| r.id == rt.id && r.version == rt.version)
                            .unwrap();
                        if existing.namespace != rt.namespace || existing.name != rt.name {
                            return Err(RepositoryError::PackageRefConflict {
                                path: rel_path.to_string(),
                                kind: "type".to_string(),
                                id: rt.id.clone(),
                                first_path: first_path.clone(),
                                second_path: sub_dir.clone(),
                            });
                        }
                    } else {
                        type_sources.insert(key, sub_dir.clone());
                        record_types.push(rt);
                    }
                }
                for view in sub_views {
                    let key = (view.id.clone(), view.version);
                    if let Some(first_path) = view_sources.get(&key) {
                        let existing = views
                            .iter()
                            .find(|v| v.id == view.id && v.version == view.version)
                            .unwrap();
                        if existing.name != view.name {
                            return Err(RepositoryError::PackageRefConflict {
                                path: rel_path.to_string(),
                                kind: "view".to_string(),
                                id: view.id.clone(),
                                first_path: first_path.clone(),
                                second_path: sub_dir.clone(),
                            });
                        }
                    } else {
                        view_sources.insert(key, sub_dir.clone());
                        views.push(view);
                    }
                }
                for dv in sub_doc_views {
                    let key = (dv.id.clone(), dv.version);
                    if let Some(first_path) = doc_view_sources.get(&key) {
                        let existing = compositions
                            .iter()
                            .find(|d| d.id == dv.id && d.version == dv.version)
                            .unwrap();
                        if existing.name != dv.name {
                            return Err(RepositoryError::PackageRefConflict {
                                path: rel_path.to_string(),
                                kind: "composition".to_string(),
                                id: dv.id.clone(),
                                first_path: first_path.clone(),
                                second_path: sub_dir.clone(),
                            });
                        }
                    } else {
                        doc_view_sources.insert(key, sub_dir.clone());
                        compositions.push(dv);
                    }
                }
                for theme in sub_themes {
                    let key = (theme.id.clone(), theme.version);
                    if let Some(first_path) = theme_sources.get(&key) {
                        let existing = themes
                            .iter()
                            .find(|t| t.id == theme.id && t.version == theme.version)
                            .unwrap();
                        if existing.namespace != theme.namespace || existing.name != theme.name {
                            return Err(RepositoryError::PackageRefConflict {
                                path: rel_path.to_string(),
                                kind: "theme".to_string(),
                                id: theme.id.clone(),
                                first_path: first_path.clone(),
                                second_path: sub_dir.clone(),
                            });
                        }
                    } else {
                        theme_sources.insert(key, sub_dir.clone());
                        themes.push(theme);
                    }
                }
                for mut lb in sub_blueprints {
                    if let Some(first_path) = blueprint_sources.get(&lb.blueprint.id) {
                        let existing = blueprints
                            .iter()
                            .find(|b| b.blueprint.id == lb.blueprint.id)
                            .unwrap();
                        if existing.blueprint.name != lb.blueprint.name {
                            return Err(RepositoryError::PackageRefConflict {
                                path: rel_path.to_string(),
                                kind: "blueprint".to_string(),
                                id: lb.blueprint.id.clone(),
                                first_path: first_path.clone(),
                                second_path: sub_dir.clone(),
                            });
                        }
                    } else {
                        lb.source_package = Some(rel_path.to_string());
                        blueprint_sources.insert(lb.blueprint.id.clone(), sub_dir.clone());
                        blueprints.push(lb);
                    }
                }
                for mut lp in sub_protocols {
                    if let Some(first_path) = protocol_sources.get(&lp.protocol.id) {
                        let existing = protocols
                            .iter()
                            .find(|p| p.protocol.id == lp.protocol.id)
                            .unwrap();
                        if existing.protocol.name != lp.protocol.name {
                            return Err(RepositoryError::PackageRefConflict {
                                path: rel_path.to_string(),
                                kind: "protocol".to_string(),
                                id: lp.protocol.id.clone(),
                                first_path: first_path.clone(),
                                second_path: sub_dir.clone(),
                            });
                        }
                    } else {
                        lp.source_package = Some(rel_path.to_string());
                        protocol_sources.insert(lp.protocol.id.clone(), sub_dir.clone());
                        protocols.push(lp);
                    }
                }
                for lc in sub_lifecycles {
                    // First occurrence wins (same policy as other definition kinds).
                    if !lifecycles.iter().any(|existing| existing.id == lc.id) {
                        lifecycles.push(lc);
                    }
                }
                for vocab in sub_vocabularies {
                    // Keyed by (id, version) like types: several versions of one
                    // vocabulary lineage coexist (srs-rust#1550).
                    let key = (vocab.id.clone(), vocab.version);
                    if let Some(first_path) = vocab_sources.get(&key) {
                        let existing = vocabularies
                            .iter()
                            .find(|v| v.id == vocab.id && v.version == vocab.version)
                            .unwrap();
                        if existing.namespace != vocab.namespace || existing.name != vocab.name {
                            return Err(RepositoryError::PackageRefConflict {
                                path: rel_path.to_string(),
                                kind: "vocabulary".to_string(),
                                id: vocab.id.clone(),
                                first_path: first_path.clone(),
                                second_path: sub_dir.clone(),
                            });
                        }
                    } else {
                        vocab_sources.insert(key, sub_dir.clone());
                        vocabularies.push(vocab);
                    }
                }
            }
        }

        // `rt_by_type` is a HashMap, whose iteration order is randomized per
        // process. Sort by (key, id) so the resulting Vec — and anything derived
        // from it, e.g. the regenerated package.json `relationTypes` index in
        // `repo copy` — is deterministic across runs.
        let mut relation_type_definitions: Vec<RelationTypeDefinition> =
            rt_by_type.into_values().map(|(def, _)| def).collect();
        relation_type_definitions.sort_by(|a, b| a.key.cmp(&b.key).then(a.id.cmp(&b.id)));

        crate::core_package::merge_core_into_package(
            &mut fields,
            &mut record_types,
            &mut relation_type_definitions,
        )?;

        Ok(Package {
            id: metadata.id,
            namespace: metadata.namespace,
            name: metadata.name,
            version: metadata.version,
            fields,
            record_types,
            relation_type_definitions,
            views,
            compositions,
            themes,
            blueprints,
            protocols,
            root: self.repo_root.clone(),
            package_dependencies: metadata.package_dependencies.clone(),
            vocabularies,
            lifecycles,
        })
    }

    // --- Package JSON ---

    fn load_package_json(&self) -> Result<serde_json::Value, RepositoryError> {
        self.read_json("package/package.json")
    }

    fn save_package_json(&self, value: &serde_json::Value) -> Result<(), RepositoryError> {
        self.write_json("package/package.json", value)
    }

    // --- Fields ---

    // --- Types ---

    // --- Instances ---

    fn load_instance_json(
        &self,
        relative_path: &str,
    ) -> Result<serde_json::Value, RepositoryError> {
        self.read_json(relative_path)
    }

    fn read_candidate_source(
        &self,
        relative_path: &str,
    ) -> Result<CandidateSource, RepositoryError> {
        Ok(CandidateSource::Text {
            text: self.vfs.read_to_string(relative_path)?,
            display_path: self.abs(relative_path),
        })
    }

    fn candidate_stamp(&self, relative_path: &str) -> Option<crate::vfs::FileStamp> {
        self.vfs.stamp(relative_path)
    }

    fn catalog_cache_read(&self) -> Option<Vec<u8>> {
        self.vfs.cache_read(crate::catalog_cache::CACHE_FILE)
    }

    fn catalog_cache_write(&self, bytes: &[u8]) {
        self.vfs
            .cache_write(crate::catalog_cache::CACHE_FILE, bytes)
    }

    fn save_instance_json(
        &self,
        relative_path: &str,
        value: &serde_json::Value,
    ) -> Result<(), RepositoryError> {
        self.write_json(relative_path, value)
    }

    fn delete_instance_file(&self, relative_path: &str) -> Result<(), RepositoryError> {
        self.delete_file(relative_path)
    }

    fn ensure_instance_dir(&self, relative_dir: &str) -> Result<(), RepositoryError> {
        self.ensure_dir(relative_dir)
    }

    fn list_instance_files(&self, relative_dir: &str) -> Result<Vec<String>, RepositoryError> {
        let mut paths = Vec::new();
        for entry in self.vfs.list_dir(relative_dir)? {
            if !entry.is_dir && entry.name.ends_with(".json") {
                paths.push(vfs_join(relative_dir, &entry.name));
            }
        }
        Ok(paths)
    }

    fn record_tier_dir(&self, tier: RecordTier) -> &'static str {
        tier.dir()
    }

    // --- Catalog (RFC-038; one walker over the Vfs seam: DiskVfs and MemVfs) ---

    fn catalog(&self) -> Result<Rc<crate::catalog::RepositoryCatalog>, RepositoryError> {
        // srs-rust#1108: memoized per FileStore instance. Every mutation path
        // (vfs_write/vfs_remove/vfs_create_dir_all above) clears this before
        // the next read, so a hit here is always current. The memo is handed
        // out as the shared Rc: a per-id lookup (`load_record_by_id` per
        // listed record) cloning the whole catalog made listings O(n^2).
        self.sync_cache_epoch();
        if let Some(cached) = self.catalog_cache.borrow().as_ref() {
            return Ok(cached.clone());
        }
        let built = Rc::new(crate::catalog::check_fatal(self.assemble_catalog()?)?);
        *self.catalog_cache.borrow_mut() = Some(built.clone());
        Ok(built)
    }

    fn discovery_index_cache(&self) -> Option<&DiscoveryIndexCache> {
        self.sync_cache_epoch();
        Some(&self.discovery_index_cache)
    }

    fn read_memo(&self) -> Option<&ReadMemoCell> {
        self.sync_cache_epoch();
        Some(&self.read_memo)
    }

    fn catalog_unchecked(&self) -> Result<Rc<crate::catalog::RepositoryCatalog>, RepositoryError> {
        // Separate memo from `catalog()` — build() and build_checked() return
        // different snapshots; never let one serve the other's cache.
        self.sync_cache_epoch();
        if let Some(cached) = self.catalog_unchecked_cache.borrow().as_ref() {
            return Ok(cached.clone());
        }
        let built = Rc::new(self.assemble_catalog()?);
        *self.catalog_unchecked_cache.borrow_mut() = Some(built.clone());
        Ok(built)
    }

    fn catalog_validity_token(&self) -> Result<String, RepositoryError> {
        // Semantics unchanged (still a full `build()` under the hood) but
        // now routes through the memoized `catalog_unchecked()` so it
        // benefits from the same cache rather than doubling the work. Not
        // itself the cache's invalidation signal — the Vfs mutator wrappers
        // are (see `after_mutation`).
        Ok(self.catalog_unchecked()?.validity_token())
    }

    // --- Relations ---

    fn load_relations_json(
        &self,
        relative_path: &str,
    ) -> Result<serde_json::Value, RepositoryError> {
        self.read_json(relative_path)
    }

    fn save_relations_json(
        &self,
        relative_path: &str,
        value: &serde_json::Value,
    ) -> Result<(), RepositoryError> {
        self.write_json(relative_path, value)
    }

    fn ensure_relations_dir(&self, relative_dir: &str) -> Result<(), RepositoryError> {
        self.ensure_dir(relative_dir)
    }

    fn delete_relations_json(&self, relative_path: &str) -> Result<(), RepositoryError> {
        match self.delete_file(relative_path) {
            Err(e) if e.is_not_found() => Ok(()),
            other => other,
        }
    }

    // --- Containers: catalog-backed trait defaults apply ---

    #[allow(deprecated)]
    fn load_container_json(
        &self,
        relative_path: &str,
    ) -> Result<serde_json::Value, RepositoryError> {
        self.read_json(relative_path)
    }

    #[allow(deprecated)]
    fn save_container_json(
        &self,
        relative_path: &str,
        value: &serde_json::Value,
    ) -> Result<(), RepositoryError> {
        self.write_json(relative_path, value)
    }

    #[allow(deprecated)]
    fn delete_container_file(&self, relative_path: &str) -> Result<(), RepositoryError> {
        self.delete_file(relative_path)
    }

    #[allow(deprecated)]
    fn ensure_containers_dir(&self) -> Result<(), RepositoryError> {
        self.ensure_dir("containers")
    }

    // --- Package boundaries ---

    fn list_package_boundaries(&self) -> Result<Vec<PackageBoundary>, RepositoryError> {
        let mut result = Vec::new();

        // Primary package
        let primary_json = self.read_json("package/package.json")?;
        let primary = PackageBoundary::from_pkg_json(&primary_json, None);
        let primary_id = primary.id.clone();
        result.push(primary);

        // Sub-packages from manifest packageRefs (packageRefs wins over the
        // singular packageRef entirely; a singular-only manifest resolves to
        // that one ref — srs-rust#1225, see `manifest::resolve_package_refs`).
        // Deduped by resolved package id, matching `installed_set`: a ref
        // that resolves back to the primary (e.g. `{mode: local, path:
        // "package"}`) does not count twice.
        let manifest = self.load_manifest()?;
        for pkg_ref in crate::manifest::resolve_package_refs(&manifest) {
            if pkg_ref.get("mode").and_then(|m| m.as_str()) != Some("local") {
                continue;
            }
            if let Some(path) = pkg_ref.get("path").and_then(|p| p.as_str()) {
                let pkg_json_rel = vfs_join(path, "package.json");
                if let Ok(pkg_json) = self.read_json(&pkg_json_rel) {
                    let boundary =
                        PackageBoundary::from_pkg_json(&pkg_json, Some(path.to_string()));
                    if boundary.id == primary_id {
                        continue;
                    }
                    result.push(boundary);
                }
            }
        }
        Ok(result)
    }

    fn load_package_boundary(
        &self,
        selector: &PackageSelector,
    ) -> Result<PackageBoundary, RepositoryError> {
        let pkg_json_rel = match selector {
            None => "package/package.json".to_string(),
            Some(path) => vfs_join(path, "package.json"),
        };
        let pkg_json =
            self.read_json(&pkg_json_rel)
                .map_err(|_| RepositoryError::PackageNotFound {
                    selector: selector.clone(),
                })?;
        Ok(PackageBoundary::from_pkg_json(&pkg_json, selector.clone()))
    }

    fn save_package_boundary_metadata(
        &self,
        boundary: &PackageBoundary,
    ) -> Result<(), RepositoryError> {
        let pkg_json_rel = match &boundary.selector {
            None => "package/package.json".to_string(),
            Some(path) => vfs_join(path, "package.json"),
        };
        // Load existing or create a skeleton. The skeleton must satisfy every
        // required property of package-manifest.json (srs-rust#933: a boundary
        // package.json missing `$schema`/`title`/`description`/`status`/
        // `createdAt` failed its own schema, cascading to a fatal catalog-load
        // error for every installed sub-package) — mirrors the primary
        // package's skeleton (`initialize_repository`, above) so there is one
        // conformant shape for both the primary and sub-package writers.
        let mut pkg_json = if self.vfs.is_file(&pkg_json_rel) {
            self.read_json(&pkg_json_rel)?
        } else {
            serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "title": boundary.name,
                "description": "",
                "status": "active",
                "createdAt": chrono::Utc::now().to_rfc3339(),
                "fields": [],
                "types": [],
                "relationTypes": [],
                "views": [],
                "compositions": [],
                "blueprints": []
            })
        };
        if let Some(obj) = pkg_json.as_object_mut() {
            obj.insert("id".to_string(), serde_json::json!(boundary.id));
            obj.insert(
                "namespace".to_string(),
                serde_json::json!(boundary.namespace),
            );
            obj.insert("name".to_string(), serde_json::json!(boundary.name));
            obj.insert("version".to_string(), serde_json::json!(boundary.version));
            if let Some(deps) = &boundary.package_dependencies {
                obj.insert("packageDependencies".to_string(), serde_json::json!(deps));
            }
        }
        self.write_json(&pkg_json_rel, &pkg_json)
    }

    fn register_package_boundary(&self, selector: &PackageSelector) -> Result<(), RepositoryError> {
        let path = match selector {
            None => return Ok(()), // primary — no-op
            Some(p) => p,
        };
        let mut manifest = self.load_manifest()?;
        let mut refs: Vec<serde_json::Value> = manifest
            .extra
            .get("packageRefs")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let already = refs
            .iter()
            .any(|r| r.get("path").and_then(|p| p.as_str()) == Some(path));
        if !already {
            refs.push(serde_json::json!({"mode": "local", "path": path}));
            refs.sort_by(|a, b| {
                a.get("path")
                    .and_then(|p| p.as_str())
                    .cmp(&b.get("path").and_then(|p| p.as_str()))
            });
            manifest
                .extra
                .insert("packageRefs".to_string(), serde_json::Value::Array(refs));
            self.save_manifest(&manifest)?;
        }
        Ok(())
    }

    fn add_definition_to_boundary(
        &self,
        selector: &PackageSelector,
        kind: DefinitionKind,
        path: &str,
    ) -> Result<(), RepositoryError> {
        let pkg_json_rel = match selector {
            None => "package/package.json".to_string(),
            Some(p) => vfs_join(p, "package.json"),
        };
        let mut pkg_json = self.read_json(&pkg_json_rel)?;
        let key = definition_kind_key(kind);
        // Insert an empty array if the key is absent (e.g. pre-RFC-006 package.json files).
        if pkg_json[key].is_null() {
            pkg_json[key] = serde_json::json!([]);
        }
        let arr = pkg_json[key]
            .as_array_mut()
            .ok_or_else(|| RepositoryError::PackageLoad {
                path: self.abs(&pkg_json_rel),
                source: serde_json::Error::custom(format!("{key} is not an array")),
            })?;
        if !arr.iter().any(|e| e.as_str() == Some(path)) {
            arr.push(serde_json::json!(path));
        }
        self.write_json(&pkg_json_rel, &pkg_json)
    }

    fn remove_definition_from_boundary(
        &self,
        selector: &PackageSelector,
        kind: DefinitionKind,
        path: &str,
    ) -> Result<(), RepositoryError> {
        let pkg_json_rel = match selector {
            None => "package/package.json".to_string(),
            Some(p) => vfs_join(p, "package.json"),
        };
        let mut pkg_json = self.read_json(&pkg_json_rel)?;
        let key = definition_kind_key(kind);
        if let Some(arr) = pkg_json[key].as_array_mut() {
            arr.retain(|e| e.as_str() != Some(path));
        }
        self.write_json(&pkg_json_rel, &pkg_json)
    }

    fn resolve_definition_owner(
        &self,
        id: &str,
        kind: DefinitionKind,
    ) -> Result<PackageSelector, RepositoryError> {
        let boundaries = self.list_package_boundaries()?;
        let key = definition_kind_key(kind);
        for boundary in &boundaries {
            let boundary_prefix = match &boundary.selector {
                None => "package".to_string(),
                Some(p) => p.clone(),
            };
            let pkg_json_rel = vfs_join(&boundary_prefix, "package.json");
            if let Ok(pkg_json) = self.read_json(&pkg_json_rel) {
                if let Some(paths) = pkg_json[key].as_array() {
                    for entry in paths {
                        if let Some(rel) = entry.as_str() {
                            let full = vfs_join(&boundary_prefix, rel);
                            if let Ok(def_json) = self.read_json(&full) {
                                if def_json["id"].as_str() == Some(id) {
                                    return Ok(boundary.selector.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
        Err(RepositoryError::DefinitionNotFound { id: id.to_string() })
    }

    // --- Generic file access ---

    fn list_files_recursive(&self, relative_dir: &str) -> Vec<String> {
        self.vfs.list_recursive(relative_dir)
    }

    fn load_text_file(&self, relative_path: &str) -> Result<String, RepositoryError> {
        self.vfs.read_to_string(relative_path)
    }

    fn save_text_file(&self, relative_path: &str, content: &str) -> Result<(), RepositoryError> {
        if let Some((parent, _)) = relative_path.rsplit_once('/') {
            self.vfs_create_dir_all(parent)?;
        }
        self.vfs_write(relative_path, content.as_bytes())
    }

    fn load_binary_file(&self, relative_path: &str) -> Result<Vec<u8>, RepositoryError> {
        self.vfs.read_bytes(relative_path)
    }

    fn file_byte_len(&self, relative_path: &str) -> Result<u64, RepositoryError> {
        self.vfs.byte_len(relative_path)
    }

    fn save_binary_file(&self, relative_path: &str, content: &[u8]) -> Result<(), RepositoryError> {
        if let Some((parent, _)) = relative_path.rsplit_once('/') {
            self.vfs_create_dir_all(parent)?;
        }
        self.vfs_write(relative_path, content)
    }

    fn delete_source_file(&self, relative_path: &str) -> Result<(), RepositoryError> {
        self.vfs_remove(relative_path)
    }

    // --- Sub-package path validation ---

    fn as_tree_snapshot(&self) -> Option<std::collections::BTreeMap<String, Vec<u8>>> {
        self.vfs.as_mem_snapshot()
    }

    fn is_file_tree_store(&self) -> bool {
        true
    }

    fn path_has_symlink(&self, relative_path: &str) -> bool {
        self.vfs.has_symlink_component(relative_path)
    }

    fn validate_package_ref_path(&self, relative_path: &str) -> Result<(), RepositoryError> {
        match self.vfs.check_dir_within_root(relative_path)? {
            DirCheck::Missing => Err(RepositoryError::PackageRefMissing {
                path: relative_path.to_string(),
            }),
            DirCheck::OutsideRoot => Err(RepositoryError::PackageRefOutsideRepo {
                path: relative_path.to_string(),
            }),
            DirCheck::Ok => {
                if !self.vfs.is_file(&vfs_join(relative_path, "package.json")) {
                    return Err(RepositoryError::PackageRefMissing {
                        path: relative_path.to_string(),
                    });
                }
                Ok(())
            }
        }
    }
}

/// Map a `DefinitionKind` to the JSON array key in `package.json`.
pub(crate) fn definition_kind_key(kind: DefinitionKind) -> &'static str {
    match kind {
        DefinitionKind::Field => "fields",
        DefinitionKind::Type => "types",
        DefinitionKind::View => "views",
        DefinitionKind::Composition => "compositions",
        DefinitionKind::RelationType => "relationTypes",
        DefinitionKind::Blueprint => "blueprints",
        DefinitionKind::Protocol => "protocols",
        DefinitionKind::Vocabulary => "vocabularies",
        DefinitionKind::Lifecycle => "lifecycles",
        DefinitionKind::Theme => "themes",
    }
}

// ---------------------------------------------------------------------------
// Instance persistence helpers (ADR-042, catalog-backed per RFC-038) — shared
// by the typed store default methods.
// ---------------------------------------------------------------------------

/// One catalog snapshot ([R24] applied), returning the instance's locator or
/// `InstanceNotFound`.
fn catalog_require_instance_locator<S: RepositoryStore + ?Sized>(
    store: &S,
    instance_id: &str,
) -> Result<String, RepositoryError> {
    let cat = store.catalog()?;
    cat.instances
        .iter()
        .find(|e| e.id == instance_id)
        .and_then(|e| e.locator.clone())
        .ok_or_else(|| RepositoryError::InstanceNotFound {
            id: instance_id.to_string(),
        })
}

/// Derive an [`InstanceRef`] from a catalog entry by reading `title`/`tags`
/// out of the entity body at its locator (RFC-038: no index columns).
pub(crate) fn catalog_instance_ref<S: RepositoryStore + ?Sized>(
    store: &S,
    entry: &crate::catalog::CatalogEntry,
) -> Result<InstanceRef, RepositoryError> {
    let body = store.load_instance_json(entry.locator.as_deref().unwrap_or_default())?;
    Ok(instance_ref_from_body(
        entry.id.clone(),
        entry.tier.unwrap_or(2),
        &body,
    ))
}

/// `title`/`tags` projection from an entity body (notes carry `title`; records
/// do not — their labels come from identity fields, not from here).
pub(crate) fn instance_ref_from_body(
    instance_id: String,
    tier: u8,
    body: &serde_json::Value,
) -> InstanceRef {
    InstanceRef {
        instance_id,
        tier,
        title: body
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        tags: body
            .get("tags")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The two-branch save shared by the `save_record`/`save_note` defaults:
/// existing id ⇒ overwrite at the existing catalog locator (path preserved, no
/// rename); new id ⇒ collision-safe filename under `tier_dir`. Only the entity
/// file is written — never `manifest.json` ([R22]).
fn catalog_save_instance<S: RepositoryStore + ?Sized>(
    store: &S,
    instance_id: &str,
    value: &serde_json::Value,
    tier_dir: &str,
    slug_source: &str,
) -> Result<(), RepositoryError> {
    require_canonical_instance_id(instance_id)?;
    let cat = store.catalog()?;
    let existing = cat
        .instances
        .iter()
        .find(|e| e.id == instance_id)
        .and_then(|e| e.locator.clone());
    match existing {
        Some(path) => {
            store.ensure_instance_dir(tier_dir)?;
            store.save_instance_json(&path, value)
        }
        None => save_new_instance(store, instance_id, value, tier_dir, slug_source),
    }
}

/// Write an instance whose id the repository does not hold, under a collision-safe name.
pub(crate) fn save_new_instance<S: RepositoryStore + ?Sized>(
    store: &S,
    instance_id: &str,
    value: &serde_json::Value,
    tier_dir: &str,
    slug_source: &str,
) -> Result<(), RepositoryError> {
    require_canonical_instance_id(instance_id)?;
    let candidate = instance_filename(tier_dir, slug_source, instance_id);
    // Collision safety (ADR-040): if a different file already occupies
    // the slug-{id8} name, fall back to the full-UUID form.
    let path = if matches!(store.load_instance_json(&candidate), Err(ref e) if e.is_not_found()) {
        candidate
    } else {
        format!("{tier_dir}/{instance_id}.json")
    };
    store.ensure_instance_dir(tier_dir)?;
    store.save_instance_json(&path, value)
}

// --- Field definition persistence (srs-rust#728, ADR-041 G3-G5) ---
//
// The shared file-tree adapter behind the typed `save_field` / `load_field_by_id` /
// `delete_field` defaults. Paths are built here and never leave the store.

struct FoundFieldFile {
    full_path: String,
    rel_path: String,
    owner: PackageSelector,
    value: serde_json::Value,
}

/// Find the file holding a field by id (and version), walking the owning boundary's
/// field index. Reads raw JSON so a malformed sibling never blocks the lookup.
fn find_field_file<S: RepositoryStore + ?Sized>(
    store: &S,
    id: &str,
    version: Option<u32>,
) -> Result<Option<FoundFieldFile>, RepositoryError> {
    let owner = match store.resolve_definition_owner(id, DefinitionKind::Field) {
        Ok(sel) => sel,
        Err(RepositoryError::DefinitionNotFound { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let boundary = store.load_package_boundary(&owner)?;
    let prefix = owner.as_deref().unwrap_or("package").to_string();
    for rel_path in &boundary.field_paths {
        let full_path = format!("{prefix}/{rel_path}");
        if let Ok(value) = store.load_instance_json(&full_path) {
            if value["id"].as_str() == Some(id)
                && version.is_none_or(|v| value["version"].as_u64() == Some(u64::from(v)))
            {
                return Ok(Some(FoundFieldFile {
                    full_path,
                    rel_path: rel_path.clone(),
                    owner,
                    value,
                }));
            }
        }
    }
    Ok(None)
}

struct FoundTypeFile {
    full_path: String,
    rel_path: String,
    owner: PackageSelector,
    value: serde_json::Value,
}

/// Find the file holding a type by id (and version), walking the owning boundary's
/// type index. Reads raw JSON so a malformed sibling never blocks the lookup.
fn find_type_file<S: RepositoryStore + ?Sized>(
    store: &S,
    id: &str,
    version: Option<u32>,
) -> Result<Option<FoundTypeFile>, RepositoryError> {
    let owner = match store.resolve_definition_owner(id, DefinitionKind::Type) {
        Ok(sel) => sel,
        Err(RepositoryError::DefinitionNotFound { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let boundary = store.load_package_boundary(&owner)?;
    let prefix = owner.as_deref().unwrap_or("package").to_string();
    for rel_path in &boundary.type_paths {
        let full_path = format!("{prefix}/{rel_path}");
        if let Ok(value) = store.load_instance_json(&full_path) {
            if value["id"].as_str() == Some(id)
                && version.is_none_or(|v| value["version"].as_u64() == Some(u64::from(v)))
            {
                return Ok(Some(FoundTypeFile {
                    full_path,
                    rel_path: rel_path.clone(),
                    owner,
                    value,
                }));
            }
        }
    }
    Ok(None)
}

fn save_type_impl<S: RepositoryStore + ?Sized>(
    store: &S,
    boundary: &PackageSelector,
    record_type: &RecordType,
) -> Result<(), RepositoryError> {
    let meta = store.load_package_boundary(boundary)?;
    let prefix = boundary.as_deref().unwrap_or("package");
    let existing = meta.type_paths.iter().find(|rel| {
        store
            .load_instance_json(&format!("{prefix}/{rel}"))
            .is_ok_and(|v| {
                v["id"].as_str() == Some(record_type.id.as_str())
                    && v["version"].as_u64() == Some(u64::from(record_type.version))
            })
    });
    let mut value = serde_json::to_value(record_type).map_err(|e| RepositoryError::Serialize {
        path: PathBuf::from(prefix),
        source: e,
    })?;
    inject_definition_schema(&mut value, srs_schema::TYPE_SCHEMA_ID);
    if let Some(rel) = existing {
        return store.save_instance_json(&format!("{prefix}/{rel}"), &value);
    }
    let rel = crate::package_service::new_definition_rel_path(
        store,
        prefix,
        DefinitionKind::Type,
        &record_type.name,
        &record_type.id,
        u64::from(record_type.version),
    );
    store.ensure_instance_dir(&format!("{prefix}/types"))?;
    store.save_instance_json(&format!("{prefix}/{rel}"), &value)?;
    store.add_definition_to_boundary(boundary, DefinitionKind::Type, &rel)
}

fn save_field_impl<S: RepositoryStore + ?Sized>(
    store: &S,
    boundary: &PackageSelector,
    field: &Field,
) -> Result<(), RepositoryError> {
    let meta = store.load_package_boundary(boundary)?;
    let prefix = boundary.as_deref().unwrap_or("package");
    let existing = meta.field_paths.iter().find(|rel| {
        store
            .load_instance_json(&format!("{prefix}/{rel}"))
            .is_ok_and(|v| {
                v["id"].as_str() == Some(field.id.as_str())
                    && v["version"].as_u64() == Some(u64::from(field.version))
            })
    });
    let value = serde_json::to_value(field).map_err(|e| RepositoryError::Serialize {
        path: PathBuf::from(prefix),
        source: e,
    })?;
    if let Some(rel) = existing {
        return store.save_instance_json(&format!("{prefix}/{rel}"), &value);
    }
    let rel = crate::package_service::new_definition_rel_path(
        store,
        prefix,
        DefinitionKind::Field,
        &field.name,
        &field.id,
        u64::from(field.version),
    );
    store.ensure_instance_dir(&format!("{prefix}/fields"))?;
    store.save_instance_json(&format!("{prefix}/{rel}"), &value)?;
    store.add_definition_to_boundary(boundary, DefinitionKind::Field, &rel)
}

// ── View / Composition definition files (ADR-041 G3-G5, srs-rust#730) ──────────
// The shared file-tree adapter behind the typed `save_view` / `load_view_by_id` /
// `delete_view` (and Composition) defaults. Paths are built here and never leave
// the store.

struct FoundDefinitionFile {
    full_path: String,
    rel_path: String,
    owner: PackageSelector,
}

/// The `package.json` array that indexes a definition kind's files.
fn definition_array_key(kind: DefinitionKind) -> &'static str {
    definition_kind_key(kind)
}

/// Locate a View/Composition file by logical id (and version when given) in the
/// boundary that owns it, via that boundary's own `package.json` index.
fn find_definition_file<S: RepositoryStore + ?Sized>(
    store: &S,
    id: &str,
    kind: DefinitionKind,
    version: Option<u32>,
) -> Result<Option<FoundDefinitionFile>, RepositoryError> {
    let owner = match store.resolve_definition_owner(id, kind) {
        Ok(sel) => sel,
        Err(RepositoryError::DefinitionNotFound { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    scan_definition_index(store, owner, id, kind, version)
}

/// Scan one boundary's own `package.json` index for a View/Composition file by id
/// (and version when given). No catalog is consulted, so it also serves a
/// repository that has not been migrated yet.
fn scan_definition_index<S: RepositoryStore + ?Sized>(
    store: &S,
    owner: PackageSelector,
    id: &str,
    kind: DefinitionKind,
    version: Option<u32>,
) -> Result<Option<FoundDefinitionFile>, RepositoryError> {
    let prefix = owner.as_deref().unwrap_or("package").to_string();
    let pkg_json = store.load_instance_json(&format!("{prefix}/package.json"))?;
    let entries = pkg_json[definition_array_key(kind)]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for entry in &entries {
        let Some(rel) = entry.as_str() else { continue };
        let full_path = format!("{prefix}/{rel}");
        if let Ok(value) = store.load_instance_json(&full_path) {
            if value["id"].as_str() == Some(id)
                && version.is_none_or(|v| value["version"].as_u64() == Some(u64::from(v)))
            {
                return Ok(Some(FoundDefinitionFile {
                    full_path,
                    rel_path: rel.to_string(),
                    owner,
                }));
            }
        }
    }
    Ok(None)
}

/// Serialize a definition and stamp its `$schema`, as every definition write does.
fn definition_value<'a, T: serde::Serialize>(
    def: &T,
    boundary: &PackageSelector,
    schema_id: impl Into<Option<&'a str>>,
) -> Result<serde_json::Value, RepositoryError> {
    let mut value = serde_json::to_value(def).map_err(|e| RepositoryError::Serialize {
        path: PathBuf::from(boundary.as_deref().unwrap_or("package")),
        source: e,
    })?;
    if let Some(schema_id) = schema_id.into() {
        inject_definition_schema(&mut value, schema_id);
    }
    Ok(value)
}

fn save_definition_impl<S: RepositoryStore + ?Sized>(
    store: &S,
    boundary: &PackageSelector,
    kind: DefinitionKind,
    (id, name, version): (&str, &str, u32),
    value: &serde_json::Value,
) -> Result<(), RepositoryError> {
    store.load_package_boundary(boundary)?;
    let prefix = boundary.as_deref().unwrap_or("package");
    // Same id and version already in this boundary: rewrite in place.
    if let Some(found) = scan_definition_index(store, boundary.clone(), id, kind, Some(version))? {
        return store.save_instance_json(&found.full_path, value);
    }
    let rel = crate::package_service::new_definition_rel_path(
        store,
        prefix,
        kind,
        name,
        id,
        u64::from(version),
    );
    // The directory is the first segment of the ADR-050 relative path.
    let dir = rel.split('/').next().unwrap_or_default();
    store.ensure_instance_dir(&format!("{prefix}/{dir}"))?;
    store.save_instance_json(&format!("{prefix}/{rel}"), value)?;
    store.add_definition_to_boundary(boundary, kind, &rel)
}

fn load_definition_impl<S: RepositoryStore + ?Sized, T: serde::de::DeserializeOwned>(
    store: &S,
    id: &str,
    kind: DefinitionKind,
) -> Result<Option<(T, PackageSelector)>, RepositoryError> {
    let Some(found) = find_definition_file(store, id, kind, None)? else {
        return Ok(None);
    };
    let value = store.load_instance_json(&found.full_path)?;
    let def: T = serde_json::from_value(value).map_err(|e| RepositoryError::Serialize {
        path: PathBuf::from(&found.full_path),
        source: e,
    })?;
    Ok(Some((def, found.owner)))
}

/// Rewrite an existing definition in place (full replace), found by id (and
/// version when given) in whichever boundary owns it. `not_found` builds the
/// kind's own error when no boundary holds it.
fn update_definition_impl<S: RepositoryStore + ?Sized, T: serde::Serialize>(
    store: &S,
    kind: DefinitionKind,
    (id, version): (&str, Option<u32>),
    def: &T,
    schema_id: Option<&str>,
    not_found: impl FnOnce() -> RepositoryError,
) -> Result<(), RepositoryError> {
    let found = find_definition_file(store, id, kind, version)?.ok_or_else(not_found)?;
    let value = definition_value(def, &found.owner, schema_id)?;
    store.save_instance_json(&found.full_path, &value)
}

/// Delete a definition by id (and version when given) and drop it from its
/// boundary's index. The file removal is best-effort: the file may already be gone.
fn delete_definition_impl<S: RepositoryStore + ?Sized>(
    store: &S,
    kind: DefinitionKind,
    id: &str,
    version: Option<u32>,
    not_found: impl FnOnce() -> RepositoryError,
) -> Result<(), RepositoryError> {
    let found = find_definition_file(store, id, kind, version)?.ok_or_else(not_found)?;
    let _ = store.delete_instance_file(&found.full_path);
    store.remove_definition_from_boundary(&found.owner, kind, &found.rel_path)
}

/// One catalog snapshot ([R24] applied), returning a container's locator.
fn catalog_file_container_locator<S: RepositoryStore + ?Sized>(
    store: &S,
    container_id: &str,
) -> Result<Option<String>, RepositoryError> {
    Ok(file_container_locator_in(&*store.catalog()?, container_id))
}

/// [`catalog_file_container_locator`] over the **unchecked** builder: a fatal
/// [R24] diagnostic elsewhere in the repository does not stop the lookup. Backs
/// the repair seam (ADR-045) and nothing else.
fn unchecked_file_container_locator<S: RepositoryStore + ?Sized>(
    store: &S,
    container_id: &str,
) -> Result<Option<String>, RepositoryError> {
    Ok(file_container_locator_in(
        &*store.catalog_unchecked()?,
        container_id,
    ))
}

fn file_container_locator_in(
    cat: &crate::catalog::RepositoryCatalog,
    container_id: &str,
) -> Option<String> {
    cat.containers
        .iter()
        .find(|e| e.id == container_id)
        .and_then(|e| e.locator.clone())
}

/// Persist the root container (RFC-052 Change A): overwrite it at its
/// catalog locator when it exists, otherwise write it at
/// `containers/<containerId>.json`, the root's fixed file name. Writes the
/// container only; the caller points `manifest.rootContainerId` at it
/// afterwards (the catalog refuses a pointer to a container that does not
/// exist yet, [R1]). Resolves through the unchecked catalog so it also serves
/// the repair seam (ADR-045).
pub fn save_root_container<S: RepositoryStore + ?Sized>(
    store: &S,
    container: &srs_core::types::container::Container,
) -> Result<(), RepositoryError> {
    let locator = unchecked_file_container_locator(store, &container.container_id)?;
    let directory = match &locator {
        Some(path) => crate::container_store::is_head(path),
        None => writes_container_directories(store)?,
    };
    if directory {
        let keying = crate::container_store::Keying::Op { moved: None };
        return crate::container_store::save(store, container, keying).map(|_| ());
    }
    let val = serde_json::to_value(container).map_err(|source| RepositoryError::Serialize {
        path: PathBuf::from("containers"),
        source,
    })?;
    if let Some(path) = locator {
        return store.save_instance_json(&path, &val);
    }
    store.ensure_instance_dir("containers")?;
    store.save_instance_json(&root_container_path(&container.container_id), &val)
}

/// The file a root container is written at when it has none yet:
/// `containers/<containerId>.json` (RFC-052 Change A, [R7]).
pub fn root_container_path(container_id: &str) -> String {
    format!("containers/{container_id}.json")
}

/// RFC-051: the head path of the container an entry file belongs to (`None` for any other
/// path), so a change log records an entry write as a change to its container.
fn entry_head(rel: &str) -> Option<String> {
    match crate::container_store::place(rel) {
        Some(crate::container_store::Place::Entry { dir, .. }) => {
            Some(crate::container_store::head_path(dir))
        }
        _ => None,
    }
}

/// The body shared by `load_container` and `load_container_unchecked` — the two
/// differ only in which catalog builder resolved `locator`.
fn load_container_at<S: RepositoryStore + ?Sized>(
    store: &S,
    container_id: &str,
    locator: Option<String>,
) -> Result<srs_core::types::container::Container, RepositoryError> {
    let Some(path) = locator else {
        return Err(RepositoryError::ContainerNotFound {
            container_id: container_id.to_string(),
        });
    };
    // RFC-051: a stored head is decoded with its entries; a flat file is read as it is.
    crate::container_store::load(store, &path)
}

/// RFC-051 [R1]: at `dataModelRevision` 11 a new container is written as a directory.
pub(crate) fn writes_container_directories<S: RepositoryStore + ?Sized>(
    store: &S,
) -> Result<bool, RepositoryError> {
    let revision = match store.load_manifest() {
        Ok(m) => m
            .extra
            .get(crate::field_type_migration_service::DATA_MODEL_REVISION_KEY)
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        Err(RepositoryError::ContainerMigrationNeeded { declared, .. }) => declared,
        Err(e) => return Err(e),
    };
    Ok(revision >= crate::field_type_migration_service::RFC051_CONTAINER_ENTRIES_REVISION)
}

/// The body shared by `save_container` and `save_container_unchecked`. A stored directory
/// (an existing head, or a new container at revision 11) is written through
/// [`crate::container_store::save`] with `keying`; a flat file is overwritten whole.
fn save_container_at<S: RepositoryStore + ?Sized>(
    store: &S,
    container: &srs_core::types::container::Container,
    locator: Option<String>,
    keying: crate::container_store::Keying<'_>,
) -> Result<(), RepositoryError> {
    let directory = match &locator {
        Some(path) => crate::container_store::is_head(path),
        None => writes_container_directories(store)?,
    };
    if directory {
        return crate::container_store::save(store, container, keying).map(|_| ());
    }
    let id = &container.container_id;
    let val = serde_json::to_value(container).map_err(|source| RepositoryError::Serialize {
        path: PathBuf::from("containers"),
        source,
    })?;
    if let Some(path) = locator {
        // Existing file-backed container — overwrite in place.
        return store.save_instance_json(&path, &val);
    }
    // New container — collision-safe `containers/` filename, no index write.
    let slug = container
        .title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>();
    let prefix = &id[..id.len().min(8)];
    let mut filename = format!("containers/{slug}-{prefix}.json");
    if !matches!(store.load_instance_json(&filename), Err(ref e) if e.is_not_found()) {
        filename = format!("containers/{slug}-{id}.json");
    }
    store.ensure_instance_dir("containers")?;
    store.save_instance_json(&filename, &val)
}

/// Inject `$schema` into a serialized definition value when absent. The typed
/// definition structs (`RecordType`, `View`, ...) mostly carry no `$schema`
/// field, but RFC-038's catalog validates every definition against its schema
/// — and type.json / relation-type.json / view.json / composition.json /
/// theme.json all REQUIRE `$schema` — so a writer that omits it produces a
/// file its own repository can no longer load.
pub(crate) fn inject_definition_schema(value: &mut serde_json::Value, schema_id: &str) {
    if let serde_json::Value::Object(obj) = value {
        obj.entry("$schema")
            .or_insert_with(|| serde_json::Value::String(schema_id.to_string()));
    }
}

/// Serialize a `Record` to its on-disk JSON value, injecting `$schema` (parity
/// with the transitional `write_record`).
pub(crate) fn record_to_value(record: &Record) -> Result<serde_json::Value, RepositoryError> {
    let mut value = serde_json::to_value(record).map_err(|source| RepositoryError::Serialize {
        path: PathBuf::from("records/tier-2"),
        source,
    })?;
    if let serde_json::Value::Object(ref mut obj) = value {
        obj.insert(
            "$schema".to_string(),
            serde_json::Value::String(RECORD_SCHEMA_ID.to_string()),
        );
    }
    Ok(value)
}

/// Serialize a `Note` to its on-disk JSON value, injecting `$schema` (parity
/// with the transitional `write_note`).
pub(crate) fn note_to_value(note: &Note) -> Result<serde_json::Value, RepositoryError> {
    let mut value = serde_json::to_value(note).map_err(|source| RepositoryError::Serialize {
        path: PathBuf::from("records/notes"),
        source,
    })?;
    if let serde_json::Value::Object(ref mut obj) = value {
        obj.insert(
            "$schema".to_string(),
            serde_json::Value::String(NOTE_SCHEMA_ID.to_string()),
        );
    }
    Ok(value)
}

/// Deserialize + validate a `Note` from its on-disk JSON value — the exact parity
/// counterpart of `loader::load_note` (parse errors → `NoteLoad`, `validate_note`
/// failures → `NoteValidation`), so `load_note_by_id` preserves the read-side
/// validation the path-based loader performed.
pub(crate) fn note_from_value(
    value: serde_json::Value,
    relative_path: &str,
) -> Result<Note, RepositoryError> {
    let note: Note = serde_json::from_value(value).map_err(|source| RepositoryError::NoteLoad {
        path: PathBuf::from(relative_path),
        source,
    })?;
    srs_core::validation::note::validate_note(&note).map_err(|source| {
        RepositoryError::NoteValidation {
            path: PathBuf::from(relative_path),
            source,
        }
    })?;
    Ok(note)
}

/// Collision-safe canonical filename for a new instance: `{tier_dir}/{slug}-{id8}.json`
/// (id-only when the slug is empty). Reuses the scheme from `create_record_at_dir`
/// (ADR-040 cited for reuse, not for its full-UUID disambiguation fallback).
pub(crate) fn instance_filename(tier_dir: &str, slug_source: &str, instance_id: &str) -> String {
    let slug = crate::writer::slugify_instance_name(slug_source);
    let id8 = &instance_id[..instance_id.len().min(8)];
    if slug.is_empty() {
        format!("{tier_dir}/{id8}.json")
    } else {
        format!("{tier_dir}/{slug}-{id8}.json")
    }
}

// ---------------------------------------------------------------------------
// MemoryStore — in-memory test implementation
// ---------------------------------------------------------------------------

pub mod memory {
    use super::*;
    use std::cell::RefCell;

    /// Fault-injection point for `MemoryStore`. When armed, the next call to the
    /// named operation returns an `Io` error; subsequent calls proceed normally.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum FailPoint {
        /// Fail the next `save_manifest` call.
        SaveManifest,
        /// Fail the next `delete_instance_file` call, whatever its path.
        DeleteInstanceFile,
        /// Fail the next `delete_instance_file` call **for this exact path**.
        ///
        /// Some operations delete more than one file in sequence (e.g. a
        /// record plus a sidecar), so a caller targeting one specific path
        /// cannot use the path-blind variant above — the one-shot fault fires
        /// on whichever comes first and is consumed there (srs-rust#839).
        DeleteInstanceFileAt(String),
        /// Fail the next `load_package` call.
        LoadPackage,
        /// Fail the next `catalog_unchecked` call (one-shot). Exercises a
        /// mid-loop I/O failure in `doctor_service::doctor`'s `--fix` path,
        /// which rebuilds the catalog between repairs.
        CatalogUnchecked,
        /// Fail the next `save_instance_json` call **for this exact path** (e.g. the
        /// root container's file, RFC-052).
        SaveInstanceJsonAt(String),
    }

    /// The `repositoryId` of [`MemoryStore::empty`].
    pub const MEMORY_STORE_REPOSITORY_ID: &str = "00000000-0000-4000-8000-00000000e570";

    /// In-memory implementation of [`RepositoryStore`] for unit tests.
    ///
    /// No filesystem access. All `ensure_*` methods are no-ops.
    pub struct MemoryStore {
        manifest: RefCell<Manifest>,
        package: RefCell<Package>,
        data: RefCell<HashMap<String, serde_json::Value>>,
        /// Binary files keyed by relative path (parallel to `data` for text/JSON).
        binary_data: RefCell<HashMap<String, Vec<u8>>>,
        repository_initialized: RefCell<bool>,
        /// Package boundary metadata keyed by `PackageSelector`.
        /// Always pre-populated with the primary boundary (`None`).
        boundaries: RefCell<HashMap<Option<String>, crate::package_types::PackageBoundary>>,
        fail_at: RefCell<Option<FailPoint>>,
    }

    impl MemoryStore {
        fn sync_relation_type(&self, def: &RelationTypeDefinition) {
            let mut pkg = self.package.borrow_mut();
            match pkg
                .relation_type_definitions
                .iter_mut()
                .find(|rt| rt.id == def.id)
            {
                Some(existing) => *existing = def.clone(),
                None => pkg.relation_type_definitions.push(def.clone()),
            }
        }

        fn sync_vocabulary(&self, vocabulary: &Vocabulary) {
            let mut pkg = self.package.borrow_mut();
            match pkg.vocabularies.iter_mut().find(|v| v.id == vocabulary.id) {
                Some(existing) => *existing = vocabulary.clone(),
                None => pkg.vocabularies.push(vocabulary.clone()),
            }
        }

        fn sync_lifecycle(&self, lifecycle: &Lifecycle) {
            let mut pkg = self.package.borrow_mut();
            match pkg.lifecycles.iter_mut().find(|l| l.id == lifecycle.id) {
                Some(existing) => *existing = lifecycle.clone(),
                None => pkg.lifecycles.push(lifecycle.clone()),
            }
        }

        pub fn new(mut manifest: Manifest, package: Package) -> Self {
            // A canonical repositoryId: a copy to a file tree names its root container's
            // directory by it (RFC-051 [R2]).
            manifest
                .extra
                .entry("repositoryId".to_string())
                .or_insert_with(|| serde_json::Value::from(MEMORY_STORE_REPOSITORY_ID));
            let pkg_json = Self::package_to_json(&package);
            let primary_boundary = crate::package_types::PackageBoundary {
                selector: None,
                id: package.id.clone(),
                namespace: package.namespace.clone(),
                name: package.name.clone(),
                version: package.version.clone(),
                field_paths: vec![],
                type_paths: vec![],
                blueprint_paths: vec![],
                protocol_paths: vec![],
                view_paths: vec![],
                relation_type_paths: vec![],
                lifecycle_paths: vec![],
                composition_paths: vec![],
                package_dependencies: None,
            };
            let mut boundaries = HashMap::new();
            boundaries.insert(None, primary_boundary);
            let store = Self {
                manifest: RefCell::new(manifest),
                package: RefCell::new(package),
                data: RefCell::new(HashMap::new()),
                binary_data: RefCell::new(HashMap::new()),
                repository_initialized: RefCell::new(true),
                boundaries: RefCell::new(boundaries),
                fail_at: RefCell::new(None),
            };
            store
                .data
                .borrow_mut()
                .insert("package/package.json".to_string(), pkg_json);
            store
        }

        /// Minimal empty store — empty manifest, empty package, minimal package.json.
        pub fn empty() -> Self {
            let mut extra = std::collections::BTreeMap::new();
            // Current storage generation ([R20]) — an unstamped manifest is
            // generation 0 and rejected wherever it is exported to a file tree.
            extra.insert(
                crate::field_type_migration_service::DATA_MODEL_REVISION_KEY.to_string(),
                serde_json::Value::from(
                    crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION,
                ),
            );
            // A canonical repositoryId: a copy to a file tree names its root container's
            // directory by it (RFC-051 [R2]).
            extra.insert(
                "repositoryId".to_string(),
                serde_json::Value::from(MEMORY_STORE_REPOSITORY_ID),
            );
            let manifest = Manifest {
                root_container_id: None,
                upstream_package: None,
                extra,
                source_documents_path: None,
                root: PathBuf::from("/memory"),
            };
            let package = Package {
                id: "test-pkg".to_string(),
                namespace: "com.test".to_string(),
                name: "test".to_string(),
                version: "1.0.0".to_string(),
                fields: vec![],
                record_types: vec![],
                relation_type_definitions: vec![],
                views: vec![],
                compositions: vec![],
                themes: vec![],
                blueprints: vec![],
                protocols: vec![],
                root: PathBuf::from("/memory"),
                package_dependencies: vec![],
                vocabularies: vec![],
                lifecycles: vec![],
            };
            Self::new(manifest, package)
        }

        /// Build a store pre-populated with a single field.
        pub fn with_field(field: Field) -> Self {
            let store = Self::empty();
            store.add_field(field);
            store
        }

        /// Build a store pre-populated with a single type.
        pub fn with_type(record_type: RecordType) -> Self {
            let store = Self::empty();
            store.add_type(record_type);
            store
        }

        /// Build a store pre-populated with a field and a type that assigns it —
        /// a consistent fixture for in-use guard tests (srs-rust#1345), since
        /// `with_field`/`with_type` alone each start from a fresh empty store.
        pub fn with_field_and_type(field: Field, record_type: RecordType) -> Self {
            let store = Self::empty();
            store.add_field(field);
            store.add_type(record_type);
            store
        }

        /// Register a field into this store's in-memory package, boundary index and
        /// data map, as [`with_field`](Self::with_field) does. Shared so fixtures can
        /// pre-populate more than one definition kind in a single store.
        fn add_field(&self, field: Field) {
            let filename = format!(
                "fields/{}-{}.json",
                field.name.to_lowercase().replace(' ', "-"),
                &field.id[..8]
            );
            // Update the in-memory package
            self.package.borrow_mut().fields.push(field.clone());
            // Update package.json index (paths are package-relative, no "package/" prefix)
            self.data
                .borrow_mut()
                .get_mut("package/package.json")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .get_mut("fields")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!(filename.clone()));
            // Store the field data file at repo-root-relative key ("package/fields/...")
            let field_val = serde_json::to_value(&field).unwrap();
            self.data
                .borrow_mut()
                .insert(format!("package/{filename}"), field_val);
            // Update primary boundary field_paths for resolve_definition_owner
            self.boundaries
                .borrow_mut()
                .get_mut(&None)
                .unwrap()
                .field_paths
                .push(filename);
        }

        /// Register a type into this store's in-memory package, boundary index and
        /// data map, as [`with_type`](Self::with_type) does. See [`add_field`](Self::add_field).
        fn add_type(&self, record_type: RecordType) {
            let filename = format!(
                "types/{}-{}.json",
                record_type.name.to_lowercase().replace(' ', "-"),
                &record_type.id[..8]
            );
            self.package
                .borrow_mut()
                .record_types
                .push(record_type.clone());
            self.data
                .borrow_mut()
                .get_mut("package/package.json")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .get_mut("types")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!(filename.clone()));
            let type_val = serde_json::to_value(&record_type).unwrap();
            self.data
                .borrow_mut()
                .insert(format!("package/{filename}"), type_val);
            // Update primary boundary type_paths for resolve_definition_owner
            self.boundaries
                .borrow_mut()
                .get_mut(&None)
                .unwrap()
                .type_paths
                .push(filename);
        }

        fn package_to_json(pkg: &Package) -> serde_json::Value {
            serde_json::json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                "id": pkg.id,
                "namespace": pkg.namespace,
                "name": pkg.name,
                "version": pkg.version,
                "title": pkg.name,
                "description": "",
                "status": "active",
                "createdAt": "2026-01-01T00:00:00Z",
                "fields": [],
                "types": [],
                "relationTypes": [],
                "views": [],
                "compositions": [],
                "blueprints": [],
                "protocols": [],
                "vocabularies": [],
                "lifecycles": []
            })
        }

        /// Pre-populate with a JSON value at the given relative path.
        pub fn with_data(self, path: &str, value: serde_json::Value) -> Self {
            // RFC-051: a flat container fixture is stored as the directory a revision-11
            // corpus holds (keyed as the migration keys it).
            if crate::container_store::place(path) == Some(crate::container_store::Place::Flat) {
                let revision = self
                    .manifest
                    .borrow()
                    .extra
                    .get(crate::field_type_migration_service::DATA_MODEL_REVISION_KEY)
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let files =
                    crate::rfc051_container_entries_migration_service::fixture_container_files(
                        path, &value, revision,
                    );
                self.data.borrow_mut().extend(files);
                return self;
            }
            self.data.borrow_mut().insert(path.to_string(), value);
            self
        }

        /// Pre-populate the in-memory package with a protocol definition.
        ///
        /// `MemoryStore::load_package()` returns `self.package` directly, so only
        /// the typed package field needs updating — no `self.data` write required.
        pub fn with_protocol(self, protocol: crate::package::LoadedProtocol) -> Self {
            self.package.borrow_mut().protocols.push(protocol);
            self
        }

        /// Arm a fail point; the next call to the named operation will return an error.
        pub fn with_fail_at(self, point: FailPoint) -> Self {
            *self.fail_at.borrow_mut() = Some(point);
            self
        }

        pub fn arm_fail_at(&self, point: FailPoint) {
            *self.fail_at.borrow_mut() = Some(point);
        }

        /// Cancel a previously armed fail point without triggering it.
        /// Useful in multi-step tests where a fault is armed conditionally.
        pub fn disarm_fail_at(&self) {
            *self.fail_at.borrow_mut() = None;
        }

        pub fn uninitialized() -> Self {
            let manifest = Manifest {
                root_container_id: None,
                upstream_package: None,
                extra: std::collections::BTreeMap::new(),
                source_documents_path: None,
                root: PathBuf::from("/memory"),
            };
            let package = Package {
                id: "".to_string(),
                namespace: "".to_string(),
                name: "".to_string(),
                version: "".to_string(),
                fields: vec![],
                record_types: vec![],
                relation_type_definitions: vec![],
                views: vec![],
                compositions: vec![],
                themes: vec![],
                blueprints: vec![],
                protocols: vec![],
                root: PathBuf::from("/memory"),
                package_dependencies: vec![],
                vocabularies: vec![],
                lifecycles: vec![],
            };
            Self {
                manifest: RefCell::new(manifest),
                package: RefCell::new(package),
                data: RefCell::new(HashMap::new()),
                binary_data: RefCell::new(HashMap::new()),
                repository_initialized: RefCell::new(false),
                boundaries: RefCell::new(HashMap::new()),
                fail_at: RefCell::new(None),
            }
        }

        /// Return a clone of all stored data (for assertions).
        pub fn all_data(&self) -> HashMap<String, serde_json::Value> {
            self.data.borrow().clone()
        }

        /// Sync the `data["<prefix>/package.json"]` JSON entry when a definition
        /// is added or removed, so `load_package_json()` stays consistent.
        fn memory_store_sync_pkg_json(
            &self,
            selector: &PackageSelector,
            kind: crate::package_types::DefinitionKind,
            path: &str,
            add: bool, // true = add, false = remove
        ) -> Result<(), RepositoryError> {
            use crate::store::definition_kind_key;
            let data_key = match selector {
                None => "package/package.json".to_string(),
                Some(p) => format!("{p}/package.json"),
            };
            let array_key = definition_kind_key(kind);
            let mut data = self.data.borrow_mut();
            if let Some(pkg_json) = data.get_mut(&data_key) {
                // Mirror FileStore::add_definition_to_boundary: create the array if absent so
                // definition kinds not pre-seeded in package_to_json (e.g. protocols) still sync.
                if add && pkg_json[array_key].is_null() {
                    pkg_json[array_key] = serde_json::json!([]);
                }
                if let Some(arr) = pkg_json[array_key].as_array_mut() {
                    if add {
                        if !arr.iter().any(|e| e.as_str() == Some(path)) {
                            arr.push(serde_json::json!(path));
                        }
                    } else {
                        arr.retain(|e| e.as_str() != Some(path));
                    }
                }
            }
            Ok(())
        }
    }

    impl Default for MemoryStore {
        fn default() -> Self {
            Self::empty()
        }
    }

    fn not_found(path: &str) -> RepositoryError {
        RepositoryError::Io {
            path: PathBuf::from(path),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "not found in MemoryStore"),
        }
    }

    impl RepositoryStore for MemoryStore {
        fn repository_root(&self) -> PathBuf {
            PathBuf::from("/memory")
        }

        fn begin_batch(&self) {}

        fn commit_batch(&self) -> Result<(), RepositoryError> {
            Ok(())
        }

        fn abort_batch(&self) -> Result<(), RepositoryError> {
            Err(RepositoryError::BatchSeamUnsupported {
                store: "MemoryStore".to_string(),
            })
        }

        fn supports_batch_rollback(&self) -> bool {
            false
        }

        fn repository_exists(&self) -> Result<bool, RepositoryError> {
            Ok(*self.repository_initialized.borrow())
        }

        fn initialize_repository(
            &self,
            input: &InitializeRepositoryInput,
        ) -> Result<CreateRepositoryResult, RepositoryError> {
            if *self.repository_initialized.borrow() {
                return Err(RepositoryError::RepositoryAlreadyExists {
                    path: PathBuf::from("/memory"),
                });
            }

            let mut manifest_extra = std::collections::BTreeMap::new();
            // A freshly initialized repository is at the current storage
            // generation ([R20]/[R21]) — without the stamp its exported
            // manifest reads as generation 0 and every reader rejects it.
            manifest_extra.insert(
                crate::field_type_migration_service::DATA_MODEL_REVISION_KEY.to_string(),
                serde_json::Value::from(
                    crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION,
                ),
            );
            manifest_extra.insert(
                "srsVersion".to_string(),
                serde_json::Value::String(input.repository.srs_version.clone()),
            );
            manifest_extra.insert(
                "repositoryId".to_string(),
                serde_json::Value::String(input.repository.repository_id.clone()),
            );
            manifest_extra.insert(
                "namespace".to_string(),
                serde_json::Value::String(input.repository.namespace.clone()),
            );
            if let Some(title) = &input.repository.title {
                manifest_extra.insert(
                    "title".to_string(),
                    serde_json::Value::String(title.clone()),
                );
            }
            if let Some(desc) = &input.repository.description {
                manifest_extra.insert(
                    "description".to_string(),
                    serde_json::Value::String(desc.clone()),
                );
            }

            let mut manifest = Manifest {
                extra: manifest_extra,
                root: PathBuf::from("/memory"),
                ..Manifest::default()
            };
            // Same default root container as FileStore's initialize —
            // repo creation must yield the same repository (and the same
            // catalog) on every backend (RFC-038 acceptance test 3).
            let root = default_repository_container(
                &input.repository.repository_id,
                input.repository.title.as_deref().unwrap_or_default(),
            );
            manifest.set_root_container_id(Some(root.container_id.clone()));
            *self.manifest.borrow_mut() = manifest;

            *self.package.borrow_mut() = Package {
                id: input.primary_package.id.clone(),
                namespace: input.primary_package.namespace.clone(),
                name: input.primary_package.name.clone(),
                version: input.primary_package.version.clone(),
                fields: vec![],
                record_types: vec![],
                relation_type_definitions: vec![],
                views: vec![],
                compositions: vec![],
                themes: vec![],
                blueprints: vec![],
                protocols: vec![],
                root: PathBuf::from("/memory"),
                package_dependencies: vec![],
                vocabularies: vec![],
                lifecycles: vec![],
            };

            // RFC-038 [R4]/[R7]: the catalog validates package.json against
            // package-manifest.json on every load — this must be a fully
            // conforming manifest, not a partial index shape.
            let package_json = serde_json::json!({
                "$schema": srs_schema::PACKAGE_MANIFEST_SCHEMA_ID,
                "id": input.primary_package.id,
                "namespace": input.primary_package.namespace,
                "name": input.primary_package.name,
                "version": input.primary_package.version,
                "title": input.primary_package.name,
                "description": "",
                "status": "active",
                "createdAt": "2026-01-01T00:00:00Z",
                "fields": [],
                "types": [],
                "relationTypes": [],
                "views": [],
                "compositions": [],
                "blueprints": [],
                "protocols": [],
                "vocabularies": [],
                "lifecycles": []
            });
            self.data
                .borrow_mut()
                .insert("package/package.json".to_string(), package_json);
            crate::store::save_root_container(self, &root)?;
            *self.repository_initialized.borrow_mut() = true;

            Ok(CreateRepositoryResult {
                repo_root: PathBuf::from("/memory"),
                repository_id: input.repository.repository_id.clone(),
                package_id: input.primary_package.id.clone(),
                identity_instance_id: None,
            })
        }

        fn load_manifest(&self) -> Result<Manifest, RepositoryError> {
            Ok(self.manifest.borrow().clone())
        }

        fn save_manifest(&self, manifest: &Manifest) -> Result<(), RepositoryError> {
            let should_fail = matches!(*self.fail_at.borrow(), Some(FailPoint::SaveManifest));
            if should_fail {
                *self.fail_at.borrow_mut() = None;
                return Err(RepositoryError::Io {
                    path: std::path::PathBuf::from("manifest.json"),
                    source: std::io::Error::other("injected fault: save_manifest"),
                });
            }
            *self.manifest.borrow_mut() = manifest.clone();
            Ok(())
        }

        fn load_package(&self) -> Result<Package, RepositoryError> {
            let should_fail = matches!(*self.fail_at.borrow(), Some(FailPoint::LoadPackage));
            if should_fail {
                *self.fail_at.borrow_mut() = None;
                return Err(RepositoryError::Io {
                    path: std::path::PathBuf::from("package/package.json"),
                    source: std::io::Error::other("injected fault: load_package"),
                });
            }
            let mut pkg = self.package.borrow().clone();
            // Supplement the static package with any protocols written via the
            // write path (save_instance_json + add_definition_to_boundary). This
            // lets write-then-read tests (e.g. import_protocol followed by
            // find_protocol_by_target_type) work correctly in MemoryStore.
            let data = self.data.borrow();
            if let Some(pkg_json) = data.get("package/package.json") {
                if let Some(paths) = pkg_json["protocols"].as_array() {
                    for path_val in paths {
                        if let Some(rel) = path_val.as_str() {
                            let full = format!("package/{rel}");
                            if let Some(raw) = data.get(&full) {
                                let proto = serde_json::from_value::<
                                    srs_core::types::protocol::Protocol,
                                >(raw.clone())
                                .map_err(|source| RepositoryError::PackageLoad {
                                    path: std::path::PathBuf::from(&full),
                                    source,
                                })?;
                                if !pkg.protocols.iter().any(|p| p.protocol.id == proto.id) {
                                    pkg.protocols.push(crate::package::LoadedProtocol {
                                        protocol: proto,
                                        raw: raw.clone(),
                                        source_package: None,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            drop(data);
            crate::core_package::merge_core_into_package(
                &mut pkg.fields,
                &mut pkg.record_types,
                &mut pkg.relation_type_definitions,
            )?;
            Ok(pkg)
        }

        fn load_package_json(&self) -> Result<serde_json::Value, RepositoryError> {
            self.data
                .borrow()
                .get("package/package.json")
                .cloned()
                .ok_or_else(|| not_found("package/package.json"))
        }

        fn save_package_json(&self, value: &serde_json::Value) -> Result<(), RepositoryError> {
            self.data
                .borrow_mut()
                .insert("package/package.json".to_string(), value.clone());
            Ok(())
        }

        // The typed definition methods keep the shared file-tree defaults over `data`;
        // these overrides also mirror each write into `self.package`, so `load_package()`
        // reflects it (the in-memory package is not rebuilt from `data`).

        fn save_relation_type_definition(
            &self,
            boundary: &PackageSelector,
            relation_type: &RelationTypeDefinition,
        ) -> Result<(), RepositoryError> {
            let value =
                definition_value(relation_type, boundary, srs_schema::RELATION_TYPE_SCHEMA_ID)?;
            save_definition_impl(
                self,
                boundary,
                DefinitionKind::RelationType,
                (&relation_type.id, &relation_type.key, relation_type.version),
                &value,
            )?;
            self.sync_relation_type(relation_type);
            Ok(())
        }

        fn update_relation_type_definition(
            &self,
            relation_type: &RelationTypeDefinition,
        ) -> Result<(), RepositoryError> {
            update_definition_impl(
                self,
                DefinitionKind::RelationType,
                (&relation_type.id, None),
                relation_type,
                Some(srs_schema::RELATION_TYPE_SCHEMA_ID),
                || RepositoryError::DefinitionNotFound {
                    id: relation_type.id.clone(),
                },
            )?;
            self.sync_relation_type(relation_type);
            Ok(())
        }

        fn delete_relation_type_definition(&self, id: &str) -> Result<(), RepositoryError> {
            delete_definition_impl(self, DefinitionKind::RelationType, id, None, || {
                RepositoryError::DefinitionNotFound { id: id.to_string() }
            })?;
            // A post-delete load_package() must not still resolve the key.
            self.package
                .borrow_mut()
                .relation_type_definitions
                .retain(|rt| rt.id != id);
            Ok(())
        }

        fn save_vocabulary(
            &self,
            boundary: &PackageSelector,
            vocabulary: &Vocabulary,
        ) -> Result<(), RepositoryError> {
            let value = definition_value(vocabulary, boundary, None)?;
            save_definition_impl(
                self,
                boundary,
                DefinitionKind::Vocabulary,
                (&vocabulary.id, &vocabulary.name, vocabulary.version),
                &value,
            )?;
            self.sync_vocabulary(vocabulary);
            Ok(())
        }

        fn update_vocabulary(&self, vocabulary: &Vocabulary) -> Result<(), RepositoryError> {
            update_definition_impl(
                self,
                DefinitionKind::Vocabulary,
                (&vocabulary.id, Some(vocabulary.version)),
                vocabulary,
                None,
                || RepositoryError::NotFound {
                    path: PathBuf::from(format!("vocabulary file for {}", vocabulary.id)),
                },
            )?;
            self.sync_vocabulary(vocabulary);
            Ok(())
        }

        fn save_lifecycle(
            &self,
            boundary: &PackageSelector,
            lifecycle: &Lifecycle,
        ) -> Result<(), RepositoryError> {
            let value = definition_value(lifecycle, boundary, None)?;
            save_definition_impl(
                self,
                boundary,
                DefinitionKind::Lifecycle,
                (&lifecycle.id, &lifecycle.name, lifecycle.version),
                &value,
            )?;
            self.sync_lifecycle(lifecycle);
            Ok(())
        }

        fn update_lifecycle(&self, lifecycle: &Lifecycle) -> Result<(), RepositoryError> {
            update_definition_impl(
                self,
                DefinitionKind::Lifecycle,
                (&lifecycle.id, None),
                lifecycle,
                None,
                || RepositoryError::LifecycleNotFound {
                    id: lifecycle.id.clone(),
                },
            )?;
            self.sync_lifecycle(lifecycle);
            Ok(())
        }

        fn load_instance_json(
            &self,
            relative_path: &str,
        ) -> Result<serde_json::Value, RepositoryError> {
            let value = self
                .data
                .borrow()
                .get(relative_path)
                .cloned()
                .ok_or_else(|| not_found(relative_path))?;
            // A path registered via `save_text_file` (e.g. a source-document sidecar
            // written as serialised text, matching FileStore's byte-oriented write —
            // `attachment_service::add_attachment` is the production example) is
            // stored as a wrapped `Value::String`, not a parsed object. Parse it here
            // so the catalog (which reads every candidate through this method,
            // matching FileStore's re-parse-from-disk semantics) sees the same shape
            // regardless of which save_* method produced it. A malformed payload
            // surfaces as a `Serialize` error — [R9]'s CANDIDATE_MALFORMED case.
            match value {
                serde_json::Value::String(s) => {
                    serde_json::from_str(&s).map_err(|source| RepositoryError::Serialize {
                        path: std::path::PathBuf::from(relative_path),
                        source,
                    })
                }
                other => Ok(other),
            }
        }

        fn save_instance_json(
            &self,
            relative_path: &str,
            value: &serde_json::Value,
        ) -> Result<(), RepositoryError> {
            let should_fail = matches!(
                &*self.fail_at.borrow(),
                Some(FailPoint::SaveInstanceJsonAt(p)) if p == relative_path
            );
            if should_fail {
                *self.fail_at.borrow_mut() = None;
                return Err(RepositoryError::Io {
                    path: std::path::PathBuf::from(relative_path),
                    source: std::io::Error::other("injected fault: save_instance_json"),
                });
            }
            self.data
                .borrow_mut()
                .insert(relative_path.to_string(), value.clone());
            Ok(())
        }

        fn delete_instance_file(&self, relative_path: &str) -> Result<(), RepositoryError> {
            let should_fail = match &*self.fail_at.borrow() {
                Some(FailPoint::DeleteInstanceFile) => true,
                Some(FailPoint::DeleteInstanceFileAt(p)) => p == relative_path,
                _ => false,
            };
            if should_fail {
                *self.fail_at.borrow_mut() = None;
                return Err(RepositoryError::Io {
                    path: std::path::PathBuf::from(relative_path),
                    source: std::io::Error::other("injected fault: delete_instance_file"),
                });
            }
            self.data.borrow_mut().remove(relative_path);
            Ok(())
        }

        fn ensure_instance_dir(&self, _relative_dir: &str) -> Result<(), RepositoryError> {
            Ok(())
        }

        fn list_instance_files(&self, relative_dir: &str) -> Result<Vec<String>, RepositoryError> {
            let prefix = if relative_dir.ends_with('/') {
                relative_dir.to_string()
            } else {
                format!("{}/", relative_dir)
            };
            // Direct children only: no additional '/' after the prefix (non-recursive).
            let paths = self
                .data
                .borrow()
                .keys()
                .filter(|k| {
                    k.starts_with(&prefix)
                        && k.ends_with(".json")
                        && !k[prefix.len()..].contains('/')
                })
                .cloned()
                .collect();
            Ok(paths)
        }

        fn record_tier_dir(&self, tier: RecordTier) -> &'static str {
            tier.dir()
        }

        // --- Instances: catalog-backed trait defaults apply (ADR-042/RFC-038) ---

        // --- Catalog (RFC-038): the shared walker enumerates this store's
        // object maps through `list_files_recursive`/`load_instance_json` ---

        fn catalog(&self) -> Result<Rc<crate::catalog::RepositoryCatalog>, RepositoryError> {
            crate::catalog::build_checked(self).map(Rc::new)
        }

        fn catalog_unchecked(
            &self,
        ) -> Result<Rc<crate::catalog::RepositoryCatalog>, RepositoryError> {
            let should_fail = matches!(*self.fail_at.borrow(), Some(FailPoint::CatalogUnchecked));
            if should_fail {
                *self.fail_at.borrow_mut() = None;
                return Err(RepositoryError::Io {
                    path: std::path::PathBuf::from("<memory>"),
                    source: std::io::Error::other("injected fault: catalog_unchecked"),
                });
            }
            crate::catalog::build(self).map(Rc::new)
        }

        fn catalog_validity_token(&self) -> Result<String, RepositoryError> {
            Ok(crate::catalog::build(self)?.validity_token())
        }

        fn load_relations_json(
            &self,
            relative_path: &str,
        ) -> Result<serde_json::Value, RepositoryError> {
            self.data
                .borrow()
                .get(relative_path)
                .cloned()
                .ok_or_else(|| not_found(relative_path))
        }

        fn save_relations_json(
            &self,
            relative_path: &str,
            value: &serde_json::Value,
        ) -> Result<(), RepositoryError> {
            self.data
                .borrow_mut()
                .insert(relative_path.to_string(), value.clone());
            Ok(())
        }

        fn ensure_relations_dir(&self, _relative_dir: &str) -> Result<(), RepositoryError> {
            Ok(())
        }

        fn delete_relations_json(&self, relative_path: &str) -> Result<(), RepositoryError> {
            self.data.borrow_mut().remove(relative_path);
            Ok(())
        }

        // --- Containers: catalog-backed trait defaults apply ---

        #[allow(deprecated)]
        fn load_container_json(
            &self,
            relative_path: &str,
        ) -> Result<serde_json::Value, RepositoryError> {
            self.data
                .borrow()
                .get(relative_path)
                .cloned()
                .ok_or_else(|| not_found(relative_path))
        }

        #[allow(deprecated)]
        fn save_container_json(
            &self,
            relative_path: &str,
            value: &serde_json::Value,
        ) -> Result<(), RepositoryError> {
            self.data
                .borrow_mut()
                .insert(relative_path.to_string(), value.clone());
            Ok(())
        }

        #[allow(deprecated)]
        fn delete_container_file(&self, relative_path: &str) -> Result<(), RepositoryError> {
            self.data.borrow_mut().remove(relative_path);
            Ok(())
        }

        #[allow(deprecated)]
        fn ensure_containers_dir(&self) -> Result<(), RepositoryError> {
            Ok(())
        }

        fn list_files_recursive(&self, relative_dir: &str) -> Vec<String> {
            let data = self.data.borrow();
            let binary_data = self.binary_data.borrow();
            // data and binary_data are disjoint per ADR-031; chain() is dedup-free.
            if relative_dir.is_empty() {
                return data.keys().chain(binary_data.keys()).cloned().collect();
            }
            let prefix = format!("{}/", relative_dir.trim_end_matches('/'));
            data.keys()
                .chain(binary_data.keys())
                .filter(|k| k.starts_with(&prefix))
                .cloned()
                .collect()
        }

        fn load_text_file(&self, relative_path: &str) -> Result<String, RepositoryError> {
            let value = self
                .data
                .borrow()
                .get(relative_path)
                .cloned()
                .ok_or_else(|| not_found(relative_path))?;
            match value {
                serde_json::Value::String(s) => Ok(s),
                other => {
                    serde_json::to_string(&other).map_err(|source| RepositoryError::Serialize {
                        path: std::path::PathBuf::from(relative_path),
                        source,
                    })
                }
            }
        }

        fn save_text_file(
            &self,
            relative_path: &str,
            content: &str,
        ) -> Result<(), RepositoryError> {
            self.data.borrow_mut().insert(
                relative_path.to_string(),
                serde_json::Value::String(content.to_string()),
            );
            Ok(())
        }

        fn load_binary_file(&self, relative_path: &str) -> Result<Vec<u8>, RepositoryError> {
            self.binary_data
                .borrow()
                .get(relative_path)
                .cloned()
                .ok_or_else(|| not_found(relative_path))
        }

        fn save_binary_file(
            &self,
            relative_path: &str,
            content: &[u8],
        ) -> Result<(), RepositoryError> {
            self.binary_data
                .borrow_mut()
                .insert(relative_path.to_string(), content.to_vec());
            Ok(())
        }

        fn delete_source_file(&self, relative_path: &str) -> Result<(), RepositoryError> {
            let a = self.data.borrow_mut().remove(relative_path).is_some();
            let b = self
                .binary_data
                .borrow_mut()
                .remove(relative_path)
                .is_some();
            if a || b {
                Ok(())
            } else {
                Err(not_found(relative_path))
            }
        }

        fn validate_package_ref_path(&self, _relative_path: &str) -> Result<(), RepositoryError> {
            Ok(())
        }

        fn load_manifest_raw_text(&self) -> Result<String, RepositoryError> {
            // Route through to_value so the flattened `extra` HashMap keys are
            // normalised into BTreeMap order before serialization (ADR-017, ADR-033).
            let value = serde_json::to_value(&*self.manifest.borrow()).map_err(|e| {
                RepositoryError::Serialize {
                    path: PathBuf::from("manifest.json"),
                    source: e,
                }
            })?;
            serde_json::to_string_pretty(&value).map_err(|e| RepositoryError::Serialize {
                path: PathBuf::from("manifest.json"),
                source: e,
            })
        }

        // --- Package boundaries ---

        fn list_package_boundaries(
            &self,
        ) -> Result<Vec<crate::package_types::PackageBoundary>, RepositoryError> {
            Ok(self.boundaries.borrow().values().cloned().collect())
        }

        fn load_package_boundary(
            &self,
            selector: &PackageSelector,
        ) -> Result<crate::package_types::PackageBoundary, RepositoryError> {
            self.boundaries
                .borrow()
                .get(selector)
                .cloned()
                .ok_or_else(|| RepositoryError::PackageNotFound {
                    selector: selector.clone(),
                })
        }

        fn save_package_boundary_metadata(
            &self,
            boundary: &crate::package_types::PackageBoundary,
        ) -> Result<(), RepositoryError> {
            let mut boundaries = self.boundaries.borrow_mut();
            let entry = boundaries
                .entry(boundary.selector.clone())
                .or_insert_with(|| boundary.clone());
            entry.id = boundary.id.clone();
            entry.namespace = boundary.namespace.clone();
            entry.name = boundary.name.clone();
            entry.version = boundary.version.clone();
            entry.package_dependencies = boundary.package_dependencies.clone();
            drop(boundaries);
            // Mirror FileStore: persist identity into the boundary's package.json
            // so it validates against package-manifest.json (srs-rust#1393).
            let key = match &boundary.selector {
                None => "package/package.json".to_string(),
                Some(p) => format!("{p}/package.json"),
            };
            if let Some(obj) = self
                .data
                .borrow_mut()
                .get_mut(&key)
                .and_then(|v| v.as_object_mut())
            {
                obj.insert("id".into(), serde_json::json!(boundary.id));
                obj.insert("namespace".into(), serde_json::json!(boundary.namespace));
                obj.insert("name".into(), serde_json::json!(boundary.name));
                obj.insert("version".into(), serde_json::json!(boundary.version));
            }
            // field_paths and type_paths intentionally not updated — managed by
            // add_definition_to_boundary / remove_definition_from_boundary only.
            Ok(())
        }

        fn register_package_boundary(
            &self,
            selector: &PackageSelector,
        ) -> Result<(), RepositoryError> {
            let path = match selector {
                None => return Ok(()), // primary — no-op
                Some(p) => p.clone(),
            };
            let mut boundaries = self.boundaries.borrow_mut();
            boundaries.entry(selector.clone()).or_insert_with(|| {
                crate::package_types::PackageBoundary {
                    selector: Some(path.clone()),
                    id: String::new(),
                    namespace: String::new(),
                    name: String::new(),
                    version: String::new(),
                    field_paths: vec![],
                    type_paths: vec![],
                    blueprint_paths: vec![],
                    protocol_paths: vec![],
                    view_paths: vec![],
                    relation_type_paths: vec![],
                    lifecycle_paths: vec![],
                    composition_paths: vec![],
                    package_dependencies: None,
                }
            });
            drop(boundaries);
            // Seed the sub-package's package.json in data so memory_store_sync_pkg_json
            // can update its arrays and find_view_path can read from it. Must satisfy
            // every required property of package-manifest.json (srs-rust#933) — mirrors
            // FileStore's skeleton (`save_package_boundary_metadata`, above) so both
            // stores produce the same conformant shape (ADR-010 cross-store parity).
            let data_key = format!("{path}/package.json");
            self.data.borrow_mut().entry(data_key).or_insert_with(|| {
                serde_json::json!({
                    "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
                    // package-manifest.json requires a reverse-DNS `namespace`
                    // (pattern-checked), so a bare-registered boundary carries a
                    // valid placeholder until `save_package_boundary_metadata`
                    // writes the real identity (srs-rust#1393).
                    "id": "", "namespace": "local", "name": "", "version": "",
                    "title": "", "description": "", "status": "active",
                    "createdAt": chrono::Utc::now().to_rfc3339(),
                    "fields": [], "types": [], "relationTypes": [],
                    "views": [], "compositions": [], "blueprints": []
                })
            });
            // Also update manifest packageRefs
            let mut manifest = self.manifest.borrow().clone();
            let mut refs: Vec<serde_json::Value> = manifest
                .extra
                .get("packageRefs")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let already = refs
                .iter()
                .any(|r| r.get("path").and_then(|p| p.as_str()) == Some(&path));
            if !already {
                refs.push(serde_json::json!({"mode": "local", "path": path}));
                manifest
                    .extra
                    .insert("packageRefs".to_string(), serde_json::Value::Array(refs));
                *self.manifest.borrow_mut() = manifest;
            }
            Ok(())
        }

        fn add_definition_to_boundary(
            &self,
            selector: &PackageSelector,
            kind: crate::package_types::DefinitionKind,
            path: &str,
        ) -> Result<(), RepositoryError> {
            {
                let mut boundaries = self.boundaries.borrow_mut();
                let boundary = boundaries.get_mut(selector).ok_or_else(|| {
                    RepositoryError::PackageNotFound {
                        selector: selector.clone(),
                    }
                })?;
                match kind {
                    crate::package_types::DefinitionKind::Field
                        if !boundary.field_paths.iter().any(|p| p == path) =>
                    {
                        boundary.field_paths.push(path.to_string());
                    }
                    crate::package_types::DefinitionKind::Type
                        if !boundary.type_paths.iter().any(|p| p == path) =>
                    {
                        boundary.type_paths.push(path.to_string());
                    }
                    crate::package_types::DefinitionKind::Blueprint
                        if !boundary.blueprint_paths.iter().any(|p| p == path) =>
                    {
                        boundary.blueprint_paths.push(path.to_string());
                    }
                    crate::package_types::DefinitionKind::Protocol
                        if !boundary.protocol_paths.iter().any(|p| p == path) =>
                    {
                        boundary.protocol_paths.push(path.to_string());
                    }
                    _ => {} // View/Composition/RelationType/Vocabulary/Lifecycle — resolved via
                            // package.json in the data map (memory_store_sync_pkg_json)
                }
            }
            // Sync the data["<prefix>/package.json"] so load_package_json stays consistent
            self.memory_store_sync_pkg_json(selector, kind, path, true)
        }

        fn remove_definition_from_boundary(
            &self,
            selector: &PackageSelector,
            kind: crate::package_types::DefinitionKind,
            path: &str,
        ) -> Result<(), RepositoryError> {
            {
                let mut boundaries = self.boundaries.borrow_mut();
                if let Some(boundary) = boundaries.get_mut(selector) {
                    match kind {
                        crate::package_types::DefinitionKind::Field => {
                            boundary.field_paths.retain(|p| p != path);
                        }
                        crate::package_types::DefinitionKind::Type => {
                            boundary.type_paths.retain(|p| p != path);
                        }
                        crate::package_types::DefinitionKind::Blueprint => {
                            boundary.blueprint_paths.retain(|p| p != path);
                        }
                        crate::package_types::DefinitionKind::Protocol => {
                            boundary.protocol_paths.retain(|p| p != path);
                        }
                        _ => {}
                    }
                }
            }
            self.memory_store_sync_pkg_json(selector, kind, path, false)
        }

        fn resolve_definition_owner(
            &self,
            id: &str,
            kind: crate::package_types::DefinitionKind,
        ) -> Result<PackageSelector, RepositoryError> {
            use crate::store::definition_kind_key;
            let boundaries = self.boundaries.borrow();
            for (selector, boundary) in boundaries.iter() {
                let prefix = match selector {
                    None => "package".to_string(),
                    Some(p) => p.clone(),
                };
                // For Field/Type use the in-memory boundary paths (fast path).
                // For View/Composition/RelationType, read from the boundary's package.json in data.
                match kind {
                    crate::package_types::DefinitionKind::Field => {
                        for rel_path in &boundary.field_paths {
                            let data_key = format!("{prefix}/{rel_path}");
                            if let Some(val) = self.data.borrow().get(&data_key) {
                                if val["id"].as_str() == Some(id) {
                                    return Ok(selector.clone());
                                }
                            }
                        }
                    }
                    crate::package_types::DefinitionKind::Type => {
                        for rel_path in &boundary.type_paths {
                            let data_key = format!("{prefix}/{rel_path}");
                            if let Some(val) = self.data.borrow().get(&data_key) {
                                if val["id"].as_str() == Some(id) {
                                    return Ok(selector.clone());
                                }
                            }
                        }
                    }
                    _ => {
                        // For View, Composition, RelationType: scan the boundary's package.json
                        let pkg_key = format!("{prefix}/package.json");
                        let array_key = definition_kind_key(kind);
                        let data = self.data.borrow();
                        if let Some(pkg_json) = data.get(&pkg_key) {
                            if let Some(paths) = pkg_json[array_key].as_array() {
                                for entry in paths {
                                    if let Some(rel) = entry.as_str() {
                                        let def_key = format!("{prefix}/{rel}");
                                        if let Some(val) = data.get(&def_key) {
                                            if val["id"].as_str() == Some(id) {
                                                return Ok(selector.clone());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Err(RepositoryError::DefinitionNotFound { id: id.to_string() })
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Test-support: write a `{"relations": [...]}` collection value as standalone
/// `relations/<relationId>.json` objects — the only live form at generation 2
/// ([R11]). Setup helper for unit tests across this crate.
#[cfg(test)]
pub(crate) fn write_relations_standalone_for_test(
    store: &dyn RepositoryStore,
    collection: &serde_json::Value,
) {
    for rel in collection["relations"]
        .as_array()
        .expect("collection must carry a relations array")
    {
        let id = rel["relationId"].as_str().expect("relationId");
        let mut obj = rel.clone();
        obj["$schema"] = serde_json::Value::String(RELATION_OBJECT_SCHEMA_URL.to_string());
        store
            .save_instance_json(&format!("relations/{id}.json"), &obj)
            .expect("standalone relation write");
    }
}

#[cfg(test)]
mod tests {
    use super::memory::MemoryStore;
    use super::*;
    use crate::vfs::MemVfs;
    use srs_core::types::record::FieldValues;
    use tempfile::TempDir;

    fn minimal_manifest(repo_root: &std::path::Path) -> Manifest {
        Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: repo_root.to_path_buf(),
        }
    }

    fn empty_package(repo_root: &std::path::Path) -> Package {
        Package {
            id: "test-pkg".to_string(),
            namespace: "com.test".to_string(),
            name: "test".to_string(),
            version: "1.0.0".to_string(),
            fields: vec![],
            record_types: vec![],
            relation_type_definitions: vec![],
            views: vec![],
            compositions: vec![],
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: repo_root.to_path_buf(),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        }
    }

    fn write_minimal_file_repo(temp: &TempDir) {
        let root = temp.path();
        std::fs::create_dir_all(root.join("package")).unwrap();

        let manifest = serde_json::json!({
            "dataModelRevision": 2,
            "srsVersion": "2.0-draft",
            "repositoryId": "00000000-0000-4000-8000-00000051ed00",
            "namespace": "com.test"
        });
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let package_json = serde_json::json!({
            "id": "test-pkg",
            "namespace": "com.test",
            "name": "test",
            "version": "1.0.0",
            "fields": [],
            "types": [],
            "views": [],
            "compositions": []
        });
        std::fs::write(
            root.join("package/package.json"),
            serde_json::to_string_pretty(&package_json).unwrap(),
        )
        .unwrap();
        // Authored at revision 2; brought to the current revision through the ladder.
        crate::rfc052_root_container_migration_service::ladder_fixture(root).unwrap();
    }

    // --- FileStore tests ---

    #[test]
    fn file_store_field_instructions_roundtrip() {
        use crate::package_service::create_field;
        use srs_core::types::field::{AiGuidance, Field, FieldType};

        let temp = TempDir::new().unwrap();
        write_minimal_file_repo(&temp);
        let store = FileStore::new(temp.path());

        let field = Field {
            schema: None,
            id: "00000000-0000-0000-0000-aabbccddee02".to_string(),
            namespace: "com.test".to_string(),
            name: "help-field".to_string(),
            version: 1,
            field_type: FieldType::string(),
            description: "A help field".to_string(),
            instructions: Some("Fill this in carefully.".to_string()),
            ai_guidance: Some(AiGuidance {
                purpose: "Test guidance".to_string(),
                ..Default::default()
            }),
            editor_hint: None,
            tags: None,
            lineage: None,
            provenance: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };
        create_field(&store, field.clone()).unwrap();

        // Reload via a fresh FileStore instance to prove the value survives an
        // on-disk roundtrip, not just an in-process cache.
        let reloaded = FileStore::new(temp.path());
        let package = reloaded.load_package().unwrap();
        let loaded_field = package
            .fields
            .iter()
            .find(|f| f.id == field.id)
            .expect("field must be present after reload");
        assert_eq!(
            loaded_field.instructions,
            Some("Fill this in carefully.".to_string())
        );
    }

    #[test]
    fn file_store_load_manifest_roundtrips() {
        let temp = TempDir::new().unwrap();
        write_minimal_file_repo(&temp);
        let store = FileStore::new(temp.path());
        let manifest = store.load_manifest().unwrap();
        assert_eq!(manifest.root, temp.path());
    }

    #[test]
    fn file_store_manifest_root_container_id_roundtrip() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let write = |v: serde_json::Value| {
            std::fs::write(
                root.join("manifest.json"),
                serde_json::to_string_pretty(&v).unwrap(),
            )
            .unwrap()
        };
        // RFC-052 [R7]: the embedded root is refused below revision 10.
        write(serde_json::json!({
            "dataModelRevision": 9,
            "container": {"containerId": "aaaaaaaa-0000-4000-8000-000000000001", "title": "R"}
        }));
        let store = FileStore::new(root);
        assert_eq!(
            store.load_manifest().unwrap_err().code(),
            "container-migration-needed"
        );

        write(serde_json::json!({
            "dataModelRevision": crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION,
            "rootContainerId": "aaaaaaaa-0000-4000-8000-000000000001"
        }));
        let manifest = store.load_manifest().unwrap();
        assert_eq!(
            manifest.root_container_id(),
            Some("aaaaaaaa-0000-4000-8000-000000000001")
        );
        assert!(!manifest.extra.contains_key("rootContainerId"));

        // Write back and reload — verify round-trip.
        store.save_manifest(&manifest).unwrap();
        let reloaded = store.load_manifest().unwrap();
        assert_eq!(reloaded.root_container_id(), manifest.root_container_id());
    }

    #[test]
    fn file_store_load_package_returns_package() {
        let temp = TempDir::new().unwrap();
        write_minimal_file_repo(&temp);
        let store = FileStore::new(temp.path());
        let package = store.load_package().unwrap();
        assert_eq!(package.namespace, "com.test");
        assert!(package
            .fields
            .iter()
            .any(|f| f.namespace == "com.semanticops.core"));
    }

    #[test]
    fn load_package_includes_core_types() {
        let temp = TempDir::new().unwrap();
        write_minimal_file_repo(&temp);
        let store = FileStore::new(temp.path());
        let package = store.load_package().unwrap();
        assert!(
            package
                .resolve_type_by_name("com.semanticops.core", "purpose")
                .is_some(),
            "FileStore::load_package must include core purpose type"
        );
    }

    #[test]
    fn load_package_memory_store_includes_core_types() {
        let root = std::path::PathBuf::from("/fake");
        let store = memory::MemoryStore::new(minimal_manifest(&root), empty_package(&root));
        let package = store.load_package().unwrap();
        assert!(
            package
                .resolve_type_by_name("com.semanticops.core", "purpose")
                .is_some(),
            "MemoryStore::load_package must include core purpose type"
        );
    }

    #[test]
    fn load_package_repo_declaring_core_field_conflicts() {
        let temp = TempDir::new().unwrap();
        write_minimal_file_repo(&temp);

        // Write a field file that reuses the core statement field's ID
        let fields_dir = temp.path().join("package/fields");
        std::fs::create_dir_all(&fields_dir).unwrap();
        let conflict_field = serde_json::json!({
            "id": "3b000001-0000-4000-a000-000000000001",
            "namespace": "com.test",
            "name": "shadow-field",
            "version": 1,
            "valueType": "string",
            "description": "This conflicts with the core statement field.",
            "createdAt": "2026-01-01T00:00:00Z"
        });
        std::fs::write(
            fields_dir.join("shadow-field.json"),
            serde_json::to_string_pretty(&conflict_field).unwrap(),
        )
        .unwrap();

        // Update package.json to reference the conflicting field
        let package_json = serde_json::json!({
            "id": "test-pkg",
            "namespace": "com.test",
            "name": "test",
            "version": "1.0.0",
            "fields": ["fields/shadow-field.json"],
            "types": [],
            "views": [],
            "compositions": []
        });
        std::fs::write(
            temp.path().join("package/package.json"),
            serde_json::to_string_pretty(&package_json).unwrap(),
        )
        .unwrap();

        let store = FileStore::new(temp.path());
        let result = store.load_package();
        assert!(
            matches!(
                result,
                Err(RepositoryError::CorePackageConflict { ref kind, .. }) if kind == "field"
            ),
            "expected CorePackageConflict(field), got: {result:?}"
        );
    }

    // --- MemoryStore tests ---

    #[test]
    fn memory_store_load_manifest_returns_configured() {
        let root = std::path::PathBuf::from("/fake");
        let manifest = minimal_manifest(&root);
        let store = MemoryStore::new(manifest.clone(), empty_package(&root));
        let loaded = store.load_manifest().unwrap();
        assert_eq!(
            crate::container_service::resolve_root_container(&store, &loaded).unwrap(),
            crate::container_service::resolve_root_container(&store, &manifest).unwrap()
        );
        // MemoryStore::new supplies a canonical repositoryId when the manifest has none.
        let mut expected = manifest.extra.clone();
        expected
            .entry("repositoryId".to_string())
            .or_insert_with(|| serde_json::json!(super::memory::MEMORY_STORE_REPOSITORY_ID));
        assert_eq!(loaded.extra, expected);
    }

    #[test]
    fn memory_store_save_and_load_instance_json() {
        let root = std::path::PathBuf::from("/fake");
        let store = MemoryStore::new(minimal_manifest(&root), empty_package(&root));
        let value = serde_json::json!({ "instanceId": "abc-123", "title": "Test" });
        store
            .save_instance_json("notes/test-note.json", &value)
            .unwrap();
        let loaded = store.load_instance_json("notes/test-note.json").unwrap();
        assert_eq!(loaded["instanceId"], "abc-123");
    }

    // --- ADR-049 write recorder ---

    fn mem_file_store() -> FileStore {
        FileStore::from_vfs(Rc::new(MemVfs::new()))
    }

    fn entry(target: ChangeTarget, id: &str, kind: ChangeKind) -> ChangeEntry {
        ChangeEntry {
            target,
            id: id.into(),
            kind,
            ends: ChangedEnds::default(),
        }
    }

    #[test]
    fn recorder_reports_create_update_delete_and_coalesces() {
        let store = mem_file_store();
        store.set_change_recording(true);
        let clone = store.clone();
        let rec = serde_json::json!({ "instanceId": "r1" });
        store
            .save_instance_json("records/tier-2/r1.json", &rec)
            .unwrap();
        // created then updated stays created (clones share the buffer)
        clone
            .save_instance_json("records/tier-2/r1.json", &rec)
            .unwrap();
        store
            .save_instance_json(
                "relations/x.json",
                &serde_json::json!({ "relationId": "x" }),
            )
            .unwrap();
        store
            .save_instance_json(
                "containers/c.json",
                &serde_json::json!({ "containerId": "c" }),
            )
            .unwrap();
        // not an instance/relation/container path, and no id: unrecorded
        store
            .save_instance_json("package/p.json", &serde_json::json!({ "id": "p" }))
            .unwrap();
        store
            .save_instance_json("records/tier-2/noid.json", &serde_json::json!({}))
            .unwrap();
        assert_eq!(
            store.drain_changes(),
            vec![
                entry(ChangeTarget::Instance, "r1", ChangeKind::Created),
                entry(ChangeTarget::Relation, "x", ChangeKind::Created),
                entry(ChangeTarget::Container, "c", ChangeKind::Created),
            ]
        );
        assert!(store.drain_changes().is_empty(), "drain empties the buffer");

        store
            .save_instance_json("records/tier-2/r1.json", &rec)
            .unwrap();
        store.delete_instance_file("relations/x.json").unwrap();
        assert_eq!(
            store.drain_changes(),
            vec![
                entry(ChangeTarget::Instance, "r1", ChangeKind::Updated),
                entry(ChangeTarget::Relation, "x", ChangeKind::Deleted),
            ]
        );

        // created then deleted at the same path in one window never existed: dropped
        store
            .save_instance_json(
                "records/tier-2/t.json",
                &serde_json::json!({ "instanceId": "t" }),
            )
            .unwrap();
        store.delete_instance_file("records/tier-2/t.json").unwrap();
        assert_eq!(store.drain_changes(), vec![]);
        // path move, new path written first then old removed: the id survives
        store
            .save_instance_json(
                "records/tier-2/n1.json",
                &serde_json::json!({ "instanceId": "n" }),
            )
            .unwrap();
        store.drain_changes();
        store
            .save_instance_json(
                "records/tier-2/n2.json",
                &serde_json::json!({ "instanceId": "n" }),
            )
            .unwrap();
        store
            .delete_instance_file("records/tier-2/n1.json")
            .unwrap();
        assert_eq!(
            store.drain_changes(),
            vec![entry(ChangeTarget::Instance, "n", ChangeKind::Updated)]
        );
        store
            .save_instance_json(
                "records/tier-2/m1.json",
                &serde_json::json!({ "instanceId": "m" }),
            )
            .unwrap();
        store.drain_changes();
        store
            .delete_instance_file("records/tier-2/m1.json")
            .unwrap();
        store
            .save_instance_json(
                "records/tier-2/m2.json",
                &serde_json::json!({ "instanceId": "m" }),
            )
            .unwrap();
        assert_eq!(
            store.drain_changes(),
            vec![entry(ChangeTarget::Instance, "m", ChangeKind::Updated)]
        );
        // removing an absent / id-less file records nothing
        let _ = store.delete_instance_file("records/tier-2/absent.json");
        assert!(store.drain_changes().is_empty());
        store.set_change_recording(false);
        store
            .save_instance_json(
                "records/tier-2/q.json",
                &serde_json::json!({ "instanceId": "q" }),
            )
            .unwrap();
        assert!(
            store.drain_changes().is_empty(),
            "off by default / when disabled"
        );
    }

    #[test]
    fn recorder_is_empty_when_epoch_unmoved() {
        let store = mem_file_store();
        store
            .save_instance_json(
                "records/tier-2/a.json",
                &serde_json::json!({ "instanceId": "a" }),
            )
            .unwrap();
        store.drain_changes();
        let e = store.write_epoch();
        let _ = store.load_instance_json("records/tier-2/a.json").unwrap();
        assert_eq!(store.write_epoch(), e);
        assert!(store.drain_changes().is_empty());
    }

    /// Guard (ADR-049): every Vfs mutation must pass through the three recording
    /// wrappers, or the recorder (and the epoch) would miss it.
    #[test]
    fn no_vfs_mutation_bypasses_the_wrappers() {
        let src = include_str!("store.rs");
        let prod = &src[..src.find("#[cfg(test)]\nmod tests").expect("tests module")];
        for needle in [
            "self.vfs.write(",
            "self.vfs.remove(",
            "self.vfs.create_dir_all(",
        ] {
            assert_eq!(
                prod.matches(needle).count(),
                1,
                "{needle} must appear only in its wrapper"
            );
        }
    }

    #[test]
    fn memory_store_delete_instance_removes_key() {
        let root = std::path::PathBuf::from("/fake");
        let store = MemoryStore::new(minimal_manifest(&root), empty_package(&root));
        let value = serde_json::json!({ "instanceId": "to-delete" });
        store
            .save_instance_json("notes/to-delete.json", &value)
            .unwrap();
        store.delete_instance_file("notes/to-delete.json").unwrap();
        let result = store.load_instance_json("notes/to-delete.json");
        assert!(result.is_err());
    }

    #[test]
    fn memory_store_list_instance_files_direct_children_only() {
        let root = std::path::PathBuf::from("/fake");
        let store = MemoryStore::new(minimal_manifest(&root), empty_package(&root));
        let v = serde_json::json!({});
        store
            .save_instance_json("records/notes/a.json", &v)
            .unwrap();
        store
            .save_instance_json("records/notes/b.json", &v)
            .unwrap();
        // nested — must NOT appear when listing records/notes
        store
            .save_instance_json("records/notes/subdir/c.json", &v)
            .unwrap();
        // sibling directory — must NOT appear
        store
            .save_instance_json("records/other/d.json", &v)
            .unwrap();

        let mut files = store.list_instance_files("records/notes").unwrap();
        files.sort();
        assert_eq!(
            files,
            vec![
                "records/notes/a.json".to_string(),
                "records/notes/b.json".to_string(),
            ]
        );
    }

    // --- Container store tests ---

    fn minimal_container_for_store(id: &str, title: &str) -> srs_core::types::container::Container {
        srs_core::types::container::Container {
            container_id: id.to_string(),
            title: title.to_string(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            tags: None,
            member_instance_ids: None,
            child_container_ids: None,
            created_at: None,
            updated_at: None,
            meta: None,
            identity_instance_id: None,
            anchor_instance_id: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn memory_store_container_operations_are_addressed_by_logical_id() {
        // RFC-038: MemoryStore's save/load/delete_container fell through to the shared
        // catalog-backed trait defaults (store.rs's `catalog_file_container_locator`),
        // which derive a collision-safe `containers/{slug}-{id8}.json` locator rather
        // than the old bespoke `containers/{container_id}.json` MemoryStore used to
        // write directly — the locator is adapter-private ([R23]); logical-id addressing
        // via load_container is the only contract callers may rely on.
        let store = MemoryStore::default();
        let container =
            minimal_container_for_store("00000000-0000-4000-8000-000000000c11", "Sprint 1");

        store.save_container(&container).unwrap();

        // Load back via logical ID
        let loaded = store
            .load_container("00000000-0000-4000-8000-000000000c11")
            .unwrap();
        assert_eq!(loaded.container_id, "00000000-0000-4000-8000-000000000c11");
        assert_eq!(loaded.title, "Sprint 1");

        // The catalog resolves the same logical id back to whatever locator was chosen —
        // proves the container is discoverable without callers needing to know the path.
        let cat = store.catalog().unwrap();
        let entry = cat
            .containers
            .iter()
            .find(|e| e.id == "00000000-0000-4000-8000-000000000c11")
            .expect("container discoverable via the catalog");
        store
            .load_instance_json(entry.locator.as_deref().unwrap())
            .expect("container body loads at its catalog locator");
    }

    #[test]
    fn memory_store_container_summaries_reflects_saves() {
        let store = MemoryStore::default();
        for i in 1..=3u32 {
            store
                .save_container(&minimal_container_for_store(
                    &format!("00000000-0000-4000-8000-00000000c1d{i}"),
                    &format!("Container {i}"),
                ))
                .unwrap();
        }
        let summaries = store.list_container_summaries().unwrap();
        assert_eq!(summaries.len(), 3);
        assert!(summaries
            .iter()
            .any(|(id, _)| id == "00000000-0000-4000-8000-00000000c1d1"));
        assert!(summaries
            .iter()
            .any(|(id, _)| id == "00000000-0000-4000-8000-00000000c1d2"));
        assert!(summaries
            .iter()
            .any(|(id, _)| id == "00000000-0000-4000-8000-00000000c1d3"));
    }

    #[test]
    fn memory_store_delete_container_removes_entry() {
        let store = MemoryStore::default();
        store
            .save_container(&minimal_container_for_store(
                "00000000-0000-4000-8000-0000000000de",
                "Delete Me",
            ))
            .unwrap();

        store
            .delete_container("00000000-0000-4000-8000-0000000000de")
            .unwrap();

        let err = store
            .load_container("00000000-0000-4000-8000-0000000000de")
            .unwrap_err();
        assert!(
            matches!(err, RepositoryError::ContainerNotFound { .. }),
            "should get ContainerNotFound after delete"
        );
        let summaries = store.list_container_summaries().unwrap();
        assert!(
            !summaries
                .iter()
                .any(|(id, _)| id == "00000000-0000-4000-8000-0000000000de"),
            "summary index should not contain deleted container"
        );
    }

    #[test]
    fn memory_store_delete_container_missing_returns_not_found() {
        let store = MemoryStore::default();
        let err = store.delete_container("nonexistent").unwrap_err();
        assert!(matches!(err, RepositoryError::ContainerNotFound { .. }));
    }

    // ADR-007 entity-vs-index ordering tests retired by RFC-038 Phase 3:
    // container/instance saves no longer write any index.

    // --- Instance store tests (ADR-042) ---

    fn minimal_record_for_store(id: &str, type_name: &str, tags: Option<Vec<String>>) -> Record {
        Record {
            created_by: None,
            field_meta: None,
            instance_id: id.to_string(),
            type_id: "type-xyz-0001".to_string(),
            type_version: 1,
            type_namespace: "com.example".to_string(),
            type_name: type_name.to_string(),
            field_values: FieldValues::new(),
            lifecycle_state: None,
            tags,
            created_at: None,
            updated_at: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    fn minimal_note_for_store(id: &str, title: &str, tags: Option<Vec<String>>) -> Note {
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

    #[test]
    fn save_record_roundtrip_by_id_across_stores() {
        let store = MemoryStore::empty();
        let rec = minimal_record_for_store(
            "00000001-aaaa-4000-8000-000000000001",
            "Decision",
            Some(vec!["u".into()]),
        );
        store.save_record(&rec).unwrap();

        let loaded = store
            .load_record_by_id("00000001-aaaa-4000-8000-000000000001")
            .unwrap();
        assert_eq!(loaded.instance_id, "00000001-aaaa-4000-8000-000000000001");
        assert_eq!(loaded.type_name, "Decision");

        // memory -> file
        let temp = tempfile::TempDir::new().unwrap();
        let file_store = FileStore::new(temp.path());
        crate::repository_portability::copy_repository(&store, &file_store).unwrap();
        let from_file = file_store
            .load_record_by_id("00000001-aaaa-4000-8000-000000000001")
            .unwrap();
        assert_eq!(
            from_file.instance_id,
            "00000001-aaaa-4000-8000-000000000001"
        );
        assert_eq!(from_file.type_name, "Decision");
    }

    #[test]
    fn save_note_roundtrip_by_id_across_stores() {
        let store = MemoryStore::empty();
        let note = minimal_note_for_store("00000002-bbbb-4000-8000-000000000002", "My Note", None);
        store.save_note(&note).unwrap();

        let loaded = store
            .load_note_by_id("00000002-bbbb-4000-8000-000000000002")
            .unwrap();
        assert_eq!(loaded.instance_id, "00000002-bbbb-4000-8000-000000000002");
        assert_eq!(loaded.title.as_deref(), Some("My Note"));

        // note is Tier 0
        let r = store
            .find_instance("00000002-bbbb-4000-8000-000000000002")
            .unwrap()
            .unwrap();
        assert_eq!(r.tier, 0);

        let temp = tempfile::TempDir::new().unwrap();
        let file_store = FileStore::new(temp.path());
        crate::repository_portability::copy_repository(&store, &file_store).unwrap();
        let from_file = file_store
            .load_note_by_id("00000002-bbbb-4000-8000-000000000002")
            .unwrap();
        assert_eq!(from_file.title.as_deref(), Some("My Note"));
    }

    // --- Standalone relation objects (RFC-038 Change E) ---

    fn minimal_relation_for_store(id: &str) -> srs_core::types::relation::Relation {
        srs_core::types::relation::Relation {
            source_repository_id: None,
            target_repository_id: None,
            created_by: None,
            relation_id: id.to_string(),
            relation_type: "precedes".to_string(),
            source_instance_id: "aaaa0001-0000-4000-a000-000000000001".to_string(),
            target_instance_id: "aaaa0002-0000-4000-a000-000000000002".to_string(),
            created_at: Some("2026-01-01T00:00:00Z".to_string()),
            notes: None,
            source_refs: None,
            meta: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn save_relation_roundtrip_across_stores() {
        // memory
        let store = MemoryStore::empty();
        let rel = minimal_relation_for_store("d0000001-0000-4000-a000-000000000001");
        store.save_relation(&rel).unwrap();
        let loaded = store
            .load_relation("d0000001-0000-4000-a000-000000000001")
            .unwrap();
        assert_eq!(loaded, rel);

        // file
        let temp = tempfile::TempDir::new().unwrap();
        let file_store = FileStore::new(temp.path());
        file_store.save_relation(&rel).unwrap();
        let from_file = file_store
            .load_relation("d0000001-0000-4000-a000-000000000001")
            .unwrap();
        assert_eq!(from_file, rel);
        // one object per file, at the derived locator, with the pinned $schema
        let raw = file_store
            .load_relations_json("relations/d0000001-0000-4000-a000-000000000001.json")
            .unwrap();
        assert_eq!(
            raw.get("$schema").and_then(|v| v.as_str()),
            Some(RELATION_OBJECT_SCHEMA_URL)
        );
        assert_eq!(
            store.list_relations().unwrap(),
            file_store.list_relations().unwrap()
        );
    }

    #[test]
    fn relation_id_must_be_canonical_lowercase_uuid() {
        // The relationId is a filename component: a non-UUID id is a
        // path-traversal write primitive. Strict rejection on save/load/delete.
        let store = MemoryStore::empty();
        let uuid = "d0000001-0000-4000-a000-000000000001";
        for bad in [
            "../manifest",                            // traversal
            "..",                                     // traversal
            "a/b",                                    // slash — breaks [R11] by construction
            "D0000001-0000-4000-A000-000000000001",   // uppercase
            "{d0000001-0000-4000-a000-000000000001}", // braced
            "d000000100004000a000000000000001",       // simple (no hyphens)
            "",                                       // empty
            "not-a-uuid",
        ] {
            let mut rel = minimal_relation_for_store(uuid);
            rel.relation_id = bad.to_string();
            assert!(
                matches!(
                    store.save_relation(&rel),
                    Err(RepositoryError::InvalidRelationId { .. })
                ),
                "save must reject relationId {bad:?}"
            );
            assert!(
                matches!(
                    store.load_relation(bad),
                    Err(RepositoryError::InvalidRelationId { .. })
                ),
                "load must reject relationId {bad:?}"
            );
            assert!(
                matches!(
                    store.delete_relation(bad),
                    Err(RepositoryError::InvalidRelationId { .. })
                ),
                "delete must reject relationId {bad:?}"
            );
        }
        // The canonical form itself is accepted.
        store
            .save_relation(&minimal_relation_for_store(uuid))
            .unwrap();
    }

    #[test]
    fn traversal_relation_id_cannot_touch_manifest_on_disk() {
        // Live regression for the demonstrated attack: relationId "../manifest"
        // must neither replace nor delete manifest.json on a real FileStore.
        let temp = tempfile::TempDir::new().unwrap();
        let file_store = FileStore::new(temp.path());
        let manifest = Manifest::default();
        file_store.save_manifest(&manifest).unwrap();
        let manifest_before = std::fs::read_to_string(temp.path().join("manifest.json")).unwrap();

        let mut rel = minimal_relation_for_store("d0000001-0000-4000-a000-000000000001");
        rel.relation_id = "../manifest".to_string();
        assert!(file_store.save_relation(&rel).is_err());
        assert!(file_store.delete_relation("../manifest").is_err());

        let manifest_after = std::fs::read_to_string(temp.path().join("manifest.json")).unwrap();
        assert_eq!(
            manifest_before, manifest_after,
            "manifest.json must be untouched by the traversal attempt"
        );
    }

    #[test]
    fn load_relation_filename_mismatch_is_error() {
        // [R11]: the in-file relationId is authoritative; a disagreeing filename is
        // an error naming both.
        let store = MemoryStore::empty();
        let rel = minimal_relation_for_store("d0000001-0000-4000-a000-00000000000b");
        let mut value = serde_json::to_value(&rel).unwrap();
        value.as_object_mut().unwrap().insert(
            "$schema".to_string(),
            serde_json::json!(RELATION_OBJECT_SCHEMA_URL),
        );
        store
            .save_relations_json(
                "relations/d0000001-0000-4000-a000-00000000000a.json",
                &value,
            )
            .unwrap();

        let err = store
            .load_relation("d0000001-0000-4000-a000-00000000000a")
            .unwrap_err();
        assert!(
            matches!(err, RepositoryError::RelationFilenameMismatch { .. }),
            "expected RelationFilenameMismatch, got {err:?}"
        );
        assert_eq!(err.code(), "relation-filename-mismatch");
        let details = err.report().details.expect("structured details");
        assert!(details["path"]
            .as_str()
            .unwrap()
            .contains("d0000001-0000-4000-a000-00000000000a"));
        assert_eq!(
            details["fileRelationId"],
            "d0000001-0000-4000-a000-00000000000b"
        );

        let list_err = store.list_relations().unwrap_err();
        assert!(matches!(
            list_err,
            RepositoryError::RelationFilenameMismatch { .. }
        ));
    }

    #[test]
    fn load_relation_missing_schema_is_error() {
        let store = MemoryStore::empty();
        let rel = minimal_relation_for_store("d0000001-0000-4000-a000-00000000000c");
        let value = serde_json::to_value(&rel).unwrap();
        store
            .save_relations_json(
                "relations/d0000001-0000-4000-a000-00000000000c.json",
                &value,
            )
            .unwrap();
        let err = store
            .load_relation("d0000001-0000-4000-a000-00000000000c")
            .unwrap_err();
        assert!(
            matches!(err, RepositoryError::SchemaValidation { .. }),
            "expected SchemaValidation for missing $schema, got {err:?}"
        );
    }

    #[test]
    fn list_relations_skips_collection_files_and_sorts() {
        let store = MemoryStore::empty();
        // A collection file must not be treated as a relation object.
        store
            .save_relations_json(
                "relations/relations-collection.json",
                &serde_json::json!({ "relations": [] }),
            )
            .unwrap();
        let b = minimal_relation_for_store("d0000002-0000-4000-a000-000000000002");
        let a = minimal_relation_for_store("d0000001-0000-4000-a000-000000000001");
        store.save_relation(&b).unwrap();
        store.save_relation(&a).unwrap();

        let listed = store.list_relations().unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|r| r.relation_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "d0000001-0000-4000-a000-000000000001",
                "d0000002-0000-4000-a000-000000000002"
            ],
            "ascending byte-wise relationId order"
        );
    }

    #[test]
    fn delete_relation_removes_only_its_file() {
        let store = MemoryStore::empty();
        let a = minimal_relation_for_store("d0000001-0000-4000-a000-000000000001");
        let b = minimal_relation_for_store("d0000002-0000-4000-a000-000000000002");
        store.save_relation(&a).unwrap();
        store.save_relation(&b).unwrap();

        store
            .delete_relation("d0000001-0000-4000-a000-000000000001")
            .unwrap();
        let listed = store.list_relations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].relation_id,
            "d0000002-0000-4000-a000-000000000002"
        );

        let err = store
            .delete_relation("d0000001-0000-4000-a000-000000000001")
            .unwrap_err();
        assert!(matches!(err, RepositoryError::RelationNotFound { .. }));
    }

    #[test]
    fn save_record_existing_id_preserves_path() {
        // Existing-id save overwrites at the existing catalog locator (no rename on slug change).
        let store = MemoryStore::empty();
        let rec =
            minimal_record_for_store("00000003-cccc-4000-8000-000000000003", "OldTypeName", None);
        store.save_record(&rec).unwrap();
        let locator1 = store
            .catalog()
            .unwrap()
            .instances
            .iter()
            .find(|e| e.id == "00000003-cccc-4000-8000-000000000003")
            .unwrap()
            .locator
            .clone();

        // Type-version migration changes type_name (hence the slug) — path must NOT change.
        let mut rec2 = rec.clone();
        rec2.type_name = "BrandNewTypeName".to_string();
        rec2.tags = Some(vec!["added".to_string()]);
        store.save_record(&rec2).unwrap();

        let locator2 = store
            .catalog()
            .unwrap()
            .instances
            .iter()
            .find(|e| e.id == "00000003-cccc-4000-8000-000000000003")
            .unwrap()
            .locator
            .clone();
        assert_eq!(
            locator2, locator1,
            "existing-id save must not rename the file"
        );
        // Catalog-derived (find_instance) tags refreshed from the entity body.
        let refreshed = store
            .find_instance("00000003-cccc-4000-8000-000000000003")
            .unwrap()
            .unwrap();
        assert_eq!(refreshed.tags, vec!["added".to_string()]);
    }

    // save_record_file_first_failed_index_leaves_orphaned_data_safe retired by
    // RFC-038 Phase 3: instance saves no longer write any index entry.

    #[test]
    fn delete_instance_index_first_and_not_found() {
        let store = MemoryStore::empty();
        let rec = minimal_record_for_store("00000005-eeee-4000-8000-000000000005", "Thing", None);
        store.save_record(&rec).unwrap();
        assert!(store
            .find_instance("00000005-eeee-4000-8000-000000000005")
            .unwrap()
            .is_some());

        store
            .delete_instance("00000005-eeee-4000-8000-000000000005")
            .unwrap();
        assert!(store
            .find_instance("00000005-eeee-4000-8000-000000000005")
            .unwrap()
            .is_none());
        assert!(
            store
                .load_record_by_id("00000005-eeee-4000-8000-000000000005")
                .is_err(),
            "loading a deleted instance must error"
        );

        // Unknown id -> InstanceNotFound.
        assert!(matches!(
            store.delete_instance("does-not-exist"),
            Err(RepositoryError::InstanceNotFound { .. })
        ));
    }

    #[test]
    fn list_instances_filters_by_tier_and_tag_from_index() {
        let store = MemoryStore::empty();
        store
            .save_record(&minimal_record_for_store(
                "00000006-ffff-4000-8000-000000000006",
                "R",
                Some(vec!["alpha".to_string()]),
            ))
            .unwrap();
        store
            .save_note(&minimal_note_for_store(
                "00000007-0000-4000-8000-000000000007",
                "N",
                Some(vec!["beta".to_string()]),
            ))
            .unwrap();

        let all = store.list_instances(&InstanceQuery::default()).unwrap();
        assert_eq!(all.len(), 2, "default query returns every instance");

        let tier2 = store
            .list_instances(&InstanceQuery {
                tier: Some(2),
                tag: None,
            })
            .unwrap();
        assert_eq!(tier2.len(), 1);
        assert_eq!(tier2[0].instance_id, "00000006-ffff-4000-8000-000000000006");

        let tagged = store
            .list_instances(&InstanceQuery {
                tier: None,
                tag: Some("beta".to_string()),
            })
            .unwrap();
        assert_eq!(tagged.len(), 1);
        assert_eq!(
            tagged[0].instance_id,
            "00000007-0000-4000-8000-000000000007"
        );
        assert_eq!(tagged[0].tier, 0);
    }

    #[test]
    fn load_note_by_id_validates_note_body() {
        // Read-side parity with loader::load_note (arch-review finding): an invalid
        // note body (duplicate section names) must surface NoteValidation on load,
        // not be silently accepted.
        let store = MemoryStore::empty();
        let mut note =
            minimal_note_for_store("00000009-2222-4000-8000-000000000009", "Dup Sections", None);
        let section = srs_core::types::note::NoteSection {
            name: "s1".to_string(),
            label: None,
            content: "a".to_string(),
            content_hint: None,
            tags: None,
        };
        note.sections = vec![section.clone(), section];
        // Bypass write-side validation deliberately: write the invalid body via the
        // typed save (save_note does not validate; creation-time validation lives in
        // note_service::create).
        store.save_note(&note).unwrap();

        let err = store
            .load_note_by_id("00000009-2222-4000-8000-000000000009")
            .unwrap_err();
        assert!(
            matches!(err, RepositoryError::NoteValidation { .. }),
            "invalid note body must fail load with NoteValidation, got: {err:?}"
        );
    }

    #[test]
    fn find_instance_returns_tier_or_none() {
        let store = MemoryStore::empty();
        store
            .save_record(&minimal_record_for_store(
                "00000008-1111-4000-8000-000000000008",
                "R",
                None,
            ))
            .unwrap();
        let found = store
            .find_instance("00000008-1111-4000-8000-000000000008")
            .unwrap();
        assert_eq!(found.map(|r| r.tier), Some(2));
        assert!(store.find_instance("missing").unwrap().is_none());
    }

    // --- Package boundary tests ---

    #[test]
    fn memory_store_save_field_uses_package_prefix_key() {
        // This test is load-bearing: it proves MemoryStore stores fields at
        // "package/fields/..." rather than bare "fields/...", which is the key
        // invariant that makes resolve_definition_owner work correctly.
        use crate::package_service::create_field;
        use srs_core::types::field::{AiGuidance, Field, FieldType};

        let store = MemoryStore::default();
        let field = Field {
            schema: None,
            id: "00000000-0000-0000-0000-aabbccddee01".to_string(),
            namespace: "com.test".to_string(),
            name: "my-field".to_string(),
            version: 1,
            field_type: FieldType::string(),
            description: String::new(),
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
        };
        create_field(&store, field).unwrap();

        let data = store.all_data();
        // Must have a key under "package/fields/..."
        let has_package_prefix = data
            .keys()
            .any(|k| k.starts_with("package/fields/") && k.contains("my-field"));
        assert!(
            has_package_prefix,
            "field should be stored at package/fields/... but keys were: {:?}",
            data.keys().collect::<Vec<_>>()
        );
        // Must NOT have a bare "fields/..." key
        let has_bare = data
            .keys()
            .any(|k| k.starts_with("fields/") && k.contains("my-field"));
        assert!(!has_bare, "field should not be stored at bare fields/...");
    }

    #[test]
    fn memory_store_list_package_boundaries_returns_primary() {
        let store = MemoryStore::default();
        let boundaries = store.list_package_boundaries().unwrap();
        assert_eq!(boundaries.len(), 1);
        assert!(
            boundaries[0].selector.is_none(),
            "primary boundary has None selector"
        );
    }

    #[test]
    fn memory_store_register_sub_package_adds_to_boundaries() {
        let store = MemoryStore::default();
        store
            .register_package_boundary(&Some("pkg/ext".to_string()))
            .unwrap();
        let boundaries = store.list_package_boundaries().unwrap();
        assert_eq!(boundaries.len(), 2);
        let has_ext = boundaries
            .iter()
            .any(|b| b.selector == Some("pkg/ext".to_string()));
        assert!(has_ext, "sub-package boundary should be registered");
    }

    #[test]
    fn memory_store_add_definition_to_boundary_updates_paths() {
        use crate::package_types::DefinitionKind;

        let store = MemoryStore::default();
        store
            .add_definition_to_boundary(&None, DefinitionKind::Field, "fields/foo.json")
            .unwrap();
        let boundary = store.load_package_boundary(&None).unwrap();
        assert!(
            boundary
                .field_paths
                .contains(&"fields/foo.json".to_string()),
            "field path should appear in primary boundary field_paths"
        );
    }

    #[test]
    fn memory_store_resolve_definition_owner_primary() {
        use crate::package_types::DefinitionKind;
        use srs_core::types::field::{AiGuidance, Field, FieldType};

        let store = MemoryStore::default();
        let field_id = "00000000-0000-0000-0000-111111111111";
        let field = Field {
            schema: None,
            id: field_id.to_string(),
            namespace: "com.test".to_string(),
            name: "resolve-me".to_string(),
            version: 1,
            field_type: FieldType::string(),
            description: String::new(),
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
        };
        // Store field data at the primary package key
        store
            .add_definition_to_boundary(
                &None,
                DefinitionKind::Field,
                "fields/resolve-me-11111111.json",
            )
            .unwrap();
        store
            .save_instance_json(
                "package/fields/resolve-me-11111111.json",
                &serde_json::to_value(&field).unwrap(),
            )
            .unwrap();

        let owner = store
            .resolve_definition_owner(field_id, DefinitionKind::Field)
            .unwrap();
        assert!(owner.is_none(), "primary boundary owner should be None");
    }

    #[test]
    fn memory_store_resolve_definition_owner_sub_package() {
        use crate::package_types::DefinitionKind;
        use srs_core::types::field::{AiGuidance, Field, FieldType};

        let store = MemoryStore::default();
        let selector = Some("pkg/ext".to_string());
        store.register_package_boundary(&selector).unwrap();

        let field_id = "00000000-0000-0000-0000-222222222222";
        let field = Field {
            schema: None,
            id: field_id.to_string(),
            namespace: "com.test".to_string(),
            name: "sub-field".to_string(),
            version: 1,
            field_type: FieldType::string(),
            description: String::new(),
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
        };
        store
            .add_definition_to_boundary(
                &selector,
                DefinitionKind::Field,
                "fields/sub-field-22222222.json",
            )
            .unwrap();
        store
            .save_instance_json(
                "pkg/ext/fields/sub-field-22222222.json",
                &serde_json::to_value(&field).unwrap(),
            )
            .unwrap();

        let owner = store
            .resolve_definition_owner(field_id, DefinitionKind::Field)
            .unwrap();
        assert_eq!(
            owner, selector,
            "sub-package owner should be Some(\"pkg/ext\")"
        );
    }

    #[test]
    fn file_store_package_boundary_maps_existing_layout() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();

        // Set up primary package
        std::fs::create_dir_all(root.join("package/fields")).unwrap();
        let manifest = serde_json::json!({
            "dataModelRevision": 2,
            "srsVersion": "2.0-draft",
            "repositoryId": "boundary-test",
            "namespace": "com.test",
            "packageRefs": [{"mode": "local", "path": "extensions/myext"}]
        });
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let primary_pkg = serde_json::json!({
            "id": "primary-pkg",
            "namespace": "com.test",
            "name": "primary",
            "version": "1.0.0",
            "fields": ["fields/field-aaa.json"],
            "types": [],
            "views": [],
            "compositions": []
        });
        std::fs::write(
            root.join("package/package.json"),
            serde_json::to_string_pretty(&primary_pkg).unwrap(),
        )
        .unwrap();

        // Set up sub-package
        std::fs::create_dir_all(root.join("extensions/myext")).unwrap();
        let sub_pkg = serde_json::json!({
            "id": "ext-pkg",
            "namespace": "com.test.ext",
            "name": "myext",
            "version": "0.1.0",
            "fields": [],
            "types": [],
            "views": [],
            "compositions": []
        });
        std::fs::write(
            root.join("extensions/myext/package.json"),
            serde_json::to_string_pretty(&sub_pkg).unwrap(),
        )
        .unwrap();

        std::fs::write(
            root.join("package/fields/field-aaa.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "id": "00000000-0000-4000-8000-0000000000aa", "namespace": "com.test",
                "name": "aaa", "version": 1, "description": "a",
                "aiGuidance": {"purpose": "a"}, "fieldType": {"datatype": "string"},
                "createdAt": "2026-01-01T00:00:00Z"
            }))
            .unwrap(),
        )
        .unwrap();
        crate::rfc052_root_container_migration_service::ladder_fixture(root).unwrap();
        let store = FileStore::new(root);
        let boundaries = store.list_package_boundaries().unwrap();
        assert_eq!(boundaries.len(), 2, "should have primary + 1 sub-package");

        let primary = boundaries.iter().find(|b| b.selector.is_none()).unwrap();
        assert_eq!(primary.id, "primary-pkg");
        assert_eq!(primary.field_paths, vec!["fields/field-aaa.json"]);

        let ext = boundaries
            .iter()
            .find(|b| b.selector == Some("extensions/myext".to_string()))
            .unwrap();
        assert_eq!(ext.id, "ext-pkg");
    }

    #[test]
    fn loaded_blueprint_source_package_filestore() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();

        // Primary package with one blueprint.
        std::fs::create_dir_all(root.join("package/blueprints")).unwrap();
        let manifest = serde_json::json!({
            "dataModelRevision": 2,
            "srsVersion": "2.0-draft",
            "repositoryId": "bp-prov-test",
            "namespace": "com.test",
            "packageRefs": [{"mode": "local", "path": "extensions/subpkg"}]
        });
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        let primary_pkg = serde_json::json!({
            "id": "primary-pkg",
            "namespace": "com.test",
            "name": "primary",
            "version": "1.0.0",
            "fields": [],
            "types": [],
            "views": [],
            "compositions": [],
            "blueprints": ["blueprints/root-bp.json"]
        });
        std::fs::write(
            root.join("package/package.json"),
            serde_json::to_string_pretty(&primary_pkg).unwrap(),
        )
        .unwrap();
        let root_bp = serde_json::json!({
            "id": "root-bp-001",
            "namespace": "com.test",
            "name": "Root Blueprint",
            "version": 1,
            "description": "Root package blueprint",
            "rootTypes": [],
            "createdAt": "2026-01-01T00:00:00Z"
        });
        std::fs::write(
            root.join("package/blueprints/root-bp.json"),
            serde_json::to_string_pretty(&root_bp).unwrap(),
        )
        .unwrap();

        // Sub-package with one blueprint.
        std::fs::create_dir_all(root.join("extensions/subpkg/blueprints")).unwrap();
        let sub_pkg = serde_json::json!({
            "id": "sub-pkg-001",
            "namespace": "com.test.ext",
            "name": "subpkg",
            "version": "1.0.0",
            "fields": [],
            "types": [],
            "views": [],
            "compositions": [],
            "blueprints": ["blueprints/sub-bp.json"]
        });
        std::fs::write(
            root.join("extensions/subpkg/package.json"),
            serde_json::to_string_pretty(&sub_pkg).unwrap(),
        )
        .unwrap();
        let sub_bp = serde_json::json!({
            "id": "sub-bp-002",
            "namespace": "com.test.ext",
            "name": "Sub Blueprint",
            "version": 1,
            "description": "Sub-package blueprint",
            "rootTypes": [],
            "createdAt": "2026-01-01T00:00:00Z"
        });
        std::fs::write(
            root.join("extensions/subpkg/blueprints/sub-bp.json"),
            serde_json::to_string_pretty(&sub_bp).unwrap(),
        )
        .unwrap();

        crate::rfc052_root_container_migration_service::ladder_fixture(root).unwrap();
        let store = FileStore::new(root);
        let package = store.load_package().unwrap();
        assert_eq!(package.blueprints.len(), 2);

        let root_loaded = package
            .blueprints
            .iter()
            .find(|lb| lb.blueprint.id == "root-bp-001")
            .expect("root blueprint must be present");
        assert_eq!(
            root_loaded.source_package, None,
            "root package blueprint must have source_package = None"
        );

        let sub_loaded = package
            .blueprints
            .iter()
            .find(|lb| lb.blueprint.id == "sub-bp-002")
            .expect("sub-package blueprint must be present");
        assert_eq!(
            sub_loaded.source_package,
            Some("extensions/subpkg".to_string()),
            "sub-package blueprint must carry source_package = Some(rel_path)"
        );
    }

    #[test]
    fn record_tier_dir_values() {
        let store = MemoryStore::empty();
        assert_eq!(store.record_tier_dir(RecordTier::Note), "records/notes");
        assert_eq!(store.record_tier_dir(RecordTier::Tier2), "records/tier-2");
    }

    // --- FailPoint smoke tests ---

    #[test]
    fn memory_store_save_manifest_fail_point_triggers_error() {
        use memory::FailPoint;
        let store = MemoryStore::empty();
        store.arm_fail_at(FailPoint::SaveManifest);
        let manifest = store.load_manifest().unwrap();
        let err = store.save_manifest(&manifest);
        assert!(
            matches!(err, Err(RepositoryError::Io { .. })),
            "armed SaveManifest should return Io error"
        );
        // One-shot: second call succeeds
        store
            .save_manifest(&manifest)
            .expect("fail point must be disarmed after first fire");
    }

    #[test]
    fn memory_store_delete_instance_file_fail_point_triggers_error() {
        use memory::FailPoint;
        let store = MemoryStore::empty();
        let path = "records/test.json";
        store
            .save_instance_json(path, &serde_json::json!({"x": 1}))
            .unwrap();
        store.arm_fail_at(FailPoint::DeleteInstanceFile);
        let err = store.delete_instance_file(path);
        assert!(
            matches!(err, Err(RepositoryError::Io { .. })),
            "armed DeleteInstanceFile should return Io error"
        );
        // One-shot: second call succeeds
        store
            .delete_instance_file(path)
            .expect("fail point must be disarmed after first fire");
    }

    #[test]
    fn memory_store_with_fail_at_builder_and_disarm() {
        use memory::FailPoint;
        // with_fail_at arms at construction time
        let store = MemoryStore::empty().with_fail_at(FailPoint::SaveManifest);
        let manifest = store.load_manifest().unwrap();
        let err = store.save_manifest(&manifest);
        assert!(
            matches!(err, Err(RepositoryError::Io { .. })),
            "with_fail_at should arm the point at construction"
        );
        // Re-arm then explicitly disarm — subsequent call must succeed
        store.arm_fail_at(FailPoint::SaveManifest);
        store.disarm_fail_at();
        store
            .save_manifest(&manifest)
            .expect("disarmed point must not fire");
    }

    #[test]
    fn memory_store_fail_point_does_not_cross_contaminate() {
        use memory::FailPoint;
        // Arming SaveManifest must not consume the point when delete_instance_file is called
        let store = MemoryStore::empty();
        let path = "records/cross.json";
        store
            .save_instance_json(path, &serde_json::json!({}))
            .unwrap();
        store.arm_fail_at(FailPoint::SaveManifest);
        // delete_instance_file does not match — point must survive
        store.delete_instance_file(path).unwrap();
        // save_manifest now fires the armed point
        let manifest = store.load_manifest().unwrap();
        let err = store.save_manifest(&manifest);
        assert!(
            matches!(err, Err(RepositoryError::Io { .. })),
            "SaveManifest point must still fire after a delete_instance_file call"
        );
    }

    #[test]
    fn binary_file_roundtrip_memory() {
        let store = MemoryStore::empty();
        let bytes = b"binary\x00\x01\x02\xffcontent";
        store
            .save_binary_file("source-documents/doc.pdf", bytes)
            .expect("save_binary_file must succeed on MemoryStore");
        let loaded = store
            .load_binary_file("source-documents/doc.pdf")
            .expect("load_binary_file must return bytes that were saved");
        assert_eq!(loaded, bytes);
    }

    #[test]
    fn binary_file_roundtrip_memory_not_found() {
        let store = MemoryStore::empty();
        let err = store
            .load_binary_file("source-documents/absent.pdf")
            .expect_err("load_binary_file must return an error for absent path");
        assert!(
            err.is_not_found(),
            "absent binary file must return a not-found error, got: {err:?}"
        );
    }

    #[test]
    fn binary_file_roundtrip_file() {
        let temp = tempfile::TempDir::new().unwrap();
        write_minimal_file_repo(&temp);
        let store = FileStore::new(temp.path());
        let bytes = b"binary\x00\x01\x02\xffcontent";
        store
            .save_binary_file("source-documents/doc.pdf", bytes)
            .expect("save_binary_file must succeed on FileStore");
        let loaded = store
            .load_binary_file("source-documents/doc.pdf")
            .expect("load_binary_file must return bytes that were saved");
        assert_eq!(loaded, bytes);
    }

    #[test]
    fn binary_file_roundtrip_file_not_found() {
        let temp = tempfile::TempDir::new().unwrap();
        write_minimal_file_repo(&temp);
        let store = FileStore::new(temp.path());
        let err = store
            .load_binary_file("source-documents/absent.pdf")
            .expect_err("load_binary_file must return an error for absent path");
        assert!(
            err.is_not_found(),
            "absent binary file must return a not-found error, got: {err:?}"
        );
    }

    // --- Catalog memoization (srs-rust#1108) ---
    //
    // `catalog()`/`catalog_unchecked()` used to do a full walk-and-parse of
    // the corpus on every call, making per-node lookups (find_instance ->
    // catalog()) O(nodes x corpus). These tests prove (a) the cache is
    // actually used, and (b) every FileStore mutation shape invalidates it.

    /// Counts `list_recursive` calls (the single walk-entry-point `catalog`
    /// build hits, store.rs's `list_files_recursive` -> `Vfs::list_recursive`)
    /// while delegating everything else to an inner `Vfs`. A cache hit must
    /// not re-walk the tree, so repeated lookups should leave the count at 1.
    #[derive(Debug)]
    struct CountingVfs {
        inner: MemVfs,
        list_recursive_calls: std::cell::Cell<usize>,
        /// Reads of a file under `records/` — i.e. an actual instance parse.
        /// Used by srs-rust#1113's tree-walk test to prove `build_tree` reads
        /// each instance once, not once per visit.
        record_file_reads: std::cell::Cell<usize>,
    }

    impl CountingVfs {
        fn new(inner: MemVfs) -> Self {
            Self {
                inner,
                list_recursive_calls: std::cell::Cell::new(0),
                record_file_reads: std::cell::Cell::new(0),
            }
        }
    }

    impl crate::vfs::Vfs for CountingVfs {
        fn read_to_string(&self, rel: &str) -> Result<String, RepositoryError> {
            if rel.starts_with("records/") {
                self.record_file_reads.set(self.record_file_reads.get() + 1);
            }
            self.inner.read_to_string(rel)
        }
        fn read_bytes(&self, rel: &str) -> Result<Vec<u8>, RepositoryError> {
            self.inner.read_bytes(rel)
        }
        fn write(&self, rel: &str, bytes: &[u8]) -> Result<(), RepositoryError> {
            self.inner.write(rel, bytes)
        }
        fn remove(&self, rel: &str) -> Result<(), RepositoryError> {
            self.inner.remove(rel)
        }
        fn exists(&self, rel: &str) -> bool {
            self.inner.exists(rel)
        }
        fn is_dir(&self, rel: &str) -> bool {
            self.inner.is_dir(rel)
        }
        fn is_file(&self, rel: &str) -> bool {
            self.inner.is_file(rel)
        }
        fn byte_len(&self, rel: &str) -> Result<u64, RepositoryError> {
            self.inner.byte_len(rel)
        }
        fn list_dir(&self, rel: &str) -> Result<Vec<crate::vfs::VfsEntry>, RepositoryError> {
            self.inner.list_dir(rel)
        }
        fn list_recursive(&self, rel: &str) -> Vec<String> {
            self.list_recursive_calls
                .set(self.list_recursive_calls.get() + 1);
            self.inner.list_recursive(rel)
        }
        fn create_dir_all(&self, rel: &str) -> Result<(), RepositoryError> {
            self.inner.create_dir_all(rel)
        }
        fn check_dir_within_root(&self, rel: &str) -> Result<DirCheck, RepositoryError> {
            self.inner.check_dir_within_root(rel)
        }
        fn as_mem_snapshot(&self) -> Option<std::collections::BTreeMap<String, Vec<u8>>> {
            self.inner.as_mem_snapshot()
        }
    }

    /// A `package.json` that validates against `package-manifest.json`
    /// (unlike `write_minimal_file_repo`'s, which several tests below rely on
    /// staying schema-invalid-but-load_package-tolerant) — needed here because
    /// these tests exercise `catalog()`/`find_instance`, which run the
    /// stricter `build_checked` path.
    fn catalog_ready_package_json() -> serde_json::Value {
        serde_json::json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/package-manifest.json",
            "id": "test-pkg",
            "namespace": "com.test",
            "name": "test",
            "title": "Test Package",
            "description": "Catalog memoization test fixture package.",
            "status": "active",
            "version": "1.0.0",
            "createdAt": "2026-01-01T00:00:00Z",
            "fields": [],
            "types": [],
            "views": [],
            "compositions": []
        })
    }

    fn write_catalog_ready_file_repo(temp: &TempDir) {
        write_minimal_file_repo(temp);
        std::fs::write(
            temp.path().join("package/package.json"),
            serde_json::to_string_pretty(&catalog_ready_package_json()).unwrap(),
        )
        .unwrap();
    }

    fn minimal_mem_repo() -> MemVfs {
        let manifest = serde_json::json!({
            "dataModelRevision": 2,
            "srsVersion": "2.0-draft",
            "repositoryId": "00000000-0000-4000-8000-00000051ed00",
            "namespace": "com.test"
        });
        let mut files = std::collections::BTreeMap::new();
        files.insert(
            "manifest.json".to_string(),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        );
        files.insert(
            "package/package.json".to_string(),
            serde_json::to_vec_pretty(&catalog_ready_package_json()).unwrap(),
        );
        MemVfs::from_map(
            crate::rfc052_root_container_migration_service::ladder_fixture_tree(files).unwrap(),
        )
    }

    /// A cache hit hands out the memo itself, never a deep copy: per-id lookups
    /// (`load_record_by_id` once per listed record) cloned the whole catalog
    /// each, so listing a muSrs-sized repo by type cost ~120 ms in WASM.
    #[test]
    fn catalog_hit_shares_the_memo_instead_of_copying_it() {
        let store = FileStore::from_vfs(std::rc::Rc::new(minimal_mem_repo()));
        let a = store.catalog().unwrap();
        assert!(Rc::ptr_eq(&a, &store.catalog().unwrap()));
        let u = store.catalog_unchecked().unwrap();
        assert!(Rc::ptr_eq(&u, &store.catalog_unchecked().unwrap()));

        // A write still invalidates: the next read is a fresh snapshot, and a
        // snapshot held across the write keeps its old contents.
        let before = a.instances.len();
        store
            .save_record(&minimal_record_for_store(
                "10000000-0000-4000-8000-000000000002",
                "R",
                None,
            ))
            .unwrap();
        let c = store.catalog().unwrap();
        assert!(!Rc::ptr_eq(&a, &c));
        assert_eq!(a.instances.len(), before);
        assert_eq!(c.instances.len(), before + 1);
        assert!(!Rc::ptr_eq(&u, &store.catalog_unchecked().unwrap()));
    }

    #[test]
    fn catalog_is_memoized_across_repeated_lookups() {
        let counting = std::rc::Rc::new(CountingVfs::new(minimal_mem_repo()));
        let store = FileStore::from_vfs(counting.clone() as std::rc::Rc<dyn crate::vfs::Vfs>);

        store
            .save_record(&minimal_record_for_store(
                "10000000-0000-4000-8000-000000000001",
                "R",
                None,
            ))
            .unwrap();

        // The write above invalidates the cache it may have warmed; reset the
        // counter so this test measures only the read-side behaviour.
        counting.list_recursive_calls.set(0);

        for _ in 0..5 {
            let found = store
                .find_instance("10000000-0000-4000-8000-000000000001")
                .unwrap();
            assert!(found.is_some());
        }

        assert_eq!(
            counting.list_recursive_calls.get(),
            1,
            "5 repeated find_instance calls should build the catalog once and \
             serve the rest from the memoized cache"
        );
    }

    #[test]
    fn catalog_cache_invalidated_by_record_save() {
        let temp = tempfile::TempDir::new().unwrap();
        write_catalog_ready_file_repo(&temp);
        let store = FileStore::new(temp.path());

        // Warm the cache.
        assert!(store
            .find_instance("20000000-0000-4000-8000-000000000001")
            .unwrap()
            .is_none());

        store
            .save_record(&minimal_record_for_store(
                "20000000-0000-4000-8000-000000000001",
                "R",
                None,
            ))
            .unwrap();

        let found = store
            .find_instance("20000000-0000-4000-8000-000000000001")
            .unwrap();
        assert!(
            found.is_some(),
            "save_record must invalidate the memoized catalog so the next \
             lookup sees the new instance"
        );
    }

    /// srs-rust#1228: the discovery index memo dies with the catalog memo on any write.
    #[test]
    fn discovery_index_cache_invalidated_by_record_save() {
        #[derive(Debug)]
        struct Stub;
        impl crate::discovery_index::DiscoveryIndex for Stub {
            fn score(&self, _: &[String], c: &[&str]) -> Vec<f32> {
                vec![0.0; c.len()]
            }
            fn top_terms(&self, _: &str, _: usize) -> Option<Vec<String>> {
                None
            }
            fn token_document_fraction(&self, _: &str) -> f64 {
                0.0
            }
        }
        let temp = tempfile::TempDir::new().unwrap();
        write_catalog_ready_file_repo(&temp);
        let store = FileStore::new(temp.path());
        *store.discovery_index_cache().unwrap().borrow_mut() = Some(Rc::new(Stub));
        assert!(store.discovery_index_cache().unwrap().borrow().is_some());
        store
            .save_record(&minimal_record_for_store(
                "20000000-0000-4000-8000-000000000001",
                "R",
                None,
            ))
            .unwrap();
        assert!(store.discovery_index_cache().unwrap().borrow().is_none());
    }

    /// srs-rust#1057: clones share one VFS, so a write through one clone must
    /// invalidate the memoized catalog of every other clone.
    #[test]
    fn catalog_cache_invalidated_by_write_through_a_clone() {
        let temp = tempfile::TempDir::new().unwrap();
        write_catalog_ready_file_repo(&temp);
        let store = FileStore::new(temp.path());
        let clone = store.clone();
        let id = "20000000-0000-4000-8000-000000000001";

        // Warm both caches.
        assert!(store.find_instance(id).unwrap().is_none());
        assert!(clone.find_instance(id).unwrap().is_none());

        clone
            .save_record(&minimal_record_for_store(id, "R", None))
            .unwrap();

        assert!(store.find_instance(id).unwrap().is_some());
        assert!(clone.find_instance(id).unwrap().is_some());
    }

    #[test]
    fn catalog_cache_invalidated_by_instance_delete() {
        let temp = tempfile::TempDir::new().unwrap();
        write_catalog_ready_file_repo(&temp);
        let store = FileStore::new(temp.path());

        store
            .save_record(&minimal_record_for_store(
                "30000000-0000-4000-8000-000000000001",
                "R",
                None,
            ))
            .unwrap();

        // Warm the cache with the instance present.
        assert!(store
            .find_instance("30000000-0000-4000-8000-000000000001")
            .unwrap()
            .is_some());

        store
            .delete_instance("30000000-0000-4000-8000-000000000001")
            .unwrap();

        assert!(
            store
                .find_instance("30000000-0000-4000-8000-000000000001")
                .unwrap()
                .is_none(),
            "delete_instance must invalidate the memoized catalog so the \
             next lookup no longer sees the deleted instance"
        );
    }

    #[test]
    fn catalog_cache_invalidated_by_relation_save() {
        let temp = tempfile::TempDir::new().unwrap();
        write_catalog_ready_file_repo(&temp);
        let store = FileStore::new(temp.path());

        // minimal_relation_for_store's source/target must resolve, or
        // build_checked flags dangling-reference.
        store
            .save_record(&minimal_record_for_store(
                "aaaa0001-0000-4000-a000-000000000001",
                "R",
                None,
            ))
            .unwrap();
        store
            .save_record(&minimal_record_for_store(
                "aaaa0002-0000-4000-a000-000000000002",
                "R",
                None,
            ))
            .unwrap();

        // Warm the cache before the relation exists.
        let before = store.catalog().unwrap();
        assert!(before.relations.is_empty());

        store
            .save_relation(&minimal_relation_for_store(
                "40000000-0000-4000-a000-000000000001",
            ))
            .unwrap();

        let after = store.catalog().unwrap();
        assert_eq!(
            after.relations.len(),
            1,
            "save_relation must invalidate the memoized catalog so the next \
             catalog() call reflects the new relation"
        );
    }

    // --- tree_service header map (srs-rust#1113) ---

    /// Runs `build_tree` over a 4-instance corpus wired with the given
    /// `contains` edges and returns how many `records/` files were read from
    /// disk. Used to compare a plain 4-node chain (4 visits, no sharing)
    /// against a corpus where one node is reachable via two parents (5
    /// visits) — srs-rust#1113's shape.
    fn build_tree_record_reads(ids: [&str; 4], edges: &[(&str, &str)]) -> usize {
        let counting = std::rc::Rc::new(CountingVfs::new(minimal_mem_repo()));
        let store = FileStore::from_vfs(counting.clone() as std::rc::Rc<dyn crate::vfs::Vfs>);

        for id in ids {
            store
                .save_record(&minimal_record_for_store(id, "R", None))
                .unwrap();
        }
        for (i, (from, to)) in edges.iter().enumerate() {
            store
                .save_relation(&srs_core::types::relation::Relation {
                    source_repository_id: None,
                    target_repository_id: None,
                    created_by: None,
                    relation_id: format!("60000000-0000-4000-a000-{i:012}"),
                    relation_type: "contains".to_string(),
                    source_instance_id: from.to_string(),
                    target_instance_id: to.to_string(),
                    created_at: Some("2026-01-01T00:00:00Z".to_string()),
                    notes: None,
                    source_refs: None,
                    meta: None,
                    extra: Default::default(),
                })
                .unwrap();
        }

        // Reset the counter: the writes above (and any catalog build they
        // triggered) are setup, not the walk under test.
        counting.record_file_reads.set(0);

        crate::tree_service::build_tree(&store, crate::tree_service::TreeOptions::default())
            .unwrap();

        counting.record_file_reads.get()
    }

    /// Reproduces the srs-rust#1113 shape: a node reachable via more than one
    /// path (`root -> a -> shared`, `root -> b -> shared`) used to be
    /// re-parsed from disk once per incoming path — and, independently,
    /// every node's own file was re-parsed once per visit rather than once
    /// per `build_tree` call. Compares two 4-instance corpora that differ
    /// only in edge shape: a plain chain (4 visits total, no revisits) and
    /// the sharing DAG (5 visits total, `shared` visited twice). If the walk
    /// still read a file per visit, the sharing corpus would cost strictly
    /// more; with the header map it costs exactly the same, because reads
    /// scale with corpus size, not with how many paths (or how many times)
    /// the walk reaches a node.
    #[test]
    fn build_tree_reads_do_not_scale_with_shared_visit_count() {
        let root = "10000000-0000-4000-8000-000000000001";
        let a = "10000000-0000-4000-8000-000000000002";
        let b = "10000000-0000-4000-8000-000000000003";
        let c_or_shared = "10000000-0000-4000-8000-000000000004";

        let chain_reads = build_tree_record_reads(
            [root, a, b, c_or_shared],
            &[(root, a), (a, b), (b, c_or_shared)],
        );
        let shared_reads = build_tree_record_reads(
            [root, a, b, c_or_shared],
            &[(root, a), (root, b), (a, c_or_shared), (b, c_or_shared)],
        );

        assert_eq!(
            chain_reads, shared_reads,
            "read count must depend only on corpus size (4 instances), not \
             on how many paths (or times) the walk reaches a shared node — \
             a plain chain visits 4 times, the sharing DAG visits 5 times \
             (the shared node twice), but both must cost the same reads"
        );
    }

    /// srs-rust#1649: the package memo (and the label index built from it) is never served
    /// after a package write through another clone of the store.
    #[test]
    fn package_memo_follows_a_write_through_another_clone() {
        use crate::repository_lifecycle::{
            create_repository, InitializeRepositoryInput, PrimaryPackageMetadata,
            RepositoryMetadata,
        };
        let ui = FileStore::from_vfs(Rc::new(MemVfs::new()));
        create_repository(
            &ui,
            &InitializeRepositoryInput {
                repository: RepositoryMetadata {
                    repository_id: "16490000-0000-4000-8000-000000000101".to_string(),
                    namespace: "com.test.memo".to_string(),
                    srs_version: "2.0-draft".to_string(),
                    title: None,
                    description: None,
                },
                primary_package: PrimaryPackageMetadata {
                    id: "16490000-0000-4000-8000-000000000102".to_string(),
                    namespace: "com.test.memo".to_string(),
                    name: "primary".to_string(),
                    version: "1.0.0".to_string(),
                },
            },
        )
        .unwrap();
        let agent = ui.clone();
        assert_eq!(package_snapshot(&ui).unwrap().version, "1.0.0"); // warms the memo
        let mut json: serde_json::Value =
            serde_json::from_str(&agent.vfs.read_to_string("package/package.json").unwrap())
                .unwrap();
        json["version"] = "1.1.0".into();
        agent.save_package_json(&json).unwrap();
        assert_eq!(
            package_snapshot(&ui).unwrap().version,
            "1.1.0",
            "the memo served a package from before another clone's write"
        );
    }
}
