//! # View Service
//!
//! Public API for View (L1) and Composition (L2) CRUD operations.
//! This module is the sole entry point for all view and composition logic.
//! CLI handlers and future API handlers must call these functions;
//! they must not call internal helpers or store I/O methods directly.
//!
//! ## Service boundary contract (ADR-010)
//!
//! - Every public function takes `store: &dyn RepositoryStore` and returns a typed result.
//! - All validation, orchestration, and multi-step operations happen here.
//! - Functions marked `pub(crate)` are internal helpers; do not promote them to `pub`.
//!
//! ## Handler pattern
//!
//! ```rust,ignore
//! // CLI handler — this is the entire function body
//! let view: View = serde_json::from_reader(io::stdin())?;
//! match with_store(&ctx, |store| Ok(view_service::create_view(store, view)?)) {
//!     Ok(CreateViewResult { view }) => Ok(output::ok("view create", json!({ "view": view }))),
//!     Err(e) => Ok(output::err("view create", vec![e.to_string()])),
//! }
//! ```

use crate::container_service;
use crate::error::RepositoryError;
use crate::package_types::{validate_package_selector, PackageSelector};
use crate::store::{inject_definition_schema, RepositoryStore};
use crate::validation::validate_definition_write_schema;
use crate::writer::new_instance_id;
use srs_core::types::view::SectionSource;
use srs_core::types::view::{Composition, ExactTypeRef, View};
use srs_core::validation::view::{validate_composition, validate_view};
use srs_schema::{COMPOSITION_SCHEMA_ID, VIEW_SCHEMA_ID};

// ── Result enums (read-only) ──────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum GetCompositionResult {
    Found(Box<Composition>),
    NotFound,
}

#[derive(Debug, Clone)]
pub enum GetViewResult {
    Found(Box<View>),
    NotFound,
}

// ── Summary types ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewSummary {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatible_types: Option<Vec<String>>,
    /// Boundary path of the package that owns this view.
    /// `None` = primary package (`package/`); `Some(path)` = sub-package path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_package: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompositionSummary {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_type: Option<String>,
    /// RFC-009: version-exact Type anchors this Composition applies to (OR semantics).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_type_refs: Option<Vec<ExactTypeRef>>,
    /// Boundary path of the package that owns this document view.
    /// `None` = primary package (`package/`); `Some(path)` = sub-package path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_package: Option<String>,
}

/// Filter for [`list_compositions_summary`]. All criteria are AND-combined; a `None`
/// field imposes no constraint. `root_type_id` matches when the view's `root_type_refs`
/// contains an `ExactTypeRef` with that `type_id` (any version).
#[derive(Debug, Clone, Default)]
pub struct CompositionListFilter {
    pub namespace: Option<String>,
    pub name: Option<String>,
    pub container_type: Option<String>,
    pub root_type_id: Option<String>,
}

// ── Result structs (mutating operations) ─────────────────────────────────────

pub struct CreateViewResult {
    pub view: View,
}

#[derive(Debug)]
pub struct UpdateViewResult {
    pub view: View,
}

#[derive(Debug)]
pub struct DeleteViewResult {
    pub id: String,
}

pub struct CreateCompositionResult {
    pub composition: Composition,
}

pub struct UpdateCompositionResult {
    pub composition: Composition,
}

pub struct DeleteCompositionResult {
    pub id: String,
}

/// Outcome of [`move_composition`]: the composition's index in its package before and
/// after, and the package's composition ids in their new order.
#[derive(Debug)]
pub struct MoveCompositionResult {
    pub id: String,
    pub from: usize,
    pub to: usize,
    pub order: Vec<String>,
}

// ── Private helpers ───────────────────────────────────────────────────────────

// ── Read-only service functions ───────────────────────────────────────────────

pub fn list_compositions(store: &dyn RepositoryStore) -> Result<Vec<Composition>, RepositoryError> {
    let package = store.load_package()?;
    Ok(package.compositions)
}

pub fn get_composition_by_id(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetCompositionResult, RepositoryError> {
    let package = store.load_package()?;
    match package.resolve_composition(id) {
        Some(view) => Ok(GetCompositionResult::Found(Box::new(view.clone()))),
        None => Ok(GetCompositionResult::NotFound),
    }
}

pub fn list_views(store: &dyn RepositoryStore) -> Result<Vec<View>, RepositoryError> {
    let package = store.load_package()?;
    Ok(package.views)
}

pub fn get_view_by_id(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetViewResult, RepositoryError> {
    let package = store.load_package()?;
    match package.resolve_view(id) {
        Some(view) => Ok(GetViewResult::Found(Box::new(view.clone()))),
        None => Ok(GetViewResult::NotFound),
    }
}

pub fn list_views_summary(
    store: &dyn RepositoryStore,
) -> Result<Vec<ViewSummary>, RepositoryError> {
    // Build provenance map: view id → boundary selector by scanning each boundary's package.json
    let mut provenance: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    let boundaries = store.list_package_boundaries()?;
    for boundary in &boundaries {
        let prefix = boundary.selector.as_deref().unwrap_or("package");
        let pkg_json_path = format!("{prefix}/package.json");
        if let Ok(pkg_json) = store.load_instance_json(&pkg_json_path) {
            if let Some(paths) = pkg_json["views"].as_array() {
                for entry in paths {
                    if let Some(rel) = entry.as_str() {
                        let full = format!("{prefix}/{rel}");
                        if let Ok(val) = store.load_instance_json(&full) {
                            if let Some(id) = val["id"].as_str() {
                                provenance
                                    .entry(id.to_string())
                                    .or_insert_with(|| boundary.selector.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(list_views(store)?
        .into_iter()
        .map(|v| {
            let source_package = provenance.get(&v.id).cloned().flatten();
            ViewSummary {
                id: v.id,
                namespace: v.namespace,
                name: v.name,
                version: v.version,
                description: v.description,
                compatible_types: v.compatible_types,
                source_package,
            }
        })
        .collect())
}

pub fn list_compositions_summary(
    store: &dyn RepositoryStore,
    filter: &CompositionListFilter,
) -> Result<Vec<CompositionSummary>, RepositoryError> {
    // Build provenance map: document view id → boundary selector
    let mut provenance: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    let boundaries = store.list_package_boundaries()?;
    for boundary in &boundaries {
        let prefix = boundary.selector.as_deref().unwrap_or("package");
        let pkg_json_path = format!("{prefix}/package.json");
        if let Ok(pkg_json) = store.load_instance_json(&pkg_json_path) {
            if let Some(paths) = pkg_json["compositions"].as_array() {
                for entry in paths {
                    if let Some(rel) = entry.as_str() {
                        let full = format!("{prefix}/{rel}");
                        if let Ok(val) = store.load_instance_json(&full) {
                            if let Some(id) = val["id"].as_str() {
                                provenance
                                    .entry(id.to_string())
                                    .or_insert_with(|| boundary.selector.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(list_compositions(store)?
        .into_iter()
        .filter(|v| {
            // namespace: exact match
            if let Some(ns) = &filter.namespace {
                if &v.namespace != ns {
                    return false;
                }
            }
            // name: exact match
            if let Some(name) = &filter.name {
                if &v.name != name {
                    return false;
                }
            }
            // container_type: exact match against the (optional) hint
            if let Some(ct) = &filter.container_type {
                if v.container_type.as_deref() != Some(ct.as_str()) {
                    return false;
                }
            }
            // root_type_id: at least one ExactTypeRef with this type_id (any version)
            if let Some(rt) = &filter.root_type_id {
                let matches = v
                    .root_type_refs
                    .as_ref()
                    .is_some_and(|refs| refs.iter().any(|r| &r.type_id == rt));
                if !matches {
                    return false;
                }
            }
            true
        })
        .map(|v| {
            let source_package = provenance.get(&v.id).cloned().flatten();
            CompositionSummary {
                id: v.id,
                namespace: v.namespace,
                name: v.name,
                version: v.version,
                description: v.description,
                container_type: v.container_type,
                root_type_refs: v.root_type_refs,
                source_package,
            }
        })
        .collect())
}

/// Given a container ID, resolves its typing anchor's `typeId`/`typeVersion` — the
/// declared `anchorInstanceId` when present, falling back to `rootInstanceIds[0]` only
/// transitionally for a pre-srs#446 container with no anchor (RFC-009 Change A, amended;
/// I-145) — then returns all Compositions whose `rootTypeRefs` contains an `ExactTypeRef`
/// matching that exact type binding (both `typeId` and `typeVersion` must match).
///
/// Returns an empty vec — not an error — when:
/// - the container has no `anchorInstanceId` and no `rootInstanceIds`
/// - the anchor/root instance has no `typeId` (Tier 0 Note)
/// - no Compositions match the type binding
///
/// Returns `RepositoryError` when:
/// - the container is not found
/// - the anchor/root instance is not found in the catalog's instance set
///
/// This function does not itself emit a diagnostic for the transitional-fallback case —
/// see `container_service::typing_anchor_instance_id`'s doc comment and
/// `container_view_service::resolve_container_view`'s inline I-145 diagnostic (ADR-044).
pub fn compositions_for_container(
    store: &dyn RepositoryStore,
    container_id: &str,
) -> Result<Vec<Composition>, RepositoryError> {
    let container = container_service::get_container(store, container_id)?;

    // Resolve the typing anchor (declared anchorInstanceId, else the transitional
    // rootInstanceIds[0] fallback); if neither exists, no Composition can match.
    let root_id = match container_service::typing_anchor_instance_id(&container) {
        Some(id) => id,
        None => return Ok(vec![]),
    };

    // Find the instance locator via the catalog (RFC-038: no manifest.instanceIndex).
    let cat = store.catalog()?;
    let locator = cat
        .instances
        .iter()
        .find(|e| e.id == root_id)
        .and_then(|e| e.locator.clone())
        .ok_or_else(|| RepositoryError::InstanceLoad {
            instance_id: root_id.clone(),
            path: std::path::PathBuf::from(&root_id),
            source: Box::from(format!(
                "root instance '{root_id}' in container '{container_id}' not found in the instance set"
            )),
        })?;

    // Load the raw JSON to extract typeId / typeVersion without committing to a tier type.
    let instance_json = store.load_instance_json(&locator)?;
    let type_id = match instance_json
        .get("typeId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
    {
        Some(id) => id,
        None => return Ok(vec![]), // Tier 0 or Tier 1 — no type binding
    };
    let type_version = match instance_json.get("typeVersion").and_then(|v| v.as_u64()) {
        Some(v) => v as u32,
        None => return Ok(vec![]), // typeId present but typeVersion missing — not a valid Tier 2
    };

    // Filter all Compositions to those that reference this exact type binding.
    let all_views = list_compositions(store)?;
    let matched = all_views
        .into_iter()
        .filter(|dv| {
            dv.root_type_refs.as_ref().is_some_and(|refs| {
                refs.iter()
                    .any(|r| r.type_id == type_id && r.type_version == type_version)
            })
        })
        .collect();

    Ok(matched)
}

/// Same matching as [`compositions_for_container`], projected to [`CompositionSummary`]
/// for callers that only need listing metadata (not `sections`) — mirrors how
/// [`list_compositions_summary`] sits alongside the full-`Composition`-returning
/// [`list_compositions`]. `source_package` is not resolved here (no provenance lookup
/// scoped to a single container id today); always `None`.
pub fn compositions_for_container_summary(
    store: &dyn RepositoryStore,
    container_id: &str,
) -> Result<Vec<CompositionSummary>, RepositoryError> {
    Ok(compositions_for_container(store, container_id)?
        .into_iter()
        .map(|dv| CompositionSummary {
            id: dv.id,
            namespace: dv.namespace,
            name: dv.name,
            version: dv.version,
            description: dv.description,
            container_type: dv.container_type,
            root_type_refs: dv.root_type_refs,
            source_package: None,
        })
        .collect())
}

/// What [`compositions_showing`] was asked about, and which Compositions show it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompositionsShowing {
    pub target_id: String,
    /// `container` when `target_id` names a container, otherwise `instance`.
    pub target_kind: String,
    pub compositions: Vec<CompositionSummary>,
}

/// The Compositions that show `target_id`, without rendering any of them. `target_id` is a
/// container or an instance. A Composition shows a container when either
/// - its `rootTypeRefs` match the container's typing anchor ([`compositions_for_container`]), or
/// - one of its `container-subset` sections names that container in `containerId` (a fixed
///   container, which `compositions_for_container` cannot reach when `rootTypeRefs` is absent).
///
/// An instance is shown by every Composition that shows a container listing it as a member
/// (RFC-034 effective membership). Results are de-duplicated and keep package order.
pub fn compositions_showing(
    store: &dyn RepositoryStore,
    target_id: &str,
) -> Result<CompositionsShowing, RepositoryError> {
    let is_container = store
        .list_container_summaries()?
        .iter()
        .any(|(id, _)| id == target_id);
    let container_ids: Vec<String> = if is_container {
        vec![target_id.to_string()]
    } else {
        container_service::containers_for_instance(store, target_id)?
            .into_iter()
            .map(|c| c.container_id)
            .collect()
    };

    let all = list_compositions(store)?;
    let mut shown = std::collections::HashSet::new();
    for container_id in &container_ids {
        // A container whose anchor cannot be resolved still has its fixed-container sections.
        if let Ok(typed) = compositions_for_container(store, container_id) {
            shown.extend(typed.into_iter().map(|c| c.id));
        }
        for c in &all {
            let fixed = c.sections.iter().any(|s| {
                matches!(
                    &s.source,
                    SectionSource::ContainerSubset { container_id: Some(id), .. } if id == container_id
                )
            });
            if fixed {
                shown.insert(c.id.clone());
            }
        }
    }

    let compositions = list_compositions_summary(store, &CompositionListFilter::default())?
        .into_iter()
        .filter(|c| shown.contains(&c.id))
        .collect();
    Ok(CompositionsShowing {
        target_id: target_id.to_string(),
        target_kind: if is_container {
            "container"
        } else {
            "instance"
        }
        .to_string(),
        compositions,
    })
}

/// Refuse a View whose `fieldViews[].fieldId` names no Field (I-12), the check `repo validate`
/// runs, so a write cannot leave a repository that fails its own gate (srs-rust#1544).
/// Nothing is written when this refuses.
fn refuse_dangling_view_fields(
    store: &dyn RepositoryStore,
    view: &View,
) -> Result<(), RepositoryError> {
    let package = store.load_package()?;
    let reasons = crate::validation::view_field_reference_messages(&package, view);
    if reasons.is_empty() {
        return Ok(());
    }
    Err(RepositoryError::InvalidInput {
        message: format!(
            "view '{}' would fail repo validate (I-12): {}",
            view.name,
            reasons.join("; ")
        ),
    })
}

/// Refuse a Composition whose `sections[].renderViewId` names no View (I-35); see
/// [`refuse_dangling_view_fields`].
fn refuse_dangling_render_views(
    store: &dyn RepositoryStore,
    composition: &Composition,
) -> Result<(), RepositoryError> {
    if composition
        .sections
        .iter()
        .all(|s| s.render_view_id.is_none())
    {
        return Ok(()); // no reference to resolve: do not load the package
    }
    let package = store.load_package()?;
    let reasons = crate::validation::composition_render_view_messages(&package, composition);
    if reasons.is_empty() {
        return Ok(());
    }
    Err(RepositoryError::InvalidInput {
        message: format!(
            "composition '{}' would fail repo validate (I-35): {}",
            composition.name,
            reasons.join("; ")
        ),
    })
}

/// Refuse a Composition whose `navigationLinks` name a section it does not declare (I-44);
/// see [`refuse_dangling_view_fields`]. Needs no package load.
fn refuse_dangling_navigation_links(composition: &Composition) -> Result<(), RepositoryError> {
    let reasons = crate::validation::composition_navigation_link_messages(composition);
    if reasons.is_empty() {
        return Ok(());
    }
    Err(RepositoryError::InvalidInput {
        message: format!(
            "composition '{}' would fail repo validate (I-44): {}",
            composition.name,
            reasons.join("; ")
        ),
    })
}

// ── View CRUD ─────────────────────────────────────────────────────────────────

/// Create a View from a raw JSON value with normalized defaults (issue #511).
///
/// Boilerplate the caller may omit is defaulted before typed deserialization:
/// `createdAt` (now) and `description` (empty string). Explicit values win.
pub fn create_view_normalized(
    store: &dyn RepositoryStore,
    mut raw: serde_json::Value,
    selector: PackageSelector,
) -> Result<CreateViewResult, RepositoryError> {
    crate::input_normalization::default_created_at(&mut raw, "createdAt");
    crate::input_normalization::default_empty_string(&mut raw, "description");
    let view = crate::input_normalization::from_value_with_path(raw, "View")?;
    create_view(store, view, selector)
}

/// Create a new View. Validates, writes file, registers in the boundary's `package.json` views array.
/// Pass `selector = None` for the primary package; `Some(path)` for a sub-package.
pub fn create_view(
    store: &dyn RepositoryStore,
    mut view: View,
    selector: PackageSelector,
) -> Result<CreateViewResult, RepositoryError> {
    // Validate the selector form, then that the boundary exists, before touching the filesystem.
    validate_package_selector(&selector)?;
    store.load_package_boundary(&selector)?;

    let boundary_path = selector.as_deref().unwrap_or("package");
    if view.id.is_empty() {
        view.id = new_instance_id();
    }
    let mut raw = serde_json::to_value(&view).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(format!("{boundary_path}/views")),
        source: e,
    })?;
    inject_definition_schema(&mut raw, VIEW_SCHEMA_ID);
    validate_definition_write_schema(
        VIEW_SCHEMA_ID,
        &raw,
        std::path::Path::new(&format!("{boundary_path}/views")),
    )?;
    validate_view(&view).map_err(|e| RepositoryError::ViewValidation {
        path: std::path::PathBuf::from(format!("{boundary_path}/views")),
        source: e,
    })?;
    refuse_dangling_view_fields(store, &view)?;
    crate::package_service::refuse_cross_boundary_duplicate_id(
        store,
        crate::catalog::CatalogKind::View,
        &view.id,
        boundary_path,
    )?;
    store.save_view(&selector, &view)?;
    Ok(CreateViewResult { view })
}

/// Update an existing View (full replace). Validates, locates existing file, overwrites.
pub fn update_view(
    store: &dyn RepositoryStore,
    view_id: &str,
    mut view: View,
) -> Result<UpdateViewResult, RepositoryError> {
    // The positional id is authoritative, as for `update_composition`: the store
    // locates the file by the View's own id.
    view.id = view_id.to_string();
    let mut raw = serde_json::to_value(&view).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from("package/views"),
        source: e,
    })?;
    inject_definition_schema(&mut raw, VIEW_SCHEMA_ID);
    validate_definition_write_schema(VIEW_SCHEMA_ID, &raw, std::path::Path::new("package/views"))?;
    validate_view(&view).map_err(|e| RepositoryError::ViewValidation {
        path: std::path::PathBuf::from("package/views"),
        source: e,
    })?;
    refuse_dangling_view_fields(store, &view)?;
    store.update_view(&view)?;
    Ok(UpdateViewResult { view })
}

/// Returns the IDs of any Compositions whose sections reference `view_id` via `render_view_id`.
fn find_compositions_referencing_view(
    store: &dyn RepositoryStore,
    view_id: &str,
) -> Result<Vec<String>, RepositoryError> {
    let refs: Vec<String> = list_compositions(store)?
        .into_iter()
        .filter(|dv| {
            dv.sections
                .iter()
                .any(|s| s.render_view_id.as_deref() == Some(view_id))
        })
        .map(|dv| dv.id)
        .collect();
    Ok(refs)
}

/// Delete a View by ID. Removes the file and unregisters from `package.json` views array.
/// Returns `CannotDeleteInUse` if any Composition section references this view.
pub fn delete_view(
    store: &dyn RepositoryStore,
    view_id: &str,
) -> Result<DeleteViewResult, RepositoryError> {
    let refs = find_compositions_referencing_view(store, view_id)?;
    if !refs.is_empty() {
        return Err(RepositoryError::CannotDeleteInUse {
            entity_type: "view".to_string(),
            id: view_id.to_string(),
            used_by: refs,
        });
    }
    store.delete_view(view_id)?;
    Ok(DeleteViewResult {
        id: view_id.to_string(),
    })
}

// ── Composition CRUD ─────────────────────────────────────────────────────────

/// Create a Composition from a raw JSON value with normalized defaults (issue #511).
///
/// Boilerplate the caller may omit is defaulted before typed deserialization:
/// `createdAt` (now) and `description` (empty string). Explicit values win.
pub fn create_composition_normalized(
    store: &dyn RepositoryStore,
    mut raw: serde_json::Value,
    selector: PackageSelector,
) -> Result<CreateCompositionResult, RepositoryError> {
    crate::input_normalization::default_created_at(&mut raw, "createdAt");
    crate::input_normalization::default_empty_string(&mut raw, "description");
    let composition = crate::input_normalization::from_value_with_path(raw, "Composition")?;
    create_composition(store, composition, selector)
}

/// Create a new Composition. Validates, writes file, registers in the boundary's `package.json` compositions array.
/// Pass `selector = None` for the primary package; `Some(path)` for a sub-package.
pub fn create_composition(
    store: &dyn RepositoryStore,
    mut composition: Composition,
    selector: PackageSelector,
) -> Result<CreateCompositionResult, RepositoryError> {
    // Validate the selector form, then that the boundary exists, before touching the filesystem.
    validate_package_selector(&selector)?;
    store.load_package_boundary(&selector)?;

    let boundary_path = selector.as_deref().unwrap_or("package");
    if composition.id.is_empty() {
        composition.id = new_instance_id();
    }
    let mut raw = serde_json::to_value(&composition).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(format!("{boundary_path}/compositions")),
        source: e,
    })?;
    inject_definition_schema(&mut raw, COMPOSITION_SCHEMA_ID);
    validate_definition_write_schema(
        COMPOSITION_SCHEMA_ID,
        &raw,
        std::path::Path::new(&format!("{boundary_path}/compositions")),
    )?;
    validate_composition(&composition).map_err(|e| RepositoryError::CompositionValidation {
        path: std::path::PathBuf::from(format!("{boundary_path}/compositions")),
        source: e,
    })?;
    refuse_dangling_navigation_links(&composition)?;
    refuse_dangling_render_views(store, &composition)?;
    crate::package_service::refuse_cross_boundary_duplicate_id(
        store,
        crate::catalog::CatalogKind::Composition,
        &composition.id,
        boundary_path,
    )?;
    store.save_composition(&selector, &composition)?;
    Ok(CreateCompositionResult { composition })
}

/// Update an existing Composition (full replace). Validates, locates existing file, overwrites.
/// The `id` field of the written file is always set to `composition_id` — the caller's JSON may
/// omit or leave it blank; the positional argument is authoritative.
pub fn update_composition(
    store: &dyn RepositoryStore,
    composition_id: &str,
    mut composition: Composition,
) -> Result<UpdateCompositionResult, RepositoryError> {
    composition.id = composition_id.to_string();
    let mut raw = serde_json::to_value(&composition).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from("package/compositions"),
        source: e,
    })?;
    inject_definition_schema(&mut raw, COMPOSITION_SCHEMA_ID);
    validate_definition_write_schema(
        COMPOSITION_SCHEMA_ID,
        &raw,
        std::path::Path::new("package/compositions"),
    )?;
    validate_composition(&composition).map_err(|e| RepositoryError::CompositionValidation {
        path: std::path::PathBuf::from("package/compositions"),
        source: e,
    })?;
    refuse_dangling_navigation_links(&composition)?;
    refuse_dangling_render_views(store, &composition)?;
    store.update_composition(&composition)?;
    Ok(UpdateCompositionResult { composition })
}

/// Delete a Composition by ID. Removes the file and unregisters from `package.json`.
pub fn delete_composition(
    store: &dyn RepositoryStore,
    composition_id: &str,
) -> Result<DeleteCompositionResult, RepositoryError> {
    store.delete_composition(composition_id)?;
    Ok(DeleteCompositionResult {
        id: composition_id.to_string(),
    })
}

/// Move a Composition to `position` (0-based) in the `compositions` array of the package
/// boundary that owns it. Clients open a repository on the first composition, so position 0
/// makes it the front door. Only the array order changes; no definition file is touched, and
/// the order carries no meaning beyond the array (srs-rust#1532).
pub fn move_composition(
    store: &dyn RepositoryStore,
    composition_id: &str,
    position: usize,
) -> Result<MoveCompositionResult, RepositoryError> {
    use crate::package_types::DefinitionKind;
    let not_found = || RepositoryError::CompositionNotFoundById {
        composition_id: composition_id.to_string(),
    };
    let owner = match store.resolve_definition_owner(composition_id, DefinitionKind::Composition) {
        Ok(owner) => owner,
        Err(RepositoryError::DefinitionNotFound { .. }) => return Err(not_found()),
        Err(e) => return Err(e),
    };
    let prefix = owner.as_deref().unwrap_or("package").to_string();
    let pkg_path = format!("{prefix}/package.json");
    let mut pkg_json = store.load_instance_json(&pkg_path)?;
    let mut entries: Vec<serde_json::Value> = pkg_json["compositions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    // The index entry that names this composition's file.
    let mut from = None;
    for (i, entry) in entries.iter().enumerate() {
        let Some(rel) = entry.as_str() else { continue };
        if let Ok(value) = store.load_instance_json(&format!("{prefix}/{rel}")) {
            if value["id"].as_str() == Some(composition_id) {
                from = Some(i);
                break;
            }
        }
    }
    let from = from.ok_or_else(not_found)?;
    if position >= entries.len() {
        return Err(RepositoryError::InvalidInput {
            message: format!(
                "position {position} is out of range: the package holds {} compositions (positions 0 to {})",
                entries.len(),
                entries.len() - 1
            ),
        });
    }
    if from != position {
        let entry = entries.remove(from);
        entries.insert(position, entry);
        pkg_json["compositions"] = serde_json::Value::Array(entries.clone());
        store.save_instance_json(&pkg_path, &pkg_json)?;
    }
    let mut order = Vec::with_capacity(entries.len());
    for entry in &entries {
        if let Some(rel) = entry.as_str() {
            if let Ok(value) = store.load_instance_json(&format!("{prefix}/{rel}")) {
                if let Some(id) = value["id"].as_str() {
                    order.push(id.to_string());
                }
            }
        }
    }
    Ok(MoveCompositionResult {
        id: composition_id.to_string(),
        from,
        to: position,
        order,
    })
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::memory::MemoryStore;
    use crate::store::{FileStore, RepositoryStore};
    use srs_core::types::view::{DocumentSection, FieldView, SectionSource};

    fn setup_minimal_repo(root: &std::path::Path) {
        std::fs::create_dir_all(root.join(".srs")).unwrap();
        std::fs::write(root.join("manifest.json"), r#"{"dataModelRevision":2}"#).unwrap();
        std::fs::create_dir_all(root.join("package")).unwrap();
        std::fs::write(
            root.join("package/package.json"),
            serde_json::json!({
                "id": "pkg",
                "namespace": "com.test",
                "name": "test",
                "version": "1.0.0",
                "fields": [],
                "types": [],
                "relationTypes": [],
                "views": [],
                "compositions": []
            })
            .to_string(),
        )
        .unwrap();
        crate::rfc052_root_container_migration_service::ladder_fixture(root).unwrap();
    }

    fn minimal_view(name: &str) -> View {
        View {
            schema: Some(VIEW_SCHEMA_ID.to_string()),
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            id: String::new(),
            namespace: "com.test".to_string(),
            name: name.to_string(),
            version: 1,
            description: "test view".to_string(),
            field_views: vec![FieldView {
                display_hint: None,
                editor_hint_override: None,
                label_mode: None,
                composite_renderer: None,
                field_id: crate::core_package::core_package().fields[0].id.clone(),
                order: 0,
                required: None,
                visible: None,
                display_label: None,
            }
            .into()],
            compatible_types: None,
            export_config: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    fn minimal_composition(name: &str) -> Composition {
        Composition {
            schema: Some(COMPOSITION_SCHEMA_ID.to_string()),
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            composite_renderers: None,
            id: String::new(),
            namespace: "com.test".to_string(),
            name: name.to_string(),
            version: 1,
            description: "test doc view".to_string(),
            container_type: None,
            root_type_refs: None,
            sections: vec![DocumentSection {
                composite_renderers: None,
                section_id: "s1".to_string(),
                title: None,
                description: None,
                order: 0,
                source: SectionSource::ContainerSubset {
                    container_id: Some("00000000-0000-4000-8000-000000000c01".to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                render_view_id: None,
                type_dispatch: None,
                title_field_id: None,
                ordering: None,
                required: None,
                empty_behavior: None,
                relations_presentation: None,
            }],
            navigation_links: None,
            export_config: None,
            depth_offset: None,
            theme_ref: None,
            theme_variants: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    // ── View tests ────────────────────────────────────────────────────────────

    const MISSING_ID: &str = "00000000-0000-4000-8000-0000000000ff";

    fn package_views(store: &FileStore) -> usize {
        store.load_package_json().unwrap()["views"]
            .as_array()
            .unwrap()
            .len()
    }

    /// srs-rust#1544, I-12: a View naming a Field that does not exist is refused and nothing is written.
    #[test]
    fn create_and_update_view_refuse_dangling_field_id() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let mut bad = minimal_view("bad-view");
        bad.field_views[0] = FieldView {
            display_hint: None,
            editor_hint_override: None,
            label_mode: None,
            composite_renderer: None,
            field_id: MISSING_ID.to_string(),
            order: 0,
            required: None,
            visible: None,
            display_label: None,
        }
        .into();
        match create_view(&store, bad.clone(), None) {
            Err(RepositoryError::InvalidInput { message }) => {
                assert!(
                    message.contains("I-12") && message.contains(MISSING_ID),
                    "{message}"
                )
            }
            Ok(_) => panic!("expected InvalidInput naming I-12"),
            Err(e) => panic!("expected InvalidInput naming I-12, got {e:?}"),
        }
        assert_eq!(package_views(&store), 0, "nothing written");

        // A core field resolves, so the good view is created; updating it to the bad one is refused.
        let good = create_view(&store, minimal_view("good-view"), None)
            .unwrap()
            .view;
        bad.id = good.id.clone();
        assert!(matches!(
            update_view(&store, &good.id, bad),
            Err(RepositoryError::InvalidInput { .. })
        ));
    }

    /// srs-rust#1544, I-35: a Composition whose `renderViewId` names no View is refused;
    /// one naming an existing View is accepted; `repo validate` reports a hand-placed dangling one.
    #[test]
    fn composition_refuses_dangling_render_view_id_and_validate_reports_it() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let mut comp = minimal_composition("dangling");
        comp.sections[0].render_view_id = Some(MISSING_ID.to_string());
        match create_composition(&store, comp.clone(), None) {
            Err(RepositoryError::InvalidInput { message }) => {
                assert!(
                    message.contains("I-35") && message.contains(MISSING_ID),
                    "{message}"
                )
            }
            Ok(_) => panic!("expected InvalidInput naming I-35"),
            Err(e) => panic!("expected InvalidInput naming I-35, got {e:?}"),
        }
        let comps = store.load_package_json().unwrap()["compositions"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(comps, 0, "nothing written");

        let view = create_view(&store, minimal_view("v"), None).unwrap().view;
        comp.sections[0].render_view_id = Some(view.id.clone());
        let made = create_composition(&store, comp, None).unwrap().composition;

        // Remove the View behind the validator's back (delete_view would refuse it).
        store.delete_view(&view.id).unwrap();
        let report = crate::validation::validate_repository(&store).unwrap();
        let hits: Vec<_> = report
            .diagnostics
            .iter()
            .filter(|d| d.message.contains("I-35"))
            .collect();
        assert_eq!(hits.len(), 1, "{:?}", report.diagnostics);
        assert_eq!(
            hits[0].code.as_deref(),
            Some("composition-render-view-unresolved")
        );
        assert!(hits[0].message.contains(&made.id));
    }

    /// srs-rust#1666, I-44: a navigation link naming no declared section is refused on create and
    /// update and reported by `repo validate`; a valid link and a Composition with none pass.
    #[test]
    fn composition_refuses_dangling_navigation_link_and_validate_reports_it() {
        use srs_core::types::view::NavigationLink;
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let plain = create_composition(&store, minimal_composition("plain"), None)
            .unwrap()
            .composition;
        assert!(plain.navigation_links.is_none());

        let section = minimal_composition("probe").sections[0].section_id.clone();
        let link = |from: &str, to: &str| NavigationLink {
            from_section_id: from.to_string(),
            to_section_id: to.to_string(),
            label: None,
            bidirectional: None,
        };
        for (from, to, field) in [
            (MISSING_ID, section.as_str(), "fromSectionId"),
            (section.as_str(), MISSING_ID, "toSectionId"),
        ] {
            let mut bad = minimal_composition("bad");
            bad.navigation_links = Some(vec![link(from, to)]);
            match create_composition(&store, bad, None) {
                Err(RepositoryError::InvalidInput { message }) => assert!(
                    message.contains("I-44")
                        && message.contains(MISSING_ID)
                        && message.contains(field),
                    "{message}"
                ),
                Ok(_) => panic!("expected InvalidInput naming I-44"),
                Err(e) => panic!("expected InvalidInput naming I-44, got {e:?}"),
            }
        }

        let mut good = minimal_composition("good");
        good.navigation_links = Some(vec![link(&section, &section)]);
        let made = create_composition(&store, good, None).unwrap().composition;

        let mut updated = made.clone();
        updated.navigation_links = Some(vec![link(&section, MISSING_ID)]);
        assert!(matches!(
            update_composition(&store, &made.id, updated),
            Err(RepositoryError::InvalidInput { .. })
        ));

        // A dangling link placed behind the writer's back is reported by repo validate.
        let mut sneaked = made.clone();
        sneaked.navigation_links = Some(vec![link(MISSING_ID, &section)]);
        store.update_composition(&sneaked).unwrap();
        let report = crate::validation::validate_repository(&store).unwrap();
        let hits: Vec<_> = report
            .diagnostics
            .iter()
            .filter(|d| d.message.contains("I-44"))
            .collect();
        assert_eq!(hits.len(), 1, "{:?}", report.diagnostics);
        assert_eq!(
            hits[0].code.as_deref(),
            Some("composition-navigation-link-unresolved")
        );
        assert!(hits[0].message.contains(&made.id));
    }

    #[test]
    fn create_view_assigns_id_and_registers_in_package_json() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let result = create_view(&store, minimal_view("my-view"), None).unwrap();
        assert!(!result.view.id.is_empty());

        let pkg_json = store.load_package_json().unwrap();
        let views = pkg_json["views"].as_array().unwrap();
        assert!(
            views
                .iter()
                .any(|v| v.as_str().unwrap_or("").contains("my-view")),
            "view path should be registered in package.json"
        );
    }

    /// srs-rust#1294: `view.json` has `$schema` in its `required` list, but the
    /// `View` struct serializes it as `skip_serializing_if = "Option::is_none"` — a
    /// caller (e.g. `srs view create` fed a stdin body with no `$schema`) produces a
    /// `view.schema == None` and tripped the write-path schema check before
    /// `inject_definition_schema` was added to `create_view`. Every other fixture
    /// in this file sets `schema` explicitly, which is why this gap went untested.
    #[test]
    fn create_view_succeeds_without_explicit_schema() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let mut v = minimal_view("no-schema-view");
        v.schema = None;
        let result = create_view(&store, v, None).unwrap();
        assert!(!result.view.id.is_empty());
    }

    #[test]
    fn create_view_fails_with_empty_field_views() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let mut v = minimal_view("bad");
        v.field_views = vec![];
        assert!(create_view(&store, v, None).is_err());
    }

    /// rfc-decision-4f1e12e5 entry 5 (srs#444, srs-rust#1361): the view-root `protection`
    /// enum was removed from `view.json`; `View` is `deny_unknown_fields`, so a definition
    /// carrying it no longer deserialises.
    #[test]
    fn view_with_retired_protection_field_is_rejected() {
        let mut json = serde_json::to_value(minimal_view("retired-protection-field")).unwrap();
        json["protection"] = serde_json::json!("read-only");
        assert!(serde_json::from_value::<srs_core::types::view::View>(json).is_err());
    }

    /// RFC-041 [R7]: a duplicate `order` across the mixed FieldView/RecordPropertyView
    /// row list is rejected at package-validation time (create_view routes through
    /// `validate_view`), mirroring `srs`'s `scripts/validate-package.mjs` check.
    #[test]
    fn create_view_fails_with_duplicate_row_order_across_row_kinds() {
        use srs_core::types::view::{RecordProperty, RecordPropertyView};

        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let mut v = minimal_view("dup-order");
        // minimal_view()'s sole FieldView row already has order 0.
        v.field_views.push(
            RecordPropertyView {
                property: RecordProperty::LifecycleState,
                order: 0,
                display_label: None,
                visible: None,
            }
            .into(),
        );

        match create_view(&store, v, None) {
            Err(RepositoryError::ViewValidation {
                source: srs_core::error::CoreError::DuplicateViewRowOrder { order: 0 },
                ..
            }) => {}
            other => panic!("expected DuplicateViewRowOrder, got: {}", other.is_ok()),
        }
    }

    #[test]
    fn list_views_summary_returns_created_view() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created = create_view(&store, minimal_view("listed-view"), None).unwrap();
        let summaries = list_views_summary(&store).unwrap();
        assert!(
            summaries.iter().any(|s| s.id == created.view.id),
            "created view should appear in summary list"
        );
    }

    #[test]
    fn get_view_by_id_finds_created_view() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created = create_view(&store, minimal_view("get-me"), None).unwrap();
        match get_view_by_id(&store, &created.view.id).unwrap() {
            GetViewResult::Found(v) => assert_eq!(v.name, "get-me"),
            GetViewResult::NotFound => panic!("expected Found"),
        }
    }

    #[test]
    fn get_view_by_id_not_found_returns_not_found() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        match get_view_by_id(&store, "00000000-0000-0000-0000-000000000000").unwrap() {
            GetViewResult::NotFound => {}
            GetViewResult::Found(_) => panic!("expected NotFound"),
        }
    }

    #[test]
    fn update_view_overwrites_description() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created = create_view(&store, minimal_view("update-me"), None).unwrap();
        let mut updated = created.view.clone();
        updated.description = "updated description".to_string();

        let result = update_view(&store, &created.view.id, updated).unwrap();
        assert_eq!(result.view.description, "updated description");

        // Verify persisted
        match get_view_by_id(&store, &created.view.id).unwrap() {
            GetViewResult::Found(v) => assert_eq!(v.description, "updated description"),
            GetViewResult::NotFound => panic!("expected Found after update"),
        }
    }

    #[test]
    fn update_view_not_found_returns_view_not_found_error() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let result = update_view(
            &store,
            "00000000-0000-0000-0000-000000000000",
            minimal_view("x"),
        );
        assert!(
            matches!(result, Err(RepositoryError::ViewNotFound { .. })),
            "expected ViewNotFound, got {:?}",
            result.err()
        );
    }

    #[test]
    fn delete_view_removes_from_package_json() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created = create_view(&store, minimal_view("delete-me"), None).unwrap();
        let id = created.view.id.clone();

        delete_view(&store, &id).unwrap();

        let pkg_json = store.load_package_json().unwrap();
        let views = pkg_json["views"].as_array().unwrap();
        assert!(
            views
                .iter()
                .all(|v| !v.as_str().unwrap_or("").contains(&id[..8])),
            "view path should be removed from package.json"
        );
    }

    #[test]
    fn delete_view_not_found_returns_view_not_found_error() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let result = delete_view(&store, "00000000-0000-0000-0000-000000000000");
        assert!(
            matches!(result, Err(RepositoryError::ViewNotFound { .. })),
            "expected ViewNotFound"
        );
    }

    #[test]
    fn delete_view_blocked_when_composition_references_it() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let view = create_view(&store, minimal_view("ref-target"), None).unwrap();
        let view_id = view.view.id.clone();

        let mut dv = minimal_composition("referencing-dv");
        dv.sections[0].render_view_id = Some(view_id.clone());
        let dv_result = create_composition(&store, dv, None).unwrap();

        let result = delete_view(&store, &view_id);
        match result {
            Err(RepositoryError::CannotDeleteInUse {
                entity_type,
                id,
                used_by,
            }) => {
                assert_eq!(entity_type, "view");
                assert_eq!(id, view_id);
                assert!(used_by.contains(&dv_result.composition.id));
            }
            other => panic!("expected CannotDeleteInUse, got {:?}", other),
        }
    }

    #[test]
    fn delete_view_succeeds_when_no_composition_references_it() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        // A document view with no render_view_id — should not block deletion
        create_composition(&store, minimal_composition("unrelated-dv"), None).unwrap();

        let view = create_view(&store, minimal_view("free-view"), None).unwrap();
        delete_view(&store, &view.view.id).unwrap();
    }

    // ── Composition tests ────────────────────────────────────────────────────

    #[test]
    fn create_composition_assigns_id_and_registers_in_package_json() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let result = create_composition(&store, minimal_composition("my-doc-view"), None).unwrap();
        assert!(!result.composition.id.is_empty());

        let pkg_json = store.load_package_json().unwrap();
        let dviews = pkg_json["compositions"].as_array().unwrap();
        assert!(
            dviews
                .iter()
                .any(|v| v.as_str().unwrap_or("").contains("my-doc-view")),
            "document view path should be registered in package.json"
        );
    }

    /// srs-rust#1294: same gap as `create_view_succeeds_without_explicit_schema`,
    /// for `composition.json`'s own `$schema` requirement.
    #[test]
    fn create_composition_succeeds_without_explicit_schema() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let mut dv = minimal_composition("no-schema-composition");
        dv.schema = None;
        let result = create_composition(&store, dv, None).unwrap();
        assert!(!result.composition.id.is_empty());
    }

    #[test]
    fn create_composition_fails_with_empty_sections() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let mut dv = minimal_composition("bad");
        dv.sections = vec![];
        assert!(create_composition(&store, dv, None).is_err());
    }

    /// rfc-decision-4f1e12e5 (srs#444, srs-rust#1361): `fixed-instances` was removed from
    /// `SectionSource`; a composition section carrying it no longer deserialises.
    #[test]
    fn composition_with_fixed_instances_section_source_is_rejected() {
        let mut json =
            serde_json::to_value(minimal_composition("fixed-instances-section")).unwrap();
        json["sections"][0]["source"] = serde_json::json!({
            "type": "fixed-instances",
            "instanceIds": ["00000000-0000-4000-8000-000000000001"],
        });
        assert!(serde_json::from_value::<srs_core::types::view::Composition>(json).is_err());
    }

    /// RFC-042 Revision 5 [R21]: `containerScope: "repository"` on a
    /// `container-subset` source is invalid and MUST be reported as a
    /// validation error — never a panic, never silently accepted. Proven at
    /// the write boundary every `container-subset` composition passes
    /// through (`create_composition`). srs-core's own
    /// `validate_composition` still carries the specific
    /// `ContainerSubsetRepositoryScopeInvalid` semantic guard (exercised
    /// directly by srs-core's own tests) — but since `containerScope:
    /// "repository"` isn't in `composition.json`'s enum for `container-subset`
    /// either, `create_composition`'s now-earlier write-time schema check
    /// (srs-rust#1098) catches this shape first and reports
    /// `SchemaValidation`, before the semantic validator ever runs.
    #[test]
    fn create_composition_fails_with_repository_scope_on_container_subset() {
        use srs_core::types::view::ContainerScope;

        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let mut dv = minimal_composition("bad-scope");
        dv.sections[0].source = SectionSource::ContainerSubset {
            container_id: Some("00000000-0000-4000-8000-000000000c01".to_string()),
            container_type: None,
            type_filter: None,
            container_scope: Some(ContainerScope::Repository),
        };

        match create_composition(&store, dv, None) {
            Err(RepositoryError::SchemaValidation { message, .. }) => {
                assert!(
                    message.contains("container"),
                    "expected the schema diagnostic to implicate the container-subset shape, got: {message}"
                );
            }
            other => panic!(
                "expected SchemaValidation (schema forbids containerScope: repository on container-subset), got: {:?}",
                other.map(|r| r.composition.id)
            ),
        }

        // The same guard fires for `explicit` and `subtree` passing cleanly —
        // proving this rejects specifically `repository`, not the presence of
        // `containerScope` on `container-subset` at all.
        let mut ok_dv = minimal_composition("ok-scope");
        ok_dv.sections[0].source = SectionSource::ContainerSubset {
            container_id: Some("00000000-0000-4000-8000-000000000c01".to_string()),
            container_type: None,
            type_filter: None,
            container_scope: Some(ContainerScope::Subtree),
        };
        assert!(
            create_composition(&store, ok_dv, None).is_ok(),
            "containerScope: subtree must be accepted on container-subset"
        );
    }

    #[test]
    fn list_compositions_summary_returns_created() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created = create_composition(&store, minimal_composition("listed-dv"), None).unwrap();
        let summaries =
            list_compositions_summary(&store, &CompositionListFilter::default()).unwrap();
        assert!(summaries.iter().any(|s| s.id == created.composition.id));
    }

    #[test]
    fn list_compositions_summary_filters_by_name() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        // Two views in the same namespace — filtering by name must narrow to one (issue #404).
        let wanted = create_composition(&store, minimal_composition("wanted-dv"), None).unwrap();
        create_composition(&store, minimal_composition("other-dv"), None).unwrap();

        let filter = CompositionListFilter {
            name: Some("wanted-dv".to_string()),
            ..Default::default()
        };
        let matched = list_compositions_summary(&store, &filter).unwrap();
        assert_eq!(matched.len(), 1, "name filter must return exactly one view");
        assert_eq!(matched[0].id, wanted.composition.id);
        assert_eq!(matched[0].name, "wanted-dv");

        // A non-matching name returns nothing.
        let none_filter = CompositionListFilter {
            name: Some("no-such-dv".to_string()),
            ..Default::default()
        };
        assert!(list_compositions_summary(&store, &none_filter)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn list_compositions_summary_filters_by_root_type() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let type_id = "00000000-0000-4000-8000-00000000aaaa";
        let mut anchored = minimal_composition("anchored-dv");
        anchored.root_type_refs = Some(vec![ExactTypeRef {
            type_id: type_id.to_string(),
            type_version: 1,
        }]);
        let anchored = create_composition(&store, anchored, None).unwrap();
        // A second view with no rootTypeRefs — must be excluded by the filter.
        create_composition(&store, minimal_composition("unanchored-dv"), None).unwrap();

        // Matching root_type_id returns only the anchored view; its summary carries rootTypeRefs.
        let filter = CompositionListFilter {
            root_type_id: Some(type_id.to_string()),
            ..Default::default()
        };
        let matched = list_compositions_summary(&store, &filter).unwrap();
        assert_eq!(matched.len(), 1, "expected exactly the anchored view");
        assert_eq!(matched[0].id, anchored.composition.id);
        assert_eq!(
            matched[0].root_type_refs.as_ref().unwrap()[0].type_id,
            type_id
        );

        // A non-matching type id returns nothing.
        let none_filter = CompositionListFilter {
            root_type_id: Some("00000000-0000-4000-8000-00000000ffff".to_string()),
            ..Default::default()
        };
        assert!(list_compositions_summary(&store, &none_filter)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn get_composition_by_id_finds_created() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created = create_composition(&store, minimal_composition("get-me-dv"), None).unwrap();
        match get_composition_by_id(&store, &created.composition.id).unwrap() {
            GetCompositionResult::Found(dv) => assert_eq!(dv.name, "get-me-dv"),
            GetCompositionResult::NotFound => panic!("expected Found"),
        }
    }

    #[test]
    fn get_composition_by_id_not_found_returns_not_found() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        match get_composition_by_id(&store, "00000000-0000-0000-0000-000000000000").unwrap() {
            GetCompositionResult::NotFound => {}
            GetCompositionResult::Found(_) => panic!("expected NotFound"),
        }
    }

    #[test]
    fn update_composition_overwrites_description() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created = create_composition(&store, minimal_composition("update-dv"), None).unwrap();
        let mut updated = created.composition.clone();
        updated.description = "updated dv description".to_string();

        let result = update_composition(&store, &created.composition.id, updated).unwrap();
        assert_eq!(result.composition.description, "updated dv description");
    }

    #[test]
    fn update_composition_preserves_id_when_input_id_is_empty() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created =
            create_composition(&store, minimal_composition("id-preserve-dv"), None).unwrap();
        let authoritative_id = created.composition.id.clone();

        // Simulate caller sending update JSON with id stripped out
        let mut updated = created.composition.clone();
        updated.id = String::new();

        let result = update_composition(&store, &authoritative_id, updated).unwrap();
        assert_eq!(
            result.composition.id, authoritative_id,
            "update must restore the id from the positional argument even when input id is empty"
        );

        // Confirm the file on disk has the correct id
        let fetched = get_composition_by_id(&store, &authoritative_id).unwrap();
        assert!(
            matches!(fetched, GetCompositionResult::Found(dv) if dv.id == authoritative_id),
            "persisted file must have the authoritative id"
        );
    }

    #[test]
    fn update_composition_not_found_returns_error() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let result = update_composition(
            &store,
            "00000000-0000-0000-0000-000000000000",
            minimal_composition("x"),
        );
        assert!(
            matches!(result, Err(RepositoryError::CompositionNotFoundById { .. })),
            "expected CompositionNotFoundById"
        );
    }

    #[test]
    fn delete_composition_removes_from_package_json() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let created = create_composition(&store, minimal_composition("delete-dv"), None).unwrap();
        let id = created.composition.id.clone();

        delete_composition(&store, &id).unwrap();

        let pkg_json = store.load_package_json().unwrap();
        let dviews = pkg_json["compositions"].as_array().unwrap();
        assert!(dviews
            .iter()
            .all(|v| !v.as_str().unwrap_or("").contains(&id[..8])));
    }

    #[test]
    fn delete_composition_not_found_returns_error() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        let result = delete_composition(&store, "00000000-0000-0000-0000-000000000000");
        assert!(matches!(
            result,
            Err(RepositoryError::CompositionNotFoundById { .. })
        ));
    }

    // ── Phase B: sub-package selector + provenance tests ─────────────────────

    #[test]
    fn create_view_in_sub_package() {
        let store = MemoryStore::default();
        let selector = Some("package/ext".to_string());
        store.register_package_boundary(&selector).unwrap();

        let result = create_view(&store, minimal_view("sub-view"), selector.clone()).unwrap();
        assert!(!result.view.id.is_empty());

        // File should be stored at sub-package path
        let data = store.all_data();
        let has_sub_path = data
            .keys()
            .any(|k| k.starts_with("package/ext/views/") && k.contains("sub-view"));
        assert!(
            has_sub_path,
            "view should be stored under package/ext/views/; keys: {:?}",
            data.keys().collect::<Vec<_>>()
        );

        // Primary boundary should NOT have it
        let primary = store.load_package_boundary(&None).unwrap();
        assert!(
            primary.field_paths.is_empty(),
            "primary boundary should be unaffected"
        );
    }

    #[test]
    fn create_composition_in_sub_package() {
        let store = MemoryStore::default();
        let selector = Some("package/ext".to_string());
        store.register_package_boundary(&selector).unwrap();

        let result =
            create_composition(&store, minimal_composition("sub-dv"), selector.clone()).unwrap();
        assert!(!result.composition.id.is_empty());

        let data = store.all_data();
        let has_sub_path = data
            .keys()
            .any(|k| k.starts_with("package/ext/compositions/") && k.contains("sub-dv"));
        assert!(
            has_sub_path,
            "document view should be stored under package/ext/compositions/; keys: {:?}",
            data.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn list_views_includes_source_package() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        create_view(&store, minimal_view("primary-view"), None).unwrap();

        let summaries = list_views_summary(&store).unwrap();
        assert!(
            summaries.iter().any(|s| s.source_package.is_none()),
            "primary package views should have source_package = None"
        );
    }

    #[test]
    fn list_compositions_includes_source_package() {
        let temp = tempfile::TempDir::new().unwrap();
        setup_minimal_repo(temp.path());
        let store = FileStore::new(temp.path());

        create_composition(&store, minimal_composition("primary-dv"), None).unwrap();

        let summaries =
            list_compositions_summary(&store, &CompositionListFilter::default()).unwrap();
        assert!(
            summaries.iter().any(|s| s.source_package.is_none()),
            "primary package document views should have source_package = None"
        );
    }

    // ── Regression: find_view_path must read owner's package.json, not primary ─

    #[test]
    fn update_view_in_sub_package_finds_correct_file() {
        // Regression for find_view_path reading only primary package/package.json.
        // A view in a sub-package must be findable for update/delete.
        let store = MemoryStore::default();
        let selector = Some("package/ext".to_string());
        store.register_package_boundary(&selector).unwrap();

        let created = create_view(&store, minimal_view("sub-view"), selector).unwrap();
        let mut updated = created.view.clone();
        updated.description = "updated description".to_string();

        let result = update_view(&store, &created.view.id, updated);
        assert!(
            result.is_ok(),
            "update_view should find view in sub-package: {:?}",
            result
        );
    }

    #[test]
    fn delete_view_in_sub_package_finds_correct_file() {
        let store = MemoryStore::default();
        let selector = Some("package/ext".to_string());
        store.register_package_boundary(&selector).unwrap();

        let created = create_view(&store, minimal_view("del-sub-view"), selector).unwrap();
        let result = delete_view(&store, &created.view.id);
        assert!(
            result.is_ok(),
            "delete_view should find view in sub-package: {:?}",
            result
        );
    }

    // ── compositions_for_container tests ────────────────────────────────────

    /// Build a MemoryStore containing:
    /// - one Composition with `rootTypeRefs` pointing at the given `type_id`/`type_version`
    /// - one Tier-2 instance JSON at `instance_path` with the given `type_id`/`type_version`
    /// - one instance index entry pointing at that path
    fn make_store_with_dv_and_instance(
        type_id: &str,
        type_version: u32,
        instance_id: &str,
        instance_path: &str,
    ) -> MemoryStore {
        use crate::manifest::Manifest;
        use crate::package::Package;
        use std::path::PathBuf;

        let dv = Composition {
            schema: None,
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            composite_renderers: None,
            id: "dv-test-id".to_string(),
            namespace: "com.test".to_string(),
            name: "test-dv".to_string(),
            version: 1,
            description: "test document view".to_string(),
            container_type: None,
            root_type_refs: Some(vec![ExactTypeRef {
                type_id: type_id.to_string(),
                type_version,
            }]),
            sections: vec![srs_core::types::view::DocumentSection {
                composite_renderers: None,
                section_id: "s1".to_string(),
                title: None,
                description: None,
                order: 0,
                source: srs_core::types::view::SectionSource::ContainerSubset {
                    container_id: Some("c1".to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                render_view_id: None,
                type_dispatch: None,
                title_field_id: None,
                ordering: None,
                required: None,
                empty_behavior: None,
                relations_presentation: None,
            }],
            navigation_links: None,
            export_config: None,
            depth_offset: None,
            theme_ref: None,
            theme_variants: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };

        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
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
            compositions: vec![dv],
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        };

        // RFC-038: tier comes from body shape (record.json needs the full
        // typeNamespace/typeName pair; a stray "tier" property breaks
        // additionalProperties: false).
        let instance_json = serde_json::json!({
            "instanceId": instance_id,
            "typeId": type_id,
            "typeVersion": type_version,
            "typeNamespace": "com.test",
            "typeName": "test-type",
            "fieldValues": {}
        });

        MemoryStore::new(manifest, package).with_data(instance_path, instance_json)
    }

    #[test]
    fn compositions_for_container_root_present_returns_matching_view() {
        use crate::container_service;
        use srs_core::types::container::Container;

        let type_id = "00000000-0000-4000-8000-00000000aaaa";
        let type_version = 1u32;
        let instance_id = "11111111-1111-4111-8111-111111111111";
        let container_id = "550e8400-e29b-41d4-a716-446655440000";

        let store = make_store_with_dv_and_instance(
            type_id,
            type_version,
            instance_id,
            "records/inst.json",
        );

        // Create a container with the instance as root
        let container = Container {
            container_id: container_id.to_string(),
            title: "Test Container".to_string(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            anchor_instance_id: Some(instance_id.to_string()),
            member_instance_ids: Some(srs_core::types::container::entries(vec![
                instance_id.to_string()
            ])),
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: std::collections::BTreeMap::new(),
        };
        container_service::create_container(&store, container).unwrap();

        let result = compositions_for_container(&store, container_id).unwrap();
        assert_eq!(result.len(), 1, "expected exactly one matching Composition");
        assert_eq!(result[0].id, "dv-test-id");
        assert_eq!(
            result[0].root_type_refs.as_ref().unwrap()[0].type_id,
            type_id
        );
    }

    #[test]
    fn compositions_for_container_summary_projects_matching_view() {
        use crate::container_service;
        use srs_core::types::container::Container;

        let type_id = "00000000-0000-4000-8000-00000000aaaa";
        let type_version = 1u32;
        let instance_id = "11111111-1111-4111-8111-111111111111";
        let container_id = "550e8400-e29b-41d4-a716-446655440000";

        let store = make_store_with_dv_and_instance(
            type_id,
            type_version,
            instance_id,
            "records/inst.json",
        );

        let container = Container {
            container_id: container_id.to_string(),
            title: "Test Container".to_string(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            anchor_instance_id: Some(instance_id.to_string()),
            member_instance_ids: Some(srs_core::types::container::entries(vec![
                instance_id.to_string()
            ])),
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: std::collections::BTreeMap::new(),
        };
        container_service::create_container(&store, container).unwrap();

        let full = compositions_for_container(&store, container_id).unwrap();
        let summary = compositions_for_container_summary(&store, container_id).unwrap();

        assert_eq!(summary.len(), 1, "expected exactly one matching summary");
        assert_eq!(summary[0].id, full[0].id);
        assert_eq!(summary[0].namespace, full[0].namespace);
        assert_eq!(summary[0].name, full[0].name);
        assert_eq!(summary[0].root_type_refs, full[0].root_type_refs);
        assert_eq!(summary[0].source_package, None);
    }

    #[test]
    fn compositions_for_container_prefers_declared_anchor_over_first_root() {
        use crate::container_service;
        use srs_core::types::container::Container;

        let type_id = "00000000-0000-4000-8000-00000000aaaa";
        let type_version = 1u32;
        let anchor_instance_id = "11111111-1111-4111-8111-111111111111";
        let other_root_instance_id = "22222222-2222-4222-8222-222222222222";
        let container_id = "550e8400-e29b-41d4-a716-446655440000";

        let store = make_store_with_dv_and_instance(
            type_id,
            type_version,
            anchor_instance_id,
            "records/anchor-inst.json",
        );
        // A second instance of a DIFFERENT (non-matching) type, declared FIRST in
        // rootInstanceIds — srs#446/I-145: anchorInstanceId is declared, never
        // positional. If resolution still read `rootInstanceIds[0]` directly, this
        // instance's mismatched type would make the Composition match fail.
        let other_instance_json = serde_json::json!({
            "instanceId": other_root_instance_id,
            "typeId": "00000000-0000-4000-8000-00000000bbbb",
            "typeVersion": 1,
            "typeNamespace": "com.test",
            "typeName": "other-type",
            "fieldValues": {}
        });
        let store = store.with_data("records/other-inst.json", other_instance_json);

        let container = Container {
            container_id: container_id.to_string(),
            title: "Test Container".to_string(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            // RFC-043: position is layout — the mismatched-type instance is the FIRST entry,
            // the declared anchor comes second; the anchor (not the first entry) types the match.
            anchor_instance_id: Some(anchor_instance_id.to_string()),
            member_instance_ids: Some(srs_core::types::container::entries([
                other_root_instance_id,
                anchor_instance_id,
            ])),
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: std::collections::BTreeMap::new(),
        };
        container_service::create_container(&store, container).unwrap();

        let result = compositions_for_container(&store, container_id).unwrap();
        assert_eq!(
            result.len(),
            1,
            "expected the declared anchor's type to drive the match, not the \
             first entry's mismatched type"
        );
        assert_eq!(result[0].id, "dv-test-id");
    }

    #[test]
    fn compositions_for_container_no_root_returns_empty() {
        use crate::container_service;
        use srs_core::types::container::Container;

        let type_id = "00000000-0000-4000-8000-00000000aaaa";
        let container_id = "550e8400-e29b-41d4-a716-446655440000";
        let instance_id = "11111111-1111-4111-8111-111111111111";

        let store = make_store_with_dv_and_instance(type_id, 1, instance_id, "records/inst.json");

        // Container with no rootInstanceIds
        let container = Container {
            container_id: container_id.to_string(),
            title: "No-Root Container".to_string(),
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
        };
        container_service::create_container(&store, container).unwrap();

        let result = compositions_for_container(&store, container_id).unwrap();
        assert!(
            result.is_empty(),
            "expected empty vec when container has no rootInstanceIds"
        );
    }

    #[test]
    fn compositions_for_container_untyped_root_returns_empty() {
        use crate::container_service;
        use crate::manifest::Manifest;
        use crate::package::Package;
        use srs_core::types::container::Container;
        use std::path::PathBuf;

        let type_id = "00000000-0000-4000-8000-00000000aaaa";
        let instance_id = "11111111-1111-4111-8111-111111111111";
        let container_id = "550e8400-e29b-41d4-a716-446655440000";

        // Composition expects a typed instance, but instance is Tier 0 (Note — no typeId)
        let dv = Composition {
            schema: None,
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            composite_renderers: None,
            id: "dv-test-id".to_string(),
            namespace: "com.test".to_string(),
            name: "test-dv".to_string(),
            version: 1,
            description: "test document view".to_string(),
            container_type: None,
            root_type_refs: Some(vec![ExactTypeRef {
                type_id: type_id.to_string(),
                type_version: 1,
            }]),
            sections: vec![srs_core::types::view::DocumentSection {
                composite_renderers: None,
                section_id: "s1".to_string(),
                title: None,
                description: None,
                order: 0,
                source: srs_core::types::view::SectionSource::ContainerSubset {
                    container_id: Some("c1".to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                render_view_id: None,
                type_dispatch: None,
                title_field_id: None,
                ordering: None,
                required: None,
                empty_behavior: None,
                relations_presentation: None,
            }],
            navigation_links: None,
            export_config: None,
            depth_offset: None,
            theme_ref: None,
            theme_variants: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };

        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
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
            compositions: vec![dv],
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        };

        // Tier-0 Note JSON: no typeId or typeVersion (RFC-038: shape-classified
        // as note.json, which requires sections and denies a "tier" property).
        let note_json = serde_json::json!({
            "instanceId": instance_id,
            "title": "A note",
            "sections": []
        });

        let store = MemoryStore::new(manifest, package).with_data("records/note.json", note_json);

        let container = Container {
            container_id: container_id.to_string(),
            title: "Note Container".to_string(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            anchor_instance_id: Some(instance_id.to_string()),
            member_instance_ids: Some(srs_core::types::container::entries(vec![
                instance_id.to_string()
            ])),
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: std::collections::BTreeMap::new(),
        };
        container_service::create_container(&store, container).unwrap();

        let result = compositions_for_container(&store, container_id).unwrap();
        assert!(
            result.is_empty(),
            "expected empty vec when root instance has no typeId"
        );
    }

    #[test]
    fn compositions_for_container_not_found_returns_error() {
        let store = MemoryStore::default();
        let err = compositions_for_container(&store, "missing-container").unwrap_err();
        assert!(
            matches!(err, crate::error::RepositoryError::ContainerNotFound { .. }),
            "expected ContainerNotFound, got {:?}",
            err
        );
    }

    #[test]
    fn compositions_for_container_type_version_mismatch_returns_empty() {
        use crate::container_service;
        use srs_core::types::container::Container;

        let type_id = "00000000-0000-4000-8000-00000000aaaa";
        let instance_id = "11111111-1111-4111-8111-111111111111";
        let container_id = "550e8400-e29b-41d4-a716-446655440000";

        // Instance has typeVersion=1, Composition requires typeVersion=2
        let store = make_store_with_dv_and_instance(
            type_id,
            2, // DV expects v2
            instance_id,
            "records/inst.json",
        );

        // Overwrite the instance JSON so it has typeVersion=1 instead
        let store = store.with_data(
            "records/inst.json",
            serde_json::json!({
                "instanceId": instance_id,
                "typeId": type_id,
                "typeVersion": 1,  // mismatched
                "typeNamespace": "com.test",
                "typeName": "test-type",
                "fieldValues": {}
            }),
        );

        let container = Container {
            container_id: container_id.to_string(),
            title: "Mismatched Container".to_string(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            anchor_instance_id: Some(instance_id.to_string()),
            member_instance_ids: Some(srs_core::types::container::entries(vec![
                instance_id.to_string()
            ])),
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: std::collections::BTreeMap::new(),
        };
        container_service::create_container(&store, container).unwrap();

        let result = compositions_for_container(&store, container_id).unwrap();
        assert!(
            result.is_empty(),
            "expected empty vec when typeVersion does not match"
        );
    }
}
