//! # Blueprint Service
//!
//! Public API for Blueprint definition CRUD operations. This module is the sole entry point
//! for all blueprint logic. CLI handlers must call these functions; they must not call
//! internal helpers or store I/O methods directly.
//!
//! ## Service boundary contract (ADR-010)
//!
//! - Every public function takes `store: &dyn RepositoryStore` and returns a typed result.
//! - All validation, orchestration, and multi-step operations happen here.
//! - Functions marked `pub(crate)` are internal helpers; do not promote them to `pub`.
//!
//! ## Atomicity notes
//!
//! - **Create**: blueprint file is written first, then `package.json` is updated.
//!   If the `package.json` update fails, the orphaned file is left on disk and an error is
//!   returned including the orphaned path. Repair by deleting the file or re-running create.
//!
//! - **Delete**: `package.json` is updated first (entry removed), then the file is deleted.
//!   If file deletion fails after index removal, the entry is gone but the file remains as an
//!   orphan. The error includes the orphaned path.

use crate::error::RepositoryError;
use crate::package_types::{validate_package_selector, PackageSelector};
use crate::store::{inject_definition_schema, RepositoryStore};
use crate::validation::{validate_definition_write_schema, DiagnosticSeverity};
use crate::writer::new_instance_id;
use srs_core::types::blueprint::Blueprint;
use srs_core::validation::blueprint::{blueprint_unresolved_relation_types, validate_blueprint};

// ── Summary types ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintSummary {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    pub description: String,
    pub root_type_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_package: Option<String>,
}

// ── List result (carries provenance diagnostics) ─────────────────────────────

#[derive(Debug, Clone, serde::Serialize)]
pub struct BlueprintListResult {
    pub summaries: Vec<BlueprintSummary>,
    /// WARN-level diagnostics from provenance scan (missing files, duplicate IDs).
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057,
    /// srs-rust#1339); the text list is unchanged until srs-rust#1496.
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

// ── Mutating result types ─────────────────────────────────────────────────────

pub struct CreateBlueprintResult {
    pub blueprint: Blueprint,
}

#[derive(Debug, Clone)]
pub enum GetBlueprintResult {
    Found(Box<Blueprint>),
    NotFound,
}

pub struct UpdateBlueprintResult {
    pub blueprint: Blueprint,
}

pub struct DeleteBlueprintResult {
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct ValidateBlueprintResult {
    pub id: String,
    pub valid: bool,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057,
    /// srs-rust#1339); the text list is unchanged until srs-rust#1496.
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

// ── Private helpers ───────────────────────────────────────────────────────────

fn load_blueprint_from_value(value: &serde_json::Value) -> Option<Blueprint> {
    serde_json::from_value(value.clone()).ok()
}

// ── Read-only service functions ───────────────────────────────────────────────

/// List blueprint summaries across all package boundaries.
///
/// Scans each boundary's `package.json` `blueprints[]` array directly (no `load_package` call).
/// Emits WARN diagnostics for missing files and duplicate IDs (first boundary wins).
pub fn list_blueprints_summary(
    store: &dyn RepositoryStore,
) -> Result<BlueprintListResult, RepositoryError> {
    let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut diagnostics = crate::diagnostic::Diagnostics::new();
    let mut summaries: Vec<BlueprintSummary> = vec![];

    let boundaries = store.list_package_boundaries()?;

    for boundary in &boundaries {
        let prefix = boundary.selector.as_deref().unwrap_or("package");
        let pkg_json_path = format!("{prefix}/package.json");
        let Ok(pkg_json) = store.load_instance_json(&pkg_json_path) else {
            continue;
        };
        let Some(paths) = pkg_json["blueprints"].as_array() else {
            continue;
        };
        for entry in paths.clone() {
            let Some(rel) = entry.as_str() else { continue };
            let full = format!("{prefix}/{rel}");
            match store.load_instance_json(&full) {
                Ok(val) => {
                    if let Some(bp) = load_blueprint_from_value(&val) {
                        if seen_ids.contains(&bp.id) {
                            diagnostics.push_for(
                                DiagnosticSeverity::Warning,
                                "blueprint-duplicate-id",
                                format!(
                                    "[WARN] duplicate blueprint id '{}' found in '{prefix}'; first boundary wins",
                                    bp.id
                                ),
                                Some(bp.id.clone()),
                            );
                        } else {
                            seen_ids.insert(bp.id.clone());
                            summaries.push(BlueprintSummary {
                                root_type_count: bp.root_types.len(),
                                source_package: boundary.selector.clone(),
                                id: bp.id,
                                namespace: bp.namespace,
                                name: bp.name,
                                version: bp.version,
                                description: bp.description,
                            });
                        }
                    }
                }
                Err(_) => {
                    diagnostics.warning(
                        "blueprint-file-missing",
                        format!(
                            "[WARN] blueprint file '{full}' is indexed in {prefix}/package.json but missing on disk"
                        ),
                    );
                }
            }
        }
    }

    let (diagnostics, diagnostics_structured) = diagnostics.into_parts();
    Ok(BlueprintListResult {
        summaries,
        diagnostics,
        diagnostics_structured,
    })
}

/// Get a blueprint by its definition ID.
pub fn get_blueprint_by_id(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetBlueprintResult, RepositoryError> {
    match store.load_blueprint_by_id(id) {
        Ok(Some((bp, _owner))) => Ok(GetBlueprintResult::Found(Box::new(bp))),
        // A file that does not deserialize as a Blueprint reads as absent.
        Ok(None) | Err(RepositoryError::Serialize { .. }) => Ok(GetBlueprintResult::NotFound),
        Err(e) => Err(e),
    }
}

/// A blueprint structure entry with type names resolved alongside their ids
/// (srs-rust#1046) — a client renders a blueprint structure table from
/// `type_id` alone as a grid of UUID stubs.
///
/// Serializes camelCase (srs-rust#1127) so `srs-bindings`' `list_blueprint_structure`
/// can return this service struct directly, same shape as the CLI's
/// `BlueprintStructurePayload.relationSpecs` entries.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintRelationSpec {
    pub relation_type: String,
    pub source_type_id: String,
    /// `namespace/name` for `source_type_id`, when it resolves in the package.
    pub source_type_name: Option<String>,
    pub target_type_id: String,
    /// `namespace/name` for `target_type_id`, when it resolves in the package.
    pub target_type_name: Option<String>,
    pub cardinality: Option<String>,
    pub required: Option<bool>,
}

/// Resolve a `TypeRef` to its `namespace/name`, `None` when it doesn't resolve
/// (dangling ref, or a version-less ref with no matching type at all) — same
/// version-optional resolution `resolve_brief_type` uses in
/// `blueprint_brief_service`. Takes an already-loaded `Package` so a
/// structure list with many entries loads the package once, not once per entry.
fn resolve_type_ref_name(
    package: &crate::package::Package,
    type_ref: &srs_core::types::blueprint::TypeRef,
) -> Option<String> {
    let record_type = match type_ref.type_version {
        Some(v) => package.resolve_type(&type_ref.type_id, v),
        None => package
            .record_types
            .iter()
            .filter(|rt| rt.id == type_ref.type_id)
            .max_by_key(|rt| rt.version),
    }?;
    Some(format!("{}/{}", record_type.namespace, record_type.name))
}

/// Return the `structure` (RelationSpec list, with type names resolved) for a
/// blueprint, sorted deterministically.
///
/// Sort order: `(source_type_id, target_type_id, relation_type)` ascending.
pub fn list_blueprint_structure(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<Vec<BlueprintRelationSpec>, RepositoryError> {
    match get_blueprint_by_id(store, id)? {
        GetBlueprintResult::Found(bp) => {
            let mut structure = bp.structure;
            structure.sort_by(|a, b| {
                a.source_type
                    .type_id
                    .cmp(&b.source_type.type_id)
                    .then(a.target_type.type_id.cmp(&b.target_type.type_id))
                    .then(a.relation_type.cmp(&b.relation_type))
            });
            let package = store.load_package()?;
            Ok(structure
                .into_iter()
                .map(|rs| BlueprintRelationSpec {
                    source_type_name: resolve_type_ref_name(&package, &rs.source_type),
                    target_type_name: resolve_type_ref_name(&package, &rs.target_type),
                    relation_type: rs.relation_type,
                    source_type_id: rs.source_type.type_id,
                    target_type_id: rs.target_type.type_id,
                    cardinality: rs.cardinality,
                    required: rs.required,
                })
                .collect())
        }
        GetBlueprintResult::NotFound => Err(RepositoryError::BlueprintNotFound {
            blueprint_id: id.to_string(),
        }),
    }
}

// ── Mutating service functions ────────────────────────────────────────────────

/// Create a Blueprint from a raw JSON value with normalized defaults (issue #511).
///
/// Boilerplate the caller may omit is defaulted before typed deserialization:
/// `createdAt` (now) and `description` (empty string). Explicit values win.
pub fn create_blueprint_normalized(
    store: &dyn RepositoryStore,
    mut raw: serde_json::Value,
    selector: PackageSelector,
) -> Result<CreateBlueprintResult, RepositoryError> {
    crate::input_normalization::default_created_at(&mut raw, "createdAt");
    crate::input_normalization::default_empty_string(&mut raw, "description");
    let blueprint = crate::input_normalization::from_value_with_path(raw, "Blueprint")?;
    create_blueprint(store, blueprint, selector)
}

/// Refuse a blueprint the published `blueprint.json` would reject (decision 3a43fd0f), as every
/// other definition kind does at write time (srs-rust#1098).
fn validate_blueprint_write_schema(
    blueprint: &Blueprint,
    context: &str,
) -> Result<(), RepositoryError> {
    let mut raw = serde_json::to_value(blueprint).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(context),
        source: e,
    })?;
    inject_definition_schema(&mut raw, srs_schema::BLUEPRINT_SCHEMA_ID);
    validate_definition_write_schema(
        srs_schema::BLUEPRINT_SCHEMA_ID,
        &raw,
        std::path::Path::new(context),
    )
}

/// Create a new Blueprint definition.
///
/// Validates the selector, validates the blueprint, assigns an ID if empty,
/// writes the file, then registers it in the boundary's `package.json`.
pub fn create_blueprint(
    store: &dyn RepositoryStore,
    mut blueprint: Blueprint,
    selector: PackageSelector,
) -> Result<CreateBlueprintResult, RepositoryError> {
    validate_package_selector(&selector)?;
    store.load_package_boundary(&selector)?;

    // Assign ID before validation so the ID-not-empty check passes.
    if blueprint.id.is_empty() {
        blueprint.id = new_instance_id();
    }

    let validation = validate_blueprint(&blueprint);
    if !validation.valid {
        let messages: Vec<String> = validation
            .diagnostics
            .into_iter()
            .map(|d| d.message)
            .collect();
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: messages.join("; "),
        });
    }

    let boundary_path = selector.as_deref().unwrap_or("package");
    validate_blueprint_write_schema(&blueprint, &format!("{boundary_path}/blueprints"))?;
    crate::package_service::refuse_cross_boundary_duplicate_id(
        store,
        crate::catalog::CatalogKind::Blueprint,
        &blueprint.id,
        boundary_path,
    )?;
    // The store writes the file, then registers it in the boundary's package.json.
    store.save_blueprint(&selector, &blueprint)?;

    Ok(CreateBlueprintResult { blueprint })
}

/// Update an existing Blueprint definition (full replace).
///
/// Preserves the original `created_at` from the stored value — ignores any `created_at`
/// in the incoming blueprint.
pub fn update_blueprint(
    store: &dyn RepositoryStore,
    blueprint_id: &str,
    mut blueprint: Blueprint,
) -> Result<UpdateBlueprintResult, RepositoryError> {
    let (stored, _owner) = store.load_blueprint_by_id(blueprint_id)?.ok_or_else(|| {
        RepositoryError::BlueprintNotFound {
            blueprint_id: blueprint_id.to_string(),
        }
    })?;

    // Preserve the original created_at.
    blueprint.created_at = stored.created_at;

    let validation = validate_blueprint(&blueprint);
    if !validation.valid {
        let messages: Vec<String> = validation
            .diagnostics
            .into_iter()
            .map(|d| d.message)
            .collect();
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: messages.join("; "),
        });
    }

    validate_blueprint_write_schema(&blueprint, "package/blueprints")?;
    store.update_blueprint(&blueprint)?;
    Ok(UpdateBlueprintResult { blueprint })
}

/// Delete a Blueprint by ID.
///
/// Removes the entry from `package.json` first, then deletes the file.
/// If file deletion fails, an error is returned including the orphaned path.
pub fn delete_blueprint(
    store: &dyn RepositoryStore,
    blueprint_id: &str,
) -> Result<DeleteBlueprintResult, RepositoryError> {
    store.delete_blueprint(blueprint_id)?;

    Ok(DeleteBlueprintResult {
        id: blueprint_id.to_string(),
    })
}

/// srs-rust#1784: relation types must resolve in the installed package.
/// A package that cannot load is reported elsewhere; skip rather than guess.
///
/// Shared by [`validate_blueprint_by_id`] and the repo-wide blueprint validator
/// in `validation.rs` so the resolution rule has one definition.
pub(crate) fn blueprint_unresolved_relation_type_diagnostics(
    store: &dyn RepositoryStore,
    bp: &Blueprint,
) -> Vec<srs_core::types::blueprint::BlueprintDiagnostic> {
    let mut diagnostics = Vec::new();
    if let Ok(pkg) = store.load_package() {
        let resolves = |rt: &str| {
            pkg.resolve_relation_type(rt)
                .is_some_and(|d| d.resolves_for_reads())
        };
        for message in blueprint_unresolved_relation_types(bp, &resolves) {
            diagnostics.push(srs_core::types::blueprint::BlueprintDiagnostic {
                message,
                severity: srs_core::types::blueprint::BlueprintDiagnosticSeverity::Error,
            });
        }
    }
    diagnostics
}

/// Validate a Blueprint definition by ID.
pub fn validate_blueprint_by_id(
    store: &dyn RepositoryStore,
    blueprint_id: &str,
) -> Result<ValidateBlueprintResult, RepositoryError> {
    match get_blueprint_by_id(store, blueprint_id)? {
        GetBlueprintResult::Found(bp) => {
            let mut result = validate_blueprint(&bp);
            let relation_type_diags = blueprint_unresolved_relation_type_diagnostics(store, &bp);
            if !relation_type_diags.is_empty() {
                result.valid = false;
                result.diagnostics.extend(relation_type_diags);
            }
            let mut collected = crate::diagnostic::Diagnostics::new();
            for d in result.diagnostics {
                let (sev, label, code) = match d.severity {
                    srs_core::types::blueprint::BlueprintDiagnosticSeverity::Error => {
                        (DiagnosticSeverity::Error, "ERROR", "blueprint-error")
                    }
                    srs_core::types::blueprint::BlueprintDiagnosticSeverity::Warning => {
                        (DiagnosticSeverity::Warning, "WARNING", "blueprint-warning")
                    }
                };
                collected.push(sev, code, format!("[{label}] {}", d.message));
            }
            let (diagnostics, diagnostics_structured) = collected.into_parts();
            Ok(ValidateBlueprintResult {
                id: blueprint_id.to_string(),
                valid: result.valid,
                diagnostics,
                diagnostics_structured,
            })
        }
        GetBlueprintResult::NotFound => Err(RepositoryError::BlueprintNotFound {
            blueprint_id: blueprint_id.to_string(),
        }),
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::memory::MemoryStore;
    use srs_core::types::blueprint::{Blueprint, RelationSpec, TypeRef};

    fn minimal_blueprint(name: &str) -> Blueprint {
        Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test".to_string(),
            name: name.to_string(),
            version: 1,
            description: "test blueprint".to_string(),
            root_types: vec![TypeRef {
                type_id: "core/decision".to_string(),
                type_version: Some(1),
            }],
            structure: vec![],
            required_types: vec![],
            ai_guidance: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        }
    }

    fn blueprint_with_cardinality(card: &str) -> Blueprint {
        let mut bp = minimal_blueprint("cardinality");
        bp.structure = vec![RelationSpec {
            relation_type: "contains".to_string(),
            source_type: TypeRef {
                type_id: "core/decision".to_string(),
                type_version: Some(1),
            },
            target_type: TypeRef {
                type_id: "core/decision".to_string(),
                type_version: Some(1),
            },
            cardinality: Some(card.to_string()),
            required: None,
        }];
        bp
    }

    #[test]
    fn create_blueprint_refuses_numeric_range_cardinality() {
        // decision 3a43fd0f: only the four word forms are written.
        for bad in ["1..*", "0..3", "1"] {
            let store = MemoryStore::default();
            store.register_package_boundary(&None).unwrap();
            let err = create_blueprint(&store, blueprint_with_cardinality(bad), None)
                .err()
                .expect("refused");
            assert!(
                matches!(err, RepositoryError::SchemaValidation { .. }),
                "{bad}: {err:?}"
            );
        }
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        create_blueprint(&store, blueprint_with_cardinality("many-to-many"), None).unwrap();
    }

    #[test]
    fn update_blueprint_refuses_numeric_range_cardinality() {
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        let created = create_blueprint(&store, blueprint_with_cardinality("one-to-one"), None)
            .unwrap()
            .blueprint;
        let mut changed = created.clone();
        changed.structure[0].cardinality = Some("1..*".to_string());
        let err = update_blueprint(&store, &created.id, changed)
            .err()
            .expect("refused");
        assert!(
            matches!(err, RepositoryError::SchemaValidation { .. }),
            "{err:?}"
        );
    }

    #[test]
    fn create_blueprint_in_primary_package() {
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();

        let result = create_blueprint(&store, minimal_blueprint("my-bp"), None).unwrap();
        assert!(!result.blueprint.id.is_empty());

        let data = store.all_data();
        let has_blueprint = data
            .keys()
            .any(|k| k.starts_with("package/blueprints/") && k.ends_with(".json"));
        assert!(
            has_blueprint,
            "blueprint file not found in package/blueprints/"
        );
    }

    #[test]
    fn create_blueprint_in_sub_package() {
        let store = MemoryStore::default();
        let selector = Some("package/ext".to_string());
        store.register_package_boundary(&None).unwrap();
        store.register_package_boundary(&selector).unwrap();

        let result =
            create_blueprint(&store, minimal_blueprint("sub-bp"), selector.clone()).unwrap();
        assert!(!result.blueprint.id.is_empty());

        let data = store.all_data();
        let has_sub_path = data
            .keys()
            .any(|k| k.starts_with("package/ext/blueprints/") && k.ends_with(".json"));
        assert!(
            has_sub_path,
            "blueprint file not found under package/ext/blueprints/"
        );
    }

    #[test]
    fn create_blueprint_accepts_packages_prefixed_boundary() {
        // Regression for #507: `blueprint create --package packages/governance` must
        // accept the same boundary selector form as every other definition create.
        let store = MemoryStore::default();
        let selector = Some("packages/governance".to_string());
        store.register_package_boundary(&None).unwrap();
        store.register_package_boundary(&selector).unwrap();

        let result =
            create_blueprint(&store, minimal_blueprint("gov-bp"), selector.clone()).unwrap();
        assert!(!result.blueprint.id.is_empty());

        let data = store.all_data();
        let has_sub_path = data
            .keys()
            .any(|k| k.starts_with("packages/governance/blueprints/") && k.ends_with(".json"));
        assert!(
            has_sub_path,
            "blueprint file not found under packages/governance/blueprints/"
        );
        let pkg_json = data.get("packages/governance/package.json").unwrap();
        assert!(
            pkg_json["blueprints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().unwrap_or("").starts_with("blueprints/gov-bp")),
            "blueprint should be registered in the boundary's package.json"
        );
    }

    #[test]
    fn create_blueprint_rejects_path_traversal() {
        let store = MemoryStore::default();
        let result = create_blueprint(
            &store,
            minimal_blueprint("evil"),
            Some("package/../evil".to_string()),
        );
        assert!(result.is_err());
    }

    #[test]
    fn create_blueprint_rejects_absolute_path() {
        let store = MemoryStore::default();
        let result = create_blueprint(
            &store,
            minimal_blueprint("abs"),
            Some("/abs/path".to_string()),
        );
        assert!(result.is_err());
    }

    #[test]
    fn list_blueprints_includes_source_package() {
        let store = MemoryStore::default();
        let selector = Some("package/ext".to_string());
        store.register_package_boundary(&None).unwrap();
        store.register_package_boundary(&selector).unwrap();

        create_blueprint(&store, minimal_blueprint("primary-bp"), None).unwrap();
        create_blueprint(&store, minimal_blueprint("sub-bp"), selector).unwrap();

        let result = list_blueprints_summary(&store).unwrap();
        assert_eq!(result.summaries.len(), 2);
        assert!(result.diagnostics.is_empty());

        let primary = result
            .summaries
            .iter()
            .find(|s| s.name == "primary-bp")
            .unwrap();
        assert!(primary.source_package.is_none());

        let sub = result
            .summaries
            .iter()
            .find(|s| s.name == "sub-bp")
            .unwrap();
        assert_eq!(sub.source_package.as_deref(), Some("package/ext"));
    }

    #[test]
    fn list_blueprints_missing_file_has_structured_diagnostic() {
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        create_blueprint(&store, minimal_blueprint("present-bp"), None).unwrap();

        let mut pkg = store.load_instance_json("package/package.json").unwrap();
        pkg["blueprints"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!("blueprints/ghost.json"));
        store
            .save_instance_json("package/package.json", &pkg)
            .unwrap();

        let result = list_blueprints_summary(&store).unwrap();
        assert_eq!(result.summaries.len(), 1);
        assert_eq!(result.diagnostics.len(), 1);
        assert!(result.diagnostics[0].starts_with("[WARN] "));
        crate::diagnostic::assert_parallel(&result.diagnostics, &result.diagnostics_structured);
        let d = &result.diagnostics_structured[0];
        assert_eq!(d.code, "blueprint-file-missing");
        assert_eq!(d.severity, DiagnosticSeverity::Warning);
    }

    #[test]
    fn update_blueprint_preserves_created_at() {
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();

        let bp = create_blueprint(&store, minimal_blueprint("keep-date"), None)
            .unwrap()
            .blueprint;
        let bp_id = bp.id.clone();

        let mut updated = bp.clone();
        updated.description = "updated description".to_string();
        updated.created_at = "2099-01-01T00:00:00Z".to_string(); // should be ignored

        let result = update_blueprint(&store, &bp_id, updated).unwrap();
        assert_eq!(result.blueprint.created_at, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn validate_blueprint_unknown_relation_type() {
        let mut bp = blueprint_with_cardinality("one");
        bp.structure[0].relation_type = "no-such-relation".to_string();
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        bp.id = "test-id-rel12345".to_string();
        store.save_blueprint(&None, &bp).unwrap();
        let result = validate_blueprint_by_id(&store, &bp.id).unwrap();
        assert!(!result.valid);
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.contains("no-such-relation")));
    }

    #[test]
    fn validate_blueprint_known_relation_type_reports_nothing_new() {
        let mut bp = blueprint_with_cardinality("one");
        bp.structure[0].relation_type = "contains".to_string();
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        bp.id = "test-id-rel67890".to_string();
        store.save_blueprint(&None, &bp).unwrap();
        let result = validate_blueprint_by_id(&store, &bp.id).unwrap();
        assert!(result.valid, "{:?}", result.diagnostics);
    }

    #[test]
    fn validate_blueprint_valid() {
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        let bp = create_blueprint(&store, minimal_blueprint("valid"), None)
            .unwrap()
            .blueprint;
        let result = validate_blueprint_by_id(&store, &bp.id).unwrap();
        assert!(result.valid);
        assert!(result.diagnostics.is_empty());
    }

    #[test]
    fn validate_blueprint_missing_root_types() {
        let mut bp = minimal_blueprint("no-roots");
        bp.root_types.clear();
        // Bypass service validation to store a bad blueprint directly.
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        bp.id = "test-id-abc12345".to_string();
        store.save_blueprint(&None, &bp).unwrap();
        let result = validate_blueprint_by_id(&store, &bp.id).unwrap();
        assert!(!result.valid);
        assert!(result.diagnostics.iter().any(|d| d.contains("root_types")));
    }

    #[test]
    fn validate_blueprint_required_type_not_in_universe() {
        let mut bp = minimal_blueprint("bad-required");
        bp.required_types = vec![TypeRef {
            type_id: "nonexistent/type".to_string(),
            type_version: Some(1),
        }];
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        bp.id = "test-id-bad12345".to_string();
        store.save_blueprint(&None, &bp).unwrap();
        let result = validate_blueprint_by_id(&store, &bp.id).unwrap();
        assert!(!result.valid);
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.contains("required_type")));
    }

    #[test]
    fn validate_blueprint_type_version_zero() {
        let mut bp = minimal_blueprint("zero-version");
        bp.root_types[0].type_version = Some(0);
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();
        bp.id = "test-id-zero1234".to_string();
        store.save_blueprint(&None, &bp).unwrap();
        let result = validate_blueprint_by_id(&store, &bp.id).unwrap();
        assert!(!result.valid);
        assert!(result.diagnostics.iter().any(|d| d.contains("version 0")));
        crate::diagnostic::assert_parallel(&result.diagnostics, &result.diagnostics_structured);
        let d = result
            .diagnostics_structured
            .iter()
            .find(|d| d.message.contains("version 0"))
            .unwrap();
        assert!(d.message.starts_with("[ERROR] "));
        assert_eq!(d.severity, DiagnosticSeverity::Error);
        assert_eq!(d.code, "blueprint-error");
    }

    #[test]
    fn blueprint_structure_is_deterministically_ordered() {
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();

        let mut bp = minimal_blueprint("ordered");
        bp.structure = vec![
            RelationSpec {
                relation_type: "depends-on".to_string(),
                source_type: TypeRef {
                    type_id: "b/type".to_string(),
                    type_version: Some(1),
                },
                target_type: TypeRef {
                    type_id: "a/type".to_string(),
                    type_version: Some(1),
                },
                cardinality: None,
                required: None,
            },
            RelationSpec {
                relation_type: "contains".to_string(),
                source_type: TypeRef {
                    type_id: "a/type".to_string(),
                    type_version: Some(1),
                },
                target_type: TypeRef {
                    type_id: "a/type".to_string(),
                    type_version: Some(1),
                },
                cardinality: None,
                required: None,
            },
        ];
        bp.root_types.push(TypeRef {
            type_id: "b/type".to_string(),
            type_version: Some(1),
        });
        bp.root_types.push(TypeRef {
            type_id: "a/type".to_string(),
            type_version: Some(1),
        });

        let bp = create_blueprint(&store, bp, None).unwrap().blueprint;
        let structure = list_blueprint_structure(&store, &bp.id).unwrap();

        assert_eq!(structure[0].source_type_id, "a/type");
        assert_eq!(structure[1].source_type_id, "b/type");
        // srs-rust#1046: neither "a/type" nor "b/type" is a real registered Type in
        // this fixture's (default, empty) package — names must stay None, never a
        // fabricated or misleading value.
        assert_eq!(structure[0].source_type_name, None);
        assert_eq!(structure[1].source_type_name, None);
    }

    #[test]
    fn blueprint_structure_resolves_type_names_when_registered() {
        // srs-rust#1046: when structure[].sourceType/targetType DO resolve in the
        // package, list_blueprint_structure must surface their names — not just the
        // bare ids the srs-rust#1046 issue's V2 example showed leaking.
        let manifest = crate::manifest::Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: std::path::PathBuf::from("/memory"),
        };
        let source_type = srs_core::types::record_type::RecordType {
            schema: None,
            ai_guidance: None,
            tags: None,
            id: "type-src".to_string(),
            namespace: "com.test".to_string(),
            name: "source-type".to_string(),
            version: 1,
            description: "test".to_string(),
            fields: vec![],
            extends_type_id: None,
            extends_type_version: Some(1),
            field_order: None,
            field_assignment_overrides: None,
            identity_field_id: None,
            lifecycle: None,
            lifecycle_ref: None,
            validation_rules: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let package = crate::package::Package {
            id: "pkg".to_string(),
            namespace: "com.test".to_string(),
            name: "test-package".to_string(),
            version: "1.0.0".to_string(),
            fields: vec![],
            record_types: vec![source_type],
            relation_type_definitions: vec![],
            views: vec![],
            compositions: vec![],
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: std::path::PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        };
        let store = MemoryStore::new(manifest, package);
        store.register_package_boundary(&None).unwrap();

        let mut bp = minimal_blueprint("named");
        bp.structure = vec![RelationSpec {
            relation_type: "depends-on".to_string(),
            source_type: TypeRef {
                type_id: "type-src".to_string(),
                type_version: Some(1),
            },
            target_type: TypeRef {
                type_id: "type-does-not-exist".to_string(),
                type_version: Some(1),
            },
            cardinality: None,
            required: None,
        }];

        let bp = create_blueprint(&store, bp, None).unwrap().blueprint;
        let structure = list_blueprint_structure(&store, &bp.id).unwrap();

        assert_eq!(structure.len(), 1);
        assert_eq!(
            structure[0].source_type_name.as_deref(),
            Some("com.test/source-type")
        );
        assert_eq!(structure[0].target_type_name, None);
    }

    #[test]
    fn delete_blueprint_removes_from_store() {
        let store = MemoryStore::default();
        store.register_package_boundary(&None).unwrap();

        let bp = create_blueprint(&store, minimal_blueprint("to-delete"), None)
            .unwrap()
            .blueprint;
        let bp_id = bp.id.clone();

        delete_blueprint(&store, &bp_id).unwrap();
        assert!(matches!(
            get_blueprint_by_id(&store, &bp_id).unwrap(),
            GetBlueprintResult::NotFound
        ));
    }
}
