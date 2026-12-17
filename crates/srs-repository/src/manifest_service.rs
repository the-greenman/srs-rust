use crate::error::RepositoryError;
use crate::record_store::list_all_records;
use crate::relation_service::{list_relations, ListRelationsFilter};
use crate::store::RepositoryStore;
use crate::view_service::{get_composition_by_id, GetCompositionResult};
use crate::writer::write_manifest;
use serde_json::json;

const EXT_ADDRESSABILITY: &str = "ext:addressability";
const EXT_DISCOVERY: &str = "ext:discovery";
const EXT_LIFECYCLE: &str = "ext:lifecycle";
const EXT_RELATIONS: &str = "ext:relations";
const EXT_REPOSITORY: &str = "ext:repository";
const EXT_TYPE_INHERITANCE: &str = "ext:type-inheritance";
const EXT_VIEWS_L1: &str = "ext:views-l1";
const EXT_VIEWS_L2: &str = "ext:views-l2";

/// Extension IDs actively implemented by this version of the SRS engine.
/// This is the single authoritative list — do not add `ext:` literals elsewhere.
///
/// `ext:federation` removed per srs decision 4f1e12e5 + owner disposition
/// srs-rust#878 (2026-09-01); return is committed — see the spec roadmap's
/// federation entry.
///
/// `ext:views-l1`/`ext:views-l2` added per srs-rust#1273: RFC-036's composite
/// rendering dispatch (`FieldView.compositeRenderer`) and RFC-043's
/// Composition/Container document assembly are both implemented in
/// `render_service.rs` and `view_service.rs` — the constant had never been
/// extended to match. `ext:themes-l1`, `ext:protocol` and `ext:blueprint`
/// need the same per-extension check before they are added; left out here
/// pending that audit.
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    EXT_ADDRESSABILITY,
    EXT_DISCOVERY,
    EXT_LIFECYCLE,
    EXT_RELATIONS,
    EXT_REPOSITORY,
    EXT_TYPE_INHERITANCE,
    EXT_VIEWS_L1,
    EXT_VIEWS_L2,
];

/// Conformance report: declared vs supported vs content-detected extension usage.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredExtensionsReport {
    /// Extension IDs declared in `manifest.extra.declaredExtensions`.
    pub declared: Vec<String>,
    /// Extension IDs this implementation actively handles (from `SUPPORTED_EXTENSIONS`).
    pub supported: Vec<String>,
    /// Declared IDs that are not in the supported set.
    pub declared_but_unsupported: Vec<String>,
    /// Supported IDs detected in repo content but absent from the declared list.
    pub used_but_undeclared: Vec<String>,
}

/// Return a conformance report comparing the manifest's `declaredExtensions` against the
/// implementation's supported set and the repo's actual content usage.
pub fn declared_extensions_conformance(
    store: &dyn RepositoryStore,
) -> Result<DeclaredExtensionsReport, RepositoryError> {
    let declared = list_declared_extensions(store)?;
    let supported: Vec<String> = SUPPORTED_EXTENSIONS.iter().map(|s| s.to_string()).collect();

    let declared_but_unsupported: Vec<String> = declared
        .iter()
        .filter(|id| !supported.contains(id))
        .cloned()
        .collect();

    let used_extensions = detect_used_extensions(store)?;
    let used_but_undeclared: Vec<String> = used_extensions
        .into_iter()
        .filter(|id| !declared.contains(id))
        .collect();

    Ok(DeclaredExtensionsReport {
        declared,
        supported,
        declared_but_unsupported,
        used_but_undeclared,
    })
}

/// Detect which supported extension IDs are actively in use by this repo's content.
///
/// Only extensions with a detectable content signal are checked. `ext:repository` and
/// `ext:discovery` have no absence signal (they are structural/always-available) and are
/// excluded from detection — they will never appear in `used_but_undeclared`.
fn detect_used_extensions(store: &dyn RepositoryStore) -> Result<Vec<String>, RepositoryError> {
    let mut used = Vec::new();

    // ext:lifecycle — any Tier 2 record has lifecycleState set
    match list_all_records(store) {
        Ok(records) if records.iter().any(|r| r.lifecycle_state.is_some()) => {
            used.push(EXT_LIFECYCLE.to_string());
        }
        Ok(_) => {}
        Err(e) => return Err(e),
    }

    // ext:relations — relations collection is non-empty
    match list_relations(store, ListRelationsFilter::default()) {
        Ok(relations) if !relations.is_empty() => {
            used.push(EXT_RELATIONS.to_string());
        }
        Ok(_) => {}
        Err(e) => return Err(e),
    }

    // ext:type-inheritance — any package type declares an extends base type
    // ext:field-groups is retired (RFC-039 [R15]) — no detection.
    match store.load_package() {
        Ok(package) => {
            let mut has_inheritance = false;
            for record_type in &package.record_types {
                if record_type.extends_type_id.is_some() {
                    has_inheritance = true;
                }
            }
            if has_inheritance {
                used.push(EXT_TYPE_INHERITANCE.to_string());
            }
        }
        Err(RepositoryError::Io { .. } | RepositoryError::PackageLoad { .. }) => {}
        Err(e) => return Err(e),
    }

    used.sort();
    Ok(used)
}

/// List declared extension IDs from the manifest
pub fn list_declared_extensions(
    store: &dyn RepositoryStore,
) -> Result<Vec<String>, RepositoryError> {
    let manifest = store.load_manifest()?;

    let extensions = manifest
        .extra
        .get("declaredExtensions")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    Ok(extensions)
}

/// Add an extension ID to the declared extensions list
pub fn add_declared_extension(
    store: &dyn RepositoryStore,
    extension_id: &str,
) -> Result<Vec<String>, RepositoryError> {
    let mut manifest = store.load_manifest()?;

    let mut extensions: Vec<String> = manifest
        .extra
        .get("declaredExtensions")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    if !extensions.contains(&extension_id.to_string()) {
        extensions.push(extension_id.to_string());
        extensions.sort();

        manifest
            .extra
            .insert("declaredExtensions".to_string(), json!(extensions));
        write_manifest(store, &manifest)?;
    }

    Ok(extensions)
}

/// Remove an extension ID from the declared extensions list
pub fn remove_declared_extension(
    store: &dyn RepositoryStore,
    extension_id: &str,
) -> Result<Vec<String>, RepositoryError> {
    let mut manifest = store.load_manifest()?;

    let mut extensions: Vec<String> = manifest
        .extra
        .get("declaredExtensions")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let was_present = extensions.contains(&extension_id.to_string());

    if was_present {
        extensions.retain(|e| e != extension_id);

        if extensions.is_empty() {
            manifest.extra.remove("declaredExtensions");
        } else {
            manifest
                .extra
                .insert("declaredExtensions".to_string(), json!(extensions));
        }
        write_manifest(store, &manifest)?;
    }

    Ok(extensions)
}

/// A reference to a local sub-package declared in the manifest
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PackageRef {
    pub mode: String,
    pub path: String,
}

/// List declared package refs from the manifest
pub fn list_package_refs(store: &dyn RepositoryStore) -> Result<Vec<PackageRef>, RepositoryError> {
    let manifest = store.load_manifest()?;

    let refs = manifest
        .extra
        .get("packageRefs")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    let mode = v.get("mode").and_then(|m| m.as_str())?;
                    let path = v.get("path").and_then(|p| p.as_str())?;
                    Some(PackageRef {
                        mode: mode.to_string(),
                        path: path.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(refs)
}

/// Add a local package ref to the manifest (deduplicates by path)
pub fn add_package_ref(
    store: &dyn RepositoryStore,
    path: &str,
) -> Result<Vec<PackageRef>, RepositoryError> {
    store.validate_package_ref_path(path)?;

    let mut manifest = store.load_manifest()?;

    let mut refs = manifest
        .extra
        .get("packageRefs")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    let mode = v.get("mode").and_then(|m| m.as_str())?;
                    let p = v.get("path").and_then(|p| p.as_str())?;
                    Some(PackageRef {
                        mode: mode.to_string(),
                        path: p.to_string(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    if !refs.iter().any(|r| r.path == path) {
        refs.push(PackageRef {
            mode: "local".to_string(),
            path: path.to_string(),
        });
        refs.sort_by(|a, b| a.path.cmp(&b.path));

        let json_refs: Vec<serde_json::Value> = refs
            .iter()
            .map(|r| json!({"mode": r.mode, "path": r.path}))
            .collect();
        manifest
            .extra
            .insert("packageRefs".to_string(), json!(json_refs));
        write_manifest(store, &manifest)?;
    }

    Ok(refs)
}

/// Remove a package ref from the manifest by path
pub fn remove_package_ref(
    store: &dyn RepositoryStore,
    path: &str,
) -> Result<Vec<PackageRef>, RepositoryError> {
    let mut manifest = store.load_manifest()?;

    let mut refs: Vec<PackageRef> = manifest
        .extra
        .get("packageRefs")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    let mode = v.get("mode").and_then(|m| m.as_str())?;
                    let p = v.get("path").and_then(|p| p.as_str())?;
                    Some(PackageRef {
                        mode: mode.to_string(),
                        path: p.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let was_present = refs.iter().any(|r| r.path == path);

    if was_present {
        refs.retain(|r| r.path != path);

        if refs.is_empty() {
            manifest.extra.remove("packageRefs");
        } else {
            let json_refs: Vec<serde_json::Value> = refs
                .iter()
                .map(|r| json!({"mode": r.mode, "path": r.path}))
                .collect();
            manifest
                .extra
                .insert("packageRefs".to_string(), json!(json_refs));
        }
        write_manifest(store, &manifest)?;
    }

    Ok(refs)
}

/// Input for `set_manifest_root_container`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetManifestRootContainerInput {
    /// An existing container of the container set (RFC-052 [R8]).
    pub container_id: String,
}

/// Result of `set_manifest_root_container`: the root container now named, as it is stored.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetManifestRootContainerResult {
    pub container_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_instance_id: Option<String>,
    pub title: String,
    pub member_instance_ids: Vec<String>,
}

/// Point `manifest.rootContainerId` at an existing container (RFC-052 Change D / [R8]).
///
/// Pointer-only: the manifest is the one file written. No container changes — the promoted
/// container and the previous root keep their own titles, identity records and entries, and
/// the previous root stays an ordinary container, so swapping back restores the first state
/// exactly. An id that names no container is refused with `container-not-found`, writing
/// nothing (owner ruling A1, srs#963). Change a root's title, identity or members with
/// `container update`, never through this.
pub fn set_manifest_root_container(
    store: &dyn RepositoryStore,
    input: SetManifestRootContainerInput,
) -> Result<SetManifestRootContainerResult, RepositoryError> {
    if input.container_id.is_empty() {
        return Err(RepositoryError::InvalidInput {
            message: "container_id must not be empty".to_string(),
        });
    }
    let mut manifest = store.load_manifest()?;
    let container = store.load_container(&input.container_id)?;
    // One write, so the pointer and the container set can never disagree (N4 on
    // srs-rust#1440 needed a rollback only while this also wrote the container).
    if manifest.root_container_id() != Some(input.container_id.as_str()) {
        manifest.set_root_container_id(Some(input.container_id));
        write_manifest(store, &manifest)?;
    }
    Ok(SetManifestRootContainerResult {
        member_instance_ids: container.member_ids(),
        container_id: container.container_id,
        identity_instance_id: container.identity_instance_id,
        title: container.title,
    })
}

/// Result of `unset_manifest_root_container`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsetManifestRootContainerResult {
    pub container_id: String,
    pub identity_instance_id: Option<String>,
}

/// Refused at dataModelRevision 10 (RFC-052 [R1]): a manifest must name its root
/// container, and a manifest naming none is fatal to the load, so removing the pointer
/// would leave a repository no command can open. Nothing is written; point
/// `rootContainerId` at another container with [`set_manifest_root_container`] instead.
pub fn unset_manifest_root_container(
    store: &dyn RepositoryStore,
) -> Result<UnsetManifestRootContainerResult, RepositoryError> {
    let manifest = store.load_manifest()?;
    Err(RepositoryError::ManifestRootContainer {
        code: "manifest-root-container-missing",
        message: format!(
            "refused: a manifest must name its root container (RFC-052 [R1]) and removing \
             `rootContainerId`{} would leave a repository no command can open; nothing was \
             written — use `repo set-root-container` to point it at another container",
            manifest
                .root_container_id()
                .map(|id| format!(" ('{id}')"))
                .unwrap_or_default()
        ),
    })
}

/// A declared presentation entry in `manifest.renderedPresentations` (RFC-015 [N+31]).
///
/// `compositionId` is the only field the schema requires; `format`/`outputPath`/`isDefault`
/// are informational hints per the schema, but `outputPath` is required by this service's
/// `add` input because the entire point of this write path is making a Composition
/// publishable (srs-rust#961) — `scripts/lib/view-exports.mjs` in the spec repo already
/// requires it to be a non-empty string on every entry it reads.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedPresentation {
    pub composition_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
}

fn read_rendered_presentations(manifest: &crate::manifest::Manifest) -> Vec<RenderedPresentation> {
    manifest
        .extra
        .get("renderedPresentations")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    let composition_id = v.get("compositionId").and_then(|c| c.as_str())?;
                    Some(RenderedPresentation {
                        composition_id: composition_id.to_string(),
                        format: v.get("format").and_then(|f| f.as_str()).map(str::to_string),
                        output_path: v
                            .get("outputPath")
                            .and_then(|p| p.as_str())
                            .map(str::to_string),
                        is_default: v.get("isDefault").and_then(|d| d.as_bool()),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn write_rendered_presentations(
    store: &dyn RepositoryStore,
    manifest: &mut crate::manifest::Manifest,
    presentations: &[RenderedPresentation],
) -> Result<(), RepositoryError> {
    if presentations.is_empty() {
        manifest.extra.remove("renderedPresentations");
    } else {
        let json_presentations: Vec<serde_json::Value> = presentations
            .iter()
            .map(|p| {
                let mut obj = serde_json::Map::new();
                obj.insert("compositionId".to_string(), json!(p.composition_id));
                if let Some(format) = &p.format {
                    obj.insert("format".to_string(), json!(format));
                }
                if let Some(output_path) = &p.output_path {
                    obj.insert("outputPath".to_string(), json!(output_path));
                }
                if let Some(is_default) = p.is_default {
                    obj.insert("isDefault".to_string(), json!(is_default));
                }
                serde_json::Value::Object(obj)
            })
            .collect();
        manifest.extra.insert(
            "renderedPresentations".to_string(),
            json!(json_presentations),
        );
    }
    write_manifest(store, manifest)
}

/// List declared presentations from `manifest.renderedPresentations`.
pub fn list_rendered_presentations(
    store: &dyn RepositoryStore,
) -> Result<Vec<RenderedPresentation>, RepositoryError> {
    let manifest = store.load_manifest()?;
    Ok(read_rendered_presentations(&manifest))
}

/// Input for `add_rendered_presentation`
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRenderedPresentationInput {
    pub composition_id: String,
    pub output_path: String,
    pub format: Option<String>,
    pub is_default: Option<bool>,
}

/// Declare a Composition as a rendered presentation (RFC-015 [N+31]).
///
/// Validates that `compositionId` resolves to a Composition in the active package(s)
/// (the same resolution `view_service::get_composition_by_id` uses, including its
/// across-package-conflict error) and that `outputPath` is not already claimed by a
/// *different* composition's declared presentation. Idempotent when the exact
/// `compositionId` is already declared — mirrors `add_package_ref`/`add_declared_extension`.
pub fn add_rendered_presentation(
    store: &dyn RepositoryStore,
    input: AddRenderedPresentationInput,
) -> Result<Vec<RenderedPresentation>, RepositoryError> {
    if input.composition_id.is_empty() {
        return Err(RepositoryError::InvalidInput {
            message: "composition_id must not be empty".to_string(),
        });
    }
    if input.output_path.is_empty() {
        return Err(RepositoryError::InvalidInput {
            message: "output_path must not be empty".to_string(),
        });
    }

    match get_composition_by_id(store, &input.composition_id)? {
        GetCompositionResult::Found(_) => {}
        GetCompositionResult::NotFound => {
            return Err(RepositoryError::CompositionNotFoundById {
                composition_id: input.composition_id,
            });
        }
    }

    let mut manifest = store.load_manifest()?;
    let mut presentations = read_rendered_presentations(&manifest);

    if presentations
        .iter()
        .any(|p| p.composition_id == input.composition_id)
    {
        return Ok(presentations);
    }

    if let Some(conflict) = presentations
        .iter()
        .find(|p| p.output_path.as_deref() == Some(input.output_path.as_str()))
    {
        return Err(RepositoryError::InvalidInput {
            message: format!(
                "output path '{}' is already claimed by declared presentation '{}'",
                input.output_path, conflict.composition_id
            ),
        });
    }

    presentations.push(RenderedPresentation {
        composition_id: input.composition_id,
        format: input.format,
        output_path: Some(input.output_path),
        is_default: input.is_default,
    });

    write_rendered_presentations(store, &mut manifest, &presentations)?;

    Ok(presentations)
}

/// Remove a declared presentation from `manifest.renderedPresentations` by `compositionId`.
/// No-op (returns the unchanged list) when no entry declares that composition.
pub fn remove_rendered_presentation(
    store: &dyn RepositoryStore,
    composition_id: &str,
) -> Result<Vec<RenderedPresentation>, RepositoryError> {
    let mut manifest = store.load_manifest()?;
    let mut presentations = read_rendered_presentations(&manifest);

    let was_present = presentations
        .iter()
        .any(|p| p.composition_id == composition_id);

    if was_present {
        presentations.retain(|p| p.composition_id != composition_id);
        write_rendered_presentations(store, &mut manifest, &presentations)?;
    }

    Ok(presentations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::memory::MemoryStore;
    use serde_json::json;
    use srs_core::types::container::Container;
    use tempfile::TempDir;

    fn make_store() -> MemoryStore {
        MemoryStore::default()
    }

    fn make_store_with_extensions() -> MemoryStore {
        let store = MemoryStore::default();
        let mut manifest = store.load_manifest().unwrap();
        manifest.extra.insert(
            "declaredExtensions".to_string(),
            json!(["ext:repository", "ext:relations"]),
        );
        store.save_manifest(&manifest).unwrap();
        store
    }

    #[test]
    fn list_declared_extensions_empty_when_none() {
        let store = make_store();
        let extensions = list_declared_extensions(&store).unwrap();
        assert!(extensions.is_empty());
    }

    #[test]
    fn list_declared_extensions_returns_extensions() {
        let store = make_store_with_extensions();
        let extensions = list_declared_extensions(&store).unwrap();
        assert_eq!(extensions.len(), 2);
        assert!(extensions.contains(&"ext:repository".to_string()));
        assert!(extensions.contains(&"ext:relations".to_string()));
    }

    #[test]
    fn add_declared_extension_adds_new() {
        let store = make_store();
        let extensions = add_declared_extension(&store, "ext:new").unwrap();
        assert_eq!(extensions.len(), 1);
        assert!(extensions.contains(&"ext:new".to_string()));

        let manifest = store.load_manifest().unwrap();
        let declared = manifest.extra["declaredExtensions"].as_array().unwrap();
        assert_eq!(declared.len(), 1);
        assert_eq!(declared[0], "ext:new");
    }

    #[test]
    fn add_declared_extension_dedupes() {
        let store = make_store_with_extensions();
        let extensions = add_declared_extension(&store, "ext:repository").unwrap();
        assert_eq!(extensions.len(), 2);
    }

    #[test]
    fn remove_declared_extension_removes_existing() {
        let store = make_store_with_extensions();
        let extensions = remove_declared_extension(&store, "ext:repository").unwrap();
        assert_eq!(extensions.len(), 1);
        assert!(!extensions.contains(&"ext:repository".to_string()));
        assert!(extensions.contains(&"ext:relations".to_string()));
    }

    #[test]
    fn remove_declared_extension_noop_when_not_present() {
        let store = make_store_with_extensions();
        let extensions = remove_declared_extension(&store, "ext:nonexistent").unwrap();
        assert_eq!(extensions.len(), 2);
    }

    #[test]
    fn remove_last_extension_removes_field() {
        let store = MemoryStore::default();
        let mut manifest = store.load_manifest().unwrap();
        manifest
            .extra
            .insert("declaredExtensions".to_string(), json!(["ext:single"]));
        store.save_manifest(&manifest).unwrap();

        let extensions = remove_declared_extension(&store, "ext:single").unwrap();
        assert!(extensions.is_empty());

        let manifest = store.load_manifest().unwrap();
        assert!(!manifest.extra.contains_key("declaredExtensions"));
    }

    fn create_package_dir(temp: &TempDir, rel_path: &str) {
        let pkg_dir = temp.path().join(rel_path);
        std::fs::create_dir_all(&pkg_dir).unwrap();
        let pkg_json = json!({
            "id": "31e62964-d37a-589f-aeee-af3a66522368",
            "namespace": "com.test",
            "name": "test-package",
            "version": "1.0.0",
            "fields": [],
            "types": []
        });
        std::fs::write(
            pkg_dir.join("package.json"),
            serde_json::to_string_pretty(&pkg_json).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn add_package_ref_rejects_missing_path() {
        let temp = TempDir::new().unwrap();
        let store = crate::FileStore::new(temp.path());
        // Write minimal manifest so load_manifest succeeds after validation
        std::fs::write(
            temp.path().join("manifest.json"),
            r#"{"srsVersion":"2.0-draft","repositoryId":"test","dataModelRevision":2}"#,
        )
        .unwrap();
        crate::validation::fixture_ladder::ladder(temp.path());

        let result = add_package_ref(&store, "package/nonexistent");
        assert!(
            matches!(result, Err(RepositoryError::PackageRefMissing { .. })),
            "expected PackageRefMissing, got {result:?}"
        );
    }

    #[test]
    fn add_package_ref_rejects_traversal_outside_repo() {
        let temp = TempDir::new().unwrap();
        let store = crate::FileStore::new(temp.path());
        std::fs::write(
            temp.path().join("manifest.json"),
            r#"{"srsVersion":"2.0-draft","repositoryId":"test","dataModelRevision":2}"#,
        )
        .unwrap();
        crate::validation::fixture_ladder::ladder(temp.path());

        let outside = TempDir::new().unwrap();
        create_package_dir(&outside, ".");
        let traversal = format!("../../../{}", outside.path().display());

        let result = add_package_ref(&store, &traversal);
        assert!(
            matches!(
                result,
                Err(RepositoryError::PackageRefOutsideRepo { .. })
                    | Err(RepositoryError::PackageRefMissing { .. })
            ),
            "expected scope or missing error, got {result:?}"
        );
    }

    #[test]
    fn add_package_ref_succeeds_for_valid_local_package() {
        let temp = TempDir::new().unwrap();
        let store = crate::FileStore::new(temp.path());
        std::fs::write(
            temp.path().join("manifest.json"),
            r#"{"srsVersion":"2.0-draft","repositoryId":"test","dataModelRevision":2}"#,
        )
        .unwrap();
        create_package_dir(&temp, "package/sub");
        crate::validation::fixture_ladder::ladder(temp.path());

        let refs = add_package_ref(&store, "package/sub").unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].path, "package/sub");
        assert_eq!(refs[0].mode, "local");
    }

    #[test]
    fn add_package_ref_dedupes() {
        let temp = TempDir::new().unwrap();
        let store = crate::FileStore::new(temp.path());
        std::fs::write(
            temp.path().join("manifest.json"),
            r#"{"srsVersion":"2.0-draft","repositoryId":"test","dataModelRevision":2}"#,
        )
        .unwrap();
        create_package_dir(&temp, "package/sub");
        crate::validation::fixture_ladder::ladder(temp.path());

        add_package_ref(&store, "package/sub").unwrap();
        let refs = add_package_ref(&store, "package/sub").unwrap();
        assert_eq!(refs.len(), 1);
    }

    #[test]
    fn list_package_refs_empty_when_none() {
        let store = make_store();
        let refs = list_package_refs(&store).unwrap();
        assert!(refs.is_empty());
    }

    #[test]
    fn remove_package_ref_removes_existing() {
        let temp = TempDir::new().unwrap();
        let store = crate::FileStore::new(temp.path());
        std::fs::write(
            temp.path().join("manifest.json"),
            r#"{"srsVersion":"2.0-draft","repositoryId":"test","dataModelRevision":2}"#,
        )
        .unwrap();
        create_package_dir(&temp, "package/sub");
        crate::validation::fixture_ladder::ladder(temp.path());

        add_package_ref(&store, "package/sub").unwrap();
        let refs = remove_package_ref(&store, "package/sub").unwrap();
        assert!(refs.is_empty());
    }

    #[test]
    fn remove_package_ref_noop_when_not_present() {
        let store = make_store();
        let refs = remove_package_ref(&store, "package/nonexistent").unwrap();
        assert!(refs.is_empty());
    }

    #[test]
    fn declared_extensions_enable_disable_updates_manifest() {
        let store = make_store();

        let ext1 = add_declared_extension(&store, "ext:repository").unwrap();
        assert_eq!(ext1.len(), 1);

        let ext2 = add_declared_extension(&store, "ext:relations").unwrap();
        assert_eq!(ext2.len(), 2);

        let manifest = store.load_manifest().unwrap();
        let declared = manifest.extra["declaredExtensions"].as_array().unwrap();
        assert_eq!(declared.len(), 2);

        let ext3 = remove_declared_extension(&store, "ext:repository").unwrap();
        assert_eq!(ext3.len(), 1);

        let ext4 = remove_declared_extension(&store, "ext:relations").unwrap();
        assert!(ext4.is_empty());

        let manifest = store.load_manifest().unwrap();
        assert!(!manifest.extra.contains_key("declaredExtensions"));
    }

    const ROOT_A: &str = "550e8400-e29b-41d4-a716-446655440000";
    const ROOT_B: &str = "550e8400-e29b-41d4-a716-4466554400bb";
    const A1: &str = "aaaaaaaa-0000-4000-8000-0000000000a1";
    const A2: &str = "aaaaaaaa-0000-4000-8000-0000000000a2";
    const B1: &str = "aaaaaaaa-0000-4000-8000-0000000000b1";
    const B2: &str = "aaaaaaaa-0000-4000-8000-0000000000b2";

    fn container(id: &str, title: &str, identity: &str, members: &[&str]) -> Container {
        Container {
            container_id: id.to_string(),
            title: title.to_string(),
            identity_instance_id: Some(identity.to_string()),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            anchor_instance_id: None,
            member_instance_ids: Some(srs_core::types::container::entries(
                members
                    .iter()
                    .map(|m| m.to_string())
                    .collect::<Vec<String>>(),
            )),
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    /// Root A (identity A1, members A1 A2) and an ordinary container B (identity B1, B1 B2).
    fn store_with_two_containers() -> MemoryStore {
        let store = MemoryStore::default();
        for id in [A1, A2, B1, B2] {
            store
                .save_note(&srs_core::types::note::Note {
                    created_by: None,
                    instance_id: id.to_string(),
                    title: Some("seed".to_string()),
                    tags: None,
                    sections: vec![],
                    graduated_at: None,
                    source_refs: None,
                    created_at: None,
                    updated_at: None,
                    meta: None,
                    extra: Default::default(),
                })
                .unwrap();
        }
        let mut manifest = store.load_manifest().unwrap();
        let a = container(ROOT_A, "Root A", A1, &[A1, A2]);
        crate::container_service::set_root_container(&store, &mut manifest, &a).unwrap();
        store.save_manifest(&manifest).unwrap();
        store
            .save_container(&container(ROOT_B, "Container B", B1, &[B1, B2]))
            .unwrap();
        store
    }

    fn snapshot(store: &MemoryStore) -> (serde_json::Value, serde_json::Value) {
        let get = |id| serde_json::to_value(store.load_container(id).unwrap()).unwrap();
        (get(ROOT_A), get(ROOT_B))
    }

    #[test]
    fn set_root_container_is_pointer_only_and_a_swap_back_restores_everything() {
        // RFC-052 [R8], owner ruling 2 on srs#953.
        let store = store_with_two_containers();
        let before = snapshot(&store);

        let result = set_manifest_root_container(
            &store,
            SetManifestRootContainerInput {
                container_id: ROOT_B.to_string(),
            },
        )
        .unwrap();
        // The promoted container is reported as it is stored: nothing copied into it.
        assert_eq!(result.title, "Container B");
        assert_eq!(result.identity_instance_id.as_deref(), Some(B1));
        assert_eq!(result.member_instance_ids, vec![B1, B2]);
        assert_eq!(
            store.load_manifest().unwrap().root_container_id(),
            Some(ROOT_B)
        );
        assert_eq!(snapshot(&store), before, "a swap changed a container");

        set_manifest_root_container(
            &store,
            SetManifestRootContainerInput {
                container_id: ROOT_A.to_string(),
            },
        )
        .unwrap();
        assert_eq!(
            store.load_manifest().unwrap().root_container_id(),
            Some(ROOT_A)
        );
        assert_eq!(
            snapshot(&store),
            before,
            "swapping back changed a container"
        );
    }

    #[test]
    fn set_root_container_refuses_an_unknown_id_with_container_not_found() {
        // Owner ruling A1 (srs#963): no rename path; nothing is written.
        let store = store_with_two_containers();
        let before = snapshot(&store);
        let err = set_manifest_root_container(
            &store,
            SetManifestRootContainerInput {
                container_id: "99999999-0000-4000-8000-000000000099".to_string(),
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), "container-not-found", "{err}");
        assert_eq!(
            store.load_manifest().unwrap().root_container_id(),
            Some(ROOT_A)
        );
        assert_eq!(snapshot(&store), before);
    }

    #[test]
    fn set_root_container_empty_id_returns_error() {
        let store = store_with_two_containers();
        let err = set_manifest_root_container(
            &store,
            SetManifestRootContainerInput {
                container_id: String::new(),
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, RepositoryError::InvalidInput { .. }),
            "{err:?}"
        );
    }

    // ── unset_manifest_root_container (owner ruling srs-rust#742) ──────────────

    #[test]
    fn unset_manifest_root_container_is_refused_and_writes_nothing() {
        // RFC-052 [R1]/[R8]: a manifest must name its root container, so the pointer cannot
        // be removed; the refusal leaves the root exactly as it was.
        let store = store_with_two_containers();
        let before = snapshot(&store);
        let err = unset_manifest_root_container(&store).unwrap_err();
        assert_eq!(err.code(), "manifest-root-container-missing", "{err}");
        assert_eq!(
            store.load_manifest().unwrap().root_container_id(),
            Some(ROOT_A)
        );
        assert_eq!(snapshot(&store), before);
    }

    // ── Conformance tests ─────────────────────────────────────────────────────

    #[test]
    fn conformance_empty_repo_reports_nothing_used_or_declared() {
        let store = MemoryStore::default();
        let report = declared_extensions_conformance(&store).unwrap();
        assert!(report.declared.is_empty());
        assert_eq!(report.supported.len(), SUPPORTED_EXTENSIONS.len());
        assert!(report.declared_but_unsupported.is_empty());
        assert!(report.used_but_undeclared.is_empty());
    }

    #[test]
    fn stray_revisions_sidecar_is_not_reported_as_an_extension() {
        // rfc-decision-2a1e1590 / srs-rust#866: `.revisions.json` is no longer a
        // sidecar, so it must never surface `ext:addressability`.
        let store = MemoryStore::default();
        store
            .save_text_file("records/tier-2/x.revisions.json", "{}")
            .unwrap();
        // The catalog refuses the stray file; it is never an extension signal.
        match detect_used_extensions(&store) {
            Err(RepositoryError::CatalogLoad { .. }) => {}
            Ok(used) => assert!(!used.iter().any(|e| e == "ext:addressability")),
            Err(e) => panic!("unexpected error: {e:?}"),
        }
    }

    #[test]
    fn conformance_declared_but_unsupported_extension_is_flagged() {
        let store = MemoryStore::default();
        let mut manifest = store.load_manifest().unwrap();
        manifest
            .extra
            .insert("declaredExtensions".to_string(), json!(["ext:nonexistent"]));
        store.save_manifest(&manifest).unwrap();

        let report = declared_extensions_conformance(&store).unwrap();
        assert_eq!(report.declared, vec!["ext:nonexistent"]);
        assert_eq!(report.declared_but_unsupported, vec!["ext:nonexistent"]);
        assert!(report.used_but_undeclared.is_empty());
    }

    #[test]
    fn conformance_supported_declared_extension_not_flagged() {
        let store = MemoryStore::default();
        let mut manifest = store.load_manifest().unwrap();
        manifest
            .extra
            .insert("declaredExtensions".to_string(), json!(["ext:lifecycle"]));
        store.save_manifest(&manifest).unwrap();

        let report = declared_extensions_conformance(&store).unwrap();
        assert!(
            report.declared_but_unsupported.is_empty(),
            "ext:lifecycle is supported; should not appear in declared_but_unsupported"
        );
    }

    #[test]
    fn conformance_views_extensions_are_supported_not_flagged() {
        // Regression for srs-rust#1273: ext:views-l1/ext:views-l2 are implemented
        // (composite rendering dispatch + Composition/Container document assembly)
        // but SUPPORTED_EXTENSIONS had never been extended to include them.
        let store = MemoryStore::default();
        let mut manifest = store.load_manifest().unwrap();
        manifest.extra.insert(
            "declaredExtensions".to_string(),
            json!(["ext:views-l1", "ext:views-l2"]),
        );
        store.save_manifest(&manifest).unwrap();

        let report = declared_extensions_conformance(&store).unwrap();
        assert!(
            report.supported.contains(&"ext:views-l1".to_string()),
            "ext:views-l1 must be in supported"
        );
        assert!(
            report.supported.contains(&"ext:views-l2".to_string()),
            "ext:views-l2 must be in supported"
        );
        assert!(
            report.declared_but_unsupported.is_empty(),
            "ext:views-l1/ext:views-l2 are implemented; must not be declaredButUnsupported, got {:?}",
            report.declared_but_unsupported
        );
    }

    #[test]
    fn conformance_lifecycle_state_detected_as_used() {
        use crate::manifest::Manifest;
        use crate::store::memory::MemoryStore;
        use std::path::PathBuf;

        let record_path = "records/abc123.json";
        let record_json = json!({
            "instanceId": "9dea2ae8-6c9e-59a1-8c93-96bbfcbeacbf",
            "typeId": "test-type-id",
            "typeVersion": 1,
            "typeNamespace": "com.test",
            "typeName": "note",
            "fieldValues": {},
            "lifecycleState": "active"
        });
        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: PathBuf::from("/memory"),
        };
        let store = MemoryStore::new(
            manifest,
            crate::package::Package {
                id: "31e62964-d37a-589f-aeee-af3a66522368".to_string(),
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
            },
        )
        .with_data(record_path, record_json);

        let report = declared_extensions_conformance(&store).unwrap();
        assert!(
            report
                .used_but_undeclared
                .contains(&"ext:lifecycle".to_string()),
            "ext:lifecycle should be detected as used: {:?}",
            report.used_but_undeclared
        );
    }

    #[test]
    fn conformance_declared_lifecycle_not_in_undeclared() {
        use crate::manifest::Manifest;
        use crate::store::memory::MemoryStore;
        use std::path::PathBuf;

        let record_path = "records/abc123.json";
        let record_json = json!({
            "instanceId": "9dea2ae8-6c9e-59a1-8c93-96bbfcbeacbf",
            "typeId": "test-type-id",
            "typeVersion": 1,
            "typeNamespace": "com.test",
            "typeName": "note",
            "fieldValues": {},
            "lifecycleState": "active"
        });
        let mut extra = std::collections::BTreeMap::new();
        extra.insert("declaredExtensions".to_string(), json!(["ext:lifecycle"]));
        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra,
            source_documents_path: None,
            root: PathBuf::from("/memory"),
        };
        let store = MemoryStore::new(
            manifest,
            crate::package::Package {
                id: "31e62964-d37a-589f-aeee-af3a66522368".to_string(),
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
            },
        )
        .with_data(record_path, record_json);

        let report = declared_extensions_conformance(&store).unwrap();
        assert!(
            !report
                .used_but_undeclared
                .contains(&"ext:lifecycle".to_string()),
            "ext:lifecycle is declared; must not appear in used_but_undeclared"
        );
    }

    #[test]
    fn conformance_lifecycle_used_roundtrip_filestore() {
        // Cross-store roundtrip: write a record with lifecycleState to FileStore,
        // assert that conformance detects ext:lifecycle as used-but-undeclared.
        let temp = TempDir::new().unwrap();
        let repo = temp.path();

        // Minimal manifest with one Tier 2 record entry
        let manifest_json = json!({
            "srsVersion": "2.0-draft",
            "dataModelRevision": 2,
            "repositoryId": "test-repo"
        });
        std::fs::write(
            repo.join("manifest.json"),
            serde_json::to_string_pretty(&manifest_json).unwrap(),
        )
        .unwrap();

        // Record with lifecycleState — implies ext:lifecycle is in use
        std::fs::create_dir_all(repo.join("records")).unwrap();
        let record_json = json!({
            "instanceId": "ab631bd0-1e63-5ee4-b496-0bd358c6fc2b",
            "typeId": "test-type-id",
            "typeVersion": 1,
            "typeNamespace": "com.test",
            "typeName": "note",
            "fieldValues": {},
            "lifecycleState": "active"
        });
        std::fs::write(
            repo.join("records/rec001.json"),
            serde_json::to_string_pretty(&record_json).unwrap(),
        )
        .unwrap();

        crate::validation::fixture_ladder::ladder(repo);
        let store = crate::FileStore::new(repo);
        let report = declared_extensions_conformance(&store).unwrap();

        assert!(
            report
                .used_but_undeclared
                .contains(&"ext:lifecycle".to_string()),
            "FileStore: ext:lifecycle should be detected via record lifecycleState: {:?}",
            report.used_but_undeclared
        );
        assert!(
            report.declared.is_empty(),
            "no extensions declared in manifest"
        );
    }

    // ── renderedPresentations (srs-rust#961) ─────────────────────────────────
    //
    // FileStore is used throughout rather than MemoryStore: `get_composition_by_id`
    // (via `view_service::create_composition`/`load_package`) requires a resolvable
    // Composition, and MemoryStore's `load_package` only supplements write-then-read
    // for protocols (store.rs), not compositions — a pre-existing test-double gap
    // orthogonal to this unit, not something to special-case around here.

    fn setup_presentation_repo() -> (TempDir, crate::FileStore) {
        let temp = TempDir::new().unwrap();
        std::fs::write(
            temp.path().join("manifest.json"),
            r#"{"srsVersion":"2.0-draft","repositoryId":"test-repo","dataModelRevision":2}"#,
        )
        .unwrap();
        create_package_dir(&temp, "package");
        crate::validation::fixture_ladder::ladder(temp.path());
        let store = crate::FileStore::new(temp.path());
        (temp, store)
    }

    fn make_composition(store: &crate::FileStore, name: &str) -> String {
        use srs_core::types::view::{Composition, DocumentSection, SectionSource};

        let composition = Composition {
            schema: Some("https://srs.semanticops.com/schema/2.0/composition.json".to_string()),
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            composite_renderers: None,
            id: String::new(),
            namespace: "com.test".to_string(),
            name: name.to_string(),
            version: 1,
            description: "test composition".to_string(),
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
        };
        crate::view_service::create_composition(store, composition, None)
            .unwrap()
            .composition
            .id
    }

    #[test]
    fn list_rendered_presentations_empty_when_none() {
        let store = make_store();
        assert!(list_rendered_presentations(&store).unwrap().is_empty());
    }

    #[test]
    fn add_rendered_presentation_rejects_unresolvable_composition() {
        let (_temp, store) = setup_presentation_repo();
        let result = add_rendered_presentation(
            &store,
            AddRenderedPresentationInput {
                composition_id: "not-a-real-composition".to_string(),
                output_path: "../docs/out.md".to_string(),
                format: Some("markdown".to_string()),
                is_default: None,
            },
        );
        assert!(
            matches!(result, Err(RepositoryError::CompositionNotFoundById { .. })),
            "expected CompositionNotFoundById, got {result:?}"
        );
    }

    #[test]
    fn add_rendered_presentation_rejects_empty_output_path() {
        let (_temp, store) = setup_presentation_repo();
        let composition_id = make_composition(&store, "doc-a");
        let result = add_rendered_presentation(
            &store,
            AddRenderedPresentationInput {
                composition_id,
                output_path: String::new(),
                format: None,
                is_default: None,
            },
        );
        assert!(matches!(result, Err(RepositoryError::InvalidInput { .. })));
    }

    #[test]
    fn add_rendered_presentation_writes_and_lists() {
        let (_temp, store) = setup_presentation_repo();
        let composition_id = make_composition(&store, "doc-a");

        let presentations = add_rendered_presentation(
            &store,
            AddRenderedPresentationInput {
                composition_id: composition_id.clone(),
                output_path: "../docs/spec/doc-a.md".to_string(),
                format: Some("markdown".to_string()),
                is_default: Some(true),
            },
        )
        .unwrap();

        assert_eq!(presentations.len(), 1);
        assert_eq!(presentations[0].composition_id, composition_id);
        assert_eq!(
            presentations[0].output_path.as_deref(),
            Some("../docs/spec/doc-a.md")
        );
        assert_eq!(presentations[0].format.as_deref(), Some("markdown"));
        assert_eq!(presentations[0].is_default, Some(true));

        let listed = list_rendered_presentations(&store).unwrap();
        assert_eq!(listed, presentations);

        let manifest = store.load_manifest().unwrap();
        let raw = manifest.extra["renderedPresentations"].as_array().unwrap();
        assert_eq!(raw.len(), 1);
        assert_eq!(
            raw[0]["compositionId"].as_str(),
            Some(composition_id.as_str())
        );
        assert_eq!(raw[0]["outputPath"].as_str(), Some("../docs/spec/doc-a.md"));
    }

    #[test]
    fn add_rendered_presentation_is_idempotent_for_same_composition() {
        let (_temp, store) = setup_presentation_repo();
        let composition_id = make_composition(&store, "doc-a");
        let input = || AddRenderedPresentationInput {
            composition_id: composition_id.clone(),
            output_path: "../docs/spec/doc-a.md".to_string(),
            format: Some("markdown".to_string()),
            is_default: None,
        };

        add_rendered_presentation(&store, input()).unwrap();
        let second = add_rendered_presentation(&store, input()).unwrap();
        assert_eq!(second.len(), 1, "re-adding the same composition is a no-op");
    }

    #[test]
    fn add_rendered_presentation_rejects_output_path_claimed_by_another_composition() {
        let (_temp, store) = setup_presentation_repo();
        let composition_a = make_composition(&store, "doc-a");
        let composition_b = make_composition(&store, "doc-b");

        add_rendered_presentation(
            &store,
            AddRenderedPresentationInput {
                composition_id: composition_a,
                output_path: "../docs/spec/shared.md".to_string(),
                format: None,
                is_default: None,
            },
        )
        .unwrap();

        let result = add_rendered_presentation(
            &store,
            AddRenderedPresentationInput {
                composition_id: composition_b,
                output_path: "../docs/spec/shared.md".to_string(),
                format: None,
                is_default: None,
            },
        );
        assert!(
            matches!(result, Err(RepositoryError::InvalidInput { .. })),
            "expected the claimed output path to be rejected, got {result:?}"
        );
    }

    #[test]
    fn remove_rendered_presentation_removes_existing() {
        let (_temp, store) = setup_presentation_repo();
        let composition_id = make_composition(&store, "doc-a");
        add_rendered_presentation(
            &store,
            AddRenderedPresentationInput {
                composition_id: composition_id.clone(),
                output_path: "../docs/spec/doc-a.md".to_string(),
                format: None,
                is_default: None,
            },
        )
        .unwrap();

        let remaining = remove_rendered_presentation(&store, &composition_id).unwrap();
        assert!(remaining.is_empty());

        let manifest = store.load_manifest().unwrap();
        assert!(!manifest.extra.contains_key("renderedPresentations"));
    }

    #[test]
    fn remove_rendered_presentation_noop_when_not_present() {
        let store = make_store();
        let remaining = remove_rendered_presentation(&store, "not-declared").unwrap();
        assert!(remaining.is_empty());
    }

    #[test]
    fn rendered_presentations_roundtrip_through_json() {
        let (_temp, store) = setup_presentation_repo();
        let composition_id = make_composition(&store, "doc-a");
        add_rendered_presentation(
            &store,
            AddRenderedPresentationInput {
                composition_id: composition_id.clone(),
                output_path: "../docs/spec/doc-a.md".to_string(),
                format: Some("markdown".to_string()),
                is_default: Some(true),
            },
        )
        .unwrap();

        let manifest = store.load_manifest().unwrap();
        let json = serde_json::to_string(&manifest).unwrap();
        let reparsed: crate::manifest::Manifest = serde_json::from_str(&json).unwrap();
        let reparsed_presentations = read_rendered_presentations(&reparsed);

        assert_eq!(reparsed_presentations.len(), 1);
        assert_eq!(reparsed_presentations[0].composition_id, composition_id);
        assert_eq!(
            reparsed_presentations[0].output_path.as_deref(),
            Some("../docs/spec/doc-a.md")
        );
        assert_eq!(reparsed_presentations[0].is_default, Some(true));
    }
}
