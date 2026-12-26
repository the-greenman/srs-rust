//! # Package Install Service (#506)
//!
//! One-shot install of an external package directory (e.g. the canonical
//! `com.mudemocracy.governance` package) into an *existing* repository.
//!
//! Unlike `package_service::import_package_local` — which only registers a
//! boundary whose files already live inside the repository — `install_package`
//! copies every definition from an external source directory into a sub-package
//! boundary (default `packages/<name>`), registers the boundary (RFC-014), and
//! reports what was installed, skipped, or in conflict.
//!
//! ## Layering
//!
//! Reading the external source directory is **input acquisition**, not target-repo
//! storage: it happens in [`load_package_source_dir`] with direct `std::fs` reads,
//! exactly parallel to the repo-loading machinery in `store.rs`
//! (`load_package_from_dir`). All *target-repository* I/O goes through the
//! [`RepositoryStore`] trait, so [`install_package_bundle`] works against
//! `FileStore` (disk or tree session) and `MemoryStore` alike.
//!
//! ## Conflict semantics
//!
//! - **Skip** identical-UUID definitions already present anywhere in the repo
//!   (embedded core, primary package, or any sub-package boundary). Counted as
//!   `skipped_identical`. This makes re-running the install idempotent.
//! - **Flag** same-key/different-UUID collisions (e.g. the source ships a
//!   `precedes` relation type but the target already defines `precedes` under a
//!   different UUID). These are *not* installed — they are listed in
//!   `conflicts` and the install still succeeds, unless `strict` is set, in
//!   which case the install fails before writing anything.
//!
//! "Same key" follows how each definition kind's identity works in this codebase:
//! `namespace/name@version` for fields, types, views, document views, themes,
//! blueprints, lifecycles, vocabularies, and protocols; and the `key` string for
//! relation types (the loader hard-errors on same-key/different-content relation
//! types, so duplicating those would break `load_package`).

use serde::de::Error as SerdeDeError;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use srs_core::extensions::import_tracking::{
    ConflictState, DefinitionType, ImportMode, ImportRecord, ImportSummary,
};

use crate::error::RepositoryError;
use crate::package_service::{create_package, CreatePackageInput};
use crate::package_types::{
    validate_package_selector, DefinitionKind, PackageBoundary, PackageSelector,
};
use crate::store::{definition_kind_key, RepositoryStore};

/// Definition kinds handled by install, in install order (dependencies first).
pub(crate) const INSTALL_ORDER: [DefinitionKind; 10] = [
    DefinitionKind::Field,
    DefinitionKind::Type,
    DefinitionKind::RelationType,
    DefinitionKind::Lifecycle,
    DefinitionKind::Vocabulary,
    DefinitionKind::View,
    DefinitionKind::Composition,
    DefinitionKind::Theme,
    DefinitionKind::Blueprint,
    DefinitionKind::Protocol,
];

/// Human-readable singular label for a definition kind (used in reports).
pub(crate) fn kind_label(kind: DefinitionKind) -> &'static str {
    match kind {
        DefinitionKind::Field => "field",
        DefinitionKind::Type => "type",
        DefinitionKind::View => "view",
        DefinitionKind::Composition => "composition",
        DefinitionKind::RelationType => "relationType",
        DefinitionKind::Blueprint => "blueprint",
        DefinitionKind::Protocol => "protocol",
        DefinitionKind::Vocabulary => "vocabulary",
        DefinitionKind::Lifecycle => "lifecycle",
        DefinitionKind::Theme => "theme",
    }
}

// ---------------------------------------------------------------------------
// Source bundle
// ---------------------------------------------------------------------------

/// One definition read from an external package source.
#[derive(Debug, Clone)]
pub struct PackageSourceDefinition {
    pub kind: DefinitionKind,
    /// Path relative to the package directory, exactly as listed in the source
    /// `package.json` (e.g. `"fields/title-d7e82557.json"`). Preserved verbatim
    /// in the target boundary.
    pub rel_path: String,
    /// Raw definition JSON, copied verbatim into the target repository.
    pub value: serde_json::Value,
}

/// An external package loaded into memory: metadata plus all definitions.
#[derive(Debug, Clone)]
pub struct PackageSourceBundle {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
    /// The source manifest's raw `packageDependencies` (RFC-044), copied
    /// verbatim onto a newly created boundary so the installed package's
    /// requirements stay checkable. `None` = absent.
    pub package_dependencies: Option<Vec<serde_json::Value>>,
    pub definitions: Vec<PackageSourceDefinition>,
    /// The bundle's valid `readme` (RFC-045), kept unchanged ([R5]). Writing it
    /// out on install is srs-rust#1164 slice 2.
    pub readme: Option<crate::bundled_readme::BundledReadme>,
}

/// Read an external package directory (containing `package.json` plus the
/// definition subdirectories it indexes) into a [`PackageSourceBundle`].
///
/// This is the input-acquisition layer: it reads the *source* from the local
/// filesystem, mirroring `load_package_from_dir` in `store.rs`. It never touches
/// the target repository.
///
/// Every definition is validated with the same strictness the repository loader
/// applies (typed parse + core validation for views/compositions/themes/
/// relation types), so a successful install can never leave the target repo in a
/// state where `load_package()` fails.
pub fn load_package_source_dir(source_dir: &Path) -> Result<PackageSourceBundle, RepositoryError> {
    let pkg_json_path = source_dir.join("package.json");
    if !pkg_json_path.is_file() {
        return Err(RepositoryError::PackageRefMissing {
            path: source_dir.display().to_string(),
        });
    }
    let pkg_json = read_json_file(&pkg_json_path)?;

    let meta_str = |key: &str| -> Result<String, RepositoryError> {
        pkg_json[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| RepositoryError::InvalidRepositoryInitialization {
                message: format!(
                    "source package.json at {} is missing required '{key}'",
                    pkg_json_path.display()
                ),
            })
    };

    let mut bundle = PackageSourceBundle {
        id: meta_str("id")?,
        namespace: meta_str("namespace")?,
        name: meta_str("name")?,
        version: meta_str("version")?,
        package_dependencies: pkg_json["packageDependencies"].as_array().cloned(),
        definitions: Vec::new(),
        readme: None,
    };

    for kind in INSTALL_ORDER {
        let Some(entries) = pkg_json[definition_kind_key(kind)].as_array() else {
            continue;
        };
        for entry in entries {
            let Some(rel_path) = entry.as_str() else {
                continue;
            };
            validate_source_rel_path(rel_path)?;
            let full = source_dir.join(rel_path);
            let value = read_json_file(&full)?;
            validate_source_definition(kind, &full, &value)?;
            if definition_id(kind, &value).is_none() {
                return Err(RepositoryError::InvalidRepositoryInitialization {
                    message: format!(
                        "source {} at {} is missing its identity field",
                        kind_label(kind),
                        full.display()
                    ),
                });
            }
            bundle.definitions.push(PackageSourceDefinition {
                kind,
                rel_path: rel_path.to_string(),
                value,
            });
        }
    }

    Ok(bundle)
}

fn read_json_file(path: &Path) -> Result<serde_json::Value, RepositoryError> {
    let content = std::fs::read_to_string(path).map_err(|e| RepositoryError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    serde_json::from_str(&content).map_err(|e| RepositoryError::Serialize {
        path: path.to_path_buf(),
        source: e,
    })
}

/// A source-relative definition path must stay inside the source directory.
fn validate_source_rel_path(rel_path: &str) -> Result<(), RepositoryError> {
    if rel_path.trim().is_empty()
        || rel_path.starts_with('/')
        || rel_path.split('/').any(|c| c == "..")
    {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: format!("source package.json lists an invalid definition path '{rel_path}'"),
        });
    }
    Ok(())
}

/// Validate a source definition with the same strictness `load_package()` applies.
pub(crate) fn validate_source_definition(
    kind: DefinitionKind,
    path: &Path,
    value: &serde_json::Value,
) -> Result<(), RepositoryError> {
    let parse_err = |msg: String| RepositoryError::PackageLoad {
        path: path.to_path_buf(),
        source: serde_json::Error::custom(msg),
    };
    let require_str = |key: &str| -> Result<(), RepositoryError> {
        if value[key].as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(parse_err(format!("missing required string '{key}'")));
        }
        Ok(())
    };
    // Fields and Types are read by `FieldJson`/`TypeJson`, not by their core
    // structs, so those are what install has to agree with — and both reject
    // unknown keys (`FieldJson` always did; `TypeJson` since srs-rust#863).
    // Checking only the load-bearing keys would let install accept a file the
    // next `load_package()` refuses, which is the worst outcome available: the
    // repository becomes unloadable by the command that would have explained
    // why.
    //
    // The typed parse is added to the key checks, not substituted for them.
    // Both readers take `id`/`namespace`/`name` as plain `String`, so an empty
    // one deserializes happily — `require_str` is the only thing that has ever
    // rejected a blank namespace here, and dropping it would trade one silent
    // acceptance for another.
    match kind {
        DefinitionKind::Field => {
            require_str("id")?;
            require_str("namespace")?;
            require_str("name")?;
            serde_json::from_value::<crate::field_json::FieldJson>(value.clone()).map_err(
                |source| RepositoryError::PackageLoad {
                    path: path.to_path_buf(),
                    source,
                },
            )?;
            // RFC-032/RFC-039: a Field carries an inline `fieldType`; the
            // load-bearing key is its `datatype`.
            let datatype = value["fieldType"]["datatype"].as_str().unwrap_or("");
            const ALLOWED: [&str; 9] = [
                "string",
                "number",
                "integer",
                "boolean",
                "date",
                "date-time",
                "ref",
                "map",
                "dependent",
            ];
            if !ALLOWED.contains(&datatype) {
                return Err(RepositoryError::InvalidValueType {
                    path: path.to_path_buf(),
                    value_type: datatype.to_string(),
                });
            }
        }
        DefinitionKind::Type => {
            require_str("id")?;
            require_str("namespace")?;
            require_str("name")?;
            serde_json::from_value::<crate::type_json::TypeJson>(value.clone()).map_err(
                |source| RepositoryError::PackageLoad {
                    path: path.to_path_buf(),
                    source,
                },
            )?;
        }
        DefinitionKind::RelationType => {
            let def: srs_core::types::relation_type_definition::RelationTypeDefinition =
                serde_json::from_value(value.clone()).map_err(|source| {
                    RepositoryError::PackageLoad {
                        path: path.to_path_buf(),
                        source,
                    }
                })?;
            srs_core::validation::relation_type_definition::validate_relation_type_definition(&def)
                .map_err(|source| RepositoryError::RelationTypeDefinitionValidation {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
        DefinitionKind::View => {
            let view: srs_core::types::view::View =
                serde_json::from_value(value.clone()).map_err(|source| {
                    RepositoryError::ViewLoad {
                        path: path.to_path_buf(),
                        source,
                    }
                })?;
            srs_core::validation::view::validate_view(&view).map_err(|source| {
                RepositoryError::ViewValidation {
                    path: path.to_path_buf(),
                    source,
                }
            })?;
        }
        DefinitionKind::Composition => {
            let dv: srs_core::types::view::Composition = serde_json::from_value(value.clone())
                .map_err(|source| RepositoryError::CompositionLoad {
                    path: path.to_path_buf(),
                    source,
                })?;
            srs_core::validation::view::validate_composition(&dv).map_err(|source| {
                RepositoryError::CompositionValidation {
                    path: path.to_path_buf(),
                    source,
                }
            })?;
        }
        DefinitionKind::Theme => {
            let theme: srs_core::types::theme::Theme = serde_json::from_value(value.clone())
                .map_err(|source| RepositoryError::ThemeLoad {
                    path: path.to_path_buf(),
                    source,
                })?;
            srs_core::validation::theme::validate_theme(&theme).map_err(|source| {
                RepositoryError::ThemeValidation {
                    path: path.to_path_buf(),
                    source,
                }
            })?;
        }
        DefinitionKind::Blueprint => {
            serde_json::from_value::<srs_core::types::blueprint::Blueprint>(value.clone())
                .map_err(|source| RepositoryError::PackageLoad {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
        DefinitionKind::Protocol => {
            serde_json::from_value::<srs_core::types::protocol::Protocol>(value.clone()).map_err(
                |source| RepositoryError::PackageLoad {
                    path: path.to_path_buf(),
                    source,
                },
            )?;
        }
        DefinitionKind::Vocabulary => {
            serde_json::from_value::<srs_core::types::vocabulary::Vocabulary>(value.clone())
                .map_err(|source| RepositoryError::PackageLoad {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
        DefinitionKind::Lifecycle => {
            serde_json::from_value::<srs_core::types::lifecycle::Lifecycle>(value.clone())
                .map_err(|source| RepositoryError::PackageLoad {
                    path: path.to_path_buf(),
                    source,
                })?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Definition identity
// ---------------------------------------------------------------------------

/// Stable UUID identity of a definition (the `id` property, on every kind).
fn definition_id(_kind: DefinitionKind, value: &serde_json::Value) -> Option<String> {
    value["id"]
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
}

/// Logical identity key of a definition, per how each kind's identity works here.
fn definition_key(kind: DefinitionKind, value: &serde_json::Value) -> Option<String> {
    match kind {
        DefinitionKind::RelationType => value["key"]
            .as_str()
            .or_else(|| value["relationType"].as_str())
            .map(str::to_string),
        _ => {
            let ns = value["namespace"].as_str()?;
            let name = value["name"].as_str()?;
            Some(format!("{ns}/{name}@{}", value["version"]))
        }
    }
}

/// Map a DefinitionKind to its DefinitionType (returns None for unmappable kinds).
fn to_definition_type(kind: DefinitionKind) -> Option<DefinitionType> {
    match kind {
        DefinitionKind::Field => Some(DefinitionType::Field),
        DefinitionKind::Type => Some(DefinitionType::Type),
        DefinitionKind::RelationType => Some(DefinitionType::RelationType),
        DefinitionKind::View => Some(DefinitionType::View),
        DefinitionKind::Blueprint => Some(DefinitionType::Blueprint),
        DefinitionKind::Protocol => Some(DefinitionType::Protocol),
        DefinitionKind::Composition
        | DefinitionKind::Lifecycle
        | DefinitionKind::Vocabulary
        | DefinitionKind::Theme => None,
    }
}

/// Extract the namespace string from a definition JSON.
fn definition_namespace(_kind: DefinitionKind, value: &serde_json::Value) -> Option<String> {
    value["namespace"].as_str().map(str::to_string)
}

/// Extract the logical name from a definition JSON.
pub(crate) fn definition_name(kind: DefinitionKind, value: &serde_json::Value) -> Option<String> {
    match kind {
        DefinitionKind::RelationType => value["key"].as_str().map(str::to_string),
        _ => value["name"].as_str().map(str::to_string),
    }
}

/// Extract the version as u32 from a definition JSON (defaults to 1 if absent).
fn definition_version(_kind: DefinitionKind, value: &serde_json::Value) -> u32 {
    value["version"].as_u64().unwrap_or(1) as u32
}

/// Index of definitions already present in the target repository.
#[derive(Default)]
struct ExistingIndex {
    /// (kind label, uuid, version) — the one definition identity (#1267)
    ids: HashSet<(&'static str, String, u32)>,
    /// (kind label, logical key) → existing uuid
    keys: HashMap<(&'static str, String), String>,
}

impl ExistingIndex {
    fn insert(&mut self, kind: DefinitionKind, id: String, version: u32, key: Option<String>) {
        let label = kind_label(kind);
        if let Some(k) = key {
            self.keys.entry((label, k)).or_insert_with(|| id.clone());
        }
        self.ids.insert((label, id, version));
    }
}

/// Collect every definition already present in the repository: the embedded
/// `com.semanticops.core` package plus every package boundary (primary and
/// sub-packages), walked through the store so it works on all adapters.
fn collect_existing(store: &dyn RepositoryStore) -> Result<ExistingIndex, RepositoryError> {
    let mut idx = ExistingIndex::default();

    // Embedded core (RFC-018): merged into every load_package(), so identical-UUID
    // copies shipped by a source package must be skipped, not duplicated.
    let core = crate::core_package::core_package();
    for f in &core.fields {
        idx.insert(
            DefinitionKind::Field,
            f.id.clone(),
            f.version,
            Some(format!("{}/{}@{}", f.namespace, f.name, f.version)),
        );
    }
    for t in &core.record_types {
        idx.insert(
            DefinitionKind::Type,
            t.id.clone(),
            t.version,
            Some(format!("{}/{}@{}", t.namespace, t.name, t.version)),
        );
    }

    for boundary in store.list_package_boundaries()? {
        for def in load_boundary_definitions(store, &boundary)? {
            if let Some(id) = definition_id(def.kind, &def.value) {
                idx.insert(
                    def.kind,
                    id,
                    definition_version(def.kind, &def.value),
                    definition_key(def.kind, &def.value),
                );
            }
        }
    }

    Ok(idx)
}

/// The ONE reader of a boundary's definitions (ADR-042 shim migration point,
/// srs-rust#726), used by `collect_existing` and `.srspkg` export.
/// `{prefix}/package.json` not found -> `Ok(vec![])` (a boundary without an
/// index contributes nothing); a listed definition file that fails to load ->
/// `Err` naming the path (ADR-039 rule). `rel_path` is the index entry.
pub(crate) fn load_boundary_definitions(
    store: &dyn RepositoryStore,
    boundary: &PackageBoundary,
) -> Result<Vec<PackageSourceDefinition>, RepositoryError> {
    let prefix = boundary.selector.as_deref().unwrap_or("package");
    let Ok(pkg_json) = store.load_instance_json(&format!("{prefix}/package.json")) else {
        return Ok(vec![]);
    };
    let mut out = Vec::new();
    for kind in INSTALL_ORDER {
        let Some(entries) = pkg_json[definition_kind_key(kind)].as_array() else {
            continue;
        };
        for rel in entries.iter().filter_map(|e| e.as_str()) {
            let path = format!("{prefix}/{rel}");
            let value = store.load_instance_json(&path).map_err(|e| {
                RepositoryError::InvalidRepositoryInitialization {
                    message: format!(
                        "package boundary '{prefix}' lists {path}, which cannot be loaded: {e}"
                    ),
                }
            })?;
            out.push(PackageSourceDefinition {
                kind,
                rel_path: rel.to_string(),
                value,
            });
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Shared analyser (install + upgrade, #1152)
// ---------------------------------------------------------------------------

/// Per-definition classification against the target repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Not present anywhere: write it.
    Install,
    /// Same (kind, uuid, version) already present somewhere in the repo.
    SkipIdentical,
    /// Same logical key, different UUID: never written.
    Conflict,
}

pub(crate) struct Analysis {
    /// One per `bundle.definitions` entry, in order.
    pub decisions: Vec<Decision>,
    /// For `Install` decisions: the uuid already exists at another version.
    pub known_uuid: Vec<bool>,
    pub conflicts: Vec<InstallConflictDetail>,
    pub counts: HashMap<&'static str, InstallKindCount>,
}

/// Phase 1 of install and upgrade: classify every bundle definition. No writes.
pub(crate) fn analyse_definitions(
    store: &dyn RepositoryStore,
    bundle: &PackageSourceBundle,
) -> Result<Analysis, RepositoryError> {
    let mut existing = collect_existing(store)?;
    let mut decisions: Vec<Decision> = Vec::with_capacity(bundle.definitions.len());
    let mut known_uuid: Vec<bool> = Vec::with_capacity(bundle.definitions.len());
    let mut conflicts: Vec<InstallConflictDetail> = Vec::new();
    // Per-kind counters keyed by label, filled in INSTALL_ORDER by the caller.
    let mut counts: HashMap<&'static str, InstallKindCount> = HashMap::new();

    for def in &bundle.definitions {
        let label = kind_label(def.kind);
        let id = definition_id(def.kind, &def.value).ok_or_else(|| {
            RepositoryError::InvalidRepositoryInitialization {
                message: format!(
                    "source {label} '{}' is missing its identity field",
                    def.rel_path
                ),
            }
        })?;
        let key = definition_key(def.kind, &def.value);
        let version = definition_version(def.kind, &def.value);

        let entry = counts.entry(label).or_insert_with(|| InstallKindCount {
            kind: label.to_string(),
            installed: 0,
            skipped_identical: 0,
            conflicts: 0,
        });

        if existing.ids.contains(&(label, id.clone(), version)) {
            entry.skipped_identical += 1;
            decisions.push(Decision::SkipIdentical);
            known_uuid.push(true);
            continue;
        }
        if let Some(existing_id) = key
            .as_ref()
            .and_then(|k| existing.keys.get(&(label, k.clone())))
            .cloned()
        {
            entry.conflicts += 1;
            conflicts.push(InstallConflictDetail {
                kind: label.to_string(),
                key: key.clone().unwrap_or_default(),
                source_id: id.clone(),
                existing_id,
            });
            decisions.push(Decision::Conflict);
            known_uuid.push(false);
            continue;
        }

        entry.installed += 1;
        decisions.push(Decision::Install);
        known_uuid.push(existing.ids.iter().any(|(l, i, _)| *l == label && *i == id));
        // Track within-run so later source entries can't duplicate earlier ones.
        existing.insert(def.kind, id, version, key);
    }
    Ok(Analysis {
        decisions,
        known_uuid,
        conflicts,
        counts,
    })
}

// ---------------------------------------------------------------------------
// Install input / result types
// ---------------------------------------------------------------------------

/// Input for [`install_package`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPackageInput {
    /// Filesystem path of the source package directory (contains `package.json`).
    pub source_dir: String,
    /// Target boundary path relative to the repo root. Defaults to
    /// `packages/<source package name>`.
    #[serde(default)]
    pub boundary_path: Option<String>,
    /// When true, fail (before writing anything) if any same-key/different-UUID
    /// conflict is found instead of skipping the conflicting definitions.
    #[serde(default)]
    pub strict: bool,
}

/// Options for [`install_package_bundle`] (the source-agnostic install core).
/// Deserializable: it is the WASM `install_package_bundle` `options_json` contract.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InstallBundleOptions {
    /// See [`InstallPackageInput::boundary_path`].
    pub boundary_path: Option<String>,
    /// See [`InstallPackageInput::strict`].
    pub strict: bool,
}

/// A same-key/different-UUID collision between the source and the target repo.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallConflictDetail {
    /// Definition kind label (`field`, `type`, `relationType`, ...).
    pub kind: String,
    /// The colliding logical key (e.g. `precedes` or `governance/title@1`).
    pub key: String,
    /// UUID the source ships for this key (not installed).
    pub source_id: String,
    /// UUID the target repository already defines for this key.
    pub existing_id: String,
}

/// Per-kind install counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallKindCount {
    pub kind: String,
    pub installed: usize,
    pub skipped_identical: usize,
    pub conflicts: usize,
}

/// Result of [`install_package`] / [`install_package_bundle`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPackageResult {
    /// Boundary the package was installed into (or found already registered at).
    pub boundary_path: String,
    /// Upstream package identity (provenance echo).
    pub package_id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
    /// When this boundary's install-records summary was first generated.
    /// Preserved across re-runs (idempotent installs keep the original stamp;
    /// srs-rust#933 — no longer stamped onto the boundary's package.json).
    pub installed_at: String,
    /// Total definitions written into the boundary by this run.
    pub installed: usize,
    /// Total identical-UUID definitions skipped because they already exist.
    pub skipped_identical: usize,
    /// Same-key/different-UUID collisions (skipped, not silently duplicated).
    pub conflicts: Vec<InstallConflictDetail>,
    /// Per-kind breakdown, in install order, for kinds present in the source.
    pub kinds: Vec<InstallKindCount>,
    /// Non-fatal notes from the `.srspkg` pre-load transformer (RFC-043
    /// `migration-memberorder-dropped`, ...). Always empty for a directory install.
    #[serde(default)]
    pub notes: Vec<String>,
    /// `notes` as structured findings, entry for entry (ADR-057, srs-rust#1339);
    /// the text list is unchanged until srs-rust#1496.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

/// A bundle must carry non-empty package identity (id, namespace, name, version).
fn validate_bundle_identity(bundle: &PackageSourceBundle) -> Result<(), RepositoryError> {
    for (label, value) in [
        ("id", &bundle.id),
        ("namespace", &bundle.namespace),
        ("name", &bundle.name),
        ("version", &bundle.version),
    ] {
        if value.trim().is_empty() {
            return Err(RepositoryError::InvalidRepositoryInitialization {
                message: format!("source package {label} must not be empty"),
            });
        }
    }
    Ok(())
}

/// The import record for a definition installed/refreshed from `bundle`.
fn import_record(
    bundle: &PackageSourceBundle,
    def: &PackageSourceDefinition,
    def_type: DefinitionType,
    id: String,
    imported_at: &str,
) -> ImportRecord {
    ImportRecord {
        definition_id: id,
        definition_type: def_type,
        namespace: definition_namespace(def.kind, &def.value).unwrap_or_default(),
        name: definition_name(def.kind, &def.value).unwrap_or_default(),
        version: definition_version(def.kind, &def.value),
        mode: ImportMode::UpstreamTracked,
        imported_at: imported_at.to_string(),
        source_package_id: bundle.id.clone(),
        source_package_name: bundle.namespace.clone(),
        source_package_version: bundle.version.clone(),
        latest_known_upstream_version: None,
        update_available: None,
        update_checked_at: None,
        conflict_state: Some(ConflictState::Clean),
        conflict_detected_at: None,
        local_version: None,
        local_edited_at: None,
    }
}

fn import_records_mut<'a>(
    summary: &'a mut ImportSummary,
    t: &DefinitionType,
) -> &'a mut Vec<ImportRecord> {
    match t {
        DefinitionType::Field => &mut summary.fields,
        DefinitionType::Type => &mut summary.types,
        DefinitionType::View => &mut summary.views,
        DefinitionType::Blueprint => &mut summary.blueprints,
        DefinitionType::Protocol => &mut summary.protocols,
        DefinitionType::RelationType => &mut summary.relation_types,
    }
}

/// Write the install-time reference copy of a definition (`conflictState` baseline).
fn write_ref_copy(
    store: &dyn RepositoryStore,
    boundary_path: &str,
    rel_path: &str,
    value: &serde_json::Value,
) -> Result<(), RepositoryError> {
    let refs = format!("{boundary_path}/.srs-import/refs");
    store.ensure_instance_dir(&refs)?;
    if let Some((dir, _)) = rel_path.rsplit_once('/') {
        store.ensure_instance_dir(&format!("{refs}/{dir}"))?;
    }
    store.save_instance_json(&format!("{refs}/{rel_path}"), value)
}

/// Target path (relative to the boundary) for each bundle definition. A definition
/// that is to be installed never lands on a file holding a different
/// `(uuid, version)` identity, or one this run already wrote: it takes the
/// `-v{n}` path (the one rule, [`crate::package_bundle::version_suffixed`]). Shared
/// by install and upgrade (#1152).
fn resolve_install_paths(
    store: &dyn RepositoryStore,
    boundary_path: &str,
    bundle: &PackageSourceBundle,
    decisions: &[Decision],
) -> Result<Vec<String>, RepositoryError> {
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(decisions.len());
    for (def, decision) in bundle.definitions.iter().zip(decisions) {
        if *decision != Decision::Install {
            out.push(def.rel_path.clone());
            continue;
        }
        let id = definition_id(def.kind, &def.value).unwrap_or_default();
        let version = definition_version(def.kind, &def.value);
        let occupied = |p: &str| {
            taken.contains(p)
                || store
                    .load_instance_json(&format!("{boundary_path}/{p}"))
                    .ok()
                    .is_some_and(|v| {
                        v["id"].as_str() != Some(id.as_str())
                            || definition_version(def.kind, &v) != version
                    })
        };
        let mut path = def.rel_path.clone();
        if occupied(&path) {
            path = crate::package_bundle::version_suffixed(&path, u64::from(version));
            if occupied(&path) {
                return Err(RepositoryError::InvalidRepositoryInitialization {
                    message: format!(
                        "cannot install {} '{}' v{version}: both '{}' and '{path}' hold another definition",
                        kind_label(def.kind),
                        definition_name(def.kind, &def.value).unwrap_or_default(),
                        def.rel_path
                    ),
                });
            }
        }
        taken.insert(path.clone());
        out.push(path);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Install
// ---------------------------------------------------------------------------

/// Refuse, before any write, an install whose Types assign a Field that is in
/// neither the repository nor the package (srs-rust#1786). Such an install
/// leaves a catalog that fails to load (dangling-reference), so the store
/// would be unwritable. Dependencies stay a warning (RFC-044); the check is on
/// what the installed definitions actually reach.
fn check_field_references_resolve(
    store: &dyn RepositoryStore,
    bundle: &PackageSourceBundle,
    decisions: &[Decision],
) -> Result<(), RepositoryError> {
    let existing = collect_existing(store)?;
    let mut known: HashSet<String> = existing
        .ids
        .iter()
        .filter(|(l, _, _)| *l == "field")
        .map(|(_, i, _)| i.clone())
        .collect();
    for def in &bundle.definitions {
        if def.kind == DefinitionKind::Field {
            if let Some(id) = definition_id(def.kind, &def.value) {
                known.insert(id);
            }
        }
    }
    let mut missing: Vec<String> = Vec::new();
    for (def, decision) in bundle.definitions.iter().zip(decisions) {
        if def.kind != DefinitionKind::Type || !matches!(decision, Decision::Install) {
            continue;
        }
        let Some(fields) = def.value.get("fields").and_then(|f| f.as_array()) else {
            continue;
        };
        for fa in fields {
            if let Some(fid) = fa.get("fieldId").and_then(|v| v.as_str()) {
                if !known.contains(fid) && !missing.iter().any(|m| m == fid) {
                    missing.push(fid.to_string());
                }
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    let deps: Vec<String> = bundle
        .package_dependencies
        .iter()
        .flatten()
        .filter_map(|d| {
            let ns = d.get("namespace").and_then(|v| v.as_str())?;
            let name = d.get("name").and_then(|v| v.as_str())?;
            Some(format!("{ns}/{name}"))
        })
        .collect();
    let declared = if deps.is_empty() {
        String::new()
    } else {
        format!(" (the package declares: {})", deps.join(", "))
    };
    let count = missing.len();
    let shown: Vec<String> = missing.into_iter().take(5).collect();
    Err(RepositoryError::PackageInstallDanglingReferences {
        count,
        missing: shown.join(", "),
        declared,
    })
}

/// Install an external package directory into the repository (one service call
/// per CLI handler, ADR-010). Loads the source from disk, then delegates to
/// [`install_package_bundle`].
pub fn install_package(
    store: &dyn RepositoryStore,
    input: InstallPackageInput,
) -> Result<InstallPackageResult, RepositoryError> {
    let source_dir = input.source_dir.trim();
    if source_dir.is_empty() {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "source_dir must not be empty".to_string(),
        });
    }
    let bundle = load_package_source_dir(&PathBuf::from(source_dir))?;
    install_package_bundle(
        store,
        &bundle,
        InstallBundleOptions {
            boundary_path: input.boundary_path,
            strict: input.strict,
        },
    )
}

/// Install an in-memory [`PackageSourceBundle`] into the repository.
///
/// Source-agnostic core of the install: all target I/O goes through the store,
/// so this runs against `FileStore` (disk and tree session) and `MemoryStore`.
///
/// Explicit IDs from the source are honoured for everything installed, which is
/// what makes re-running the install skip everything (idempotence).
pub fn install_package_bundle(
    store: &dyn RepositoryStore,
    bundle: &PackageSourceBundle,
    options: InstallBundleOptions,
) -> Result<InstallPackageResult, RepositoryError> {
    validate_bundle_identity(bundle)?;

    let requested_path = options
        .boundary_path
        .clone()
        .unwrap_or_else(|| format!("packages/{}", bundle.name));
    validate_package_selector(&Some(requested_path.clone()))?;
    if requested_path == "package" {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: "cannot install into the primary package boundary 'package'".to_string(),
        });
    }

    // ── Phase 1: analyse (no writes) ─────────────────────────────────────────
    let Analysis {
        decisions,
        conflicts,
        mut counts,
        ..
    } = analyse_definitions(store, bundle)?;

    if options.strict && !conflicts.is_empty() {
        let keys = conflicts
            .iter()
            .map(|c| format!("{} '{}'", c.kind, c.key))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(RepositoryError::PackageInstallConflicts {
            count: conflicts.len(),
            keys,
        });
    }

    check_field_references_resolve(store, bundle, &decisions)?;

    // ── Phase 2: boundary create-or-reuse ────────────────────────────────────
    let boundaries = store.list_package_boundaries()?;
    let boundary_path = match boundaries.iter().find(|b| b.id == bundle.id) {
        Some(existing_boundary) => match &existing_boundary.selector {
            Some(path) => path.clone(),
            None => {
                return Err(RepositoryError::InvalidRepositoryInitialization {
                    message: format!(
                        "source package id '{}' is the repository's primary package — nothing to install",
                        bundle.id
                    ),
                });
            }
        },
        None => {
            create_package(
                store,
                CreatePackageInput {
                    id: bundle.id.clone(),
                    namespace: bundle.namespace.clone(),
                    name: bundle.name.clone(),
                    version: bundle.version.clone(),
                    boundary_path: Some(requested_path.clone()),
                },
            )?;
            if bundle.package_dependencies.is_some() {
                let selector = Some(requested_path.clone());
                let mut boundary = store.load_package_boundary(&selector)?;
                boundary.package_dependencies = bundle.package_dependencies.clone();
                store.save_package_boundary_metadata(&boundary)?;
            }
            requested_path
        }
    };
    let selector: PackageSelector = Some(boundary_path.clone());
    let import_summary_path = format!("{boundary_path}/.srs-import/import-records.json");
    // Loaded before any definition write (ADR-030 addendum): an unparseable
    // summary must abort the install while nothing is on disk yet, otherwise a
    // re-run would see every definition as skipped-identical and the records
    // would be lost for good. Only needed when something will be installed.
    let existing_summary: Option<ImportSummary> = if decisions
        .iter()
        .any(|d| matches!(d, Decision::Install))
    {
        match store.load_instance_json(&import_summary_path) {
            Ok(v) => Some(
                serde_json::from_value(v).map_err(|e| RepositoryError::Serialize {
                    path: PathBuf::from(&import_summary_path),
                    source: e,
                })?,
            ),
            Err(RepositoryError::NotFound { .. }) => None,
            Err(RepositoryError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                None
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };

    // ── Phase 3: write installs ──────────────────────────────────────────────
    let mut installed_total = 0usize;
    let mut skipped_total = 0usize;
    let paths = resolve_install_paths(store, &boundary_path, bundle, &decisions)?;
    for ((def, decision), rel_path) in bundle.definitions.iter().zip(&decisions).zip(&paths) {
        match decision {
            Decision::Install => {
                if let Some((dir, _)) = rel_path.rsplit_once('/') {
                    store.ensure_instance_dir(&format!("{boundary_path}/{dir}"))?;
                }
                store.save_instance_json(&format!("{boundary_path}/{rel_path}"), &def.value)?;
                store.add_definition_to_boundary(&selector, def.kind, rel_path)?;
                installed_total += 1;
            }
            Decision::SkipIdentical => skipped_total += 1,
            Decision::Conflict => {}
        }
    }

    // ── Phase 4: installed_at (idempotent across re-runs) ────────────────────
    // No provenance is stamped onto the boundary's package.json: RFC-014's
    // `upstreamPackage` is a repository-manifest field (singular, whole-repo
    // scope), and `package-manifest.json` (`additionalProperties: false`) has
    // no such property — writing it there produced a boundary package.json
    // that failed its own schema (srs-rust#933), cascading to a fatal
    // catalog-load error for every installed sub-package. Owner ruling
    // (the-greenman/srs#373 / srs-rust#824, 2026-08-11): retire the boundary
    // stamp — it duplicated `manifest.packageRefs[]` — rather than widen the
    // schema. Per-boundary `installedAt` has no spec home and is deliberately
    // deferred (srs#374); reuse the already-persisted, already-idempotent
    // `.srs-import/import-records.json` timestamp instead of inventing a
    // second channel (Phase 5 only rewrites it when something new installed).
    let installed_at = existing_summary
        .as_ref()
        .map(|s| s.generated_at.clone())
        .or_else(|| {
            // No-op re-run (nothing loaded above): reuse the persisted timestamp
            // if readable; an unreadable file is not an error when nothing installs.
            let v = store.load_instance_json(&import_summary_path).ok()?;
            v["generatedAt"].as_str().map(str::to_string)
        })
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());

    // ── Phase 5: import records + reference copies ───────────────────────────
    // Only written when something was actually installed (no-op re-runs leave the
    // existing ImportSummary untouched). The existing summary was loaded (and
    // validated) before Phase 3; here it is merged into, not replaced
    // (ADR-030 addendum). Writing is best-effort: a failure here does not affect
    // the definitions already committed in Phases 1–3.
    if installed_total > 0 {
        let _ = (|| -> Result<(), RepositoryError> {
            let import_prefix = format!("{boundary_path}/.srs-import");
            store.ensure_instance_dir(&import_prefix)?;
            store.ensure_instance_dir(&format!("{import_prefix}/refs"))?;

            // Start from whatever is already on disk — a second install into this
            // boundary (e.g. an upgraded bundle adding new definitions) must keep the
            // records from earlier installs, not discard them (srs-rust#1206).
            let mut summary = existing_summary.unwrap_or_else(|| ImportSummary {
                generated_at: installed_at.clone(),
                fields: Vec::new(),
                types: Vec::new(),
                views: Vec::new(),
                blueprints: Vec::new(),
                protocols: Vec::new(),
                relation_types: Vec::new(),
                skipped_definitions: Vec::new(),
            });
            summary.generated_at = installed_at.clone();

            for ((def, decision), rel_path) in bundle.definitions.iter().zip(&decisions).zip(&paths)
            {
                if !matches!(decision, Decision::Install) {
                    continue;
                }
                // One rule for every kind: a reference copy beside each installed definition.
                write_ref_copy(store, &boundary_path, rel_path, &def.value)?;
                let Some(def_type) = to_definition_type(def.kind) else {
                    summary.skipped_definitions.push(rel_path.clone());
                    continue;
                };
                let Some(id) = definition_id(def.kind, &def.value) else {
                    continue;
                };
                let record = import_record(bundle, def, def_type.clone(), id, &installed_at);
                import_records_mut(&mut summary, &def_type).push(record);
            }

            let summary_path = format!("{import_prefix}/import-records.json");
            let summary_value =
                serde_json::to_value(&summary).map_err(|e| RepositoryError::Serialize {
                    path: PathBuf::from(&summary_path),
                    source: e,
                })?;
            store.save_instance_json(&summary_path, &summary_value)?;
            Ok(())
        })();
    }

    // ── Phase 6: the bundled readme, after every other file (RFC-045 [R3], [R6]) ──
    let mut findings = crate::diagnostic::Diagnostics::new();
    if let Some(readme) = &bundle.readme {
        if let Some(msg) = crate::bundled_readme::write_readme(store, &boundary_path, readme) {
            findings.warning(crate::bundled_readme::README_WRITE_CONFLICT, msg);
        }
    }
    let (notes, diagnostics_structured) = findings.into_parts();

    let kinds = INSTALL_ORDER
        .iter()
        .filter_map(|kind| counts.remove(kind_label(*kind)))
        .collect();

    Ok(InstallPackageResult {
        boundary_path,
        package_id: bundle.id.clone(),
        namespace: bundle.namespace.clone(),
        name: bundle.name.clone(),
        version: bundle.version.clone(),
        installed_at,
        installed: installed_total,
        skipped_identical: skipped_total,
        conflicts,
        kinds,
        notes,
        diagnostics_structured,
    })
}

/// Install a `.srspkg` Package Bundle from its bytes (ADR-050): the one reader
/// ([`crate::package_bundle::read_package_bundle`]) then the one install core.
/// Store-agnostic, so the CLI (disk) and WASM (tree session) share it. A bundle
/// below the reader floor (RFC-003 [C6]: a step with no bundle form) is refused
/// before anything is written; the install does not check `dependencyRefs`.
pub fn install_package_bundle_bytes(
    store: &dyn RepositoryStore,
    bytes: &[u8],
    options: InstallBundleOptions,
) -> Result<InstallPackageResult, RepositoryError> {
    let read = crate::package_bundle::read_package_bundle(bytes)?;
    let mut result = install_package_bundle(store, &read.bundle, options)?;
    let mut findings = crate::diagnostic::Diagnostics::new();
    for note in read.notes {
        findings.push_note(note, "package-bundle-note");
    }
    if let Some(e) = read.readme_error {
        findings.error(crate::bundled_readme::README_INVALID, e);
    }
    let (notes, structured) = findings.into_parts();
    // The reader's findings lead; the install's own (readme-write-conflict) follow.
    result.notes.splice(0..0, notes);
    result.diagnostics_structured.splice(0..0, structured);
    Ok(result)
}

// ---------------------------------------------------------------------------
// Upgrade (#1152)
// ---------------------------------------------------------------------------

/// Options for [`upgrade_package_bundle`]. Deserializable: it is the WASM
/// `upgrade_package_bundle` `options_json` contract.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpgradeOptions {
    /// Compute the full result without writing anything.
    pub dry_run: bool,
    /// The boundary to upgrade; default = the boundary installed with the bundle's `packageId`.
    pub boundary_path: Option<String>,
    /// Earlier published `.srspkg` texts of the same package (`packageId`), used only as
    /// proof (RFC-014 Change E (b), ADR-052): a no-reference-copy definition whose
    /// installed content equals a prior bundle's definition of the same (kind, id,
    /// version) is clean and is overwritten (reported in `updated` with `provenBy`).
    /// Trust: these must be published artifacts the caller verified (e.g. by sha256); a
    /// bundle exported from the user's own edited boundary would "prove" edits clean. A
    /// prior whose version is >= the new bundle's or > the installed version is refused.
    pub prior_bundles: Vec<String>,
    /// Definition ids the caller consents to replace although nothing proves them clean
    /// (`no-reference-copy` only; reported in `adopted`). A `local-edit` or
    /// `key-collision` is never adoptable: it stays a conflict and a note says so. A conflict
    /// is adoptable exactly when its `conflictKind` is `no-reference-copy`. An id matches
    /// every version of that id in the bundle.
    pub adopt: Vec<String>,
}

/// One definition in an [`UpgradePackageResult`] list.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeItem {
    /// Definition kind label (`field`, `type`, ...).
    pub kind: String,
    pub id: String,
    pub version: u32,
    pub name: String,
    /// `updated` only: version of the prior bundle that proved the installed content clean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proven_by: Option<String>,
}

/// A definition the upgrade did not write.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeConflict {
    #[serde(flatten)]
    pub item: UpgradeItem,
    /// `local-edit` (installed file differs from its install-time reference copy; kept),
    /// `no-reference-copy` (differs from the bundle and no reference copy proves it clean; kept)
    /// or `key-collision` (same logical key, different UUID; not installed).
    pub conflict_kind: String,
}

/// One unsatisfied RFC-044 requirement. The one flat JSON shape every adapter
/// (CLI, MCP, WASM) emits for `dependencyWarnings`; `packageId` is `null` for a
/// legacy entry and `reason` is one of RFC-044's kebab-case codes.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeDependencyWarning {
    pub package_id: Option<String>,
    pub namespace: String,
    pub name: String,
    pub version: String,
    pub satisfied: bool,
    pub reason: Option<String>,
    pub candidate_versions: Vec<Option<String>>,
    pub mismatched_labels: Vec<String>,
}

impl From<crate::package_dependency_service::PackageDependencyStatus> for UpgradeDependencyWarning {
    fn from(d: crate::package_dependency_service::PackageDependencyStatus) -> Self {
        Self {
            package_id: d.entry.package_id,
            namespace: d.entry.namespace,
            name: d.entry.name,
            version: d.entry.version,
            satisfied: d.satisfied,
            reason: d.reason.map(|r| r.as_str().to_string()),
            candidate_versions: d.candidate_versions,
            mismatched_labels: d.mismatched_labels,
        }
    }
}

/// Result of [`upgrade_package_bundle`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradePackageResult {
    pub package_id: String,
    pub name: String,
    pub previous_version: String,
    pub version: String,
    /// The boundary version was (or, on a dry run, would be) bumped.
    pub upgraded: bool,
    pub dry_run: bool,
    /// New definition UUIDs.
    pub added: Vec<UpgradeItem>,
    /// New versions of an already-installed UUID (installed alongside, RFC-014 R6).
    pub new_versions: Vec<UpgradeItem>,
    /// Same UUID and version, changed upstream, local copy clean: overwritten.
    pub updated: Vec<UpgradeItem>,
    /// Unproven (`no-reference-copy`) definitions overwritten because the caller listed
    /// them in `adopt`; any local change to them is lost.
    pub adopted: Vec<UpgradeItem>,
    /// Content already current (a local edit of a definition upstream did not change is
    /// also unchanged). A definition whose reference copy or import record had to be
    /// rewritten is in `repaired` instead.
    pub unchanged: Vec<UpgradeItem>,
    /// Content current, but the reference copy or import record was missing or stale
    /// (e.g. after a partial failure or a version bump); rewritten.
    pub repaired: Vec<UpgradeItem>,
    pub conflicts: Vec<UpgradeConflict>,
    /// Installed from this package but absent from the bundle: reported, never deleted.
    pub removed_upstream: Vec<UpgradeItem>,
    /// RFC-044 requirement outcomes that are not satisfied; never blocking.
    pub dependency_warnings: Vec<UpgradeDependencyWarning>,
    pub notes: Vec<String>,
    /// `notes` as structured findings, entry for entry (ADR-057, srs-rust#1339);
    /// the text list is unchanged until srs-rust#1496.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

/// Add one upgrade note to both lists, so they stay parallel (ADR-057).
fn upgrade_note(result: &mut UpgradePackageResult, code: &str, message: String) {
    let mut findings = crate::diagnostic::Diagnostics::new();
    findings.warning(code, message);
    let (texts, structured) = findings.into_parts();
    result.notes.extend(texts);
    result.diagnostics_structured.extend(structured);
}

fn upgrade_item(def: &PackageSourceDefinition) -> UpgradeItem {
    UpgradeItem {
        kind: kind_label(def.kind).to_string(),
        id: definition_id(def.kind, &def.value).unwrap_or_default(),
        version: definition_version(def.kind, &def.value),
        name: definition_name(def.kind, &def.value).unwrap_or_default(),
        proven_by: None,
    }
}

/// Upgrade an installed package boundary from a `.srspkg` (RFC-014 R2/R3/R6,
/// srs-rust#1152). Reads the bundle with the one reader, then
/// [`upgrade_package_source`].
pub fn upgrade_package_bundle(
    store: &dyn RepositoryStore,
    bytes: &[u8],
    options: UpgradeOptions,
) -> Result<UpgradePackageResult, RepositoryError> {
    let read = crate::package_bundle::read_package_bundle(bytes)?;
    let mut priors = Vec::with_capacity(options.prior_bundles.len());
    for text in &options.prior_bundles {
        let prior = crate::package_bundle::read_package_bundle(text.as_bytes())?.bundle;
        if prior.id != read.bundle.id {
            return Err(RepositoryError::InvalidInput {
                message: format!(
                    "prior bundle '{}' {} has packageId {}, not {}",
                    prior.name, prior.version, prior.id, read.bundle.id
                ),
            });
        }
        priors.push(prior);
    }
    let mut result = upgrade_with_priors(store, &read.bundle, &priors, options)?;
    let mut findings = crate::diagnostic::Diagnostics::new();
    for note in read.notes {
        findings.push_note(note, "package-bundle-note");
    }
    if let Some(e) = read.readme_error {
        findings.error(crate::bundled_readme::README_INVALID, e);
    }
    let (texts, structured) = findings.into_parts();
    result.notes.splice(0..0, texts);
    result.diagnostics_structured.splice(0..0, structured);
    Ok(result)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    /// New file (and boundary index entry).
    New,
    /// Overwrite a clean file whose upstream changed.
    Overwrite,
    /// Content current; rewrite the reference copy and/or import record only.
    Repair,
}

/// The source-agnostic upgrade core: shares [`analyse_definitions`] with install.
///
/// Records are never touched (RFC-014 R3); nothing is ever deleted; a locally
/// edited definition that upstream also changed is kept and reported. The plan
/// (everything up to the dry-run return) reads and validates exactly what a real
/// run does, so a dry run fails wherever the real run would.
pub fn upgrade_package_source(
    store: &dyn RepositoryStore,
    bundle: &PackageSourceBundle,
    options: UpgradeOptions,
) -> Result<UpgradePackageResult, RepositoryError> {
    // Prior bundles are parsed by `upgrade_package_bundle`; a source has none.
    upgrade_with_priors(store, bundle, &[], options)
}

fn upgrade_with_priors(
    store: &dyn RepositoryStore,
    bundle: &PackageSourceBundle,
    priors: &[PackageSourceBundle],
    options: UpgradeOptions,
) -> Result<UpgradePackageResult, RepositoryError> {
    use srs_core::types::package_dependency::SemVer;
    use std::cmp::Ordering;

    validate_bundle_identity(bundle)?;
    let invalid = |message: String| RepositoryError::InvalidRepositoryInitialization { message };

    // ── Target boundary ──────────────────────────────────────────────────────
    let mut candidates: Vec<PackageBoundary> = store
        .list_package_boundaries()?
        .into_iter()
        .filter(|b| {
            b.id == bundle.id
                && b.selector.is_some()
                && options
                    .boundary_path
                    .as_ref()
                    .is_none_or(|p| b.selector.as_ref() == Some(p))
        })
        .collect();
    if candidates.len() > 1 {
        let selectors: Vec<&str> = candidates
            .iter()
            .filter_map(|b| b.selector.as_deref())
            .collect();
        return Err(invalid(format!(
            "package '{}' ({}) is installed at several boundaries ({}); pass --boundary",
            bundle.name,
            bundle.id,
            selectors.join(", ")
        )));
    }
    let boundary = candidates.pop().ok_or_else(|| {
        invalid(format!(
            "package '{}' ({}) is not installed{}; use install",
            bundle.name,
            bundle.id,
            options
                .boundary_path
                .as_ref()
                .map(|p| format!(" at '{p}'"))
                .unwrap_or_default()
        ))
    })?;
    let boundary_path = boundary.selector.clone().unwrap_or_default();

    // ── Version check (SemVer) ───────────────────────────────────────────────
    let parse = |v: &str| {
        SemVer::parse(v).ok_or_else(|| invalid(format!("'{v}' is not a SemVer 2.0.0 version")))
    };
    let upgraded = match parse(&bundle.version)?.precedence(&parse(&boundary.version)?) {
        Ordering::Less => {
            return Err(invalid(format!(
                "downgrade refused: bundle version {} is lower than installed {}",
                bundle.version, boundary.version
            )))
        }
        Ordering::Equal => false,
        Ordering::Greater => true,
    };

    // Prior bundles are proof, so they must predate the new bundle and not exceed what is installed.
    for p in priors {
        let pv = parse(&p.version)?;
        if pv.precedence(&parse(&bundle.version)?) != Ordering::Less {
            return Err(RepositoryError::InvalidInput {
                message: format!(
                    "prior bundle {} is not older than the new bundle {}",
                    p.version, bundle.version
                ),
            });
        }
        if pv.precedence(&parse(&boundary.version)?) == Ordering::Greater {
            return Err(RepositoryError::InvalidInput {
                message: format!(
                    "prior bundle {} is newer than the installed version {}",
                    p.version, boundary.version
                ),
            });
        }
    }

    // ── Import records, read and parsed up front (ADR-030 addendum) ──────────
    let summary_path = format!("{boundary_path}/.srs-import/import-records.json");
    let loaded = match store.load_instance_json(&summary_path) {
        Ok(v) => Some(serde_json::from_value::<ImportSummary>(v).map_err(|e| {
            RepositoryError::Serialize {
                path: PathBuf::from(&summary_path),
                source: e,
            }
        })?),
        Err(RepositoryError::NotFound { .. }) => None,
        Err(RepositoryError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            None
        }
        Err(e) => return Err(e),
    };
    let now = chrono::Utc::now().to_rfc3339();
    let mut summary = loaded.unwrap_or_else(|| ImportSummary {
        generated_at: now.clone(),
        fields: Vec::new(),
        types: Vec::new(),
        views: Vec::new(),
        blueprints: Vec::new(),
        protocols: Vec::new(),
        relation_types: Vec::new(),
        skipped_definitions: Vec::new(),
    });

    // ── Classify (shared analyser) ───────────────────────────────────────────
    let analysis = analyse_definitions(store, bundle)?;
    let paths = resolve_install_paths(store, &boundary_path, bundle, &analysis.decisions)?;
    let boundary_defs = load_boundary_definitions(store, &boundary)?;
    let identity = |d: &PackageSourceDefinition| {
        (
            kind_label(d.kind),
            definition_id(d.kind, &d.value).unwrap_or_default(),
            definition_version(d.kind, &d.value),
        )
    };
    // For a definition whose content is current: `None` = reference copy and import
    // record are in order; `Some(false)` = only the record's sourcePackageVersion is
    // stale (a version bump: refreshed quietly); `Some(true)` = the reference copy
    // or the record is missing or wrong (reported as repaired).
    let repair_need =
        |summary: &mut ImportSummary, def: &PackageSourceDefinition, rel: &str| -> Option<bool> {
            let ref_ok = store
                .load_instance_json(&format!("{boundary_path}/.srs-import/refs/{rel}"))
                .ok()
                .as_ref()
                == Some(&def.value);
            let (id, version) = (
                definition_id(def.kind, &def.value).unwrap_or_default(),
                definition_version(def.kind, &def.value),
            );
            let (present, current) = match to_definition_type(def.kind) {
                None => (true, true),
                Some(t) => {
                    let list = import_records_mut(summary, &t);
                    let mut mine = list
                        .iter()
                        .filter(|r| r.definition_id == id && r.version == version);
                    let first = mine.next();
                    (
                        first.is_some(),
                        first.is_some_and(|r| r.source_package_version == bundle.version),
                    )
                }
            };
            match (ref_ok && present, current) {
                (true, true) => None,
                (true, false) => Some(false),
                _ => Some(true),
            }
        };

    let mut result = UpgradePackageResult {
        package_id: bundle.id.clone(),
        name: bundle.name.clone(),
        previous_version: boundary.version.clone(),
        version: bundle.version.clone(),
        upgraded,
        dry_run: options.dry_run,
        added: vec![],
        new_versions: vec![],
        updated: vec![],
        adopted: vec![],
        unchanged: vec![],
        repaired: vec![],
        conflicts: vec![],
        removed_upstream: vec![],
        dependency_warnings: vec![],
        notes: vec![],
        diagnostics_structured: vec![],
    };
    // (bundle index, file path inside the boundary, what to write)
    let mut acts: Vec<(usize, String, Act)> = Vec::new();
    for (i, def) in bundle.definitions.iter().enumerate() {
        let item = upgrade_item(def);
        match analysis.decisions[i] {
            Decision::Install => {
                acts.push((i, paths[i].clone(), Act::New));
                if analysis.known_uuid[i] {
                    result.new_versions.push(item);
                } else {
                    result.added.push(item);
                }
            }
            Decision::Conflict => {
                if options.adopt.contains(&item.id) {
                    upgrade_note(
                        &mut result,
                        "adopt-not-adoptable-key-collision",
                        format!(
                            "not adoptable: {} '{}' ({}) is a key-collision",
                            item.kind, item.name, item.id
                        ),
                    );
                }
                result.conflicts.push(UpgradeConflict {
                    item,
                    conflict_kind: "key-collision".to_string(),
                });
            }
            Decision::SkipIdentical => {
                // Present in this boundary? Otherwise it lives in core or another
                // package, which an upgrade of this one does not own.
                let Some(installed) = boundary_defs.iter().find(|b| identity(b) == identity(def))
                else {
                    result.unchanged.push(item);
                    continue;
                };
                let rel = installed.rel_path.clone();
                let reference = store
                    .load_instance_json(&format!("{boundary_path}/.srs-import/refs/{rel}"))
                    .ok();
                let upstream_unchanged =
                    installed.value == def.value || reference.as_ref() == Some(&def.value);
                if upstream_unchanged {
                    // Content current (a local edit upstream did not touch stays).
                    // The reference copy is only (re)written when it is truthful:
                    // the installed file equals the bundle, or it already does.
                    let need = if installed.value == def.value || reference.is_some() {
                        repair_need(&mut summary, def, &rel)
                    } else {
                        None
                    };
                    if need.is_some() {
                        acts.push((i, rel, Act::Repair));
                    }
                    if need == Some(true) {
                        result.repaired.push(item);
                    } else {
                        result.unchanged.push(item);
                    }
                } else if reference.as_ref() == Some(&installed.value) {
                    acts.push((i, rel, Act::Overwrite));
                    result.updated.push(item);
                } else {
                    let adopt = options.adopt.contains(&item.id);
                    if reference.is_none() {
                        // Proof by a prior published bundle (RFC-014 Change E (b)).
                        let proof = priors.iter().find(|p| {
                            p.definitions
                                .iter()
                                .any(|d| identity(d) == identity(def) && d.value == installed.value)
                        });
                        if let Some(p) = proof {
                            acts.push((i, rel, Act::Overwrite));
                            result.updated.push(UpgradeItem {
                                proven_by: Some(p.version.clone()),
                                ..item
                            });
                            continue;
                        }
                        if adopt {
                            acts.push((i, rel, Act::Overwrite));
                            result.adopted.push(item);
                            continue;
                        }
                    } else if adopt {
                        upgrade_note(
                            &mut result,
                            "adopt-not-adoptable-local-edit",
                            format!(
                                "not adoptable: {} '{}' ({}) is a local-edit",
                                item.kind, item.name, item.id
                            ),
                        );
                    }
                    result.conflicts.push(UpgradeConflict {
                        item,
                        conflict_kind: if reference.is_some() {
                            "local-edit"
                        } else {
                            "no-reference-copy"
                        }
                        .to_string(),
                    });
                }
            }
        }
    }
    for id in &options.adopt {
        let handled = result.adopted.iter().any(|i| &i.id == id)
            || result
                .notes
                .iter()
                .any(|n| n.starts_with("not adoptable") && n.contains(id.as_str()));
        if !handled {
            upgrade_note(
                &mut result,
                "adopt-nothing-to-adopt",
                format!("adopt {id}: nothing to adopt"),
            );
        }
    }
    let in_bundle: HashSet<_> = bundle.definitions.iter().map(identity).collect();
    result.removed_upstream = boundary_defs
        .iter()
        .filter(|b| !in_bundle.contains(&identity(b)))
        .map(upgrade_item)
        .collect();

    // ── RFC-044 requirement check: warnings only ─────────────────────────────
    if let Some(deps) = &bundle.package_dependencies {
        let req: crate::package_dependency_service::BundleRequirements = serde_json::from_value(
            serde_json::json!({"packageId": bundle.id, "packageDependencies": deps}),
        )
        .map_err(|e| invalid(format!("packageDependencies unreadable: {e}")))?;
        result.dependency_warnings = crate::package_dependency_service::check_bundle(store, &req)?
            .dependencies
            .into_iter()
            .filter(|d| !d.satisfied)
            .map(UpgradeDependencyWarning::from)
            .collect();
    }

    if options.dry_run {
        return Ok(result);
    }

    // ── Writes ───────────────────────────────────────────────────────────────
    let selector: PackageSelector = Some(boundary_path.clone());
    for (i, rel_path, act) in &acts {
        let def = &bundle.definitions[*i];
        if *act != Act::Repair {
            if let Some((dir, _)) = rel_path.rsplit_once('/') {
                store.ensure_instance_dir(&format!("{boundary_path}/{dir}"))?;
            }
            store.save_instance_json(&format!("{boundary_path}/{rel_path}"), &def.value)?;
            if *act == Act::New {
                store.add_definition_to_boundary(&selector, def.kind, rel_path)?;
            }
        }
        // The reference copy lives at the installed path, which may differ from the bundle's.
        write_ref_copy(store, &boundary_path, rel_path, &def.value)?;

        let Some(def_type) = to_definition_type(def.kind) else {
            if !summary.skipped_definitions.contains(rel_path) {
                summary.skipped_definitions.push(rel_path.clone());
            }
            continue;
        };
        let id = definition_id(def.kind, &def.value).unwrap_or_default();
        let version = definition_version(def.kind, &def.value);
        let list = import_records_mut(&mut summary, &def_type);
        // Replace, never append a duplicate; keep the original import time.
        let imported_at = list
            .iter()
            .find(|r| r.definition_id == id && r.version == version)
            .map_or_else(|| now.clone(), |r| r.imported_at.clone());
        // A repair/refresh keeps the existing record's local-edit provenance; only
        // what is missing is filled from a fresh record.
        let old = list
            .iter()
            .find(|r| r.definition_id == id && r.version == version)
            .cloned();
        list.retain(|r| !(r.definition_id == id && r.version == version));
        let mut record = import_record(bundle, def, def_type, id, &imported_at);
        if let Some(old) = old.filter(|_| *act == Act::Repair) {
            record.conflict_state = old.conflict_state.or(record.conflict_state);
            record.conflict_detected_at = old.conflict_detected_at;
            record.local_version = old.local_version;
            record.local_edited_at = old.local_edited_at;
        }
        list.push(record);
    }
    if !acts.is_empty() {
        let value = serde_json::to_value(&summary).map_err(|e| RepositoryError::Serialize {
            path: PathBuf::from(&summary_path),
            source: e,
        })?;
        store.ensure_instance_dir(&format!("{boundary_path}/.srs-import"))?;
        store.save_instance_json(&summary_path, &value)?;
    }
    if upgraded {
        crate::package_service::update_package_metadata(
            store,
            selector,
            crate::package_service::UpdatePackageMetadataInput {
                version: Some(bundle.version.clone()),
                ..Default::default()
            },
        )?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::memory::MemoryStore;

    /// srs-rust#863: install validates with exactly the loader's strictness —
    /// no looser (it would wave through a file `load_package()` then refuses,
    /// leaving the repo unloadable by the command that explains it) and no
    /// stricter.
    #[test]
    fn install_validation_rejects_a_key_the_loader_would_reject() {
        let mut doc = field_json("11111111-1111-4111-8111-111111111111", "f");
        doc["fieldType"] = serde_json::json!({"datatype": "string", "cardinality": "single"});
        doc.as_object_mut().unwrap().remove("valueType");
        validate_source_definition(DefinitionKind::Field, Path::new("f.json"), &doc)
            .expect("a clean field installs");

        doc["descriptionn"] = serde_json::json!("typo");
        let err = validate_source_definition(DefinitionKind::Field, Path::new("f.json"), &doc)
            .expect_err("a typo'd key must not install");
        assert!(format!("{err}").contains("descriptionn"), "{err}");
    }

    /// The typed parse is *added* to the key checks, not substituted for them:
    /// `FieldJson`/`TypeJson` read `namespace` as a plain `String`, so a blank
    /// one parses fine and only `require_str` has ever caught it.
    #[test]
    fn install_validation_still_rejects_a_blank_namespace() {
        let mut doc = field_json("11111111-1111-4111-8111-111111111111", "f");
        doc["fieldType"] = serde_json::json!({"datatype": "string", "cardinality": "single"});
        doc.as_object_mut().unwrap().remove("valueType");
        doc["namespace"] = serde_json::json!("   ");
        let err = validate_source_definition(DefinitionKind::Field, Path::new("f.json"), &doc)
            .expect_err("a blank namespace must not install");
        assert!(format!("{err}").contains("namespace"), "{err}");

        let mut t = serde_json::json!({
            "id": "22222222-2222-4222-8222-222222222222",
            "namespace": "", "name": "t", "version": 1,
            "description": "d", "fields": [],
            "createdAt": "2026-01-01T00:00:00Z"
        });
        let err = validate_source_definition(DefinitionKind::Type, Path::new("t.json"), &t)
            .expect_err("a blank namespace must not install");
        assert!(format!("{err}").contains("namespace"), "{err}");
        t["namespace"] = serde_json::json!("com.test");
        validate_source_definition(DefinitionKind::Type, Path::new("t.json"), &t)
            .expect("a clean type installs");
    }

    fn field_json(id: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "namespace": "com.ext.pkg",
            "name": name,
            "version": 1,
            "valueType": "string",
            "description": "A bundled field.",
            "createdAt": "2026-01-01T00:00:00Z"
        })
    }

    fn relation_type_json(id: &str, key: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "version": 1,
            "key": key,
            "namespace": "com.ext.pkg",
            "label": "Precedes",
            "description": "Source comes before target.",
            "category": "sequence",
            "createdAt": "2026-01-01T00:00:00Z"
        })
    }

    fn bundle() -> PackageSourceBundle {
        PackageSourceBundle {
            id: "ext-pkg-0001".to_string(),
            namespace: "com.ext.pkg".to_string(),
            name: "ext".to_string(),
            version: "1.0.0".to_string(),
            package_dependencies: None,
            readme: None,
            definitions: vec![
                PackageSourceDefinition {
                    kind: DefinitionKind::Field,
                    rel_path: "fields/alpha.json".to_string(),
                    value: field_json("00000000-0000-4000-8000-0000000000a1", "alpha"),
                },
                PackageSourceDefinition {
                    kind: DefinitionKind::Field,
                    rel_path: "fields/beta.json".to_string(),
                    value: field_json("00000000-0000-4000-8000-0000000000b1", "beta"),
                },
                PackageSourceDefinition {
                    kind: DefinitionKind::RelationType,
                    rel_path: "relation-types/precedes.json".to_string(),
                    value: relation_type_json("00000000-0000-4000-8000-0000000000c1", "precedes"),
                },
            ],
        }
    }

    #[test]
    fn memory_install_uses_default_boundary_and_counts() {
        let store = MemoryStore::default();
        let result =
            install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();
        assert_eq!(result.boundary_path, "packages/ext");
        assert_eq!(result.installed, 3);
        assert_eq!(result.skipped_identical, 0);
        assert!(result.conflicts.is_empty());

        // Boundary registered with the source package identity.
        let boundary = crate::store::RepositoryStore::load_package_boundary(
            &store,
            &Some("packages/ext".to_string()),
        )
        .unwrap();
        assert_eq!(boundary.id, "ext-pkg-0001");
        assert_eq!(boundary.field_paths.len(), 2);

        // The written boundary package.json must validate against its own
        // schema (srs-rust#933 red-then-green): no `upstreamPackage` stamp
        // (forbidden by `additionalProperties: false`), and every required
        // property (`$schema`, `title`, `description`, `status`, `createdAt`,
        // ...) present.
        let pkg_json =
            crate::store::RepositoryStore::load_instance_json(&store, "packages/ext/package.json")
                .unwrap();
        assert!(
            pkg_json.get("upstreamPackage").is_none(),
            "upstreamPackage must not be stamped onto a boundary package.json \
             (owner ruling srs#373 / srs-rust#824): {pkg_json:?}"
        );
        srs_schema::SchemaRegistry::global()
            .validate_by_id(srs_schema::PACKAGE_MANIFEST_SCHEMA_ID, &pkg_json)
            .expect("installed boundary package.json must validate against package-manifest.json");
    }

    #[test]
    fn memory_install_writes_import_summary_and_reference_copies() {
        let store = MemoryStore::default();
        let result =
            install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();

        // ImportSummary written at the canonical path.
        let summary_json = crate::store::RepositoryStore::load_instance_json(
            &store,
            "packages/ext/.srs-import/import-records.json",
        )
        .expect("import-records.json must exist after install");

        assert_eq!(
            summary_json["generatedAt"].as_str(),
            Some(result.installed_at.as_str())
        );
        assert_eq!(summary_json["fields"].as_array().unwrap().len(), 2);
        assert_eq!(summary_json["types"].as_array().unwrap().len(), 0);
        assert_eq!(summary_json["relationTypes"].as_array().unwrap().len(), 1);

        let field0 = &summary_json["fields"][0];
        assert_eq!(field0["sourcePackageId"].as_str(), Some("ext-pkg-0001"));
        assert_eq!(field0["sourcePackageName"].as_str(), Some("com.ext.pkg"));
        assert_eq!(field0["mode"].as_str(), Some("upstream-tracked"));
        assert_eq!(field0["definitionType"].as_str(), Some("field"));
        assert_eq!(field0["conflictState"].as_str(), Some("clean"));

        // Reference copies present alongside the installed files.
        let ref_alpha = crate::store::RepositoryStore::load_instance_json(
            &store,
            "packages/ext/.srs-import/refs/fields/alpha.json",
        )
        .expect("reference copy for alpha must exist");
        assert_eq!(
            ref_alpha["id"].as_str(),
            Some("00000000-0000-4000-8000-0000000000a1")
        );
    }

    #[test]
    fn memory_rerun_preserves_existing_import_summary() {
        let store = MemoryStore::default();
        let first =
            install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();
        // Second run: everything skipped-identical → Phase 5 is skipped (installed_total == 0).
        install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();

        // The summary from the first run is still there and unchanged.
        let summary_json = crate::store::RepositoryStore::load_instance_json(
            &store,
            "packages/ext/.srs-import/import-records.json",
        )
        .expect("import-records.json must survive re-run");
        assert_eq!(
            summary_json["generatedAt"].as_str(),
            Some(first.installed_at.as_str())
        );
        assert_eq!(summary_json["fields"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn memory_second_install_with_new_definitions_preserves_earlier_import_records() {
        // srs-rust#1206: a second install into the same boundary that adds a
        // genuinely new definition must not overwrite import-records.json with
        // only this run's records — the earlier installs' records must survive.
        let store = MemoryStore::default();
        let first =
            install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();
        assert_eq!(first.installed, 3);

        let mut second_bundle = bundle();
        second_bundle.definitions.push(PackageSourceDefinition {
            kind: DefinitionKind::Field,
            rel_path: "fields/gamma.json".to_string(),
            value: field_json("00000000-0000-4000-8000-0000000000c2", "gamma"),
        });
        let second =
            install_package_bundle(&store, &second_bundle, InstallBundleOptions::default())
                .unwrap();
        assert_eq!(second.installed, 1);
        assert_eq!(second.skipped_identical, 3);

        let summary_json = crate::store::RepositoryStore::load_instance_json(
            &store,
            "packages/ext/.srs-import/import-records.json",
        )
        .expect("import-records.json must exist after second install");

        // All 3 fields (2 original + 1 new) must be present, not just the new one.
        assert_eq!(summary_json["fields"].as_array().unwrap().len(), 3);
        assert_eq!(summary_json["relationTypes"].as_array().unwrap().len(), 1);

        let ids: Vec<&str> = summary_json["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["definitionId"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"00000000-0000-4000-8000-0000000000a1"));
        assert!(ids.contains(&"00000000-0000-4000-8000-0000000000b1"));
        assert!(ids.contains(&"00000000-0000-4000-8000-0000000000c2"));

        // Reference copies for the original definitions must still be there too.
        crate::store::RepositoryStore::load_instance_json(
            &store,
            "packages/ext/.srs-import/refs/fields/alpha.json",
        )
        .expect("reference copy for alpha must survive the second install");
    }

    fn corrupt_then_bundle_with_gamma(store: &MemoryStore) -> (&'static str, PackageSourceBundle) {
        install_package_bundle(store, &bundle(), InstallBundleOptions::default()).unwrap();
        let path = "packages/ext/.srs-import/import-records.json";
        crate::store::RepositoryStore::save_instance_json(
            store,
            path,
            &serde_json::json!({ "fields": "not-an-array" }),
        )
        .unwrap();
        let mut b = bundle();
        b.definitions.push(PackageSourceDefinition {
            kind: DefinitionKind::Field,
            rel_path: "fields/gamma.json".to_string(),
            value: field_json("00000000-0000-4000-8000-0000000000c2", "gamma"),
        });
        (path, b)
    }

    #[test]
    fn memory_corrupt_import_summary_fails_before_any_write() {
        let store = MemoryStore::default();
        let (path, second) = corrupt_then_bundle_with_gamma(&store);
        assert!(install_package_bundle(&store, &second, InstallBundleOptions::default()).is_err());
        let after = crate::store::RepositoryStore::load_instance_json(&store, path).unwrap();
        assert_eq!(after, serde_json::json!({ "fields": "not-an-array" }));
        assert!(
            crate::store::RepositoryStore::load_instance_json(
                &store,
                "packages/ext/fields/gamma.json"
            )
            .is_err(),
            "new definition must not be written when the summary is unparseable"
        );
    }

    #[test]
    fn memory_corrupt_import_summary_with_identical_rerun_is_noop_ok() {
        let store = MemoryStore::default();
        let (_, _) = corrupt_then_bundle_with_gamma(&store);
        let r = install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();
        assert_eq!(r.installed, 0);
    }

    #[test]
    fn memory_rerun_is_idempotent() {
        let store = MemoryStore::default();
        let first =
            install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();
        let second =
            install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();
        assert_eq!(second.installed, 0);
        assert_eq!(second.skipped_identical, 3);
        assert!(second.conflicts.is_empty());
        assert_eq!(second.installed_at, first.installed_at);
    }

    #[test]
    fn memory_flags_same_key_different_uuid_conflict() {
        let store = MemoryStore::default();
        let existing: srs_core::types::relation_type_definition::RelationTypeDefinition =
            serde_json::from_value(relation_type_json(
                "00000000-9999-4000-8000-000000000099",
                "precedes",
            ))
            .unwrap();
        crate::package_service::create_relation_type(&store, existing, None).unwrap();

        let result =
            install_package_bundle(&store, &bundle(), InstallBundleOptions::default()).unwrap();
        assert_eq!(result.installed, 2);
        assert_eq!(result.conflicts.len(), 1);
        assert_eq!(result.conflicts[0].kind, "relationType");
        assert_eq!(result.conflicts[0].key, "precedes");
        assert_eq!(
            result.conflicts[0].existing_id,
            "00000000-9999-4000-8000-000000000099"
        );
    }

    #[test]
    fn memory_strict_fails_on_conflict() {
        let store = MemoryStore::default();
        let existing: srs_core::types::relation_type_definition::RelationTypeDefinition =
            serde_json::from_value(relation_type_json(
                "00000000-9999-4000-8000-000000000099",
                "precedes",
            ))
            .unwrap();
        crate::package_service::create_relation_type(&store, existing, None).unwrap();

        let err = install_package_bundle(
            &store,
            &bundle(),
            InstallBundleOptions {
                boundary_path: None,
                strict: true,
            },
        )
        .unwrap_err();
        assert!(matches!(
            err,
            RepositoryError::PackageInstallConflicts { count: 1, .. }
        ));
        // No boundary written in strict failure.
        assert!(crate::store::RepositoryStore::load_package_boundary(
            &store,
            &Some("packages/ext".to_string())
        )
        .is_err());
    }

    #[test]
    fn memory_skips_identical_uuid_from_embedded_core() {
        // Ship a copy of an embedded-core field: same UUID → skipped, not duplicated.
        let core_field = &crate::core_package::core_package().fields[0];
        let mut b = bundle();
        b.definitions.push(PackageSourceDefinition {
            kind: DefinitionKind::Field,
            rel_path: "fields/core-copy.json".to_string(),
            value: serde_json::json!({
                "id": core_field.id,
                "namespace": core_field.namespace,
                "name": core_field.name,
                "version": core_field.version,
                "valueType": "string",
                "description": "embedded core copy",
                "createdAt": "2026-01-01T00:00:00Z"
            }),
        });

        let store = MemoryStore::default();
        let result = install_package_bundle(&store, &b, InstallBundleOptions::default()).unwrap();
        assert_eq!(result.installed, 3);
        assert_eq!(result.skipped_identical, 1);
        assert!(result.conflicts.is_empty());
    }

    #[test]
    fn memory_rejects_empty_metadata() {
        let store = MemoryStore::default();
        let mut b = bundle();
        b.name = "  ".to_string();
        let err = install_package_bundle(&store, &b, InstallBundleOptions::default()).unwrap_err();
        assert!(matches!(
            err,
            RepositoryError::InvalidRepositoryInitialization { .. }
        ));
    }
}
