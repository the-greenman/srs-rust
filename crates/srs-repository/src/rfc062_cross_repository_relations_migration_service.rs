//! `rfc062-cross-repository-relations` migration (srs-rust#1782, RFC-062 Change G), data-model
//! revision 12 -> 13.
//!
//! A re-stamp: a relation may now carry `sourceRepositoryId` or `targetRepositoryId`, and an
//! absent one keeps today's meaning, so no instance and no relation changes. It refuses, before
//! any write, a corpus below 13 that already carries either property: the revision-12 schema
//! never allowed them, so what they mean there is unknown.

use crate::error::RepositoryError;
use crate::field_type_migration_service::{
    DATA_MODEL_REVISION_KEY, RFC006_LIFECYCLE_STATE_IDENTITY_REVISION,
    RFC062_CROSS_REPOSITORY_RELATIONS_REVISION,
};
use crate::rfc052_root_container_migration_service::{
    framed, package_roots, raw_manifest, revision, write_bytes, write_manifest_raw,
};
use crate::store::RepositoryStore;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const MIGRATION_ID: &str = "rfc062-cross-repository-relations";

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rfc062Result {
    pub from_revision: u64,
    pub to_revision: u64,
    /// `true` when the corpus was already at revision 13: nothing was written.
    pub already_applied: bool,
    pub packages_stamped: usize,
}

/// `Needed` while the stamp is below 13.
pub fn migration_needed(store: &dyn RepositoryStore) -> bool {
    raw_manifest(store).is_ok_and(|m| revision(&m) < RFC062_CROSS_REPOSITORY_RELATIONS_REVISION)
}

/// The first relation file naming a repository, with the property it does it by.
fn carries_repository_id<'a>(
    files: impl IntoIterator<Item = (&'a String, &'a Vec<u8>)>,
) -> Option<(String, &'static str)> {
    files
        .into_iter()
        .filter(|(path, _)| path.starts_with("relations/"))
        .find_map(|(path, bytes)| {
            let file: Value = serde_json::from_slice(bytes).ok()?;
            // The retired collection form (before RFC-038) holds a list.
            let relations = match file.get("relations").and_then(Value::as_array) {
                Some(list) => list.iter().collect(),
                None => vec![&file],
            };
            ["sourceRepositoryId", "targetRepositoryId"]
                .into_iter()
                .find(|property| relations.iter().any(|r| r.get(property).is_some()))
                .map(|property| (path.clone(), property))
        })
}

/// Change G, [R8]: a `.srs` or `.srsj` below revision 13 whose relations already name a
/// repository is refused before anything is read into a store or written.
pub(crate) fn refuse_early_repository_ids<'a>(
    files: impl IntoIterator<Item = (&'a String, &'a Vec<u8>)>,
    declared: u64,
) -> Result<(), RepositoryError> {
    let to = RFC062_CROSS_REPOSITORY_RELATIONS_REVISION;
    if declared >= to {
        return Ok(());
    }
    match carries_repository_id(files) {
        None => Ok(()),
        Some((path, property)) => Err(RepositoryError::MigrationRefused {
            code: "revision-too-old",
            message: format!(
                "revision-too-old: {path} carries `{property}`, which needs dataModelRevision \
                 >= {to} (RFC-062); this document declares {declared}. Nothing was written"
            ),
        }),
    }
}

/// What this stamp reads: the manifest, the relations and the repository's own package files. Not
/// the archive enumeration, which refuses a repository that borrows a package from a folder
/// beside it (`"path": "../other/package"`). A borrowed package, by path or by symlink, is left
/// alone: the repository it lives in stamps it.
fn files_to_judge(
    store: &dyn RepositoryStore,
    manifest: &Value,
) -> Result<BTreeMap<String, Vec<u8>>, RepositoryError> {
    let mut files = BTreeMap::new();
    files.insert(
        "manifest.json".to_string(),
        store.load_manifest_raw_text()?.into_bytes(),
    );
    let packages = package_roots(manifest)
        .into_iter()
        .filter(|root| crate::vfs::ensure_contained(root).is_ok())
        .map(|root| format!("{root}/package.json"))
        .filter(|path| !store.path_has_symlink(path));
    for path in store
        .list_files_recursive("relations")
        .into_iter()
        .filter(|path| path.ends_with(".json"))
        .chain(packages)
    {
        match store.load_text_file(&path) {
            Ok(text) => files.insert(path, text.into_bytes()),
            Err(e) if e.is_not_found() => None,
            Err(e) => return Err(e),
        };
    }
    Ok(files)
}

pub fn migrate_rfc062_cross_repository_relations(
    store: &dyn RepositoryStore,
) -> Result<Rfc062Result, RepositoryError> {
    let manifest_raw = raw_manifest(store)?;
    let from_revision = revision(&manifest_raw);
    let to = RFC062_CROSS_REPOSITORY_RELATIONS_REVISION;
    let mut result = Rfc062Result {
        from_revision,
        to_revision: to,
        ..Default::default()
    };
    if from_revision >= to {
        result.already_applied = true;
        return Ok(result);
    }
    let required = RFC006_LIFECYCLE_STATE_IDENTITY_REVISION;
    if from_revision < required {
        return Err(RepositoryError::InvalidSnapshotData {
            message: format!(
                "{MIGRATION_ID} migration requires data-model revision >= {required} (found \
                 {from_revision}): run `srs repo apply-migration --id \
                 rfc006-lifecycle-state-identity` first (RFC-006 Revision 9, migration #12)"
            ),
        });
    }

    let files = files_to_judge(store, &manifest_raw)?;
    if let Some((path, property)) = carries_repository_id(&files) {
        // Change G: the closed-schema diagnostic this is below revision 13.
        return Err(RepositoryError::SchemaValidation {
            message: format!(
                "additional property '{property}' is not allowed below dataModelRevision {to}; \
                 {MIGRATION_ID} refused the corpus and wrote nothing"
            ),
            path: path.into(),
        });
    }

    // Every package file is parsed before the first write: one skipped here would stay at the
    // old revision for good, since a re-run finds the manifest already moved.
    let mut packages = BTreeMap::new();
    for root in package_roots(&manifest_raw) {
        let path = format!("{root}/package.json");
        if let Some(bytes) = files.get(&path) {
            let package: Value =
                serde_json::from_slice(bytes).map_err(|source| RepositoryError::Serialize {
                    path: path.clone().into(),
                    source,
                })?;
            packages.insert(path, package);
        }
    }

    // The manifest goes last: until it is written the corpus is still revision 12, and a re-run
    // completes a half-applied one.
    for (path, mut package) in packages {
        if package
            .get(DATA_MODEL_REVISION_KEY)
            .is_some_and(|r| r != &json!(to))
        {
            package[DATA_MODEL_REVISION_KEY] = json!(to);
            write_bytes(store, &path, &framed(files.get(&path), &package)?)?;
            result.packages_stamped += 1;
        }
    }
    let mut manifest = manifest_raw;
    manifest[DATA_MODEL_REVISION_KEY] = json!(to);
    let bytes = framed(files.get("manifest.json"), &manifest)?;
    write_manifest_raw(store, &manifest, &bytes)?;
    Ok(result)
}
