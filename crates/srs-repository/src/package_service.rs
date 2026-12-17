//! # Package Service
//!
//! Public API for field, type, and package definition operations. This module is the
//! sole entry point for all package-level logic. CLI handlers and future API handlers
//! must call these functions; they must not call internal helpers directly.
//!
//! ## Service boundary contract (ADR-010)
//!
//! - Every public function takes a typed input struct and returns a typed result struct.
//! - All validation and multi-step operations happen here.
//! - Functions marked `pub(crate)` are internal helpers; do not promote them to `pub`.
//!
//! ## Handler pattern
//!
//! ```rust,ignore
//! // CLI or API handler — this is the entire function body
//! let filter = FieldListFilter { namespace: ns, package: pkg };
//! let result = package_service::list_fields_filtered(store, filter)?;
//! output::ok("field list", result)
//! ```

use crate::error::RepositoryError;
use crate::package_types::{
    validate_package_selector, DefinitionKind, PackageBoundary, PackageSelector,
};
use crate::relation_service;
use crate::store::{inject_definition_schema, RepositoryStore};
use crate::validation::validate_definition_write_schema;
use crate::writer::new_instance_id;
use serde::{Deserialize, Serialize};
use srs_core::extensions::import_tracking::{
    ConflictState, DefinitionType, ImportMode, ImportRecord, ImportSummary,
};
use srs_core::types::field::{Field, FieldType};
use srs_core::types::record_type::RecordType;
use srs_core::types::relation_type_definition::{RelationTypeDefinition, RelationTypeStatus};
use srs_core::validation::relation_type_definition::validate_relation_type_definition;
use srs_schema::{SchemaRegistry, FIELD_SCHEMA_ID, RELATION_TYPE_SCHEMA_ID, TYPE_SCHEMA_ID};

/// Summary for field list operations
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldSummary {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    /// RFC-032 — the decomposed value type, carried whole. Clients present it;
    /// they do not re-derive semantics from a flattened string.
    pub field_type: FieldType,
    pub description: Option<String>,
    /// Boundary path of the package that owns this field.
    /// `None` = primary package (`package/`); `Some(path)` = sub-package path.
    pub source_package: Option<String>,
}

/// Summary for type list operations
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeSummary {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    pub description: Option<String>,
    pub field_count: usize,
    /// Correct on disk and returned by `type get`; carried here so the
    /// discovery ladder's list step can tell whether a type has an identity
    /// field without a `get` per type (srs-rust#958).
    pub identity_field_id: Option<String>,
    /// Same rationale as `identity_field_id` (srs-rust#958).
    pub lifecycle_ref: Option<String>,
    /// Boundary path of the package that owns this type.
    /// `None` = primary package (`package/`); `Some(path)` = sub-package path.
    pub source_package: Option<String>,
}

/// Metadata for a package boundary (primary or sub-package).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageBoundaryInfo {
    /// `None` for the primary package; `Some(path)` for sub-packages.
    pub boundary_path: Option<String>,
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
    pub field_count: usize,
    pub type_count: usize,
}

/// Result for get_field_by_id
#[derive(Debug, Clone)]
pub enum GetFieldResult {
    Found(Box<Field>),
    NotFound,
}

/// Result for get_type_by_id
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum GetTypeResult {
    Found(RecordType),
    NotFound,
}

/// Result for create_field
#[derive(Debug, Clone)]
pub struct CreateFieldResult {
    pub field: Field,
}

/// Result for update_field
#[derive(Debug, Clone)]
pub struct UpdateFieldResult {
    pub field: Field,
}

/// Result for delete_field
#[derive(Debug, Clone)]
pub struct DeleteFieldResult {
    pub id: String,
}

/// Result for create_type
#[derive(Debug, Clone)]
pub struct CreateTypeResult {
    pub record_type: RecordType,
}

/// Result for update_type
#[derive(Debug, Clone)]
pub struct UpdateTypeResult {
    pub record_type: RecordType,
}

/// Result for delete_type
#[derive(Debug, Clone)]
pub struct DeleteTypeResult {
    pub id: String,
}

/// List all fields across all package boundaries with source provenance.
pub fn list_fields(store: &dyn RepositoryStore) -> Result<Vec<FieldSummary>, RepositoryError> {
    list_fields_internal(store, None)
}

/// List fields filtered by namespace.
pub fn list_fields_by_namespace(
    store: &dyn RepositoryStore,
    namespace: &str,
) -> Result<Vec<FieldSummary>, RepositoryError> {
    let all = list_fields(store)?;
    Ok(all
        .into_iter()
        .filter(|f| f.namespace == namespace)
        .collect())
}

/// List fields belonging to a specific package boundary.
/// Pass `None` for the primary package; `Some(path)` for a sub-package.
pub fn list_fields_by_package(
    store: &dyn RepositoryStore,
    boundary_path: Option<&str>,
) -> Result<Vec<FieldSummary>, RepositoryError> {
    list_fields_internal(store, Some(boundary_path))
}

fn list_fields_internal(
    store: &dyn RepositoryStore,
    filter: Option<Option<&str>>,
) -> Result<Vec<FieldSummary>, RepositoryError> {
    // Build a map from field ID → boundary selector by walking each boundary
    let mut provenance: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();

    let boundaries = store.list_package_boundaries()?;
    for boundary in &boundaries {
        let prefix = match &boundary.selector {
            None => "package".to_string(),
            Some(p) => p.clone(),
        };
        for rel_path in &boundary.field_paths {
            let full = format!("{prefix}/{rel_path}");
            if let Ok(val) = store.load_instance_json(&full) {
                if let Some(id) = val["id"].as_str() {
                    provenance
                        .entry(id.to_string())
                        .or_insert_with(|| boundary.selector.clone());
                }
            }
        }
    }

    let package = store.load_package()?;
    let summaries = package
        .fields
        .iter()
        .filter(|f| match filter {
            None => true,
            Some(boundary) => provenance.get(&f.id).map(|p| p.as_deref()) == Some(boundary),
        })
        .map(|f| FieldSummary {
            id: f.id.clone(),
            namespace: f.namespace.clone(),
            name: f.name.clone(),
            version: f.version,
            field_type: f.field_type.clone(),
            description: if f.description.is_empty() {
                None
            } else {
                Some(f.description.clone())
            },
            source_package: provenance.get(&f.id).cloned().flatten(),
        })
        .collect();

    Ok(summaries)
}

/// Get a field by its ID
pub fn get_field_by_id(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetFieldResult, RepositoryError> {
    let package = store.load_package()?;

    match package.resolve_field(id) {
        Some(field) => Ok(GetFieldResult::Found(Box::new(field.clone()))),
        None => Ok(GetFieldResult::NotFound),
    }
}

/// List all types across all package boundaries with source provenance.
pub fn list_types(store: &dyn RepositoryStore) -> Result<Vec<TypeSummary>, RepositoryError> {
    list_types_internal(store, None)
}

/// List types filtered by namespace.
pub fn list_types_by_namespace(
    store: &dyn RepositoryStore,
    namespace: &str,
) -> Result<Vec<TypeSummary>, RepositoryError> {
    let all = list_types(store)?;
    Ok(all
        .into_iter()
        .filter(|t| t.namespace == namespace)
        .collect())
}

/// List types belonging to a specific package boundary.
/// Pass `None` for the primary package; `Some(path)` for a sub-package.
pub fn list_types_by_package(
    store: &dyn RepositoryStore,
    boundary_path: Option<&str>,
) -> Result<Vec<TypeSummary>, RepositoryError> {
    list_types_internal(store, Some(boundary_path))
}

fn list_types_internal(
    store: &dyn RepositoryStore,
    filter: Option<Option<&str>>,
) -> Result<Vec<TypeSummary>, RepositoryError> {
    let mut provenance: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();

    let boundaries = store.list_package_boundaries()?;
    for boundary in &boundaries {
        let prefix = match &boundary.selector {
            None => "package".to_string(),
            Some(p) => p.clone(),
        };
        for rel_path in &boundary.type_paths {
            let full = format!("{prefix}/{rel_path}");
            if let Ok(val) = store.load_instance_json(&full) {
                if let Some(id) = val["id"].as_str() {
                    provenance
                        .entry(id.to_string())
                        .or_insert_with(|| boundary.selector.clone());
                }
            }
        }
    }

    let package = store.load_package()?;
    let summaries = package
        .record_types
        .iter()
        .filter(|t| match filter {
            None => true,
            Some(boundary) => provenance.get(&t.id).map(|p| p.as_deref()) == Some(boundary),
        })
        .map(|t| TypeSummary {
            id: t.id.clone(),
            namespace: t.namespace.clone(),
            name: t.name.clone(),
            version: t.version,
            description: if t.description.is_empty() {
                None
            } else {
                Some(t.description.clone())
            },
            field_count: t.fields.len(),
            identity_field_id: t.identity_field_id.clone(),
            lifecycle_ref: t.lifecycle_ref.clone(),
            source_package: provenance.get(&t.id).cloned().flatten(),
        })
        .collect();

    Ok(summaries)
}

/// Filter options for listing fields
#[derive(Debug, Clone, Default)]
pub struct FieldListFilter {
    /// If Some, only return fields with this namespace.
    pub namespace: Option<String>,
    /// If Some, only return fields from this package boundary path
    /// (`None` string = primary package; `Some(path)` = sub-package).
    pub package: Option<Option<String>>,
}

/// Filter options for listing types
#[derive(Debug, Clone, Default)]
pub struct TypeListFilter {
    /// If Some, only return types with this namespace.
    pub namespace: Option<String>,
    /// If Some, only return types from this package boundary path.
    pub package: Option<Option<String>>,
}

/// Filter options for listing relation types
#[derive(Debug, Clone, Default)]
pub struct RelationTypeListFilter {
    /// If Some, only return relation types whose serialized status string matches.
    pub status: Option<String>,
}

/// Unified field listing function combining namespace and package filtering.
pub fn list_fields_filtered(
    store: &dyn RepositoryStore,
    filter: FieldListFilter,
) -> Result<Vec<FieldSummary>, RepositoryError> {
    let all = if let Some(boundary) = filter.package {
        list_fields_internal(store, Some(boundary.as_deref()))?
    } else {
        list_fields_internal(store, None)?
    };

    Ok(if let Some(ref ns) = filter.namespace {
        all.into_iter().filter(|f| &f.namespace == ns).collect()
    } else {
        all
    })
}

/// Unified type listing function combining namespace and package filtering.
pub fn list_types_filtered(
    store: &dyn RepositoryStore,
    filter: TypeListFilter,
) -> Result<Vec<TypeSummary>, RepositoryError> {
    let all = if let Some(boundary) = filter.package {
        list_types_internal(store, Some(boundary.as_deref()))?
    } else {
        list_types_internal(store, None)?
    };

    Ok(if let Some(ref ns) = filter.namespace {
        all.into_iter().filter(|t| &t.namespace == ns).collect()
    } else {
        all
    })
}

/// List relation type definitions, optionally filtered by status.
///
/// If `filter.status` is `None`, all definitions are returned. If `Some`, only definitions
/// whose serialized status string matches are returned.
pub fn list_relation_types_filtered(
    store: &dyn RepositoryStore,
    filter: RelationTypeListFilter,
) -> Result<Vec<RelationTypeDefinition>, RepositoryError> {
    let package = store.load_package()?;
    let defs = package.relation_type_definitions;

    Ok(if let Some(ref status_filter) = filter.status {
        defs.into_iter()
            .filter(|rtd| {
                let serialized = rtd
                    .status
                    .as_ref()
                    .and_then(|s| serde_json::to_value(s).ok())
                    .and_then(|v| v.as_str().map(|s| s.to_string()))
                    .unwrap_or_default();
                &serialized == status_filter
            })
            .collect()
    } else {
        defs
    })
}

/// RFC-032 conformance on the write path: the check `repo validate` applies to
/// a stored field is applied before the field is written, so no adapter can
/// create a field the validator then rejects (srs-rust#1396).
fn ensure_field_type_conforms(field: &Field) -> Result<(), RepositoryError> {
    let violations = field.field_type.validate();
    if violations.is_empty() {
        return Ok(());
    }
    let detail = violations
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("; ");
    Err(RepositoryError::InvalidInput {
        message: format!("RFC-032 conformance: field '{}': {detail}", field.name),
    })
}

/// Create a field with normalized defaults (id, description, createdAt),
/// deserializing from a raw JSON value.
///
/// Moves normalization logic from CLI handlers into the service layer.
///
/// **Two things this deliberately does not do.**
///
/// *It does not manufacture `aiGuidance`* (srs-rust#768). The previous
/// implementation injected `{"purpose": ""}` when guidance was absent, so a
/// required property was satisfied by a value that carries no information and is
/// indistinguishable from authored-but-empty guidance. Absent guidance is now an
/// error the caller can act on. `createdAt` keeps its default: a timestamp is a
/// mechanical value the system can supply correctly, where guidance is a
/// semantic one only the author can.
///
/// *It does not require the caller to have migrated.* Input carrying the
/// pre-RFC-032 `valueType` (+ companions) is upgraded through the same
/// [`crate::field_json::FieldJson`] path the loaders use, so `field create` has
/// exactly one parser and one answer about what a Field document may contain.
pub fn create_field_normalized(
    store: &dyn RepositoryStore,
    mut raw: serde_json::Value,
    package_selector: PackageSelector,
) -> Result<CreateFieldResult, RepositoryError> {
    // Normalize mechanical defaults first so that schema validation sees a
    // complete document.
    if raw["id"].as_str().is_none_or(|s| s.is_empty()) {
        raw["id"] = serde_json::json!(new_instance_id());
    }
    if raw.get("description").is_none() || raw["description"].is_null() {
        raw["description"] = serde_json::json!("");
    }
    if raw.get("createdAt").is_none() || raw["createdAt"].is_null() {
        raw["createdAt"] = serde_json::json!(chrono::Utc::now().to_rfc3339());
    }

    let purpose = raw
        .get("aiGuidance")
        .and_then(|g| g.get("purpose"))
        .and_then(|p| p.as_str())
        .unwrap_or("");
    if purpose.trim().is_empty() {
        return Err(RepositoryError::InvalidInput {
            message: format!(
                "field '{}': aiGuidance.purpose is required and must be non-empty — it is what \
                 makes the field legible to an AI consumer. State in a sentence or two what this \
                 field captures.",
                raw.get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("<unnamed>")
            ),
        });
    }

    // Upgrade a data-model-revision-0 document (`valueType` + companions) before
    // validating, so the schema always sees the current model.
    let field: Field = {
        let field_json: crate::field_json::FieldJson =
            crate::input_normalization::from_value_with_path(raw.clone(), "Field")?;
        field_json.into_field(std::path::Path::new("<stdin>"))?
    };
    let normalized = serde_json::to_value(&field).map_err(|e| RepositoryError::InvalidInput {
        message: format!("failed to re-serialize normalized Field: {e}"),
    })?;

    SchemaRegistry::global()
        .validate_by_id(FIELD_SCHEMA_ID, &normalized)
        .map_err(|e| RepositoryError::SchemaValidation {
            path: std::path::PathBuf::from("<stdin>"),
            message: e.to_string(),
        })?;

    create_field_in_package(store, field, package_selector)
}

/// Get a type by its ID and version
pub fn get_type_by_id(
    store: &dyn RepositoryStore,
    id: &str,
    version: u32,
) -> Result<GetTypeResult, RepositoryError> {
    let package = store.load_package()?;

    match package.resolve_type(id, version) {
        Some(record_type) => Ok(GetTypeResult::Found(record_type.clone())),
        None => Ok(GetTypeResult::NotFound),
    }
}

/// Get a type by its ID using the latest available version.
pub fn get_type_by_id_latest(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetTypeResult, RepositoryError> {
    let package = store.load_package()?;

    let latest = package
        .record_types
        .iter()
        .filter(|rt| rt.id == id)
        .max_by_key(|rt| rt.version);

    match latest {
        Some(record_type) => Ok(GetTypeResult::Found(record_type.clone())),
        None => Ok(GetTypeResult::NotFound),
    }
}

/// Get a type by its namespace and name (latest version)
pub fn get_type_by_name(
    store: &dyn RepositoryStore,
    namespace: &str,
    name: &str,
) -> Result<GetTypeResult, RepositoryError> {
    let package = store.load_package()?;

    match package.resolve_type_by_name(namespace, name) {
        Some(record_type) => Ok(GetTypeResult::Found(record_type.clone())),
        None => Ok(GetTypeResult::NotFound),
    }
}

/// RFC-038 [R12] at the write boundary (srs-rust#1571): refuse a definition create whose id is
/// already declared by another package boundary. Writing it anyway succeeds but leaves a
/// repository whose catalog no longer loads (`duplicate-id`). Nothing is written when this
/// refuses. A same-boundary id is the version lineage and is left to the caller's own path.
/// Callers run it only after the id is minted, and before any file is written.
pub(crate) fn refuse_cross_boundary_duplicate_id(
    store: &dyn RepositoryStore,
    kind: crate::catalog::CatalogKind,
    id: &str,
    boundary_path: &str,
) -> Result<(), RepositoryError> {
    // A repository whose catalog already fails to load cannot be judged here; the create
    // proceeds exactly as before and `repo validate` names the existing fault.
    let Ok(catalog) = store.catalog() else {
        return Ok(());
    };
    let prefix = format!("{boundary_path}/");
    let mut locators: Vec<String> = catalog
        .definitions
        .iter()
        .filter(|e| e.kind == kind && e.id == id)
        .filter_map(|e| e.locator.clone())
        .filter(|l| !l.starts_with(&prefix))
        .collect();
    if locators.is_empty() {
        return Ok(());
    }
    locators.sort();
    Err(RepositoryError::DuplicateDefinitionId {
        id: id.to_string(),
        locators,
    })
}

/// Create a new field definition in the primary package.
/// Writes the field JSON file and updates the boundary index.
pub fn create_field(
    store: &dyn RepositoryStore,
    field: Field,
) -> Result<CreateFieldResult, RepositoryError> {
    create_field_in_package(store, field, None)
}

/// Create a new field definition in a specific package boundary.
/// Pass `selector = None` for the primary package; `Some(path)` for a sub-package.
pub fn create_field_in_package(
    store: &dyn RepositoryStore,
    field: Field,
    selector: PackageSelector,
) -> Result<CreateFieldResult, RepositoryError> {
    // Validate the selector form, then that the boundary exists, before touching the filesystem.
    validate_package_selector(&selector)?;
    ensure_field_type_conforms(&field)?;
    store.load_package_boundary(&selector)?;

    let boundary_path = selector.as_deref().unwrap_or("package");
    refuse_cross_boundary_duplicate_id(
        store,
        crate::catalog::CatalogKind::Field,
        &field.id,
        boundary_path,
    )?;
    let created_at = if field.created_at.trim().is_empty() {
        chrono::Utc::now().to_rfc3339()
    } else {
        field.created_at.clone()
    };

    let field_with_timestamp = Field {
        created_at: created_at.clone(),
        ..field
    };

    store.save_field(&selector, &field_with_timestamp)?;

    Ok(CreateFieldResult {
        field: field_with_timestamp,
    })
}

/// Update an existing field definition. The same version is rewritten in place; a new
/// version of an existing field is written beside the earlier ones and indexed
/// (srs-rust#1473). Refused when either write would leave records invalid
/// (`definition-change-breaks-records`, srs-rust#1484).
pub fn update_field(
    store: &dyn RepositoryStore,
    field: Field,
) -> Result<UpdateFieldResult, RepositoryError> {
    update_field_inner(store, field, true)
}

/// `update_field` without the records check, for the data-model migrations, which rewrite
/// definitions on a repository whose records are migrated in a later step (and which may not
/// load as a catalog yet).
pub(crate) fn update_field_for_migration(
    store: &dyn RepositoryStore,
    field: Field,
) -> Result<UpdateFieldResult, RepositoryError> {
    update_field_inner(store, field, false)
}

fn update_field_inner(
    store: &dyn RepositoryStore,
    field: Field,
    check_records: bool,
) -> Result<UpdateFieldResult, RepositoryError> {
    ensure_field_type_conforms(&field)?;
    let same_version = store.field_owner(&field.id, Some(field.version))?;
    let owner =
        store
            .field_owner(&field.id, None)?
            .ok_or_else(|| RepositoryError::FieldNotFound {
                field_id: field.id.clone(),
            })?;
    if check_records {
        // The package as either write leaves it: this version replaced in place, or added
        // beside the earlier ones.
        refuse_if_records_stop_conforming(store, "field", &field.id, |package| {
            package
                .fields
                .retain(|f| !(f.id == field.id && f.version == field.version));
            package.fields.push(field.clone());
        })?;
    }
    if let Some(same_owner) = same_version {
        store.save_field(&same_owner, &field)?;
        return Ok(UpdateFieldResult { field });
    }
    let field = create_field_in_package(store, field, owner)?.field;
    Ok(UpdateFieldResult { field })
}

/// Most record ids named in a `definition-change-breaks-records` refusal.
const BREAKS_RECORDS_ID_CAP: usize = 10;

/// Refuse a field or type write that would leave records invalid (srs-rust#1484, RFC-039
/// [R1]). `apply` rewrites the candidate definition inside a copy of the loaded package;
/// every record is checked against the copy with the validator `repo validate` uses, and
/// the write is refused when a record that conforms today would not afterwards. Records
/// already invalid are not blamed on the change, and a record whose type the candidate no
/// longer carries is left to `refuse_if_version_orphaned`.
fn refuse_if_records_stop_conforming(
    store: &dyn RepositoryStore,
    entity_type: &str,
    id: &str,
    apply: impl FnOnce(&mut crate::package::Package),
) -> Result<(), RepositoryError> {
    let records = crate::record_store::list_all_records(store)?;
    if records.is_empty() {
        return Ok(());
    }
    let before = store.load_package()?;
    let mut after = before.clone();
    apply(&mut after);

    let diagnostics_under = |package: &crate::package::Package,
                             record: &srs_core::types::record::Record| {
        let record_type = package.resolve_type(&record.type_id, record.type_version)?;
        let effective = package.resolved_effective_fields(record_type).ok()?;
        Some(srs_core::validation::record::validate_record_all(
            record,
            record_type,
            &effective,
            package,
        ))
    };

    let mut broken: Vec<(String, String)> = Vec::new();
    for record in &records {
        let (Some(was), Some(now)) = (
            diagnostics_under(&before, record),
            diagnostics_under(&after, record),
        ) else {
            continue;
        };
        if was.is_empty() && !now.is_empty() {
            broken.push((record.instance_id.clone(), now[0].to_string()));
        }
    }
    let Some((_, first_diagnostic)) = broken.first().cloned() else {
        return Ok(());
    };
    let count = broken.len();
    let used_by = broken
        .into_iter()
        .take(BREAKS_RECORDS_ID_CAP)
        .map(|(record_id, _)| record_id)
        .collect();
    Err(RepositoryError::DefinitionChangeBreaksRecords {
        entity_type: entity_type.to_string(),
        id: id.to_string(),
        count,
        used_by,
        first_diagnostic,
    })
}

/// Returns the IDs of any Types whose `fields` carry a `FieldAssignment` for `field_id`.
fn find_types_using_field(
    store: &dyn RepositoryStore,
    field_id: &str,
) -> Result<Vec<String>, RepositoryError> {
    let package = store.load_package()?;
    let refs: Vec<String> = package
        .record_types
        .iter()
        .filter(|t| t.fields.iter().any(|fa| fa.field_id == field_id))
        .map(|t| t.id.clone())
        .collect();
    Ok(refs)
}

/// Delete a field definition.
/// Removes the field JSON file and updates the boundary index.
/// Returns `CannotDeleteInUse` if any Type assigns this field (srs-rust#1345).
pub fn delete_field(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<DeleteFieldResult, RepositoryError> {
    store
        .field_owner(id, None)?
        .ok_or_else(|| RepositoryError::FieldNotFound {
            field_id: id.to_string(),
        })?;

    let refs = find_types_using_field(store, id)?;
    if !refs.is_empty() {
        return Err(RepositoryError::CannotDeleteInUse {
            entity_type: "field".to_string(),
            id: id.to_string(),
            used_by: refs,
        });
    }

    store.delete_field(id, None)?;
    Ok(DeleteFieldResult { id: id.to_string() })
}

/// Test-only: the repo-root-relative path and owner boundary for a field by its ID, to
/// assert on-disk file names. Services use `RepositoryStore::load_field_by_id`.
#[cfg(test)]
pub(crate) fn find_field_path(
    store: &dyn RepositoryStore,
    id: &str,
    version: Option<u32>,
) -> Result<Option<(String, PackageSelector)>, RepositoryError> {
    let owner = match store.resolve_definition_owner(id, DefinitionKind::Field) {
        Ok(sel) => sel,
        Err(RepositoryError::DefinitionNotFound { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    // Walk the boundary's field_paths to find the matching path
    let boundary = store.load_package_boundary(&owner)?;
    let prefix = owner.as_deref().unwrap_or("package");
    for rel_path in &boundary.field_paths {
        let full = format!("{prefix}/{rel_path}");
        if let Ok(val) = store.load_instance_json(&full) {
            if val["id"].as_str() == Some(id)
                && version.is_none_or(|v| val["version"].as_u64() == Some(u64::from(v)))
            {
                return Ok(Some((full, owner)));
            }
        }
    }
    Ok(None)
}

/// The shared filename scheme for a definition inside a package boundary (ADR-050):
/// `{dir}/{slugify(slug_source)}-{id[..min(8)]}.json`, `dir` per kind, and for version
/// N > 1 the same name with the `-v{N}` suffix ([`crate::package_bundle::version_suffixed`]),
/// so each version of a definition keeps its own file beside the others (srs-rust#1473).
/// Used by the field/type/relation-type/view/composition/theme/blueprint/protocol/
/// lifecycle/vocabulary creators and the `.srspkg` reader. This is the convention for NEW
/// definition files (srs-rust#1209): existing files are found by their index and are never
/// renamed, so a lifecycle or vocabulary written earlier may carry the retired `a_b` -> `a-b`
/// slug.
pub(crate) fn definition_rel_path(
    kind: DefinitionKind,
    slug_source: &str,
    id: &str,
    version: u64,
) -> String {
    definition_rel_path_inner(kind, slug_source, id, version, false)
}

fn definition_rel_path_full(
    kind: DefinitionKind,
    slug_source: &str,
    id: &str,
    version: u64,
) -> String {
    definition_rel_path_inner(kind, slug_source, id, version, true)
}

fn definition_rel_path_inner(
    kind: DefinitionKind,
    slug_source: &str,
    id: &str,
    version: u64,
    full_id: bool,
) -> String {
    let dir = match kind {
        DefinitionKind::Field => "fields",
        DefinitionKind::Type => "types",
        DefinitionKind::View => "views",
        DefinitionKind::Composition => "compositions",
        DefinitionKind::RelationType => "relation-types",
        DefinitionKind::Blueprint => "blueprints",
        DefinitionKind::Protocol => "protocols",
        DefinitionKind::Vocabulary => "vocabularies",
        DefinitionKind::Lifecycle => "lifecycles",
        DefinitionKind::Theme => "themes",
    };
    let id_part = if full_id {
        id
    } else {
        id.get(..8).unwrap_or(id)
    };
    let path = format!("{dir}/{}-{id_part}.json", slugify(slug_source));
    if version > 1 {
        crate::package_bundle::version_suffixed(&path, version)
    } else {
        path
    }
}

/// The filename for a NEW definition file in `boundary_path`, collision-safe (srs-rust#1621,
/// I-137 / RFC-039 [R19]). Two definitions with the same slug and the same first eight hex
/// digits of their ids compute the same [`definition_rel_path`]; when that file already holds
/// a definition with a different id, the name carries the full id instead, so a create never
/// overwrites another definition. Existing files are never renamed (srs-rust#1209).
pub(crate) fn new_definition_rel_path<S: RepositoryStore + ?Sized>(
    store: &S,
    boundary_path: &str,
    kind: DefinitionKind,
    slug_source: &str,
    id: &str,
    version: u64,
) -> String {
    let short = definition_rel_path(kind, slug_source, id, version);
    let held_by_other = store
        .load_instance_json(&format!("{boundary_path}/{short}"))
        .ok()
        .is_some_and(|v| v["id"].as_str() != Some(id));
    if held_by_other {
        definition_rel_path_full(kind, slug_source, id, version)
    } else {
        short
    }
}

/// Convert a name to a filesystem-friendly slug
fn slugify(name: &str) -> String {
    name.to_lowercase()
        .replace(|c: char| !c.is_alphanumeric() && c != '-' && c != ' ', "")
        .replace(' ', "-")
}

/// Create a new type definition in the primary package.
/// Writes the type JSON file and updates the boundary index.
pub fn create_type(
    store: &dyn RepositoryStore,
    record_type: RecordType,
) -> Result<CreateTypeResult, RepositoryError> {
    create_type_in_package(store, record_type, None)
}

/// Create a type from a raw JSON value with normalized defaults (issue #511).
///
/// Boilerplate the caller may omit is defaulted before typed deserialization:
/// `createdAt` (now) and `description` (empty string). Explicit values win.
pub fn create_type_normalized(
    store: &dyn RepositoryStore,
    mut raw: serde_json::Value,
    selector: PackageSelector,
) -> Result<CreateTypeResult, RepositoryError> {
    crate::input_normalization::default_created_at(&mut raw, "createdAt");
    crate::input_normalization::default_empty_string(&mut raw, "description");
    let record_type = crate::input_normalization::from_value_with_path(raw, "Type")?;
    create_type_in_package(store, record_type, selector)
}

/// Create a new type definition in a specific package boundary.
/// Pass `selector = None` for the primary package; `Some(path)` for a sub-package.
pub fn create_type_in_package(
    store: &dyn RepositoryStore,
    mut record_type: RecordType,
    selector: PackageSelector,
) -> Result<CreateTypeResult, RepositoryError> {
    // Validate the selector form, then that the boundary exists, before touching the filesystem.
    validate_package_selector(&selector)?;
    store.load_package_boundary(&selector)?;

    // Reject a FieldAssignment.fieldId that would fail RFC-038 [R13] dangling-reference
    // resolution at catalog load — writing it anyway leaves a type on disk that makes the
    // whole repository catalog unloadable (srs-rust#1039). Resolve against exactly the set
    // [R13] itself resolves against — the on-disk definition catalog plus the implicit core
    // package (ADR-025), via `catalog::resolvable_field_ids` — so a reference accepted here
    // is guaranteed to still resolve at the next catalog load (srs-rust#1291 owner ruling).
    let catalog = store.catalog()?;
    let known_field_ids = crate::catalog::resolvable_field_ids(&catalog.definitions);
    for assignment in &record_type.fields {
        if !known_field_ids.contains(assignment.field_id.as_str()) {
            return Err(RepositoryError::FieldNotFound {
                field_id: assignment.field_id.clone(),
            });
        }
    }

    refuse_misconfigured_cross_field_rules(store, &record_type)?;
    refuse_invalid_type_definition(store, &record_type)?;

    if record_type.id.trim().is_empty() {
        record_type.id = new_instance_id();
    }
    refuse_cross_boundary_duplicate_id(
        store,
        crate::catalog::CatalogKind::Type,
        &record_type.id,
        selector.as_deref().unwrap_or("package"),
    )?;
    write_type_version(store, &record_type, &selector)?;

    Ok(CreateTypeResult { record_type })
}

/// I-92/94/95/96: the Type-level cross-field check `repo validate` runs, applied at the
/// write boundary so a type whose rules silently do nothing is refused before anything is
/// written (srs-rust#1533). Fields resolve against the package the store serves.
fn refuse_misconfigured_cross_field_rules(
    store: &dyn RepositoryStore,
    record_type: &RecordType,
) -> Result<(), RepositoryError> {
    if record_type
        .validation_rules
        .as_ref()
        .is_none_or(|rules| rules.is_empty())
    {
        return Ok(());
    }
    let package = store.load_package()?;
    let reasons: Vec<String> =
        srs_core::validation::record_type::validate_cross_field_rules_for_type(
            record_type,
            &package.fields,
        )
        .into_iter()
        .map(|e| e.to_string())
        .collect();
    if reasons.is_empty() {
        return Ok(());
    }
    Err(RepositoryError::InvalidInput {
        message: format!(
            "type '{}/{}@{}' has misconfigured cross-field rules (ext:cross-field-validation, I-92/94/95/96): {}",
            record_type.namespace,
            record_type.name,
            record_type.version,
            reasons.join("; ")
        ),
    })
}

/// The Type-level checks `repo validate` runs for one Type, applied at the write boundary
/// so a write cannot leave a repository that fails its own gate (srs-rust#1543): I-131
/// distinct effective field names, I-4/I-5 inline lifecycle integrity, I-39 `extendsTypeId`
/// resolution and acyclicity. The candidate is checked inside the package the store serves,
/// replacing the stored copy of the same id and version, and the check functions are the
/// ones `repo validate` calls. Nothing is written when this refuses.
fn refuse_invalid_type_definition(
    store: &dyn RepositoryStore,
    record_type: &RecordType,
) -> Result<(), RepositoryError> {
    let mut package = store.load_package()?;
    package
        .record_types
        .retain(|t| !(t.id == record_type.id && t.version == record_type.version));
    package.record_types.push(record_type.clone());

    let mut reasons: Vec<String> = Vec::new();
    match package.effective_fields(record_type) {
        Ok(_) => {
            reasons.extend(crate::validation::type_duplicate_field_name_messages(
                &package,
                record_type,
            ));
        }
        Err(e) => reasons.push(e.to_string()),
    }
    reasons.extend(crate::validation::type_inline_lifecycle_messages(
        record_type,
    ));
    reasons.extend(crate::validation::type_lifecycle_ref_messages(
        &package,
        record_type,
    ));
    reasons.extend(crate::validation::type_cross_field_rule_scope_messages(
        &package,
        record_type,
    ));
    if reasons.is_empty() {
        return Ok(());
    }
    Err(RepositoryError::InvalidInput {
        message: format!(
            "type '{}/{}@{}' would fail repo validate (I-131, I-4/I-5, V8, I-10, I-39): {}",
            record_type.namespace,
            record_type.name,
            record_type.version,
            reasons.join("; ")
        ),
    })
}

/// Write one version of a type into `selector`'s boundary. A version that already has a
/// file is rewritten in place; a new version gets its own file beside the others
/// (`-v{N}`), so the versions records bind to stay on disk and no write can orphan them
/// (srs-rust#1473, replacing the #1412 refusal). The store owns the file locator and the
/// boundary index (ADR-041 G3-G5, srs-rust#729).
fn write_type_version(
    store: &dyn RepositoryStore,
    record_type: &RecordType,
    selector: &PackageSelector,
) -> Result<(), RepositoryError> {
    let raw = serde_json::to_value(record_type).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(selector.as_deref().unwrap_or("package")),
        source: e,
    })?;
    validate_definition_write_schema(
        TYPE_SCHEMA_ID,
        &raw,
        std::path::Path::new(&format!(
            "{}/types/{}",
            selector.as_deref().unwrap_or("package"),
            record_type.name
        )),
    )?;
    store.save_type(selector, record_type)
}

/// Update an existing type definition. The same version is rewritten in place; a new
/// version of an existing type is written beside the earlier ones and indexed.
pub fn update_type(
    store: &dyn RepositoryStore,
    record_type: RecordType,
) -> Result<UpdateTypeResult, RepositoryError> {
    update_type_inner(store, record_type, true)
}

/// `update_type` without the records check, for the data-model migrations (see
/// [`update_field_for_migration`]).
pub(crate) fn update_type_for_migration(
    store: &dyn RepositoryStore,
    record_type: RecordType,
) -> Result<UpdateTypeResult, RepositoryError> {
    update_type_inner(store, record_type, false)
}

fn update_type_inner(
    store: &dyn RepositoryStore,
    record_type: RecordType,
    check_records: bool,
) -> Result<UpdateTypeResult, RepositoryError> {
    let (_, owner) = find_type_path(store, &record_type.id, None)?.ok_or_else(|| {
        RepositoryError::TypeNotFound {
            type_id: record_type.id.clone(),
            version: record_type.version,
        }
    })?;

    // Same RFC-038 [R13] field-existence check `create_type_in_package` applies: `update_type`
    // had none (srs-rust#1291 owner ruling), so a hand-written update could introduce a
    // dangling fieldId and make the catalog fatally unloadable at the next `repo validate`.
    let catalog = store.catalog()?;
    let known_field_ids = crate::catalog::resolvable_field_ids(&catalog.definitions);
    for assignment in &record_type.fields {
        if !known_field_ids.contains(assignment.field_id.as_str()) {
            return Err(RepositoryError::FieldNotFound {
                field_id: assignment.field_id.clone(),
            });
        }
    }

    refuse_misconfigured_cross_field_rules(store, &record_type)?;
    refuse_invalid_type_definition(store, &record_type)?;

    if check_records {
        // The package as the write leaves it: this version replaced in place, or added
        // beside the earlier ones (srs-rust#1473).
        refuse_if_records_stop_conforming(store, "type", &record_type.id, |package| {
            package
                .record_types
                .retain(|t| !(t.id == record_type.id && t.version == record_type.version));
            package.record_types.push(record_type.clone());
        })?;
    }

    write_type_version(store, &record_type, &owner)?;
    Ok(UpdateTypeResult { record_type })
}

/// Returns the IDs of any Records bound to `type_id` at `version`.
fn find_records_of_type(
    store: &dyn RepositoryStore,
    type_id: &str,
    version: u32,
) -> Result<Vec<String>, RepositoryError> {
    let refs: Vec<String> = crate::record_store::list_all_records(store)?
        .into_iter()
        .filter(|r| r.type_id == type_id && r.type_version == version)
        .map(|r| r.instance_id)
        .collect();
    Ok(refs)
}

/// Delete one version of a type definition.
/// Removes that version's JSON file and updates the boundary index.
/// Returns `CannotDeleteInUse` if any Record is bound to that version (srs-rust#1345).
pub fn delete_type(
    store: &dyn RepositoryStore,
    id: &str,
    version: u32,
) -> Result<DeleteTypeResult, RepositoryError> {
    if store.load_type_by_id(id, Some(version))?.is_none() {
        return Err(RepositoryError::TypeNotFound {
            type_id: id.to_string(),
            version,
        });
    }

    let refs = find_records_of_type(store, id, version)?;
    if !refs.is_empty() {
        return Err(RepositoryError::CannotDeleteInUse {
            entity_type: "type".to_string(),
            id: id.to_string(),
            used_by: refs,
        });
    }

    store.delete_type(id, version)?;
    Ok(DeleteTypeResult { id: id.to_string() })
}

/// Find the repo-root-relative path and owner for a type by its ID; with `version`, the
/// file holding that version (a type may have several, srs-rust#1473).
pub(crate) fn find_type_path(
    store: &dyn RepositoryStore,
    id: &str,
    version: Option<u32>,
) -> Result<Option<(String, PackageSelector)>, RepositoryError> {
    let owner = match store.resolve_definition_owner(id, DefinitionKind::Type) {
        Ok(sel) => sel,
        Err(RepositoryError::DefinitionNotFound { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let boundary = store.load_package_boundary(&owner)?;
    let prefix = owner.as_deref().unwrap_or("package");
    for rel_path in &boundary.type_paths {
        let full = format!("{prefix}/{rel_path}");
        if let Ok(val) = store.load_instance_json(&full) {
            if val["id"].as_str() == Some(id)
                && version.is_none_or(|v| val["version"].as_u64() == Some(u64::from(v)))
            {
                return Ok(Some((full, owner)));
            }
        }
    }
    Ok(None)
}

// ── Relation type result types ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRelationTypeResult {
    pub relation_type_definition: RelationTypeDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRelationTypeResult {
    pub relation_type_definition: RelationTypeDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRelationTypeResult {
    pub id: String,
    /// Notes, e.g., when the deleted definition's key remains resolvable through
    /// another installed definition or the embedded core package (srs-rust#995) —
    /// empty when nothing is worth flagging.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057,
    /// srs-rust#1339); the text list is unchanged until srs-rust#1496.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

// ── Relation type CRUD ───────────────────────────────────────────────────────

/// Create a relation type from a raw JSON value with normalized defaults (issue #511).
///
/// Boilerplate the caller may omit is defaulted before typed deserialization:
/// `createdAt` (now) and `description` (empty string). Explicit values win.
pub fn create_relation_type_normalized(
    store: &dyn RepositoryStore,
    mut raw: serde_json::Value,
    selector: PackageSelector,
) -> Result<CreateRelationTypeResult, RepositoryError> {
    crate::input_normalization::default_created_at(&mut raw, "createdAt");
    crate::input_normalization::default_empty_string(&mut raw, "description");
    let def = crate::input_normalization::from_value_with_path(raw, "RelationTypeDefinition")?;
    create_relation_type(store, def, selector)
}

/// Refuse a definition whose `key` another installed definition already holds
/// (RFC-005 resolution rule: same key coalesces only when `id`, `version` and content are
/// equal; anything else is an installation conflict the loader would reject after the
/// write, srs-rust#1474). Uses the same effective package set and error as the loader.
fn ensure_relation_type_key_free(
    store: &dyn RepositoryStore,
    def: &RelationTypeDefinition,
) -> Result<(), RepositoryError> {
    // RFC-006 V5 step 1: a retired definition holds no key, and a retired
    // definition being written holds none either.
    if !def.resolves_for_reads() {
        return Ok(());
    }
    let package = store.load_package()?;
    // Only locally installed definitions hold a key: a local definition may shadow an
    // embedded core one (merge_core_into_package), which is not a conflict.
    let holder = package.relation_type_definitions.iter().find(|d| {
        d.key == def.key
            && d.id != def.id
            && d.resolves_for_reads()
            && matches!(find_relation_type_path(store, &d.id), Ok(Some(_)))
    });
    if let Some(existing) = holder {
        let path_of = |id: &str| -> std::path::PathBuf {
            find_relation_type_path(store, id)
                .ok()
                .flatten()
                .map(|(p, _)| std::path::PathBuf::from(p))
                .unwrap_or_default()
        };
        return Err(RepositoryError::RelationTypeDefinitionConflict {
            relation_type: def.key.clone(),
            path_a: path_of(&existing.id),
            path_b: path_of(&def.id),
        });
    }
    Ok(())
}

/// RFC-023 I-88: a relation-type key must not equal a `sourceRole` value. Enforced on
/// create and update only; the loader stays lenient so a collision already at rest still
/// loads and `repo validate` reports `SOURCEROLE_RELATIONTYPE_COLLISION` (warning).
fn ensure_key_not_source_role(
    def: &RelationTypeDefinition,
    path: &str,
) -> Result<(), RepositoryError> {
    if srs_core::types::source_reference::SourceRole::is_source_role_value(&def.key) {
        return Err(RepositoryError::RelationTypeDefinitionValidation {
            path: std::path::PathBuf::from(path),
            source: srs_core::error::CoreError::InvalidFieldValue {
                key: "key".to_string(),
                reason: format!(
                    "I-88: relation-type key '{k}' equals a sourceRole value; use a namespaced key such as 'com.acme/{k}'",
                    k = def.key
                ),
            },
        });
    }
    Ok(())
}

/// Create a new relation type definition in a specific package boundary.
/// Pass `selector = None` for the primary package; `Some(path)` for a sub-package.
/// Writes the definition JSON file and updates the boundary index.
/// Auto-generates `id` if empty.
pub fn create_relation_type(
    store: &dyn RepositoryStore,
    mut def: RelationTypeDefinition,
    selector: PackageSelector,
) -> Result<CreateRelationTypeResult, RepositoryError> {
    // Validate the selector form, then that the boundary exists, before touching the filesystem.
    validate_package_selector(&selector)?;
    store.load_package_boundary(&selector)?;

    if def.id.trim().is_empty() {
        def.id = new_instance_id();
    }
    if def.created_at.trim().is_empty() {
        def.created_at = chrono::Utc::now().to_rfc3339();
    }

    let boundary_path = selector.as_deref().unwrap_or("package");
    let rel_filename = new_definition_rel_path(
        store,
        boundary_path,
        DefinitionKind::RelationType,
        &def.key,
        &def.id,
        u64::from(def.version),
    );
    let full_path = format!("{boundary_path}/{rel_filename}");

    let mut raw = serde_json::to_value(&def).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(&full_path),
        source: e,
    })?;
    inject_definition_schema(&mut raw, RELATION_TYPE_SCHEMA_ID);
    validate_definition_write_schema(
        RELATION_TYPE_SCHEMA_ID,
        &raw,
        std::path::Path::new(&full_path),
    )?;
    validate_relation_type_definition(&def).map_err(|source| {
        RepositoryError::RelationTypeDefinitionValidation {
            path: std::path::PathBuf::from(&full_path),
            source,
        }
    })?;

    ensure_key_not_source_role(&def, &full_path)?;
    ensure_relation_type_key_free(store, &def)?;
    refuse_cross_boundary_duplicate_id(
        store,
        crate::catalog::CatalogKind::RelationType,
        &def.id,
        boundary_path,
    )?;

    store.save_relation_type_definition(&selector, &def)?;

    Ok(CreateRelationTypeResult {
        relation_type_definition: def,
    })
}

/// Most relation ids named in a `relation-type-retire-in-use` or `relation-type-rekey-in-use` refusal.
const RETIRE_IN_USE_ID_CAP: usize = 10;

/// Update an existing relation type definition.
/// Re-writes the definition JSON file in place.
/// Returns `RelationTypeRetireInUse` when the update moves the definition to `retired`
/// while Relations still use its key (RFC-006 V5, RFC-005 E1; srs-rust#1475), and
/// `RelationTypeRekeyInUse` when it changes `key` while Relations use the stored key
/// (srs-rust#1485).
pub fn update_relation_type(
    store: &dyn RepositoryStore,
    def: RelationTypeDefinition,
) -> Result<UpdateRelationTypeResult, RepositoryError> {
    let (relative_path, _owner) = find_relation_type_path(store, &def.id)?
        .ok_or_else(|| RepositoryError::DefinitionNotFound { id: def.id.clone() })?;

    let mut raw = serde_json::to_value(&def).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(&relative_path),
        source: e,
    })?;
    inject_definition_schema(&mut raw, RELATION_TYPE_SCHEMA_ID);
    validate_definition_write_schema(
        RELATION_TYPE_SCHEMA_ID,
        &raw,
        std::path::Path::new(&relative_path),
    )?;
    validate_relation_type_definition(&def).map_err(|source| {
        RepositoryError::RelationTypeDefinitionValidation {
            path: std::path::PathBuf::from(&relative_path),
            source,
        }
    })?;

    ensure_key_not_source_role(&def, &relative_path)?;
    ensure_relation_type_key_free(store, &def)?;

    let stored_key = store
        .load_instance_json(&relative_path)
        .ok()
        .and_then(|cur| cur["key"].as_str().map(str::to_string));
    if let Some(old_key) = stored_key.filter(|k| *k != def.key) {
        let mut refs = find_relations_of_type(store, &old_key)?;
        if !refs.is_empty() {
            let count = refs.len();
            refs.truncate(RETIRE_IN_USE_ID_CAP);
            return Err(RepositoryError::RelationTypeRekeyInUse {
                id: def.id.clone(),
                old_key,
                new_key: def.key.clone(),
                count,
                used_by: refs,
            });
        }
    }

    if matches!(def.status, Some(RelationTypeStatus::Retired)) {
        let was_retired = store
            .load_instance_json(&relative_path)
            .ok()
            .is_some_and(|cur| cur["status"].as_str() == Some("retired"));
        if !was_retired {
            let mut refs = find_relations_of_type(store, &def.key)?;
            if !refs.is_empty() {
                let count = refs.len();
                refs.truncate(RETIRE_IN_USE_ID_CAP);
                return Err(RepositoryError::RelationTypeRetireInUse {
                    id: def.id.clone(),
                    key: def.key.clone(),
                    count,
                    used_by: refs,
                });
            }
        }
    }

    store.update_relation_type_definition(&def)?;
    Ok(UpdateRelationTypeResult {
        relation_type_definition: def,
    })
}

/// Delete a relation type definition.
/// Removes the definition JSON file and updates the boundary index.
/// Returns the IDs of any Relations whose `relationType` matches `type_name`.
fn find_relations_of_type(
    store: &dyn RepositoryStore,
    type_name: &str,
) -> Result<Vec<String>, RepositoryError> {
    let refs: Vec<String> = relation_service::load_relations(store)?
        .into_iter()
        .filter(|r| r.relation_type == type_name)
        .map(|r| r.relation_id)
        .collect();
    Ok(refs)
}

/// Delete a RelationTypeDefinition by ID.
/// Returns `CannotDeleteInUse` if any Relations use this type.
pub fn delete_relation_type(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<DeleteRelationTypeResult, RepositoryError> {
    let (full_path, _owner) = find_relation_type_path(store, id)?
        .ok_or_else(|| RepositoryError::DefinitionNotFound { id: id.to_string() })?;

    // Resolve the type's key so we can match against relation_type strings.
    // RFC-006 renamed the field from "relationType" to "key"; accept both.
    let type_name = {
        if let Ok(val) = store.load_instance_json(&full_path) {
            val["key"]
                .as_str()
                .or_else(|| val["relationType"].as_str())
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        }
    };

    let mut diagnostics = crate::diagnostic::Diagnostics::new();
    if !type_name.is_empty() {
        let refs = find_relations_of_type(store, &type_name)?;
        if !refs.is_empty() {
            // The key may still resolve after this definition is gone — via another
            // installed definition sharing the same key, or via the embedded core
            // package's canonical definition (ADR-025). RFC-048 ruling 8 / [R11]
            // (srs-rust#1341): core governs every key it defines, so
            // `merge_core_into_package` already substitutes core's own definition
            // into `package.relation_type_definitions` for a core key even while
            // this local shadow still exists on disk — the merged entry under a
            // different id can therefore be core's substitution, not a second
            // local definition. Exclude core's own ids from "another installed
            // definition" so that case still reports "via the embedded core
            // package", not a misattributed local source. Either way, deleting is
            // safe by construction: relations reference types by key, not by
            // definition id, so nothing re-resolves to a different meaning
            // (srs-rust#995).
            let package = store.load_package()?;
            let cp = crate::core_package::core_package();
            let core_ids: std::collections::HashSet<&str> =
                cp.relation_types.iter().map(|rt| rt.id.as_str()).collect();
            let other_local_source = package.relation_type_definitions.iter().find(|rt| {
                rt.key == type_name && rt.id != id && !core_ids.contains(rt.id.as_str())
            });
            let core_has_key = cp.relation_types.iter().any(|rt| rt.key == type_name);

            match other_local_source {
                Some(other) => {
                    diagnostics.warning(
                        "relation-type-key-resolvable-via-definition",
                        format!(
                            "relation-type '{id}' deleted while still referenced by {} relation(s); \
                             key '{type_name}' remains resolvable via installed definition '{}'",
                            refs.len(),
                            other.id
                        ),
                    );
                }
                None if core_has_key => {
                    diagnostics.warning(
                        "relation-type-key-resolvable-via-core",
                        format!(
                            "relation-type '{id}' deleted while still referenced by {} relation(s); \
                             key '{type_name}' remains resolvable via the embedded core package",
                            refs.len()
                        ),
                    );
                }
                None => {
                    return Err(RepositoryError::CannotDeleteInUse {
                        entity_type: "relation-type".to_string(),
                        id: id.to_string(),
                        used_by: refs,
                    });
                }
            }
        }
    }

    store.delete_relation_type_definition(id)?;
    let (diagnostics, diagnostics_structured) = diagnostics.into_parts();
    Ok(DeleteRelationTypeResult {
        id: id.to_string(),
        diagnostics,
        diagnostics_structured,
    })
}

/// Find the repo-root-relative path and owner for a relation type definition by its ID.
///
/// `PackageBoundary` only carries `field_paths`/`type_paths`/`blueprint_paths`/
/// `protocol_paths` — RelationType (like View, Composition, Lifecycle,
/// Vocabulary) is resolved by scanning the owner's `package.json`
/// `relationTypes` array directly (mirrors
/// `lifecycle_service::find_lifecycle_path`/`view_service::find_view_path`),
/// not `PackageBoundary.relation_type_paths`, which `MemoryStore` never
/// populates.
pub(crate) fn find_relation_type_path(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<Option<(String, PackageSelector)>, RepositoryError> {
    let owner = match store.resolve_definition_owner(id, DefinitionKind::RelationType) {
        Ok(sel) => sel,
        Err(RepositoryError::DefinitionNotFound { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let prefix = owner.as_deref().unwrap_or("package");
    let pkg_json = store.load_instance_json(&format!("{prefix}/package.json"))?;
    if let Some(paths) = pkg_json.get("relationTypes").and_then(|v| v.as_array()) {
        for entry in paths {
            if let Some(rel) = entry.as_str() {
                let full = format!("{prefix}/{rel}");
                if let Ok(val) = store.load_instance_json(&full) {
                    if val["id"].as_str() == Some(id) {
                        return Ok(Some((full, owner)));
                    }
                }
            }
        }
    }
    Ok(None)
}

/// List all package boundaries (primary + declared sub-packages).
pub fn list_packages(
    store: &dyn RepositoryStore,
) -> Result<Vec<PackageBoundaryInfo>, RepositoryError> {
    let boundaries = store.list_package_boundaries()?;
    Ok(boundaries
        .into_iter()
        .map(|b| PackageBoundaryInfo {
            boundary_path: b.selector,
            id: b.id,
            namespace: b.namespace,
            name: b.name,
            version: b.version,
            field_count: b.field_paths.len(),
            type_count: b.type_paths.len(),
        })
        .collect())
}

/// Input for creating a new package boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePackageInput {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
    /// Optional sub-package path relative to repo root (e.g. `package/my-ext`).
    /// If `None`, this replaces the primary package — use only for repo init.
    /// If `Some`, a new sub-package boundary is created and registered in the manifest.
    pub boundary_path: Option<String>,
}

/// Result for create_package
#[derive(Debug, Clone)]
pub struct CreatePackageResult {
    pub boundary_path: Option<String>,
    pub id: String,
}

/// Create a new sub-package boundary, write its `package.json`, and register it
/// in the manifest `packageRefs`. The primary package is managed by
/// `repository_lifecycle::create_repository` — this function is for sub-packages only.
pub fn create_package(
    store: &dyn RepositoryStore,
    input: CreatePackageInput,
) -> Result<CreatePackageResult, RepositoryError> {
    let boundary_path = input.boundary_path.as_ref().ok_or_else(|| {
        RepositoryError::InvalidRepositoryInitialization {
            message: "boundary_path is required for create_package (use create_repository for the primary package)".to_string(),
        }
    })?;

    // Validate the path won't collide with primary package
    if boundary_path == "package" {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "boundary_path 'package' is reserved for the primary package".to_string(),
        });
    }

    // Validate fields
    for (field, value) in [
        ("id", input.id.trim()),
        ("namespace", input.namespace.trim()),
        ("name", input.name.trim()),
        ("version", input.version.trim()),
        ("boundary_path", boundary_path.trim()),
    ] {
        if value.is_empty() {
            return Err(RepositoryError::InvalidRepositoryInitialization {
                message: format!("{field} must not be empty"),
            });
        }
    }

    let selector: PackageSelector = Some(boundary_path.clone());

    // Check for duplicate: reject if id or path already registered
    if let Ok(existing) = store.load_package_boundary(&selector) {
        if !existing.id.is_empty() {
            return Err(RepositoryError::PackageAlreadyRegistered { id: existing.id });
        }
    }
    // Also check by id across all boundaries
    let all = store.list_package_boundaries()?;
    if all.iter().any(|b| b.id == input.id) {
        return Err(RepositoryError::PackageAlreadyRegistered {
            id: input.id.clone(),
        });
    }

    // Ensure directory exists and write package.json via boundary methods
    store.ensure_instance_dir(boundary_path)?;
    let boundary = PackageBoundary {
        selector: selector.clone(),
        id: input.id.clone(),
        namespace: input.namespace.clone(),
        name: input.name.clone(),
        version: input.version.clone(),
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
    store.save_package_boundary_metadata(&boundary)?;
    store.register_package_boundary(&selector)?;

    Ok(CreatePackageResult {
        boundary_path: Some(boundary_path.clone()),
        id: input.id,
    })
}

fn default_import_mode() -> ImportMode {
    ImportMode::UpstreamTracked
}

/// Input for importing a local pre-existing package directory.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImportPackageLocalInput {
    /// Path relative to repository root of a directory containing a `package.json`.
    pub source_path: String,
    /// How this package should be tracked: upstream-tracked (default), local-copy, or local-fork.
    #[serde(default = "default_import_mode")]
    pub mode: ImportMode,
}

/// Result for import_package_local
#[derive(Debug, Clone)]
pub struct ImportPackageLocalResult {
    pub selector: PackageSelector,
    pub id: String,
    pub namespace: String,
    pub name: String,
}

/// Import a pre-existing local package directory as a new boundary.
///
/// `source_path` is a pre-existing directory (relative to repo root) that already
/// contains a `package.json`. The service reads it via `load_instance_json` — no
/// file copying, no `std::fs`.
pub fn import_package_local(
    store: &dyn RepositoryStore,
    input: ImportPackageLocalInput,
) -> Result<ImportPackageLocalResult, RepositoryError> {
    let source_path = input.source_path.trim().to_string();
    if source_path.is_empty() {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "source_path must not be empty".to_string(),
        });
    }

    // Read the existing package.json from source_path
    let pkg_json_key = format!("{source_path}/package.json");
    let pkg_json = store.load_instance_json(&pkg_json_key).map_err(|_| {
        RepositoryError::PackageRefMissing {
            path: source_path.clone(),
        }
    })?;

    // Register the boundary using metadata from the existing package.json
    let boundary = PackageBoundary::from_pkg_json(&pkg_json, Some(source_path.clone()));

    if boundary.id.is_empty() {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "source package.json missing required 'id' field".to_string(),
        });
    }

    // Reject duplicate id
    let all = store.list_package_boundaries()?;
    if all.iter().any(|b| b.id == boundary.id) {
        return Err(RepositoryError::PackageAlreadyRegistered {
            id: boundary.id.clone(),
        });
    }

    store.save_package_boundary_metadata(&boundary)?;
    store.register_package_boundary(&boundary.selector)?;

    // Build ImportRecords for definitions found in the boundary (best-effort, ADR-030).
    // Pass the boundary struct directly — it already has field_paths from from_pkg_json.
    let _ = write_local_import_records(store, &source_path, &boundary, &input.mode);

    Ok(ImportPackageLocalResult {
        selector: boundary.selector.clone(),
        id: boundary.id.clone(),
        namespace: boundary.namespace.clone(),
        name: boundary.name.clone(),
    })
}

/// Create an ImportSummary for a newly-registered local boundary (best-effort).
///
/// No reference copies are written for local imports (no upstream to compare against
/// until divergence detection is wired to a registry). Failures are silently discarded
/// per ADR-030 (pattern from ADR-024): the import already succeeded, and
/// `list_package_imports` will simply skip boundaries whose import-records.json is absent.
fn write_local_import_records(
    store: &dyn RepositoryStore,
    source_path: &str,
    boundary: &PackageBoundary,
    mode: &ImportMode,
) -> Result<(), RepositoryError> {
    // Use the boundary struct directly (populated from package.json via from_pkg_json)
    // rather than reloading from the store, because save_package_boundary_metadata
    // intentionally does not propagate field_paths to the store index.
    let imported_at = chrono::Utc::now().to_rfc3339();

    let mut skipped_definitions: Vec<String> = Vec::new();

    let path_groups: &[(&[String], DefinitionType)] = &[
        (&boundary.field_paths, DefinitionType::Field),
        (&boundary.type_paths, DefinitionType::Type),
        (&boundary.blueprint_paths, DefinitionType::Blueprint),
        (&boundary.protocol_paths, DefinitionType::Protocol),
    ];

    let mut fields: Vec<ImportRecord> = Vec::new();
    let mut types: Vec<ImportRecord> = Vec::new();
    let mut blueprints: Vec<ImportRecord> = Vec::new();
    let mut protocols: Vec<ImportRecord> = Vec::new();

    for (paths, def_type) in path_groups {
        for path in *paths {
            let json_key = format!("{source_path}/{path}");
            let Ok(value) = store.load_instance_json(&json_key) else {
                skipped_definitions.push(format!("skipped {path}: load failed"));
                continue;
            };
            let definition_id = value["id"].as_str().unwrap_or("").to_string();
            if definition_id.is_empty() {
                skipped_definitions.push(format!("skipped {path}: missing id"));
                continue;
            }
            let namespace = value["namespace"].as_str().unwrap_or("").to_string();
            let name = value["name"].as_str().unwrap_or("").to_string();
            let version = value["version"].as_u64().map(|v| v as u32).unwrap_or(0);

            let record = ImportRecord {
                definition_id,
                definition_type: def_type.clone(),
                namespace,
                name,
                version,
                mode: mode.clone(),
                imported_at: imported_at.clone(),
                source_package_id: boundary.id.clone(),
                source_package_name: boundary.namespace.clone(),
                source_package_version: boundary.version.clone(),
                latest_known_upstream_version: None,
                update_available: None,
                update_checked_at: None,
                conflict_state: None,
                conflict_detected_at: None,
                local_version: None,
                local_edited_at: None,
            };

            match def_type {
                DefinitionType::Field => fields.push(record),
                DefinitionType::Type => types.push(record),
                DefinitionType::Blueprint => blueprints.push(record),
                DefinitionType::Protocol => protocols.push(record),
                _ => {}
            }
        }
    }

    let summary = ImportSummary {
        generated_at: imported_at,
        fields,
        types,
        views: Vec::new(),
        blueprints,
        protocols,
        relation_types: Vec::new(),
        skipped_definitions,
    };

    let summary_path = format!("{source_path}/.srs-import/import-records.json");
    let summary_value = serde_json::to_value(&summary).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(&summary_path),
        source: e,
    })?;
    store.ensure_instance_dir(&format!("{source_path}/.srs-import"))?;
    store.save_instance_json(&summary_path, &summary_value)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// list_package_imports
// ---------------------------------------------------------------------------

/// Empty filter struct per ADR-010 (list functions take a filter struct).
#[derive(Debug, Clone, Default)]
pub struct ListPackageImportsFilter {}

/// Aggregate all boundaries' import records and run live divergence detection.
///
/// For each boundary that has a `.srs-import/import-records.json`, deserializes
/// the stored `ImportSummary` and, for `UpstreamTracked` records, compares the
/// current definition JSON against the stored reference copy:
/// - Equal → `ConflictState::Clean`
/// - Different → `ConflictState::LocalAhead`
///
/// Boundaries without an import-records.json are silently skipped (normal for
/// the primary package and any boundary not created via `install` or `import`).
pub fn list_package_imports(
    store: &dyn RepositoryStore,
    _filter: ListPackageImportsFilter,
) -> Result<ImportSummary, RepositoryError> {
    let boundaries = store.list_package_boundaries()?;

    let mut all_fields: Vec<ImportRecord> = Vec::new();
    let mut all_types: Vec<ImportRecord> = Vec::new();
    let mut all_views: Vec<ImportRecord> = Vec::new();
    let mut all_blueprints: Vec<ImportRecord> = Vec::new();
    let mut all_protocols: Vec<ImportRecord> = Vec::new();
    let mut all_relation_types: Vec<ImportRecord> = Vec::new();
    let mut all_skipped: Vec<String> = Vec::new();

    for boundary in &boundaries {
        let boundary_path = match &boundary.selector {
            None => "package".to_string(),
            Some(p) => p.clone(),
        };

        let records_key = format!("{boundary_path}/.srs-import/import-records.json");
        let Ok(records_value) = store.load_instance_json(&records_key) else {
            continue;
        };
        let Ok(mut summary) = serde_json::from_value::<ImportSummary>(records_value) else {
            continue;
        };

        // Collect all tracked definition paths for divergence lookups.
        let tracked_paths: Vec<&str> = boundary
            .field_paths
            .iter()
            .chain(&boundary.type_paths)
            .chain(&boundary.blueprint_paths)
            .chain(&boundary.protocol_paths)
            .chain(&boundary.view_paths)
            .chain(&boundary.relation_type_paths)
            .chain(&boundary.lifecycle_paths)
            .chain(&boundary.composition_paths)
            .map(String::as_str)
            .collect();

        // Run divergence detection for upstream-tracked records.
        let record_lists: [&mut Vec<ImportRecord>; 6] = [
            &mut summary.fields,
            &mut summary.types,
            &mut summary.views,
            &mut summary.blueprints,
            &mut summary.protocols,
            &mut summary.relation_types,
        ];
        for record_list in record_lists {
            for record in record_list.iter_mut() {
                if record.mode != ImportMode::UpstreamTracked {
                    continue;
                }
                // Find the path whose JSON id AND version match this record; fall back to
                // id alone so an in-place local version bump still maps to its file (#1267).
                let matches = |path: &&&str, with_version: bool| {
                    store
                        .load_instance_json(&format!("{boundary_path}/{path}"))
                        .ok()
                        .is_some_and(|v| {
                            v["id"].as_str() == Some(record.definition_id.as_str())
                                && (!with_version
                                    || v["version"].as_u64().unwrap_or(1)
                                        == u64::from(record.version))
                        })
                };
                let def_path = tracked_paths
                    .iter()
                    .find(|p| matches(p, true))
                    .or_else(|| tracked_paths.iter().find(|p| matches(p, false)));

                let Some(&def_path) = def_path else {
                    all_skipped.push(format!(
                        "divergence skipped for {}: definition not found in boundary",
                        record.definition_id
                    ));
                    continue;
                };

                let current = store
                    .load_instance_json(&format!("{boundary_path}/{def_path}"))
                    .ok();
                let reference = store
                    .load_instance_json(&format!("{boundary_path}/.srs-import/refs/{def_path}"))
                    .ok();

                if let (Some(cur), Some(ref_)) = (current, reference) {
                    record.conflict_state = Some(if cur == ref_ {
                        ConflictState::Clean
                    } else {
                        ConflictState::LocalAhead
                    });
                }
            }
        }

        all_fields.extend(summary.fields);
        all_types.extend(summary.types);
        all_views.extend(summary.views);
        all_blueprints.extend(summary.blueprints);
        all_protocols.extend(summary.protocols);
        all_relation_types.extend(summary.relation_types);
        all_skipped.extend(summary.skipped_definitions);
    }

    Ok(ImportSummary {
        generated_at: chrono::Utc::now().to_rfc3339(),
        fields: all_fields,
        types: all_types,
        views: all_views,
        blueprints: all_blueprints,
        protocols: all_protocols,
        relation_types: all_relation_types,
        skipped_definitions: all_skipped,
    })
}

/// `ImportSummary.skippedDefinitions` as structured findings, entry for entry
/// (ADR-057, srs-rust#1339). The list mixes two shapes: a message written by
/// the import-record writer (`skipped <path>: load failed`, `skipped <path>:
/// missing id`) and a bare path (a definition whose kind has no import
/// record). The text list is unchanged. Every entry is a warning, because the
/// import itself succeeded; the path is the `message`'s subject.
pub fn skipped_definition_diagnostics(skipped: &[String]) -> Vec<crate::diagnostic::Diagnostic> {
    let mut findings = crate::diagnostic::Diagnostics::new();
    for entry in skipped {
        let code = if entry.starts_with("skipped ") && entry.ends_with(": load failed") {
            "import-definition-load-failed"
        } else if entry.starts_with("skipped ") && entry.ends_with(": missing id") {
            "import-definition-missing-id"
        } else {
            "import-definition-kind-untracked"
        };
        findings.warning(code, entry.clone());
    }
    findings.into_parts().1
}

/// Input for updating package boundary metadata.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePackageMetadataInput {
    pub namespace: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
}

/// Result for update_package_metadata
#[derive(Debug, Clone)]
pub struct UpdatePackageMetadataResult {
    pub boundary: PackageBoundary,
}

/// Update package boundary metadata (namespace/name/version only).
/// Never touches field_paths or type_paths.
pub fn update_package_metadata(
    store: &dyn RepositoryStore,
    selector: PackageSelector,
    input: UpdatePackageMetadataInput,
) -> Result<UpdatePackageMetadataResult, RepositoryError> {
    let mut boundary = store.load_package_boundary(&selector)?;
    if let Some(ns) = input.namespace {
        boundary.namespace = ns;
    }
    if let Some(name) = input.name {
        boundary.name = name;
    }
    if let Some(version) = input.version {
        boundary.version = version;
    }
    store.save_package_boundary_metadata(&boundary)?;
    Ok(UpdatePackageMetadataResult { boundary })
}

#[cfg(test)]
mod tests {

    #[test]
    fn skipped_definition_diagnostics_parallel_the_text_list() {
        let skipped = vec![
            "skipped a/b.json: load failed".to_string(),
            "skipped c.json: missing id".to_string(),
            "composition/x.json".to_string(),
        ];
        let d = skipped_definition_diagnostics(&skipped);
        let codes: Vec<&str> = d.iter().map(|x| x.code.as_str()).collect();
        assert_eq!(
            codes,
            [
                "import-definition-load-failed",
                "import-definition-missing-id",
                "import-definition-kind-untracked"
            ]
        );
        let messages: Vec<&String> = d.iter().map(|x| &x.message).collect();
        assert_eq!(messages, skipped.iter().collect::<Vec<_>>());
        assert!(skipped_definition_diagnostics(&[]).is_empty());
    }
    use super::*;
    use crate::package_types::DefinitionKind;
    use crate::store::memory::MemoryStore;
    use srs_core::types::field::{AiGuidance, FieldType};
    use srs_schema::RELATION_TYPE_SCHEMA_ID;

    fn make_field(id: &str, name: &str) -> Field {
        Field {
            schema: None,
            id: id.to_string(),
            namespace: "com.test".to_string(),
            name: name.to_string(),
            version: 1,
            field_type: FieldType::string(),
            description: "A test field".to_string(),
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

    fn make_type(id: &str, name: &str) -> RecordType {
        RecordType {
            schema: None,
            ai_guidance: None,
            tags: None,
            id: id.to_string(),
            namespace: "com.test".to_string(),
            name: name.to_string(),
            version: 1,
            description: "A test type".to_string(),
            fields: vec![],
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

    #[test]
    fn list_fields_returns_fields() {
        let store = MemoryStore::with_field(make_field(
            "00000000-0000-0000-0000-000000000001",
            "test-field",
        ));
        let fields = list_fields(&store).unwrap();
        // Core fields are always present; assert our field is among them.
        assert!(
            fields
                .iter()
                .any(|f| f.name == "test-field" && f.namespace == "com.test"),
            "test-field must be in the list"
        );
    }

    #[test]
    fn list_fields_by_namespace_filters() {
        let store = MemoryStore::with_field(make_field(
            "00000000-0000-0000-0000-000000000001",
            "test-field",
        ));

        let fields = list_fields_by_namespace(&store, "com.test").unwrap();
        assert_eq!(fields.len(), 1);

        let empty = list_fields_by_namespace(&store, "other").unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn get_field_by_id_finds_field() {
        let store = MemoryStore::with_field(make_field(
            "00000000-0000-0000-0000-000000000001",
            "test-field",
        ));

        let result = get_field_by_id(&store, "00000000-0000-0000-0000-000000000001").unwrap();
        match result {
            GetFieldResult::Found(field) => assert_eq!(field.name, "test-field"),
            GetFieldResult::NotFound => panic!("Should have found field"),
        }
    }

    #[test]
    fn get_field_by_id_not_found() {
        let store = MemoryStore::with_field(make_field(
            "00000000-0000-0000-0000-000000000001",
            "test-field",
        ));

        let result = get_field_by_id(&store, "00000000-0000-0000-0000-000000000999").unwrap();
        match result {
            GetFieldResult::Found(_) => panic!("Should not have found field"),
            GetFieldResult::NotFound => (),
        }
    }

    #[test]
    fn list_types_returns_types() {
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000002",
            "test-type",
        ));
        let types = list_types(&store).unwrap();
        // Core types are always present; assert our type is among them.
        let found = types.iter().find(|t| t.name == "test-type").unwrap();
        assert_eq!(found.field_count, 0);
    }

    #[test]
    fn get_type_by_id_finds_type() {
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000002",
            "test-type",
        ));

        let result = get_type_by_id(&store, "00000000-0000-0000-0000-000000000002", 1).unwrap();
        match result {
            GetTypeResult::Found(record_type) => assert_eq!(record_type.name, "test-type"),
            GetTypeResult::NotFound => panic!("Should have found type"),
        }
    }

    #[test]
    fn get_type_by_name_finds_type() {
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000002",
            "test-type",
        ));

        let result = get_type_by_name(&store, "com.test", "test-type").unwrap();
        match result {
            GetTypeResult::Found(record_type) => assert_eq!(record_type.name, "test-type"),
            GetTypeResult::NotFound => panic!("Should have found type"),
        }
    }

    #[test]
    fn field_create_updates_package_json() {
        let store = MemoryStore::default();
        let field = make_field("00000000-0000-0000-0000-000000000010", "new-field");

        let result = create_field(&store, field).unwrap();
        assert_eq!(result.field.id, "00000000-0000-0000-0000-000000000010");

        // package.json should now list the field
        let pkg = store.load_package_json().unwrap();
        let fields = pkg["fields"].as_array().unwrap();
        assert!(fields
            .iter()
            .any(|f| f.as_str().unwrap().contains("new-field")));
    }

    #[test]
    fn field_delete_removes_from_package_json() {
        let store = MemoryStore::with_field(make_field(
            "00000000-0000-0000-0000-000000000001",
            "test-field",
        ));

        delete_field(&store, "00000000-0000-0000-0000-000000000001").unwrap();

        let pkg = store.load_package_json().unwrap();
        let fields = pkg["fields"].as_array().unwrap();
        assert!(!fields
            .iter()
            .any(|f| f.as_str().unwrap().contains("00000000")));
    }

    #[test]
    fn type_create_updates_package_json() {
        let store = MemoryStore::default();
        let rt = make_type("00000000-0000-0000-0000-000000000020", "new-type");

        let result = create_type(&store, rt).unwrap();
        assert_eq!(
            result.record_type.id,
            "00000000-0000-0000-0000-000000000020"
        );

        let pkg = store.load_package_json().unwrap();
        let types = pkg["types"].as_array().unwrap();
        assert!(types
            .iter()
            .any(|t| t.as_str().unwrap().contains("new-type")));
    }

    /// srs-rust#1098: `type.json`'s `version` requires `minimum: 1`, but `RecordType.version`
    /// is a bare `u32` (Rust happily allows `0`). Before this fix, `create_type` wrote such a
    /// type to disk and it would only fail at the next `repo validate`/catalog load.
    #[test]
    fn create_type_rejects_schema_violation() {
        let store = MemoryStore::default();
        let mut rt = make_type("00000000-0000-0000-0000-000000000021", "bad-version");
        rt.version = 0;

        let result = create_type(&store, rt);
        assert!(
            matches!(result, Err(RepositoryError::SchemaValidation { .. })),
            "expected SchemaValidation (version must be >= 1 per type.json), got {result:?}"
        );

        let pkg = store.load_package_json().unwrap();
        let types = pkg["types"].as_array().unwrap();
        assert!(
            !types
                .iter()
                .any(|t| t.as_str().unwrap().contains("bad-version")),
            "no type file should have been registered after a rejected create"
        );
    }

    #[test]
    fn type_create_rejects_dangling_field_id() {
        let store = MemoryStore::default();
        let mut rt = make_type("00000000-0000-0000-0000-000000000021", "probe");
        rt.fields = vec![srs_core::types::record_type::FieldAssignment {
            field_id: "00000000-0000-0000-0000-0000000000ff".to_string(),
            order: 0,
            required: true,
            display_label: None,
            description: None,
        }];

        let result = create_type(&store, rt);
        assert!(
            matches!(
                result,
                Err(RepositoryError::FieldNotFound { ref field_id }) if field_id == "00000000-0000-0000-0000-0000000000ff"
            ),
            "expected FieldNotFound, got {result:?}"
        );

        // Nothing should have been written: package.json's types array is unchanged.
        let pkg = store.load_package_json().unwrap();
        let types = pkg["types"].as_array().unwrap();
        assert!(
            !types.iter().any(|t| t.as_str().unwrap().contains("probe")),
            "no type file should have been registered after a rejected create"
        );
    }

    fn assert_type_refused_and_unwritten(
        store: &MemoryStore,
        result: Result<impl std::fmt::Debug, RepositoryError>,
        needle: &str,
        name: &str,
    ) {
        match result {
            Err(RepositoryError::InvalidInput { message }) => assert!(
                message.contains(needle),
                "expected '{needle}' in refusal, got: {message}"
            ),
            other => panic!("expected InvalidInput naming '{needle}', got {other:?}"),
        }
        let pkg = store.load_package_json().unwrap();
        assert!(
            !pkg["types"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t.as_str().unwrap().contains(name)),
            "nothing may be written after a refused type write"
        );
    }

    /// srs-rust#1543, I-4/I-5: an inline lifecycle `repo validate` rejects is refused at create.
    #[test]
    fn type_create_refuses_invalid_inline_lifecycle() {
        let store = MemoryStore::default();
        let mut rt = make_type("00000000-0000-0000-0000-000000000031", "bad-lifecycle");
        rt.lifecycle = Some(
            serde_json::from_value(serde_json::json!({
                "initialState": "nope",
                "states": [{"key": "draft"}],
                "transitions": [{"name": "go", "from": "draft", "to": "gone"}]
            }))
            .unwrap(),
        );
        let result = create_type(&store, rt);
        assert_type_refused_and_unwritten(&store, result, "unknown to-state", "bad-lifecycle");
    }

    /// srs-rust#1691, V8: a `lifecycleRef` naming no installed Lifecycle is refused at create.
    #[test]
    fn type_create_refuses_unresolved_lifecycle_ref() {
        let store = MemoryStore::default();
        let mut rt = make_type("00000000-0000-0000-0000-000000000035", "dangling-lc");
        rt.lifecycle_ref = Some("00000000-0000-0000-0000-0000000000bb".to_string());
        let result = create_type(&store, rt);
        assert_type_refused_and_unwritten(&store, result, "V8", "dangling-lc");
    }

    /// srs-rust#1543, I-39: `extendsTypeId` naming no Type is refused at create.
    #[test]
    fn type_create_refuses_unresolved_extends() {
        let store = MemoryStore::default();
        let mut rt = make_type("00000000-0000-0000-0000-000000000032", "orphan-child");
        rt.extends_type_id = Some("00000000-0000-0000-0000-0000000000aa".to_string());
        let result = create_type(&store, rt);
        assert_type_refused_and_unwritten(
            &store,
            result,
            "would fail repo validate",
            "orphan-child",
        );
    }

    /// srs-rust#1543, I-39: an update that makes a Type extend itself (a cycle) is refused.
    #[test]
    fn type_update_refuses_extends_cycle() {
        let id = "00000000-0000-0000-0000-000000000033";
        let store = MemoryStore::with_type(make_type(id, "cyclic"));
        let mut rt = make_type(id, "cyclic");
        rt.extends_type_id = Some(id.to_string());
        let result = update_type(&store, rt);
        assert!(
            matches!(result, Err(RepositoryError::InvalidInput { ref message }) if message.contains("would fail repo validate")),
            "expected a refusal, got {result:?}"
        );
    }

    /// srs-rust#1543, I-131: two Fields sharing a name in one Type's field set are refused.
    #[test]
    fn type_create_refuses_duplicate_effective_field_name() {
        let store =
            MemoryStore::with_field(make_field("aaaa0041-0000-0000-0000-000000000041", "title"));
        let mut rt = make_type("00000000-0000-0000-0000-000000000034", "dup-names");
        rt.fields = [
            "aaaa0041-0000-0000-0000-000000000041",
            "aaaa0041-0000-0000-0000-000000000041",
        ]
        .iter()
        .enumerate()
        .map(|(i, id)| srs_core::types::record_type::FieldAssignment {
            field_id: id.to_string(),
            order: i as u32,
            required: false,
            display_label: None,
            description: None,
        })
        .collect();
        let result = create_type(&store, rt);
        assert_type_refused_and_unwritten(&store, result, "title", "dup-names");
    }

    /// Invariant 10 (RFC-019): a cross-field rule naming a Field outside the Type's effective
    /// field list is refused at write; a package Field the Type does not assign is outside too.
    #[test]
    fn type_create_refuses_cross_field_rule_naming_unassigned_field() {
        let store =
            MemoryStore::with_field(make_field("aaaa0042-0000-0000-0000-000000000042", "status"));
        let mut rt = make_type("00000000-0000-0000-0000-000000000035", "i10-unassigned");
        rt.validation_rules = Some(
            serde_json::from_value(serde_json::json!([{
                "type": "conditional-required",
                "predicateFieldId": "aaaa0042-0000-0000-0000-000000000042",
                "predicateValue": "x",
                "targetFieldId": "no-such-field",
            }]))
            .unwrap(),
        );
        let result = create_type(&store, rt);
        assert_type_refused_and_unwritten(&store, result, "I-10", "i10-unassigned");
    }

    fn mixed_kind_rules() -> Vec<srs_core::types::record_type::CrossFieldRule> {
        serde_json::from_value(serde_json::json!([{
            "type": "mutual-exclusion",
            "fieldIds": ["a", "b"],
            "predicateFieldId": "a",
            "predicateValue": "x",
            "targetFieldId": "b",
        }]))
        .unwrap()
    }

    #[test]
    fn type_create_refuses_cross_field_rule_with_another_kinds_property() {
        let store = MemoryStore::default();
        let mut rt = make_type("00000000-0000-0000-0000-000000000023", "mixed-rule");
        rt.validation_rules = Some(mixed_kind_rules());

        let result = create_type(&store, rt);
        assert!(
            matches!(
                result,
                Err(RepositoryError::InvalidInput { ref message })
                    if message.contains("I-96") && message.contains("'predicateFieldId'")
            ),
            "expected InvalidInput naming the rule and property, got {result:?}"
        );

        let pkg = store.load_package_json().unwrap();
        let types = pkg["types"].as_array().unwrap();
        assert!(
            !types
                .iter()
                .any(|t| t.as_str().unwrap().contains("mixed-rule")),
            "no type file should have been registered after a refused create"
        );
    }

    #[test]
    fn type_create_refuses_conditional_forbidden_rule_with_field_ids() {
        let store = MemoryStore::default();
        let mut rt = make_type("00000000-0000-0000-0000-000000000025", "forbidden-rule");
        rt.validation_rules = Some(
            serde_json::from_value(serde_json::json!([{
                "type": "conditional-forbidden",
                "predicateFieldId": "a",
                "predicateValue": "x",
                "targetFieldId": "b",
                "fieldIds": ["a", "b"],
            }]))
            .unwrap(),
        );

        let result = create_type(&store, rt);
        assert!(
            matches!(
                result,
                Err(RepositoryError::InvalidInput { ref message })
                    if message.contains("I-96") && message.contains("'fieldIds'")
            ),
            "expected InvalidInput naming I-96 and fieldIds, got {result:?}"
        );
    }

    #[test]
    fn type_update_refuses_cross_field_rule_with_another_kinds_property() {
        let rt = make_type("00000000-0000-0000-0000-000000000024", "mixed-update");
        let store = MemoryStore::with_type(rt.clone());
        let mut updated = rt;
        updated.validation_rules = Some(mixed_kind_rules());

        let result = update_type(&store, updated);
        assert!(
            matches!(
                result,
                Err(RepositoryError::InvalidInput { ref message }) if message.contains("I-96")
            ),
            "expected InvalidInput, got {result:?}"
        );
    }

    #[test]
    fn type_create_accepts_implicit_core_field_id() {
        // The implicit core package (ADR-025) is merged into `load_package()` results on every
        // load, so a Type may reference a core field by id (srs-rust#1291 owner ruling) — both
        // `create_type`'s write-time check and the [R13] catalog check it mirrors now resolve
        // against the on-disk definitions plus the core package, not the on-disk set alone.
        let store = MemoryStore::default();
        let core_field_id = store
            .load_package()
            .unwrap()
            .fields
            .iter()
            .find(|f| f.namespace == "com.semanticops.core")
            .expect("implicit core package merges at least one field")
            .id
            .clone();

        let mut rt = make_type("00000000-0000-0000-0000-000000000022", "core-probe");
        rt.fields = vec![srs_core::types::record_type::FieldAssignment {
            field_id: core_field_id.clone(),
            order: 0,
            required: true,
            display_label: None,
            description: None,
        }];

        let result = create_type(&store, rt).unwrap();
        assert_eq!(result.record_type.fields[0].field_id, core_field_id);

        // And the type just written must still pass [R13] at the next catalog load — the
        // exact bug this issue closes (srs-rust#1039's fix rejected the reference at create
        // time instead of making it resolve).
        let catalog = store.catalog().unwrap();
        assert!(
            !catalog.has_fatal(),
            "a type assigning a core fieldId must not trip [R13] at catalog load: {:?}",
            catalog.diagnostics
        );
    }

    #[test]
    fn type_update_rejects_dangling_field_id() {
        // `update_type` previously had no field-existence check at all (srs-rust#1291 owner
        // ruling) — a hand-written update could introduce a dangling fieldId and only fail
        // much later, fatally, at the next `repo validate`.
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000023",
            "update-probe",
        ));
        let mut rt = make_type("00000000-0000-0000-0000-000000000023", "update-probe");
        rt.fields = vec![srs_core::types::record_type::FieldAssignment {
            field_id: "00000000-0000-0000-0000-0000000000ff".to_string(),
            order: 0,
            required: true,
            display_label: None,
            description: None,
        }];

        let result = update_type(&store, rt);
        assert!(
            matches!(
                result,
                Err(RepositoryError::FieldNotFound { ref field_id })
                    if field_id == "00000000-0000-0000-0000-0000000000ff"
            ),
            "expected FieldNotFound, got {result:?}"
        );
    }

    #[test]
    fn type_update_accepts_implicit_core_field_id() {
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000024",
            "update-core-probe",
        ));
        let core_field_id = store
            .load_package()
            .unwrap()
            .fields
            .iter()
            .find(|f| f.namespace == "com.semanticops.core")
            .expect("implicit core package merges at least one field")
            .id
            .clone();

        let mut rt = make_type("00000000-0000-0000-0000-000000000024", "update-core-probe");
        rt.fields = vec![srs_core::types::record_type::FieldAssignment {
            field_id: core_field_id.clone(),
            order: 0,
            required: true,
            display_label: None,
            description: None,
        }];

        let result = update_type(&store, rt).unwrap();
        assert_eq!(result.record_type.fields[0].field_id, core_field_id);
    }

    #[test]
    fn type_create_accepts_local_field_id() {
        // Consistency check: a fieldId that legitimately resolves (a local field already in
        // the package) must not be rejected by the new check, and the written type must in
        // turn pass the exact same [R13] catalog check it was validated against.
        let field = make_field("00000000-0000-0000-0000-000000000030", "local-field");
        let store = MemoryStore::with_field(field);

        let mut rt = make_type("00000000-0000-0000-0000-000000000031", "local-probe");
        rt.fields = vec![srs_core::types::record_type::FieldAssignment {
            field_id: "00000000-0000-0000-0000-000000000030".to_string(),
            order: 0,
            required: true,
            display_label: None,
            description: None,
        }];

        let result = create_type(&store, rt).unwrap();
        assert_eq!(result.record_type.fields.len(), 1);

        let catalog = store.catalog().unwrap();
        assert!(
            !catalog.has_fatal(),
            "a type accepted by create_type must not trip [R13] at catalog load: {:?}",
            catalog.diagnostics
        );
    }

    #[test]
    fn type_delete_removes_from_package_json() {
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000002",
            "test-type",
        ));

        delete_type(&store, "00000000-0000-0000-0000-000000000002", 1).unwrap();

        let pkg = store.load_package_json().unwrap();
        let types = pkg["types"].as_array().unwrap();
        assert!(!types
            .iter()
            .any(|t| t.as_str().unwrap().contains("00000000")));
    }

    // --- Phase 3: package lifecycle tests ---

    #[test]
    fn create_package_auto_registers_boundary() {
        let store = MemoryStore::default();
        let input = CreatePackageInput {
            id: "ext-pkg-001".to_string(),
            namespace: "com.ext".to_string(),
            name: "extension".to_string(),
            version: "1.0.0".to_string(),
            boundary_path: Some("pkg/ext".to_string()),
        };
        create_package(&store, input).unwrap();

        let boundaries = store.list_package_boundaries().unwrap();
        let has_ext = boundaries
            .iter()
            .any(|b| b.selector == Some("pkg/ext".to_string()));
        assert!(
            has_ext,
            "boundary should be registered after create_package"
        );
    }

    #[test]
    fn create_package_rejects_primary_path() {
        let store = MemoryStore::default();
        let input = CreatePackageInput {
            id: "bad-pkg".to_string(),
            namespace: "com.ext".to_string(),
            name: "bad".to_string(),
            version: "1.0.0".to_string(),
            boundary_path: Some("package".to_string()),
        };
        let result = create_package(&store, input);
        assert!(
            matches!(
                result,
                Err(RepositoryError::InvalidRepositoryInitialization { .. })
            ),
            "expected error for reserved path 'package'"
        );
    }

    #[test]
    fn create_package_rejects_duplicate_id() {
        let store = MemoryStore::default();
        let input = CreatePackageInput {
            id: "dup-pkg".to_string(),
            namespace: "com.ext".to_string(),
            name: "ext".to_string(),
            version: "1.0.0".to_string(),
            boundary_path: Some("pkg/ext".to_string()),
        };
        create_package(&store, input.clone()).unwrap();
        let second = create_package(
            &store,
            CreatePackageInput {
                boundary_path: Some("pkg/ext2".to_string()),
                ..input
            },
        );
        assert!(
            matches!(
                second,
                Err(RepositoryError::PackageAlreadyRegistered { .. })
            ),
            "second create with same id should fail"
        );
    }

    #[test]
    fn import_package_local_registers_logical_package() {
        let store = MemoryStore::default();
        // Pre-seed a package.json at a sub-package path
        let pkg_json = serde_json::json!({
            "id": "import-pkg-001",
            "namespace": "com.imported",
            "name": "imported",
            "version": "2.0.0",
            "fields": [],
            "types": []
        });
        store
            .save_instance_json("external/mypkg/package.json", &pkg_json)
            .unwrap();

        let input = ImportPackageLocalInput {
            source_path: "external/mypkg".to_string(),
            mode: Default::default(),
        };
        let result = import_package_local(&store, input).unwrap();
        assert_eq!(result.id, "import-pkg-001");
        assert_eq!(result.namespace, "com.imported");
        assert_eq!(result.selector, Some("external/mypkg".to_string()));

        // list_packages should now include it
        let packages = list_packages(&store).unwrap();
        assert!(
            packages.iter().any(|p| p.id == "import-pkg-001"),
            "imported package should appear in list_packages"
        );
    }

    #[test]
    fn import_package_local_rejects_duplicate() {
        let store = MemoryStore::default();
        let pkg_json = serde_json::json!({
            "id": "dup-import",
            "namespace": "com.test",
            "name": "dup",
            "version": "1.0.0",
            "fields": [],
            "types": []
        });
        store
            .save_instance_json("ext/dup/package.json", &pkg_json)
            .unwrap();

        import_package_local(
            &store,
            ImportPackageLocalInput {
                source_path: "ext/dup".to_string(),
                mode: Default::default(),
            },
        )
        .unwrap();

        // Seed a second path with same id
        store
            .save_instance_json("ext/dup2/package.json", &pkg_json)
            .unwrap();
        let second = import_package_local(
            &store,
            ImportPackageLocalInput {
                source_path: "ext/dup2".to_string(),
                mode: Default::default(),
            },
        );
        assert!(
            matches!(
                second,
                Err(RepositoryError::PackageAlreadyRegistered { .. })
            ),
            "duplicate import should return PackageAlreadyRegistered"
        );
    }

    #[test]
    fn import_package_local_rejects_missing_source() {
        let store = MemoryStore::default();
        let result = import_package_local(
            &store,
            ImportPackageLocalInput {
                source_path: "nonexistent/path".to_string(),
                mode: Default::default(),
            },
        );
        assert!(
            matches!(result, Err(RepositoryError::PackageRefMissing { .. })),
            "missing source should return PackageRefMissing"
        );
    }

    #[test]
    fn import_package_local_creates_import_records() {
        use crate::store::RepositoryStore;
        use srs_core::extensions::import_tracking::ImportMode;

        let store = MemoryStore::default();
        // field_paths are read from package.json by from_pkg_json — no add_definition_to_boundary needed.
        let pkg_json = serde_json::json!({
            "id": "local-pkg-001",
            "namespace": "com.local",
            "name": "local",
            "version": "1.0.0",
            "fields": ["fields/alpha.json"],
            "types": []
        });
        let field_json = serde_json::json!({
            "id": "00000000-0000-4000-8000-00000000aa01",
            "namespace": "com.local",
            "name": "alpha",
            "version": 1,
            "valueType": "string",
            "description": "A local field.",
            "createdAt": "2026-01-01T00:00:00Z"
        });
        store
            .save_instance_json("local/pkg/package.json", &pkg_json)
            .unwrap();
        store
            .save_instance_json("local/pkg/fields/alpha.json", &field_json)
            .unwrap();

        import_package_local(
            &store,
            ImportPackageLocalInput {
                source_path: "local/pkg".to_string(),
                mode: ImportMode::UpstreamTracked,
            },
        )
        .unwrap();

        let summary_json = store
            .load_instance_json("local/pkg/.srs-import/import-records.json")
            .expect("import-records.json must exist after import_package_local");

        let fields = summary_json["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0]["mode"].as_str(), Some("upstream-tracked"));
        assert_eq!(fields[0]["definitionType"].as_str(), Some("field"));
        assert_eq!(
            fields[0]["definitionId"].as_str(),
            Some("00000000-0000-4000-8000-00000000aa01")
        );
    }

    #[test]
    fn import_package_local_respects_mode() {
        use crate::store::RepositoryStore;
        use srs_core::extensions::import_tracking::ImportMode;

        let store = MemoryStore::default();
        let pkg_json = serde_json::json!({
            "id": "fork-pkg-001",
            "namespace": "com.fork",
            "name": "fork",
            "version": "1.0.0",
            "fields": ["fields/beta.json"],
            "types": []
        });
        let field_json = serde_json::json!({
            "id": "00000000-0000-4000-8000-00000000bb01",
            "namespace": "com.fork",
            "name": "beta",
            "version": 1,
            "valueType": "string",
            "description": "A forked field.",
            "createdAt": "2026-01-01T00:00:00Z"
        });
        store
            .save_instance_json("fork/pkg/package.json", &pkg_json)
            .unwrap();
        store
            .save_instance_json("fork/pkg/fields/beta.json", &field_json)
            .unwrap();

        import_package_local(
            &store,
            ImportPackageLocalInput {
                source_path: "fork/pkg".to_string(),
                mode: ImportMode::LocalFork,
            },
        )
        .unwrap();

        let summary_json = store
            .load_instance_json("fork/pkg/.srs-import/import-records.json")
            .expect("import-records.json must exist");

        let fields = summary_json["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0]["mode"].as_str(), Some("local-fork"));
    }

    #[test]
    fn update_package_metadata_does_not_rewrite_definitions() {
        use crate::store::RepositoryStore;

        let store = MemoryStore::default();
        // Add a field path to the primary boundary
        store
            .add_definition_to_boundary(&None, DefinitionKind::Field, "fields/keep-me.json")
            .unwrap();

        update_package_metadata(
            &store,
            None,
            UpdatePackageMetadataInput {
                name: Some("updated-name".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let boundary = store.load_package_boundary(&None).unwrap();
        assert_eq!(boundary.name, "updated-name");
        assert!(
            boundary
                .field_paths
                .contains(&"fields/keep-me.json".to_string()),
            "field_paths should be preserved after metadata update"
        );
    }

    #[test]
    fn update_package_metadata_changes_name() {
        let store = MemoryStore::default();
        update_package_metadata(
            &store,
            None,
            UpdatePackageMetadataInput {
                name: Some("new-name".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let packages = list_packages(&store).unwrap();
        let primary = packages.iter().find(|p| p.boundary_path.is_none()).unwrap();
        assert_eq!(primary.name, "new-name");
    }

    // --- Phase 4: package-aware definition tests ---

    #[test]
    fn create_field_refuses_allowed_values_without_closed_domain() {
        let store = MemoryStore::default();
        let mut field = make_field("00000000-0000-0000-0000-abc000000002", "status");
        field.field_type.allowed_values = Some(vec!["working".into(), "partial".into()]);
        field.field_type.value_domain = None;

        let err = create_field(&store, field.clone()).unwrap_err();
        assert_eq!(err.code(), "invalid-input");
        assert!(err.to_string().contains("[R3]"), "{err}");

        // Update path refuses it too.
        assert!(update_field(&store, field).is_err());
    }

    #[test]
    fn create_field_in_sub_package() {
        use crate::store::RepositoryStore;

        let store = MemoryStore::default();
        let selector = Some("pkg/ext".to_string());
        store.register_package_boundary(&selector).unwrap();

        let field = make_field("00000000-0000-0000-0000-abc000000001", "ext-field");
        create_field_in_package(&store, field, selector.clone()).unwrap();

        let boundary = store.load_package_boundary(&selector).unwrap();
        assert!(
            boundary.field_paths.iter().any(|p| p.contains("ext-field")),
            "field path should appear in sub-package boundary"
        );

        // Primary boundary should NOT have it
        let primary = store.load_package_boundary(&None).unwrap();
        assert!(
            !primary.field_paths.iter().any(|p| p.contains("ext-field")),
            "field should not appear in primary boundary"
        );
    }

    #[test]
    fn delete_field_removes_from_boundary_index() {
        let store = MemoryStore::with_field(make_field(
            "00000000-0000-0000-0000-000000000001",
            "test-field",
        ));

        delete_field(&store, "00000000-0000-0000-0000-000000000001").unwrap();

        let boundary = store.load_package_boundary(&None).unwrap();
        assert!(
            !boundary.field_paths.iter().any(|p| p.contains("00000000")),
            "field path should be removed from boundary after delete"
        );
    }

    #[test]
    fn delete_field_blocked_when_type_assigns_it() {
        use srs_core::types::record_type::FieldAssignment;

        let field = make_field("00000000-0000-0000-0000-000000000001", "test-field");
        let mut record_type = make_type("00000000-0000-0000-0000-000000000002", "test-type");
        record_type.fields = vec![FieldAssignment {
            field_id: "00000000-0000-0000-0000-000000000001".to_string(),
            order: 0,
            required: false,
            display_label: None,
            description: None,
        }];
        let store = MemoryStore::with_field_and_type(field, record_type);

        let result = delete_field(&store, "00000000-0000-0000-0000-000000000001");
        match result {
            Err(RepositoryError::CannotDeleteInUse {
                entity_type,
                id,
                used_by,
            }) => {
                assert_eq!(entity_type, "field");
                assert_eq!(id, "00000000-0000-0000-0000-000000000001");
                assert!(used_by.contains(&"00000000-0000-0000-0000-000000000002".to_string()));
            }
            other => panic!("expected CannotDeleteInUse, got {:?}", other),
        }

        // Field unchanged (still resolvable via the boundary)
        let boundary = store.load_package_boundary(&None).unwrap();
        assert!(boundary.field_paths.iter().any(|p| p.contains("00000000")));
    }

    #[test]
    fn update_field_resolves_owner_package() {
        let store = MemoryStore::with_field(make_field(
            "00000000-0000-0000-0000-000000000001",
            "test-field",
        ));

        let mut updated_field = make_field("00000000-0000-0000-0000-000000000001", "test-field");
        updated_field.description = "updated description".to_string();

        let result = update_field(&store, updated_field).unwrap();
        assert_eq!(result.field.description, "updated description");
    }

    /// srs-rust#1473: a new version is written beside the old one, so the version records
    /// bind to stays on disk (this replaces the #1412 refusal).
    #[test]
    fn new_type_version_is_written_beside_the_version_records_bind_to() {
        use srs_core::types::record::{FieldValues, Record};

        let tid = "00000000-0000-0000-0000-000000000002";
        let store = MemoryStore::with_type(make_type(tid, "test-type"));
        let record = Record {
            instance_id: "00000000-0000-0000-0000-000000000003".to_string(),
            type_id: tid.to_string(),
            type_version: 1,
            type_namespace: "com.test".to_string(),
            type_name: "test-type".to_string(),
            field_values: FieldValues(serde_json::Map::new()),
            field_meta: None,
            lifecycle_state: None,
            tags: None,
            created_at: None,
            updated_at: None,
            created_by: None,
            extra: std::collections::BTreeMap::new(),
        };
        store.save_record(&record).unwrap();

        let mut v2 = make_type(tid, "test-type");
        v2.version = 2;
        update_type(&store, v2.clone()).unwrap();
        let mut v3 = make_type(tid, "test-type");
        v3.version = 3;
        create_type(&store, v3).unwrap();

        let (v1_path, _) = find_type_path(&store, tid, Some(1)).unwrap().unwrap();
        let (v2_path, _) = find_type_path(&store, tid, Some(2)).unwrap().unwrap();
        assert_eq!(
            v2_path,
            format!(
                "package/{}",
                definition_rel_path(DefinitionKind::Type, "test-type", tid, 2)
            )
        );
        assert!(v2_path.ends_with("-v2.json"), "{v2_path}");
        assert_ne!(v1_path, v2_path);
        assert_eq!(store.load_instance_json(&v1_path).unwrap()["version"], 1);
        let boundary = store.load_package_boundary(&None).unwrap();
        assert_eq!(boundary.type_paths.len(), 3, "{:?}", boundary.type_paths);

        // A same-version update rewrites that version in place and adds no file.
        let mut v2b = v2;
        v2b.description = "second write".to_string();
        update_type(&store, v2b).unwrap();
        assert_eq!(
            store.load_instance_json(&v2_path).unwrap()["description"],
            "second write"
        );
        assert_eq!(
            store.load_package_boundary(&None).unwrap().type_paths.len(),
            3
        );

        // Deleting is per version: v1 is in use, v2 is not.
        assert!(matches!(
            delete_type(&store, tid, 1),
            Err(RepositoryError::CannotDeleteInUse { .. })
        ));
        delete_type(&store, tid, 2).unwrap();
        assert!(find_type_path(&store, tid, Some(1)).unwrap().is_some());
        assert!(find_type_path(&store, tid, Some(2)).unwrap().is_none());
    }

    #[test]
    fn new_field_version_is_written_beside_the_old_one() {
        let fid = "00000000-0000-0000-0000-000000000001";
        let store = MemoryStore::with_field(make_field(fid, "test-field"));
        let mut v2 = make_field(fid, "test-field");
        v2.version = 2;
        update_field(&store, v2).unwrap();

        let (v1_path, _) = find_field_path(&store, fid, Some(1)).unwrap().unwrap();
        let (v2_path, _) = find_field_path(&store, fid, Some(2)).unwrap().unwrap();
        assert!(
            v2_path.ends_with("test-field-00000000-v2.json"),
            "{v2_path}"
        );
        assert_ne!(v1_path, v2_path);
        assert_eq!(
            store
                .load_package_boundary(&None)
                .unwrap()
                .field_paths
                .len(),
            2
        );
    }

    #[test]
    fn delete_type_resolves_owner_package() {
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000002",
            "test-type",
        ));

        delete_type(&store, "00000000-0000-0000-0000-000000000002", 1).unwrap();

        let boundary = store.load_package_boundary(&None).unwrap();
        assert!(
            !boundary.type_paths.iter().any(|p| p.contains("00000000")),
            "type path should be removed from boundary after delete"
        );
    }

    #[test]
    fn delete_type_blocked_when_record_instantiates_it() {
        use srs_core::types::record::{FieldValues, Record};

        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000002",
            "test-type",
        ));

        let record = Record {
            instance_id: "00000000-0000-0000-0000-000000000003".to_string(),
            type_id: "00000000-0000-0000-0000-000000000002".to_string(),
            type_version: 1,
            type_namespace: "com.test".to_string(),
            type_name: "test-type".to_string(),
            field_values: FieldValues(serde_json::Map::new()),
            field_meta: None,
            lifecycle_state: None,
            tags: None,
            created_at: None,
            updated_at: None,
            created_by: None,
            extra: std::collections::BTreeMap::new(),
        };
        store.save_record(&record).unwrap();

        let result = delete_type(&store, "00000000-0000-0000-0000-000000000002", 1);
        match result {
            Err(RepositoryError::CannotDeleteInUse {
                entity_type,
                id,
                used_by,
            }) => {
                assert_eq!(entity_type, "type");
                assert_eq!(id, "00000000-0000-0000-0000-000000000002");
                assert!(used_by.contains(&"00000000-0000-0000-0000-000000000003".to_string()));
            }
            other => panic!("expected CannotDeleteInUse, got {:?}", other),
        }

        // Type unchanged (still resolvable via the boundary)
        let boundary = store.load_package_boundary(&None).unwrap();
        assert!(boundary.type_paths.iter().any(|p| p.contains("00000000")));
    }

    #[test]
    fn list_fields_by_package_filters_correctly() {
        use crate::store::RepositoryStore;

        let store = MemoryStore::default();
        let selector = Some("pkg/ext".to_string());
        store.register_package_boundary(&selector).unwrap();

        // Create field in sub-package
        create_field_in_package(
            &store,
            make_field("00000000-0000-0000-0000-aaa000000001", "ext-only-field"),
            selector.clone(),
        )
        .unwrap();

        // Seed sub-package data so load_package() can see it (need package.json with this field)
        // list_fields_by_package uses list_fields_internal which uses load_package() —
        // since MemoryStore's Package object won't have the sub-package field loaded,
        // only the provenance filtering is tested here.

        // Create a field in primary
        create_field(
            &store,
            make_field("00000000-0000-0000-0000-bbb000000002", "primary-field"),
        )
        .unwrap();

        // list_fields_by_package for sub-package should return only sub-package fields
        // (but load_package() won't see the sub-field since MemoryStore's Package is static)
        // The key behaviour: primary filter should not include sub-package fields
        let primary_fields = list_fields_by_package(&store, None).unwrap();
        assert!(
            primary_fields.iter().all(|f| f.source_package.is_none()),
            "fields from primary package filter should have no source_package"
        );
    }

    #[test]
    fn list_fields_includes_source_package() {
        let store = MemoryStore::with_field(make_field(
            "00000000-0000-0000-0000-000000000001",
            "test-field",
        ));

        let fields = list_fields(&store).unwrap();
        // Primary package fields have source_package = None
        assert!(
            fields.iter().any(|f| f.source_package.is_none()),
            "primary package fields should have source_package = None"
        );
    }

    #[test]
    fn list_types_by_package_filters_correctly() {
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000002",
            "test-type",
        ));

        let primary_types = list_types_by_package(&store, None).unwrap();
        assert!(primary_types.iter().all(|t| t.source_package.is_none()));
    }

    #[test]
    fn list_types_includes_source_package() {
        let store = MemoryStore::with_type(make_type(
            "00000000-0000-0000-0000-000000000002",
            "test-type",
        ));

        let types = list_types(&store).unwrap();
        assert!(types.iter().any(|t| t.source_package.is_none()));
    }

    #[test]
    fn create_package_rejects_duplicate_path() {
        // Two packages with different IDs but the same boundary_path must fail.
        let store = MemoryStore::default();
        let first = CreatePackageInput {
            id: "pkg-id-001".to_string(),
            namespace: "com.ext".to_string(),
            name: "ext".to_string(),
            version: "1.0.0".to_string(),
            boundary_path: Some("pkg/ext".to_string()),
        };
        create_package(&store, first).unwrap();
        // Same path, different id — the boundary already exists with a non-empty id,
        // so the duplicate guard (load_package_boundary → non-empty id) must fire.
        let second = create_package(
            &store,
            CreatePackageInput {
                id: "pkg-id-002".to_string(),
                namespace: "com.ext".to_string(),
                name: "ext2".to_string(),
                version: "1.0.0".to_string(),
                boundary_path: Some("pkg/ext".to_string()),
            },
        );
        assert!(
            matches!(
                second,
                Err(RepositoryError::PackageAlreadyRegistered { .. })
            ),
            "second create with same path but different id should fail"
        );
    }

    #[test]
    fn save_package_boundary_metadata_preserves_field_paths() {
        // Regression for Bug 1: save_package_boundary_metadata must not wipe field_paths/type_paths.
        use crate::store::RepositoryStore;
        let store = MemoryStore::default();

        // Add a field to the primary boundary so field_paths is non-empty.
        create_field(
            &store,
            make_field("00000000-0000-0000-0000-preserve0001", "preserve-me"),
        )
        .unwrap();

        // Now call update_package_metadata, which internally calls save_package_boundary_metadata.
        update_package_metadata(
            &store,
            None,
            UpdatePackageMetadataInput {
                name: Some("mutated-name".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let boundary = store.load_package_boundary(&None).unwrap();
        assert_eq!(boundary.name, "mutated-name", "name should be updated");
        assert!(
            !boundary.field_paths.is_empty(),
            "field_paths must be preserved after save_package_boundary_metadata"
        );
    }

    #[test]
    fn relation_type_delete_blocked_when_instances_exist() {
        use crate::relation_service::load_relations;
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let store = MemoryStore::default();

        let def = RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: "5ca8c3ab-998f-5694-ad6e-a5187fd0f5a1".to_string(),
            version: 1,
            key: "test-link".to_string(),
            namespace: "com.test".to_string(),
            label: "Test Link".to_string(),
            description: "A test relation type".to_string(),
            category: RelationTypeCategory::Dependency,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        create_relation_type(&store, def, None).unwrap();

        // Write a relation of this type directly, bypassing instance-existence validation
        let rel_json = serde_json::json!({
            "relations": [{
                "relationId": "eeeeeeee-0000-4000-8000-000000000031",
                "relationType": "test-link",
                "sourceInstanceId": "source-001",
                "targetInstanceId": "target-001"
            }]
        });
        crate::store::write_relations_standalone_for_test(&store, &rel_json);

        let result = delete_relation_type(&store, "rt-001");
        match result {
            Err(RepositoryError::CannotDeleteInUse {
                entity_type,
                id,
                used_by,
            }) => {
                assert_eq!(entity_type, "relation-type");
                assert_eq!(id, "rt-001");
                assert!(used_by.contains(&"eeeeeeee-0000-4000-8000-000000000031".to_string()));
            }
            other => panic!("expected CannotDeleteInUse, got {:?}", other),
        }

        // Relations unchanged
        let remaining = load_relations(&store).unwrap();
        assert_eq!(remaining.len(), 1);
    }

    fn retire_test_def(id: &str, key: &str) -> RelationTypeDefinition {
        use srs_core::types::relation_type_definition::RelationTypeCategory;
        RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: id.to_string(),
            version: 1,
            key: key.to_string(),
            namespace: "com.test".to_string(),
            label: "Retire Test".to_string(),
            description: "A relation type for retire tests".to_string(),
            category: RelationTypeCategory::Dependency,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        }
    }

    // srs-rust#1475: RFC-006 V5 / RFC-005 E1.
    #[test]
    fn relation_type_retire_refused_while_relations_use_the_key() {
        let store = MemoryStore::default();
        let def = retire_test_def("4d8fed24-0ff9-59a2-9e67-6b39b6417c3a", "retire-link");
        create_relation_type(&store, def.clone(), None).unwrap();
        let rel_json = serde_json::json!({
            "relations": [{
                "relationId": "eeeeeeee-0000-4000-8000-000000000041",
                "relationType": "retire-link",
                "sourceInstanceId": "source-001",
                "targetInstanceId": "target-001"
            }]
        });
        crate::store::write_relations_standalone_for_test(&store, &rel_json);

        let mut retired = def.clone();
        retired.status = Some(RelationTypeStatus::Retired);
        match update_relation_type(&store, retired) {
            Err(RepositoryError::RelationTypeRetireInUse {
                id,
                key,
                count,
                used_by,
            }) => {
                assert_eq!(id, "4d8fed24-0ff9-59a2-9e67-6b39b6417c3a");
                assert_eq!(key, "retire-link");
                assert_eq!(count, 1);
                assert_eq!(used_by, vec!["eeeeeeee-0000-4000-8000-000000000041"]);
            }
            other => panic!("expected RelationTypeRetireInUse, got {:?}", other),
        }

        // Nothing written: the stored definition is still not retired.
        let (path, _) = find_relation_type_path(&store, "4d8fed24-0ff9-59a2-9e67-6b39b6417c3a")
            .unwrap()
            .unwrap();
        let stored = store.load_instance_json(&path).unwrap();
        assert!(stored.get("status").is_none_or(|s| s != "retired"));

        // deprecated and tombstone keep resolving, so they stay allowed.
        for status in [
            RelationTypeStatus::Deprecated,
            RelationTypeStatus::Tombstone,
        ] {
            let mut d = def.clone();
            d.status = Some(status);
            update_relation_type(&store, d).unwrap();
        }
    }

    // srs-rust#1485: RFC-005 E1 / RFC-006 V5.
    #[test]
    fn relation_type_rekey_refused_while_relations_use_the_old_key() {
        let store = MemoryStore::default();
        let def = retire_test_def("10ac4356-a798-5e22-8ce5-dbac8a032d55", "rekey-link");
        create_relation_type(&store, def.clone(), None).unwrap();
        let rel_json = serde_json::json!({
            "relations": [{
                "relationId": "eeeeeeee-0000-4000-8000-000000000051",
                "relationType": "rekey-link",
                "sourceInstanceId": "source-001",
                "targetInstanceId": "target-001"
            }]
        });
        crate::store::write_relations_standalone_for_test(&store, &rel_json);

        let (path, _) = find_relation_type_path(&store, "10ac4356-a798-5e22-8ce5-dbac8a032d55")
            .unwrap()
            .unwrap();
        let before = store.load_instance_json(&path).unwrap();

        let mut rekeyed = def.clone();
        rekeyed.key = "rekey-link-renamed".to_string();
        match update_relation_type(&store, rekeyed) {
            Err(RepositoryError::RelationTypeRekeyInUse {
                id,
                old_key,
                new_key,
                count,
                used_by,
            }) => {
                assert_eq!(id, "10ac4356-a798-5e22-8ce5-dbac8a032d55");
                assert_eq!(old_key, "rekey-link");
                assert_eq!(new_key, "rekey-link-renamed");
                assert_eq!(count, 1);
                assert_eq!(used_by, vec!["eeeeeeee-0000-4000-8000-000000000051"]);
            }
            other => panic!("expected RelationTypeRekeyInUse, got {:?}", other),
        }
        // Nothing written.
        assert_eq!(store.load_instance_json(&path).unwrap(), before);

        // A same-key update is unaffected.
        let mut same = def;
        same.description = "edited".to_string();
        update_relation_type(&store, same).unwrap();
    }

    #[test]
    fn relation_type_rekey_allowed_when_no_relations_use_the_old_key() {
        let store = MemoryStore::default();
        let def = retire_test_def("ae905b82-daae-5243-b161-919ba09ebaa6", "unused-rekey-link");
        create_relation_type(&store, def.clone(), None).unwrap();
        let mut rekeyed = def;
        rekeyed.key = "unused-rekey-link-renamed".to_string();
        let r = update_relation_type(&store, rekeyed).unwrap();
        assert_eq!(r.relation_type_definition.key, "unused-rekey-link-renamed");
    }

    #[test]
    fn relation_type_retire_allowed_when_no_relations_use_the_key() {
        let store = MemoryStore::default();
        let def = retire_test_def("e2ef494b-2e98-5ec6-a72f-37ab104218ff", "unused-retire-link");
        create_relation_type(&store, def.clone(), None).unwrap();

        let mut retired = def;
        retired.status = Some(RelationTypeStatus::Retired);
        update_relation_type(&store, retired).unwrap();
    }

    // srs-rust#1476: RFC-006 V5 step 1 — a retired definition does not hold its key.
    fn retire_then_reuse_key<S: RepositoryStore>(store: &S) {
        let old = retire_test_def("e46fb755-2d94-5473-8965-40d4f0d93ba1", "com.test/reused");
        create_relation_type(store, old.clone(), None).unwrap();
        let mut retired = old;
        retired.status = Some(RelationTypeStatus::Retired);
        update_relation_type(store, retired).unwrap();

        let mut fresh = retire_test_def("285f2a51-e6e4-5b8c-b661-04cadd59a638", "com.test/reused");
        fresh.label = "Reused".to_string();
        create_relation_type(store, fresh, None).unwrap_or_else(|e| panic!("reuse refused: {e:?}"));

        let package = store.load_package().expect("repository still loads");
        let resolved = package.resolve_relation_type("com.test/reused").unwrap();
        assert_eq!(resolved.id, "285f2a51-e6e4-5b8c-b661-04cadd59a638", "the live definition resolves");
        assert_eq!(
            package
                .relation_type_definitions
                .iter()
                .filter(|d| d.key == "com.test/reused")
                .count(),
            2,
            "the retired definition stays listed"
        );
    }

    #[test]
    fn retired_relation_type_key_can_be_reused_memory() {
        retire_then_reuse_key(&MemoryStore::default());
    }

    #[test]
    fn retired_relation_type_key_can_be_reused_file() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".srs")).unwrap();
        std::fs::write(
            temp.path().join("manifest.json"),
            r#"{"dataModelRevision":2}"#,
        )
        .unwrap();
        std::fs::create_dir_all(temp.path().join("package")).unwrap();
        std::fs::write(
            temp.path().join("package/package.json"),
            serde_json::json!({
                "id": "a7c8f92b-d119-5b1d-b7c0-c09033941a93",
                "namespace": "com.test",
                "name": "test",
                "version": "1.0.0",
                "fields": [],
                "types": []
            })
            .to_string(),
        )
        .unwrap();
        let store = crate::validation::fixture_ladder::store(temp.path());
        retire_then_reuse_key(&store);
        // Reload from disk: the loader, not just the write path, accepts it.
        let reloaded = crate::validation::fixture_ladder::store(temp.path());
        reloaded
            .load_package()
            .expect("loader accepts retired + live");
    }

    #[test]
    fn two_live_relation_types_with_one_key_still_conflict() {
        let store = MemoryStore::default();
        create_relation_type(
            &store,
            retire_test_def("90bb4cb8-36f0-5f3d-8f16-0a27645353ab", "com.test/dup"),
            None,
        )
        .unwrap();
        let err = create_relation_type(
            &store,
            retire_test_def("bbbbbbbb-live", "com.test/dup"),
            None,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            RepositoryError::RelationTypeDefinitionConflict { .. }
        ));
    }

    #[test]
    fn relation_type_delete_succeeds_when_no_instances_exist() {
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let store = MemoryStore::default();

        let def = RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: "df5c07cc-c318-55e7-8965-ed512f89231e".to_string(),
            version: 1,
            key: "unused-link".to_string(),
            namespace: "com.test".to_string(),
            label: "Unused Link".to_string(),
            description: "A relation type with no instances".to_string(),
            category: RelationTypeCategory::Dependency,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        create_relation_type(&store, def, None).unwrap();

        delete_relation_type(&store, "rt-002").unwrap();
    }

    #[test]
    fn relation_type_delete_allowed_when_key_still_resolves_via_core() {
        use crate::relation_service::load_relations;
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let store = MemoryStore::default();

        // A local shadow of the canonical "precedes" relation type, with its own id —
        // exactly the pre-implicit-core-merge shape srs-rust#995 describes (muSrs).
        let def = RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: "b6bb16e0-3785-52f7-a9a8-ebf6f65fbefc".to_string(),
            version: 1,
            key: "precedes".to_string(),
            namespace: "com.test".to_string(),
            label: "Precedes".to_string(),
            description: "A local shadow of the canonical precedes type".to_string(),
            category: RelationTypeCategory::Sequence,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        create_relation_type(&store, def, None).unwrap();

        let rel_json = serde_json::json!({
            "relations": [{
                "relationId": "eeeeeeee-0000-4000-8000-000000000032",
                "relationType": "precedes",
                "sourceInstanceId": "source-001",
                "targetInstanceId": "target-001"
            }]
        });
        crate::store::write_relations_standalone_for_test(&store, &rel_json);

        // Must NOT be refused: the "precedes" key resolves via the embedded core
        // package once this local shadow is gone, so the 21-relation-strength
        // refusal from the bug report would be wrong here.
        let result = delete_relation_type(&store, "rt-shadow-precedes").unwrap();
        crate::diagnostic::assert_parallel(&result.diagnostics, &result.diagnostics_structured);
        assert_eq!(
            result.diagnostics_structured[0].code,
            "relation-type-key-resolvable-via-core"
        );
        assert_eq!(result.id, "rt-shadow-precedes");
        assert!(
            result.diagnostics.iter().any(|d| d.contains("core")),
            "expected a diagnostic noting re-resolution via core, got: {:?}",
            result.diagnostics
        );

        // The relation itself is untouched, and the key still resolves post-delete —
        // now via core instead of the deleted local shadow.
        let remaining = load_relations(&store).unwrap();
        assert_eq!(remaining.len(), 1);
        let package = store.load_package().unwrap();
        assert_eq!(
            package
                .resolve_relation_type("precedes")
                .map(|rt| rt.id.as_str()),
            Some(
                crate::core_package::core_package()
                    .relation_types
                    .iter()
                    .find(|rt| rt.key == "precedes")
                    .unwrap()
                    .id
                    .as_str()
            )
        );
    }

    #[test]
    fn relation_type_delete_allowed_when_another_local_definition_shares_key() {
        use crate::relation_service::load_relations;
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let store = MemoryStore::default();

        // Two locally-declared definitions sharing a non-canonical key — an unusual
        // but legal shape; deleting one must not be blocked by relations still
        // reachable through the other.
        let make_def = |id: &str| RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: id.to_string(),
            version: 1,
            key: "shared-key".to_string(),
            namespace: "com.test".to_string(),
            label: "Shared Key".to_string(),
            description: "One of two definitions sharing a key".to_string(),
            category: RelationTypeCategory::Association,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        // Distinct 8-char prefixes (`create_relation_type` derives the on-disk
        // filename from key-slug + id[..8]) so the two definitions do not collide
        // on the same file.
        create_relation_type(&store, make_def("cd1816e8-81fa-5dd4-8f0d-d44e92c0858f"), None).unwrap();
        // The second definition is installed below the service (as a hand-merged
        // repository would hold it): `create_relation_type` now refuses a held key
        // (srs-rust#1474).
        let second = make_def("bbb2-shared-key-def");
        store.save_relation_type_definition(&None, &second).unwrap();

        let rel_json = serde_json::json!({
            "relations": [{
                "relationId": "eeeeeeee-0000-4000-8000-000000000033",
                "relationType": "shared-key",
                "sourceInstanceId": "source-001",
                "targetInstanceId": "target-001"
            }]
        });
        crate::store::write_relations_standalone_for_test(&store, &rel_json);

        let result = delete_relation_type(&store, "cd1816e8-81fa-5dd4-8f0d-d44e92c0858f").unwrap();
        crate::diagnostic::assert_parallel(&result.diagnostics, &result.diagnostics_structured);
        assert_eq!(
            result.diagnostics_structured[0].code,
            "relation-type-key-resolvable-via-definition"
        );
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.contains("bbb2-shared-key-def")),
            "expected a diagnostic naming the surviving definition, got: {:?}",
            result.diagnostics
        );
        let remaining = load_relations(&store).unwrap();
        assert_eq!(remaining.len(), 1);
        let package = store.load_package().unwrap();
        assert_eq!(
            package
                .resolve_relation_type("shared-key")
                .map(|rt| rt.id.as_str()),
            Some("bbb2-shared-key-def")
        );

        // Now the sole remaining definition of "shared-key" IS blocked — nothing
        // else resolves it.
        let blocked = delete_relation_type(&store, "bbb2-shared-key-def");
        assert!(
            matches!(blocked, Err(RepositoryError::CannotDeleteInUse { .. })),
            "expected CannotDeleteInUse, got {:?}",
            blocked
        );
    }

    #[test]
    fn create_relation_type_in_memory_sub_package_registers_in_boundary() {
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let store = MemoryStore::default();
        let selector = Some("packages/governance".to_string());
        store.register_package_boundary(&selector).unwrap();

        let def = RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: "a0e1b171-ba36-50d6-a222-d31babb88e29".to_string(),
            version: 1,
            key: "gov-link".to_string(),
            namespace: "com.gov".to_string(),
            label: "Gov Link".to_string(),
            description: "A sub-package relation type".to_string(),
            category: RelationTypeCategory::Dependency,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        create_relation_type(&store, def, selector).unwrap();

        let data = store.all_data();
        assert!(
            data.keys()
                .any(|k| k.starts_with("packages/governance/relation-types/")),
            "relation type file should be written under the boundary directory"
        );
        let pkg_json = data.get("packages/governance/package.json").unwrap();
        assert!(
            pkg_json["relationTypes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap_or("").starts_with("relation-types/")),
            "relation type should be registered in the boundary's package.json"
        );
    }

    /// srs-rust#1294: `relation-type.json` has `$schema` in its `required` list
    /// (like `view.json`/`composition.json`/`theme.json`), but — unlike those three —
    /// `create_relation_type` never called `validate_definition_write_schema` at all, so
    /// a definition with `schema: None` wrote successfully with no schema validation,
    /// while `view`/`composition`/`theme` creation rejected the same omission outright.
    /// This proves the symmetric fix: `$schema` is now defaulted and schema validation
    /// actually runs for relation types too.
    #[test]
    fn create_relation_type_succeeds_without_explicit_schema() {
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let store = MemoryStore::default();

        let def = RelationTypeDefinition {
            schema: None,
            id: String::new(),
            version: 1,
            key: "no-schema-rel".to_string(),
            namespace: "com.test".to_string(),
            label: "No Schema Rel".to_string(),
            description: "a relation type with no explicit $schema".to_string(),
            category: RelationTypeCategory::Association,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        let result = create_relation_type(&store, def, None).unwrap();
        assert!(!result.relation_type_definition.id.is_empty());
    }

    /// srs-rust#1294: companion to the test above — now that `create_relation_type`
    /// actually validates against `relation-type.json`, a value legal at the Rust-struct
    /// level but illegal per the schema (`version` must be >= 1) is rejected instead of
    /// being written to disk unchecked.
    #[test]
    fn create_relation_type_rejects_schema_violation() {
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let store = MemoryStore::default();

        let def = RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: String::new(),
            version: 0,
            key: "bad-version-rel".to_string(),
            namespace: "com.test".to_string(),
            label: "Bad Version Rel".to_string(),
            description: "a relation type with an out-of-range version".to_string(),
            category: RelationTypeCategory::Association,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        match create_relation_type(&store, def, None) {
            Err(RepositoryError::SchemaValidation { .. }) => {}
            other => panic!(
                "expected SchemaValidation (version must be >= 1 per relation-type.json), got: {other:?}"
            ),
        }
    }

    #[test]
    fn create_relation_type_in_file_sub_package_registers_and_lists() {
        // Cross-store coverage for the same behavior verified on MemoryStore above.
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".srs")).unwrap();
        std::fs::write(
            temp.path().join("manifest.json"),
            r#"{"dataModelRevision":2}"#,
        )
        .unwrap();
        std::fs::create_dir_all(temp.path().join("package")).unwrap();
        std::fs::write(
            temp.path().join("package/package.json"),
            serde_json::json!({
                "id": "a7c8f92b-d119-5b1d-b7c0-c09033941a93",
                "namespace": "com.test",
                "name": "test",
                "version": "1.0.0",
                "fields": [],
                "types": []
            })
            .to_string(),
        )
        .unwrap();
        let store = crate::validation::fixture_ladder::store(temp.path());
        create_package(
            &store,
            CreatePackageInput {
                id: "gov-pkg".to_string(),
                namespace: "com.gov".to_string(),
                name: "governance".to_string(),
                version: "1.0.0".to_string(),
                boundary_path: Some("packages/governance".to_string()),
            },
        )
        .unwrap();

        let def = RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: "33e2c09f-4be8-5a22-9bdb-67523f3b529c".to_string(),
            version: 1,
            key: "gov-file-link".to_string(),
            namespace: "com.gov".to_string(),
            label: "Gov File Link".to_string(),
            description: "A sub-package relation type on FileStore".to_string(),
            category: RelationTypeCategory::Dependency,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        create_relation_type(&store, def, Some("packages/governance".to_string())).unwrap();

        // File written into the boundary's directory.
        assert!(
            temp.path()
                .join("packages/governance/relation-types")
                .is_dir(),
            "relation-types dir should exist in boundary"
        );

        // Registered in the boundary's package.json relationTypes array.
        let pkg_json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(temp.path().join("packages/governance/package.json")).unwrap(),
        )
        .unwrap();
        assert!(
            pkg_json["relationTypes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap_or("").starts_with("relation-types/")),
            "relation type should be registered in the boundary's package.json"
        );

        // Merged into the package view: list sees the sub-package relation type.
        let listed =
            list_relation_types_filtered(&store, RelationTypeListFilter { status: None }).unwrap();
        assert!(
            listed.iter().any(|rt| rt.id == "rt-sub-002"),
            "sub-package relation type should appear in relation-type list"
        );
    }

    #[test]
    fn update_relation_type_resolves_sub_package_boundary() {
        // Regression for srs-rust#1178: `relation-type update` returned
        // DefinitionNotFound for a RelationTypeDefinition created in a
        // declared sub-package, even though create/list/validate all resolve
        // it there. update_type/update_field already use the owner boundary
        // returned by resolve_definition_owner (via find_type_path/
        // find_field_path); find_relation_type_path did not.
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };

        let store = MemoryStore::default();
        let selector = Some("packages/essay".to_string());
        store.register_package_boundary(&selector).unwrap();

        let def = RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: "1adf84b1-663e-53ef-ac9b-f46f7d252ca6".to_string(),
            version: 1,
            key: "comments-on".to_string(),
            namespace: "com.mudemocracy.essay".to_string(),
            label: "Comments On".to_string(),
            description: "A sub-package relation type".to_string(),
            category: RelationTypeCategory::Dependency,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        };
        create_relation_type(&store, def.clone(), selector).unwrap();

        let mut updated = def;
        updated.description = "updated description".to_string();

        let result = update_relation_type(&store, updated).unwrap();
        assert_eq!(
            result.relation_type_definition.description,
            "updated description"
        );
    }

    fn rt_def_for_key(id: &str, key: &str) -> RelationTypeDefinition {
        use srs_core::types::relation_type_definition::RelationTypeCategory;
        RelationTypeDefinition {
            schema: Some(RELATION_TYPE_SCHEMA_ID.to_string()),
            id: id.to_string(),
            version: 1,
            key: key.to_string(),
            namespace: "com.example".to_string(),
            label: "L".to_string(),
            description: "d".to_string(),
            category: RelationTypeCategory::Dependency,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            status: None,
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            updated_at: None,
            meta: None,
        }
    }

    /// srs-rust#1610 (RFC-023 I-88): a key equal to a sourceRole value is refused on
    /// create and on update; a namespaced key is fine.
    #[test]
    fn relation_type_key_equal_to_source_role_is_refused() {
        let store = MemoryStore::default();
        let err =
            create_relation_type(&store, rt_def_for_key("faf7acf8-def8-5743-a1b9-44bad2899a0c", "evidence"), None).unwrap_err();
        assert!(err.to_string().contains("I-88"), "got {err:?}");
        assert!(store
            .load_package()
            .unwrap()
            .relation_types()
            .iter()
            .all(|d| d.key != "evidence"));

        create_relation_type(&store, rt_def_for_key("0bec6674-4c3b-50ec-8228-0dd455c17d2d", "com.acme/evidence"), None).unwrap();
        let err = update_relation_type(&store, rt_def_for_key("0bec6674-4c3b-50ec-8228-0dd455c17d2d", "attaches")).unwrap_err();
        assert!(err.to_string().contains("I-88"), "got {err:?}");
    }

    /// srs-rust#1474: a key another definition holds is refused before anything is written.
    #[test]
    fn create_relation_type_refuses_key_held_by_another_definition() {
        let store = MemoryStore::default();
        create_relation_type(&store, rt_def_for_key("0bec6674-4c3b-50ec-8228-0dd455c17d2d", "com.example/k"), None).unwrap();
        let before = store.all_data().len();

        let err = create_relation_type(&store, rt_def_for_key("259d8de4-6687-5e39-8e6f-d5abed1c809c", "com.example/k"), None)
            .unwrap_err();
        assert!(
            matches!(err, RepositoryError::RelationTypeDefinitionConflict { .. }),
            "got {err:?}"
        );
        assert_eq!(store.all_data().len(), before, "nothing written on refusal");
        store.load_package().expect("repository still loads");
    }

    /// Re-creating the identical definition (same id) coalesces rather than conflicts.
    #[test]
    fn create_relation_type_same_id_same_key_is_not_a_conflict() {
        let store = MemoryStore::default();
        create_relation_type(&store, rt_def_for_key("0bec6674-4c3b-50ec-8228-0dd455c17d2d", "com.example/k"), None).unwrap();
        create_relation_type(&store, rt_def_for_key("0bec6674-4c3b-50ec-8228-0dd455c17d2d", "com.example/k"), None).unwrap();
    }

    /// srs-rust#1474: an update that renames onto a held key is refused.
    #[test]
    fn update_relation_type_refuses_key_held_by_another_definition() {
        let store = MemoryStore::default();
        create_relation_type(&store, rt_def_for_key("0bec6674-4c3b-50ec-8228-0dd455c17d2d", "com.example/a"), None).unwrap();
        create_relation_type(&store, rt_def_for_key("259d8de4-6687-5e39-8e6f-d5abed1c809c", "com.example/b"), None).unwrap();

        let err =
            update_relation_type(&store, rt_def_for_key("259d8de4-6687-5e39-8e6f-d5abed1c809c", "com.example/a")).unwrap_err();
        assert!(
            matches!(err, RepositoryError::RelationTypeDefinitionConflict { .. }),
            "got {err:?}"
        );
        store.load_package().expect("repository still loads");
    }

    #[test]
    fn list_packages_returns_primary_and_sub_packages() {
        let store = MemoryStore::default();
        let input = CreatePackageInput {
            id: "sub-pkg-001".to_string(),
            namespace: "com.sub".to_string(),
            name: "sub".to_string(),
            version: "1.0.0".to_string(),
            boundary_path: Some("pkg/sub".to_string()),
        };
        create_package(&store, input).unwrap();

        let packages = list_packages(&store).unwrap();
        assert_eq!(packages.len(), 2, "should have primary + 1 sub-package");
        assert!(
            packages.iter().any(|p| p.boundary_path.is_none()),
            "primary package should be present"
        );
        assert!(
            packages
                .iter()
                .any(|p| p.boundary_path == Some("pkg/sub".to_string())),
            "sub-package should be present"
        );
    }

    // --- Phase 5: list_package_imports tests ---

    fn lpi_field_value(id: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "namespace": "com.test",
            "name": name,
            "version": 1,
            "valueType": "string",
            "createdAt": "2026-01-01T00:00:00Z"
        })
    }

    fn lpi_bundle(
        field_id: &str,
        field_name: &str,
    ) -> crate::package_install_service::PackageSourceBundle {
        use crate::package_install_service::{PackageSourceBundle, PackageSourceDefinition};
        PackageSourceBundle {
            id: "lpi-pkg-0001".to_string(),
            namespace: "com.lpi.pkg".to_string(),
            name: "lpi".to_string(),
            version: "1.0.0".to_string(),
            package_dependencies: None,
            readme: None,
            definitions: vec![PackageSourceDefinition {
                kind: DefinitionKind::Field,
                rel_path: "fields/alpha.json".to_string(),
                value: lpi_field_value(field_id, field_name),
            }],
        }
    }

    #[test]
    fn list_package_imports_empty() {
        let store = MemoryStore::default();
        let result = list_package_imports(&store, ListPackageImportsFilter::default()).unwrap();
        assert!(result.fields.is_empty());
        assert!(result.types.is_empty());
        assert!(result.relation_types.is_empty());
        assert!(result.skipped_definitions.is_empty());
    }

    #[test]
    fn list_package_imports_skips_boundary_without_records() {
        let store = MemoryStore::default();
        create_package(
            &store,
            CreatePackageInput {
                id: "no-rec-001".to_string(),
                namespace: "com.test".to_string(),
                name: "no-records".to_string(),
                version: "1.0.0".to_string(),
                boundary_path: Some("pkg/no-records".to_string()),
            },
        )
        .unwrap();

        let result = list_package_imports(&store, ListPackageImportsFilter::default()).unwrap();
        assert!(result.fields.is_empty());
        assert!(result.skipped_definitions.is_empty());
    }

    #[test]
    fn list_package_imports_clean_after_install() {
        use crate::package_install_service::{install_package_bundle, InstallBundleOptions};
        use srs_core::extensions::import_tracking::ConflictState;

        let store = MemoryStore::default();
        install_package_bundle(
            &store,
            &lpi_bundle("00000000-0000-4000-8000-0000000000a1", "alpha"),
            InstallBundleOptions::default(),
        )
        .unwrap();

        let result = list_package_imports(&store, ListPackageImportsFilter::default()).unwrap();
        assert_eq!(result.fields.len(), 1);
        assert_eq!(
            result.fields[0].conflict_state,
            Some(ConflictState::Clean),
            "freshly installed field should be clean"
        );
    }

    #[test]
    fn list_package_imports_local_ahead_after_edit() {
        use crate::package_install_service::{install_package_bundle, InstallBundleOptions};
        use crate::store::RepositoryStore;
        use srs_core::extensions::import_tracking::ConflictState;

        let store = MemoryStore::default();
        install_package_bundle(
            &store,
            &lpi_bundle("00000000-0000-4000-8000-0000000000a1", "alpha"),
            InstallBundleOptions::default(),
        )
        .unwrap();

        // Simulate local edit: overwrite the installed definition with different content.
        let modified = serde_json::json!({
            "id": "00000000-0000-4000-8000-0000000000a1",
            "namespace": "com.test",
            "name": "alpha-local-edit",
            "version": 2,
            "valueType": "text",
            "createdAt": "2026-01-01T00:00:00Z"
        });
        store
            .save_instance_json("packages/lpi/fields/alpha.json", &modified)
            .unwrap();

        let result = list_package_imports(&store, ListPackageImportsFilter::default()).unwrap();
        assert_eq!(result.fields.len(), 1);
        assert_eq!(
            result.fields[0].conflict_state,
            Some(ConflictState::LocalAhead),
            "locally edited field should be detected as local-ahead"
        );
    }

    #[test]
    fn list_package_imports_keeps_record_after_definition_deleted() {
        use crate::store::RepositoryStore;
        use srs_core::extensions::import_tracking::{
            ConflictState, DefinitionType, ImportMode, ImportRecord, ImportSummary,
        };

        let store = MemoryStore::default();
        // Create boundary without any field_paths (simulates a boundary whose
        // definition file was deleted after installation).
        create_package(
            &store,
            CreatePackageInput {
                id: "del-test-001".to_string(),
                namespace: "com.del".to_string(),
                name: "del-test".to_string(),
                version: "1.0.0".to_string(),
                boundary_path: Some("pkg/del-test".to_string()),
            },
        )
        .unwrap();

        // Write import-records.json referencing a definition that is not in the store.
        let record = ImportRecord {
            definition_id: "00000000-0000-4000-8000-0000000000f1".to_string(),
            definition_type: DefinitionType::Field,
            namespace: "com.del".to_string(),
            name: "gone".to_string(),
            version: 1,
            mode: ImportMode::UpstreamTracked,
            imported_at: "2026-01-01T00:00:00Z".to_string(),
            source_package_id: "del-test-001".to_string(),
            source_package_name: "com.del".to_string(),
            source_package_version: "1.0.0".to_string(),
            latest_known_upstream_version: None,
            update_available: None,
            update_checked_at: None,
            conflict_state: Some(ConflictState::Clean),
            conflict_detected_at: None,
            local_version: None,
            local_edited_at: None,
        };
        let summary = ImportSummary {
            generated_at: "2026-01-01T00:00:00Z".to_string(),
            fields: vec![record],
            types: vec![],
            views: vec![],
            blueprints: vec![],
            protocols: vec![],
            relation_types: vec![],
            skipped_definitions: vec![],
        };
        store
            .save_instance_json(
                "pkg/del-test/.srs-import/import-records.json",
                &serde_json::to_value(&summary).unwrap(),
            )
            .unwrap();
        // Definition file intentionally NOT saved — simulates post-deletion state.

        let result = list_package_imports(&store, ListPackageImportsFilter::default()).unwrap();
        assert_eq!(
            result.fields.len(),
            1,
            "import record should persist even after the definition file is deleted"
        );
        assert_eq!(
            result.fields[0].definition_id,
            "00000000-0000-4000-8000-0000000000f1"
        );
        // Divergence detection was skipped (definition not in tracked_paths),
        // so conflict_state retains the stored value.
        assert_eq!(result.fields[0].conflict_state, Some(ConflictState::Clean));
        // A message should appear in skipped_definitions.
        assert!(
            !result.skipped_definitions.is_empty(),
            "skipped_definitions should note that divergence was skipped"
        );
    }

    // ── srs-rust#1484: field/type updates that would invalidate records ──────────

    const FID: &str = "00000000-0000-0000-0000-0000000000f1";
    const TID: &str = "00000000-0000-0000-0000-0000000000a1";
    const RID: &str = "00000000-0000-0000-0000-0000000000c1";

    fn assign(field_id: &str, order: u32) -> srs_core::types::record_type::FieldAssignment {
        srs_core::types::record_type::FieldAssignment {
            field_id: field_id.to_string(),
            order,
            required: false,
            display_label: None,
            description: None,
        }
    }

    /// A store with field `title` (string), a type assigning it, and one record valued "x".
    fn store_with_record() -> MemoryStore {
        use srs_core::types::record::{FieldValues, Record};
        let mut rt = make_type(TID, "doc");
        rt.fields = vec![assign(FID, 0)];
        let store = MemoryStore::with_field_and_type(make_field(FID, "title"), rt);
        let mut values = serde_json::Map::new();
        values.insert("title".to_string(), serde_json::json!("x"));
        store
            .save_record(&Record {
                instance_id: RID.to_string(),
                type_id: TID.to_string(),
                type_version: 1,
                type_namespace: "com.test".to_string(),
                type_name: "doc".to_string(),
                field_values: FieldValues(values),
                field_meta: None,
                lifecycle_state: None,
                tags: None,
                created_at: None,
                updated_at: None,
                created_by: None,
                extra: std::collections::BTreeMap::new(),
            })
            .unwrap();
        store
    }

    fn assert_breaks<T: std::fmt::Debug>(result: Result<T, RepositoryError>, entity: &str) {
        match result {
            Err(RepositoryError::DefinitionChangeBreaksRecords {
                entity_type,
                id,
                count,
                used_by,
                first_diagnostic,
            }) => {
                assert_eq!(entity_type, entity);
                assert_eq!(id, if entity == "field" { FID } else { TID });
                assert_eq!(count, 1);
                assert_eq!(used_by, vec![RID.to_string()]);
                assert!(!first_diagnostic.is_empty());
            }
            other => panic!("expected DefinitionChangeBreaksRecords, got {other:?}"),
        }
    }

    #[test]
    fn update_field_retype_refused_when_a_record_value_would_not_conform() {
        let store = store_with_record();
        let mut f = make_field(FID, "title");
        f.field_type = FieldType::integer();
        assert_breaks(update_field(&store, f), "field");
        assert_eq!(
            store
                .load_package()
                .unwrap()
                .resolve_field(FID)
                .unwrap()
                .field_type,
            FieldType::string(),
            "nothing is written on refusal"
        );
    }

    #[test]
    fn update_field_rename_refused_when_records_carry_the_old_key() {
        let store = store_with_record();
        assert_breaks(update_field(&store, make_field(FID, "heading")), "field");
    }

    #[test]
    fn update_type_dropping_a_used_assignment_refused() {
        let store = store_with_record();
        let mut rt = make_type(TID, "doc");
        rt.fields = vec![];
        assert_breaks(update_type(&store, rt), "type");
        let pkg = store.load_package().unwrap();
        assert_eq!(pkg.resolve_type(TID, 1).unwrap().fields.len(), 1);
    }

    #[test]
    fn definition_updates_that_keep_records_valid_are_accepted() {
        let store = store_with_record();
        // description-only edit of the field
        let mut f = make_field(FID, "title");
        f.description = "reworded".to_string();
        update_field(&store, f).unwrap();
        // adding an optional field to the type
        let other = "00000000-0000-0000-0000-0000000000f2";
        create_field(&store, make_field(other, "subtitle")).unwrap();
        let mut rt = make_type(TID, "doc");
        rt.fields = vec![assign(FID, 0), assign(other, 1)];
        update_type(&store, rt).unwrap();
    }

    #[test]
    fn update_field_retype_accepted_when_no_record_uses_it() {
        let mut rt = make_type(TID, "doc");
        rt.fields = vec![assign(FID, 0)];
        let store = MemoryStore::with_field_and_type(make_field(FID, "title"), rt);
        let mut f = make_field(FID, "title");
        f.field_type = FieldType::integer();
        update_field(&store, f).unwrap();
    }
}
