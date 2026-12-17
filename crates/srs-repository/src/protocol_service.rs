//! # Protocol Service
//!
//! Public API for Protocol definition CRUD operations. This module is the sole entry point
//! for all protocol logic. CLI handlers and future API handlers must call these functions;
//! they must not call internal helpers or store I/O methods directly.
//!
//! ## Service boundary contract (ADR-010)
//!
//! - Every public function takes `store: &dyn RepositoryStore` and returns a typed result.
//! - All validation, orchestration, and multi-step operations happen here.
//! - Functions marked `pub(crate)` are internal helpers; do not promote them to `pub`.
//!
//! ## Storage model
//!
//! Protocols are **Package definitions**, exactly parallel to Blueprints (see
//! [`crate::blueprint_service`]). Each Protocol is a JSON file under `package/protocols/`
//! whose relative path is registered in the boundary's `package.json` `protocols[]` array.
//! Protocols are identified by `id`. They are **not** instance Records — this is what
//! the spec mandates (subsection 05-1-5-1, Invariant 037) and what makes a Protocol satisfy
//! both `protocol validate` and `repo validate` (the-greenman/srs-rust#169).
//!
//! ## Atomicity notes
//!
//! - **Create**: the protocol file is written first, then `package.json` is updated. If the
//!   `package.json` update fails, the orphaned file is left on disk and an error is returned
//!   including the orphaned path.
//! - **Delete**: `package.json` is updated first (entry removed), then the file is deleted. If
//!   file deletion fails after index removal, the entry is gone but the file remains as an orphan.

use srs_core::types::protocol::{Protocol, ProtocolDiagnosticSeverity, ProtocolStage};
use srs_core::validation::protocol::validate_protocol;

use crate::error::RepositoryError;
use crate::package_types::{validate_package_selector, DefinitionKind, PackageSelector};
use crate::store::RepositoryStore;
use crate::validation::validate_definition_write_schema;
use srs_schema::PROTOCOL_SCHEMA_ID;

const PROTOCOLS_DIR: &str = "protocols";

// ---------------------------------------------------------------------------
// Public input/result types
// ---------------------------------------------------------------------------

pub struct ImportProtocolInput {
    pub raw: serde_json::Value,
}

pub struct CreateProtocolResult {
    /// The stored definition JSON (preserved verbatim, including stage fields beyond the
    /// `ProtocolStage` struct).
    pub protocol: serde_json::Value,
}

pub struct UpdateProtocolResult {
    pub protocol: serde_json::Value,
}

pub struct DeleteProtocolResult {
    pub protocol_id: String,
}

/// Result for protocol get / export operations.
///
/// Carries the raw stored definition JSON rather than a typed [`Protocol`], so that stage fields
/// beyond the `ProtocolStage` struct (e.g. `contributesTo`, `completionCriteria`) survive a
/// get/export round-trip.
#[derive(Debug, Clone)]
pub enum GetProtocolResult {
    Found(serde_json::Value),
    NotFound,
}

/// Result for protocol validation.
#[derive(Debug, Clone)]
pub struct ValidateProtocolResult {
    pub protocol_id: String,
    pub valid: bool,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057,
    /// srs-rust#1339); the text list is unchanged until srs-rust#1496.
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

/// Summary of a protocol for list operations.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolSummary {
    pub protocol_id: String,
    pub protocol_namespace: String,
    pub protocol_name: String,
    pub protocol_version: i32,
    /// The Protocol's `targetType` lineage reference (bare Type UUID, or `""`).
    pub target_type: String,
    pub stage_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_package: Option<String>,
}

/// Result for finding a protocol by its target type ID.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FindProtocolByTargetTypeResult {
    pub protocol_id: String,
    pub protocol_name: String,
    pub stages: Vec<ProtocolStage>,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057,
    /// srs-rust#1339); the text list is unchanged until srs-rust#1496.
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

// ---------------------------------------------------------------------------
// Private helpers
// ---------------------------------------------------------------------------

/// Parse and structurally validate a protocol definition JSON into a typed [`Protocol`].
fn protocol_from_value(value: &serde_json::Value) -> Result<Protocol, RepositoryError> {
    crate::input_normalization::from_value_with_path(value.clone(), "Protocol")
}

/// Run semantic validation, returning the joined error messages when invalid.
///
/// Covers the field-shape rules the importer used to enforce (version >= 1, RFC 3339
/// `createdAt`, non-empty stage id/name, non-negative order) plus the stage dependency-graph
/// validation in [`validate_protocol`].
fn check_protocol(protocol: &Protocol) -> Result<(), RepositoryError> {
    let mut messages: Vec<String> = vec![];

    if protocol.version < 1 {
        messages.push(format!("version must be >= 1, got {}", protocol.version));
    }
    if chrono::DateTime::parse_from_rfc3339(&protocol.created_at).is_err() {
        messages.push(format!(
            "createdAt must be a valid RFC 3339 datetime, got '{}'",
            protocol.created_at
        ));
    }
    for stage in &protocol.stages {
        messages.extend(srs_core::validation::protocol::validate_protocol_stage(
            stage,
        ));
    }

    let validation = validate_protocol(protocol);
    if !validation.valid {
        messages.extend(
            validation
                .diagnostics
                .into_iter()
                .filter(|d| d.severity == ProtocolDiagnosticSeverity::Error)
                .map(|d| d.message),
        );
    }

    if messages.is_empty() {
        Ok(())
    } else {
        Err(RepositoryError::InvalidRepositoryInitialization {
            message: messages.join("; "),
        })
    }
}

/// Locate the full repo-root-relative path (and owning boundary) for a protocol by its
/// `id`, scanning each boundary's `package.json` `protocols[]` array.
fn find_protocol_path(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<Option<(String, PackageSelector)>, RepositoryError> {
    for boundary in store.list_package_boundaries()? {
        let prefix = boundary.selector.as_deref().unwrap_or("package");
        let Ok(pkg_json) = store.load_instance_json(&format!("{prefix}/package.json")) else {
            continue;
        };
        let Some(paths) = pkg_json["protocols"].as_array() else {
            continue;
        };
        for entry in paths {
            if let Some(rel) = entry.as_str() {
                let full = format!("{prefix}/{rel}");
                if let Ok(val) = store.load_instance_json(&full) {
                    if val["id"].as_str() == Some(id) {
                        return Ok(Some((full, boundary.selector.clone())));
                    }
                }
            }
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Read-only service functions
// ---------------------------------------------------------------------------

/// List protocol summaries from the compiled package model.
pub fn list_protocols(
    store: &dyn RepositoryStore,
) -> Result<Vec<ProtocolSummary>, RepositoryError> {
    let package = store.load_package()?;
    let summaries = package
        .protocols
        .into_iter()
        .map(|lp| ProtocolSummary {
            protocol_id: lp.protocol.id.clone(),
            protocol_namespace: lp.protocol.namespace.clone(),
            protocol_name: lp.protocol.name.clone(),
            protocol_version: lp.protocol.version,
            target_type: lp.protocol.target_type.clone(),
            stage_count: lp.protocol.stages.len(),
            source_package: lp.source_package,
        })
        .collect();
    Ok(summaries)
}

/// Get a protocol's stored definition JSON by its `id`.
pub fn get_protocol_by_id(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetProtocolResult, RepositoryError> {
    let package = store.load_package()?;
    match package
        .protocols
        .into_iter()
        .find(|lp| lp.protocol.id == id)
    {
        Some(lp) => Ok(GetProtocolResult::Found(lp.raw)),
        None => Ok(GetProtocolResult::NotFound),
    }
}

/// Export a protocol's portable definition (identical to `get` — the stored definition is
/// already the canonical, instance-free import format).
pub fn export_protocol(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetProtocolResult, RepositoryError> {
    get_protocol_by_id(store, id)
}

/// List a protocol's stages, sorted by `order`.
pub fn list_protocol_stages(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<Vec<ProtocolStage>, RepositoryError> {
    match get_protocol_by_id(store, id)? {
        GetProtocolResult::Found(val) => {
            let proto = protocol_from_value(&val)?;
            let mut stages = proto.stages;
            stages.sort_by_key(|s| s.order);
            Ok(stages)
        }
        GetProtocolResult::NotFound => Err(RepositoryError::NotFound {
            path: std::path::PathBuf::from(format!("{PROTOCOLS_DIR}/{id}")),
        }),
    }
}

/// Validate a protocol definition's stage dependency graph.
pub fn validate_protocol_definition(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<ValidateProtocolResult, RepositoryError> {
    match get_protocol_by_id(store, id)? {
        GetProtocolResult::Found(val) => {
            let proto = protocol_from_value(&val)?;
            let validation = validate_protocol(&proto);
            let mut collected = crate::diagnostic::Diagnostics::new();
            for d in validation.diagnostics {
                let (sev, label, code) = match d.severity {
                    ProtocolDiagnosticSeverity::Error => (
                        crate::validation::DiagnosticSeverity::Error,
                        "ERROR",
                        "protocol-error",
                    ),
                    ProtocolDiagnosticSeverity::Warning => (
                        crate::validation::DiagnosticSeverity::Warning,
                        "WARNING",
                        "protocol-warning",
                    ),
                };
                collected.push(sev, code, format!("[{}] {}", label, d.message));
            }
            let (diagnostics, diagnostics_structured) = collected.into_parts();
            Ok(ValidateProtocolResult {
                protocol_id: proto.id,
                valid: validation.valid,
                diagnostics,
                diagnostics_structured,
            })
        }
        GetProtocolResult::NotFound => Err(RepositoryError::NotFound {
            path: std::path::PathBuf::from(format!("{PROTOCOLS_DIR}/{id}")),
        }),
    }
}

/// Find the first protocol whose `targetType` matches `target_type_id`.
///
/// Returns `None` when no protocol targets that type.
pub fn find_protocol_by_target_type(
    store: &dyn RepositoryStore,
    target_type_id: &str,
) -> Result<Option<FindProtocolByTargetTypeResult>, RepositoryError> {
    let package = store.load_package()?;
    for lp in package.protocols {
        if lp.protocol.target_type != target_type_id {
            continue;
        }
        let stages = lp.protocol.stages.clone();
        return Ok(Some(FindProtocolByTargetTypeResult {
            protocol_id: lp.protocol.id,
            protocol_name: lp.protocol.name,
            stages,
            diagnostics: vec![],
            diagnostics_structured: vec![],
        }));
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Mutating service functions
// ---------------------------------------------------------------------------

/// Create a new Protocol definition from its JSON value.
///
/// Validates the selector and the protocol, writes the definition file (verbatim) under
/// `package/protocols/`, then registers it in the boundary's `package.json` `protocols[]`.
pub fn create_protocol(
    store: &dyn RepositoryStore,
    mut value: serde_json::Value,
    selector: PackageSelector,
) -> Result<CreateProtocolResult, RepositoryError> {
    validate_package_selector(&selector)?;
    store.load_package_boundary(&selector)?;

    // Normalize server-stampable boilerplate (issue #511): default the creation
    // timestamp when the caller omits it. Explicit values win.
    crate::input_normalization::default_created_at(&mut value, "createdAt");

    let protocol = protocol_from_value(&value)?;
    check_protocol(&protocol)?;

    let boundary_path = selector.as_deref().unwrap_or("package");
    crate::package_service::refuse_cross_boundary_duplicate_id(
        store,
        crate::catalog::CatalogKind::Protocol,
        &protocol.id,
        boundary_path,
    )?;
    let rel_filename = crate::package_service::new_definition_rel_path(
        store,
        boundary_path,
        DefinitionKind::Protocol,
        &protocol.name,
        &protocol.id,
        u64::try_from(protocol.version).unwrap_or(1),
    );
    let full_path = format!("{boundary_path}/{rel_filename}");

    // Validate the exact value about to be written (not a re-serialized `Protocol`, which
    // would lose stage fields beyond the `ProtocolStage` struct — see the write below).
    validate_definition_write_schema(PROTOCOL_SCHEMA_ID, &value, std::path::Path::new(&full_path))?;

    store.ensure_instance_dir(&format!("{boundary_path}/{PROTOCOLS_DIR}"))?;

    // Write file first (atomicity: file before index). Store the value verbatim to preserve
    // stage fields beyond the `ProtocolStage` struct.
    store.save_instance_json(&full_path, &value)?;

    // Then register in the boundary's package.json.
    if let Err(e) =
        store.add_definition_to_boundary(&selector, DefinitionKind::Protocol, &rel_filename)
    {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: format!(
                "protocol file written to '{full_path}' but package.json update failed: {e}; \
                 repair by deleting the orphaned file or re-running create"
            ),
        });
    }

    Ok(CreateProtocolResult { protocol: value })
}

/// Import a Protocol definition from a JSON payload.
///
/// Accepts either a bare Protocol object or `{ "protocol": { ... } }`. The payload must use the
/// canonical camelCase keys (`id`, `stages`, …) — the same shape `export` emits.
pub fn import_protocol(
    store: &dyn RepositoryStore,
    input: ImportProtocolInput,
    selector: PackageSelector,
) -> Result<CreateProtocolResult, RepositoryError> {
    let value = input.raw.get("protocol").cloned().unwrap_or(input.raw);
    create_protocol(store, value, selector)
}

/// Update an existing Protocol definition (full replace) from its JSON value.
///
/// Preserves the original `createdAt` from the stored value.
pub fn update_protocol(
    store: &dyn RepositoryStore,
    id: &str,
    mut value: serde_json::Value,
) -> Result<UpdateProtocolResult, RepositoryError> {
    let (path, _owner) =
        find_protocol_path(store, id)?.ok_or_else(|| RepositoryError::NotFound {
            path: std::path::PathBuf::from(PROTOCOLS_DIR),
        })?;

    // Preserve the original createdAt.
    let stored = store.load_instance_json(&path)?;
    if let (Some(created), Some(obj)) = (stored["createdAt"].as_str(), value.as_object_mut()) {
        obj.insert(
            "createdAt".to_string(),
            serde_json::Value::String(created.to_string()),
        );
    }

    let protocol = protocol_from_value(&value)?;
    check_protocol(&protocol)?;
    validate_definition_write_schema(PROTOCOL_SCHEMA_ID, &value, std::path::Path::new(&path))?;

    store.save_instance_json(&path, &value)?;
    Ok(UpdateProtocolResult { protocol: value })
}

/// Delete a Protocol by `id`.
///
/// Removes the entry from `package.json` first, then deletes the file.
pub fn delete_protocol(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<DeleteProtocolResult, RepositoryError> {
    let (full_path, owner) =
        find_protocol_path(store, id)?.ok_or_else(|| RepositoryError::NotFound {
            path: std::path::PathBuf::from(PROTOCOLS_DIR),
        })?;

    let boundary_prefix = owner.as_deref().unwrap_or("package");
    let rel_path = full_path
        .strip_prefix(&format!("{boundary_prefix}/"))
        .unwrap_or(&full_path)
        .to_string();

    // Remove from package.json first (atomicity: index before file).
    store.remove_definition_from_boundary(&owner, DefinitionKind::Protocol, &rel_path)?;

    if let Err(e) = store.delete_instance_file(&full_path) {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: format!(
                "[WARN] removed '{full_path}' from package index but file deletion failed: {e}; \
                 orphaned file may remain at '{full_path}'"
            ),
        });
    }

    Ok(DeleteProtocolResult {
        protocol_id: id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::LoadedProtocol;
    use crate::store::memory::MemoryStore;
    use srs_core::types::protocol::Protocol;

    #[test]
    fn find_protocol_by_target_type_result_serializes_camel_case() {
        let result = FindProtocolByTargetTypeResult {
            protocol_id: "468c2a20-b818-5548-bb45-a7ff5e855166".to_string(),
            protocol_name: "Alpha".to_string(),
            stages: vec![],
            diagnostics: vec![],
            diagnostics_structured: vec![],
        };
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["diagnosticsStructured"], serde_json::json!([]));
        assert!(json.get("protocolId").is_some(), "protocolId key expected");
        assert!(
            json.get("protocolName").is_some(),
            "protocolName key expected"
        );
        assert!(json.get("stages").is_some(), "stages key expected");
        assert!(
            json.get("protocol_id").is_none(),
            "snake_case key must not appear"
        );
    }

    fn make_protocol(id: &str, target_type: &str, name: &str) -> LoadedProtocol {
        let protocol = Protocol {
            schema: None,
            id: id.to_string(),
            namespace: "com.test".to_string(),
            name: name.to_string(),
            version: 1,
            description: None,
            target_type: target_type.to_string(),
            stages: vec![],
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };
        let raw = serde_json::to_value(&protocol).unwrap();
        LoadedProtocol {
            protocol,
            raw,
            source_package: None,
        }
    }

    #[test]
    fn list_protocols_empty() {
        let store = MemoryStore::empty();
        let result = list_protocols(&store).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn list_protocols_returns_all() {
        let store = MemoryStore::empty()
            .with_protocol(make_protocol("468c2a20-b818-5548-bb45-a7ff5e855166", "type-a", "Alpha"))
            .with_protocol(make_protocol("8f4a116e-9fb8-5b8f-a30c-7dbd44b9b46b", "type-b", "Beta"));
        let result = list_protocols(&store).unwrap();
        assert_eq!(result.len(), 2);
        let ids: Vec<&str> = result.iter().map(|s| s.protocol_id.as_str()).collect();
        assert!(ids.contains(&"468c2a20-b818-5548-bb45-a7ff5e855166"));
        assert!(ids.contains(&"8f4a116e-9fb8-5b8f-a30c-7dbd44b9b46b"));
    }

    #[test]
    fn get_protocol_by_id_found() {
        let store =
            MemoryStore::empty().with_protocol(make_protocol("468c2a20-b818-5548-bb45-a7ff5e855166", "type-a", "Alpha"));
        match get_protocol_by_id(&store, "468c2a20-b818-5548-bb45-a7ff5e855166").unwrap() {
            GetProtocolResult::Found(val) => {
                assert_eq!(val["id"].as_str(), Some("468c2a20-b818-5548-bb45-a7ff5e855166"));
            }
            GetProtocolResult::NotFound => panic!("expected Found"),
        }
    }

    #[test]
    fn get_protocol_by_id_not_found() {
        let store = MemoryStore::empty();
        assert!(matches!(
            get_protocol_by_id(&store, "missing-id").unwrap(),
            GetProtocolResult::NotFound
        ));
    }

    #[test]
    fn find_protocol_by_target_type_found() {
        let store = MemoryStore::empty()
            .with_protocol(make_protocol("468c2a20-b818-5548-bb45-a7ff5e855166", "type-a", "Alpha"))
            .with_protocol(make_protocol("8f4a116e-9fb8-5b8f-a30c-7dbd44b9b46b", "type-b", "Beta"));
        let result = find_protocol_by_target_type(&store, "type-b").unwrap();
        let found = result.expect("should find protocol for type-b");
        assert_eq!(found.protocol_id, "8f4a116e-9fb8-5b8f-a30c-7dbd44b9b46b");
        assert_eq!(found.protocol_name, "Beta");
    }

    #[test]
    fn validate_protocol_definition_structured_list_matches_text_list() {
        let mut lp = make_protocol("468c2a20-b818-5548-bb45-a7ff5e855166", "type-a", "Alpha");
        let stage: srs_core::types::protocol::ProtocolStage = serde_json::from_value(
            serde_json::json!({"stageId": "s1", "name": "S1", "order": 1, "dependsOn": ["s1"]}),
        )
        .unwrap();
        lp.protocol.stages = vec![stage];
        lp.raw = serde_json::to_value(&lp.protocol).unwrap();
        let store = MemoryStore::empty().with_protocol(lp);
        let result = validate_protocol_definition(&store, "468c2a20-b818-5548-bb45-a7ff5e855166").unwrap();
        assert!(!result.valid);
        assert!(!result.diagnostics.is_empty());
        assert_eq!(
            result.diagnostics.len(),
            result.diagnostics_structured.len()
        );
        for (text, d) in result
            .diagnostics
            .iter()
            .zip(result.diagnostics_structured.iter())
        {
            assert_eq!(text, &d.message);
            assert!(text.starts_with("[ERROR] "));
            assert_eq!(d.severity, crate::validation::DiagnosticSeverity::Error);
            assert_eq!(d.code, "protocol-error");
        }
    }

    #[test]
    fn find_protocol_by_target_type_not_found() {
        let store =
            MemoryStore::empty().with_protocol(make_protocol("468c2a20-b818-5548-bb45-a7ff5e855166", "type-a", "Alpha"));
        let result = find_protocol_by_target_type(&store, "type-x").unwrap();
        assert!(result.is_none());
    }
}

#[cfg(test)]
mod roundtrip_tests {
    use super::*;
    use crate::repository_lifecycle::{
        create_repository, InitializeRepositoryInput, PrimaryPackageMetadata, RepositoryMetadata,
    };
    use crate::store::FileStore;
    use tempfile::TempDir;

    fn init_store() -> (TempDir, FileStore) {
        let tmp = TempDir::new().unwrap();
        let store = crate::tree_session::new_tree_session();
        create_repository(
            &store,
            &InitializeRepositoryInput {
                repository: RepositoryMetadata {
                    repository_id: "00000000-0000-4000-8000-00000051ed03".to_string(),
                    namespace: "com.test".to_string(),
                    srs_version: "2.0-draft".to_string(),
                    title: None,
                    description: None,
                },
                primary_package: PrimaryPackageMetadata {
                    id: "pkg-001".to_string(),
                    namespace: "com.test".to_string(),
                    name: "primary".to_string(),
                    version: "1.0.0".to_string(),
                },
            },
        )
        .unwrap();
        (tmp, store)
    }

    fn proto_json(id: &str, target_type: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "namespace": "com.test",
            "name": name,
            "version": 1,
            "targetType": target_type,
            "createdAt": "2026-01-01T00:00:00Z",
            "stages": [{
                "stageId": "s1",
                "name": "Gather",
                "order": 1,
                "dependsOn": [],
                "question": "What is the topic?"
            }]
        })
    }

    #[test]
    fn protocol_roundtrip_create_list_get_find() {
        let (_tmp, store) = init_store();

        // Write via create path
        create_protocol(
            &store,
            proto_json("1d27121d-82a2-52c8-8690-fcd7a30c22b1", "type-aaa", "Roundtrip Protocol"),
            None,
        )
        .unwrap();

        // list_protocols reads compiled model
        let list = list_protocols(&store).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].protocol_id, "1d27121d-82a2-52c8-8690-fcd7a30c22b1");
        assert_eq!(list[0].protocol_name, "Roundtrip Protocol");
        assert_eq!(list[0].stage_count, 1);

        // get_protocol_by_id reads compiled model
        match get_protocol_by_id(&store, "1d27121d-82a2-52c8-8690-fcd7a30c22b1").unwrap() {
            GetProtocolResult::Found(val) => {
                assert_eq!(val["id"].as_str(), Some("1d27121d-82a2-52c8-8690-fcd7a30c22b1"));
            }
            GetProtocolResult::NotFound => panic!("expected Found"),
        }

        // find_protocol_by_target_type reads compiled model
        let found = find_protocol_by_target_type(&store, "type-aaa")
            .unwrap()
            .expect("should find protocol");
        assert_eq!(found.protocol_id, "1d27121d-82a2-52c8-8690-fcd7a30c22b1");
        assert_eq!(found.stages.len(), 1);
        assert_eq!(found.stages[0].stage_id, "s1");

        // Confirm a missing id and type return the right results
        assert!(matches!(
            get_protocol_by_id(&store, "missing").unwrap(),
            GetProtocolResult::NotFound
        ));
        assert!(find_protocol_by_target_type(&store, "type-zzz")
            .unwrap()
            .is_none());
    }
}
