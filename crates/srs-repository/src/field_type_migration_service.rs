//! RFC-032 migration #1 — `valueType` → `fieldType` (data-model revision 0 → 1).
//!
//! RFC-033 [R6] registers RFC-032's transform as **migration #1**
//! (`fromRevision: 0`, `toRevision: 1`) and requires it to stamp
//! `dataModelRevision: 1` on apply. This module is that migration.
//!
//! The transform itself lives in `srs-core`
//! ([`FieldType::from_legacy`](srs_core::types::field::FieldType::from_legacy))
//! and is applied on **load** by `field_json`, so a revision-0 repository is
//! already readable. Applying the migration is therefore a **persistence** step:
//! re-serialize every Field in the current model and stamp the manifest, so the
//! files on disk say what the engine already believes.
//!
//! Idempotent: re-running on a stamped repository is a no-op.

use crate::error::RepositoryError;
use crate::package_service::update_field_for_migration;
use crate::store::RepositoryStore;
use serde::Serialize;

/// The data-model generation this build writes.
/// The revision this build reads and writes — RFC-062: a relation may name a record in another
/// repository (migration #13, `rfc062-cross-repository-relations`; a pure re-stamp). Revision 12
/// is RFC-006 Revision 9: every lifecycle state carries
/// `id`, `version` and `namespace` (migration #12, `rfc006-lifecycle-state-identity`). Revision 11
/// is RFC-051: each container is stored as a
/// directory of a one-line head and one one-line entry file per member (migration #11,
/// `rfc051-container-entries`). Revision 10 is RFC-052: the root container is
/// stored in the container set and the manifest names it by `rootContainerId`
/// (migration #10, `rfc052-root-container`). Revision 9 is RFC-046 actor
/// provenance (`createdBy` on Record, Note and Relation; a pure re-stamp).
/// Revision 8 is RFC-043's ordered container entries; the SectionSource ->
/// DiscoveryQuery collapse + ExportConfig unification (migration #7:
/// srs-rust#924, srs#525, `rfc-decision-cce3c00e`, `rfc-decision-9ee14517`).
/// The Composition rename + semanticObjectType collapse + packageDependencies
/// fold is revision 6; the substrate escape-bag rename `properties` -> `meta`
/// is revision 5; Tier 1 (TypedRecord) retirement is revision 4; RFC-040's
/// metamodel v1.1.0 engine sync is revision 3; RFC-039's carrier model is
/// revision 2; RFC-032's fieldType model is revision 1.
pub const CURRENT_DATA_MODEL_REVISION: u64 = 13;
/// The revision the RFC-032 `field-type` migration produces.
pub const FIELD_TYPE_REVISION: u64 = 1;
/// The revision RFC-040's metamodel v1.1.0 engine sync produces. This is
/// migration #3 (revision 2 -> 3). Unlike #1/#2 it stamps only — the RFC-040
/// train's construct retirals (`Field.defaultValue`/`deprecatedAt`,
/// `SourceReference.relationType`, `SectionSource.fixed-instances`/
/// `relation-query`, ...) are enforced unconditionally by the loader/schema
/// regardless of the stamped revision (srs decision 4f1e12e5 family), so a
/// repository that still loads successfully already carries none of them —
/// there is no content left to rewrite, only the generation number to record.
pub const METAMODEL_V1_1_0_REVISION: u64 = 3;
/// The revision Tier 1 (TypedRecord) retirement produces. This is migration
/// #4 (revision 3 -> 4), per srs#448 (rfc-decision-53635966) / srs PR #505.
/// Unlike #3, Tier-1 content was not rejected unconditionally by the loader
/// when this migration first landed (srs-rust#883) — a `typed-record.json`
/// instance still loaded fine — so this migration was never a pure re-stamp:
/// it verifies the repository carries zero Tier-1 instances (the same corpus
/// attestation #505 made for the spec repo) and aborts, rather than silently
/// stamping a false claim, if any remain.
///
/// **srs-rust#888 (the deferred code-removal pass):** the raw-JSON Tier-1
/// handling code paths #883 deliberately kept live (catalog classification,
/// discovery, text projection, container-view) are now removed — Tier-1 is no
/// longer an admissible catalog shape **at any revision**, not just at
/// revision >= 4. The min-supported-revision consequence (ADR-048 rule 1):
/// `CURRENT_DATA_MODEL_REVISION` does not change and every revision 0..=5
/// still loads — this is a *content*-shape floor, not a revision floor. A
/// repository at any revision that still carries real Tier-1 content now
/// fails the checked catalog seam ([R24], `store.catalog()`) for every
/// ordinary command, repository-wide, the moment such a file exists anywhere
/// in the tree. The two sanctioned readers of that leftover content are
/// `repo validate` (the ADR-045 unchecked seam surfaces it as a diagnostic
/// naming the file) and this migration (`migrate_tier1_removal`, same
/// unchecked seam) — there is no third, more tolerant path, by design.
pub const TIER1_REMOVAL_REVISION: u64 = 4;
/// The revision the substrate `properties` -> `meta` rename produces. This is
/// migration #5 (revision 4 -> 5), per srs#433 (rfc-decision-6fc7e142,
/// rfc-decision-628cf6c4) / srs PR #510. Unlike #3/#4 this migration is a
/// real content transform, not a re-stamp or a content-count guard: the
/// `srs-core` structs read either key (serde `alias`) but always write
/// `meta`, so applying this migration means re-persisting every
/// repository-owned `Term`, `RelationTypeDefinition`, standalone `Lifecycle`
/// (its `LifecycleState`/`LifecycleTransition` entries), and `Type` carrying
/// an inline `lifecycle` — which rewrites any lingering `properties` key to
/// `meta` on disk. Idempotent: a definition already using `meta` reproduces
/// byte for byte.
pub const SUBSTRATE_META_REVISION: u64 = 5;
/// The revision the `composition-cutover` migration produces. This is
/// migration #6 (revision 5 -> 6), per srs-rust#910/#873 (srs#523/#524,
/// `rfc-decision-92d2da05`, `rfc-decision-c8704763`) — the one shared stamp
/// for three riders composed in a single first-party cutover (RFC-038/039
/// precedent, "no 6-then-7"): the `DocumentView` -> `Composition` rename
/// (schema, directory/file, `$schema` pointer, `manifest.renderedPresentations`
/// key), the `semanticObjectType` collapse (`RecordType`, `SectionSource.type-query`,
/// `RelationTypeDefinition`'s E4 constraints), and the `dependencyRefs` ->
/// `packageDependencies` fold (srs-rust#873). A real content transform, like
/// #2/#5: none of these renames carry a serde alias, so an un-migrated rev-5
/// document fails the checked catalog outright ([R24]) rather than loading
/// through a tolerant path — this migration is the only sanctioned reader of
/// the old shapes, via the raw file tree (ADR-045-style repair seam), same as
/// `rfc038-storage`.
pub const COMPOSITION_CUTOVER_REVISION: u64 = 6;
/// The revision the `discovery-query-cutover` migration produces. This is
/// migration #7 (revision 6 -> 7), per srs-rust#924 (srs#525,
/// `rfc-decision-cce3c00e`, `rfc-decision-9ee14517`): `SectionSource.type-query`
/// retired in favor of `discovery-query` (the one structured query mechanism,
/// ext:discovery, plus `containerIds`/`containerScope` arrangement layered on
/// top), and `Composition`/`View` unified onto one shared `ExportConfig` shape
/// — `Composition`'s own inline `format`/`preamble` retired in its favor. A
/// real content transform, like #2/#5/#6: neither rename carries a serde
/// alias, so an un-migrated rev-6 document fails the checked catalog outright
/// ([R24]) rather than loading through a tolerant path — this migration is the
/// only sanctioned reader of the old shapes, via the raw file tree
/// (ADR-045-style repair seam), same as `composition-cutover`.
pub const DISCOVERY_QUERY_CUTOVER_REVISION: u64 = 7;

/// The revision the RFC-043 `rfc043-container-entries` migration produces (migration #8:
/// container members become ordered entries; `rootInstanceIds` and `memberOrder` removed).
pub const RFC043_CONTAINER_ENTRIES_REVISION: u64 = 8;

/// The revision the RFC-046 `rfc046-actor-provenance` migration produces (migration #9:
/// a pure re-stamp — no existing instance carries `createdBy`, so no data changes).
pub const RFC046_ACTOR_PROVENANCE_REVISION: u64 = 9;

/// The revision the RFC-052 `rfc052-root-container` migration produces (migration #10: the
/// root container moves from `manifest.container` to `containers/<containerId>.json` and the
/// manifest names it by `rootContainerId`).
pub const RFC052_ROOT_CONTAINER_REVISION: u64 = 10;

/// The revision the RFC-051 `rfc051-container-entries` migration produces (migration #11:
/// each Container is stored as a directory of a one-line head and one one-line entry file per
/// member, `containers/<containerId>/{container.json,entries/<instanceId>.json}`).
pub const RFC051_CONTAINER_ENTRIES_REVISION: u64 = 11;

/// The revision the RFC-006 Revision 9 `rfc006-lifecycle-state-identity` migration produces
/// (migration #12: every lifecycle state carries `id`, `version` and `namespace`, [S1]/[S2]).
pub const RFC006_LIFECYCLE_STATE_IDENTITY_REVISION: u64 = 12;

/// The revision the RFC-062 `rfc062-cross-repository-relations` migration produces (migration
/// #13: a relation may carry `sourceRepositoryId` or `targetRepositoryId`).
pub const RFC062_CROSS_REPOSITORY_RELATIONS_REVISION: u64 = 13;

/// The manifest property carrying the generation stamp (RFC-033 [R6] / #265).
pub const DATA_MODEL_REVISION_KEY: &str = "dataModelRevision";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldTypeMigrationResult {
    /// Repository-owned Fields rewritten in the current model.
    pub fields_migrated: usize,
    /// Fields skipped because this repository does not own them — the embedded
    /// core package is merged in at load (ADR-025) and is not ours to rewrite.
    pub fields_skipped_not_owned: usize,
    /// The revision the repository carried before this run (absent ⇒ 0).
    pub from_revision: u64,
    /// The revision stamped on the manifest.
    pub to_revision: u64,
}

/// Read a repository's declared data-model generation. Absent ⇒ 0 (RFC-033 [R6]).
pub fn data_model_revision(store: &dyn RepositoryStore) -> Result<u64, RepositoryError> {
    match store.load_manifest() {
        Ok(manifest) => Ok(manifest
            .extra
            .get(DATA_MODEL_REVISION_KEY)
            .and_then(|v| v.as_u64())
            .unwrap_or(0)),
        // A manifest refused by the load gate (an embedded root below revision 10, RFC-052
        // [R7]) or one that does not parse: the stamp is still readable from the raw text, so
        // the migration ladder and `repo migrations` keep working on it.
        Err(
            RepositoryError::ManifestParse { .. }
            | RepositoryError::ContainerMigrationNeeded { .. },
        ) => {
            let text = store.load_manifest_raw_text()?;
            let raw: serde_json::Value =
                serde_json::from_str(&text).map_err(|source| RepositoryError::ManifestParse {
                    path: std::path::PathBuf::from("manifest.json"),
                    source,
                })?;
            Ok(raw
                .get(DATA_MODEL_REVISION_KEY)
                .and_then(|v| v.as_u64())
                .unwrap_or(0))
        }
        Err(e) => Err(e),
    }
}

/// Whether this repository still needs migration #1.
pub fn migration_needed(store: &dyn RepositoryStore) -> Result<bool, RepositoryError> {
    Ok(data_model_revision(store)? < FIELD_TYPE_REVISION)
}

/// Apply migration #1: persist every Field in the `fieldType` model and stamp
/// `dataModelRevision: 1`.
///
/// Fields are read through the loader, which has already upgraded any
/// revision-0 document in memory; writing them back is what makes the upgrade
/// durable. Rewriting an already-current Field reproduces its content byte for
/// byte, so the migration is idempotent whether or not the stamp is present.
pub fn migrate_field_types(
    store: &dyn RepositoryStore,
) -> Result<FieldTypeMigrationResult, RepositoryError> {
    let from_revision = data_model_revision(store)?;
    let package = store.load_package()?;
    let assignment_lists = assignment_level_list_field_ids(store);

    let mut fields_migrated = 0usize;
    let mut fields_skipped_not_owned = 0usize;

    for field in &package.fields {
        // Core-package fields are merged in from the embedded bundle (ADR-025)
        // and are not owned by this repository — migrating them here would
        // write a copy the repo never declared.
        if store.field_owner(&field.id, None)?.is_none() {
            fields_skipped_not_owned += 1;
            continue;
        }
        let mut field = field.clone();
        // RFC-032 Rev 6 errata (a): list-ness expressed only on a FieldAssignment becomes
        // `cardinality: "list"` here, before `rfc039-carrier` strips the evidence.
        if assignment_lists.contains(&field.id) {
            field.field_type.cardinality = Some(srs_core::types::field_type::Cardinality::List);
        }
        update_field_for_migration(store, field)?;
        fields_migrated += 1;
    }

    stamp_data_model_revision(store, FIELD_TYPE_REVISION)?;

    Ok(FieldTypeMigrationResult {
        fields_migrated,
        fields_skipped_not_owned,
        from_revision,
        to_revision: FIELD_TYPE_REVISION,
    })
}

/// Ids of Fields that some Type assigns with `repeatable: true` (or a deprecated
/// `minItems`/`maxItems`), on a top-level assignment or inside a `fieldGroups` entry.
///
/// The Type loader drops the retired trio (RFC-039 [R7]), so this reads the raw Type files of
/// every package root. Mirrors `opts.repeatable` in the spec's `rfc-032-fieldtype.mjs`.
fn assignment_level_list_field_ids(
    store: &dyn RepositoryStore,
) -> std::collections::HashSet<String> {
    use serde_json::Value;
    let mut roots: Vec<String> = vec!["package".to_string()];
    if let Ok(manifest) = store.load_manifest() {
        for r in manifest
            .extra
            .get("packageRefs")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            if r.get("mode").and_then(|m| m.as_str()) == Some("local") {
                if let Some(path) = r.get("path").and_then(|p| p.as_str()) {
                    roots.push(path.to_string());
                }
            }
        }
    }
    let marks_list = |fa: &Value| {
        fa.get("repeatable").and_then(|v| v.as_bool()) == Some(true)
            || fa.get("minItems").is_some_and(|v| !v.is_null())
            || fa.get("maxItems").is_some_and(|v| !v.is_null())
    };
    let mut ids = std::collections::HashSet::new();
    for root in &roots {
        let Ok(index) = store.load_instance_json(&format!("{root}/package.json")) else {
            continue;
        };
        for rel in index
            .get("types")
            .and_then(|t| t.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
        {
            let Ok(doc) = store.load_instance_json(&format!("{root}/{rel}")) else {
                continue;
            };
            let groups = doc
                .get("fieldGroups")
                .and_then(|g| g.as_array())
                .into_iter()
                .flatten()
                .filter_map(|g| g.get("fields").and_then(|f| f.as_array()))
                .flatten();
            let top = doc
                .get("fields")
                .and_then(|f| f.as_array())
                .into_iter()
                .flatten();
            for fa in top.chain(groups) {
                if marks_list(fa) {
                    if let Some(id) = fa.get("fieldId").and_then(|v| v.as_str()) {
                        ids.insert(id.to_string());
                    }
                }
            }
        }
    }
    ids
}

/// Write `dataModelRevision: <revision>` onto the manifest, preserving every
/// other property.
pub fn stamp_data_model_revision(
    store: &dyn RepositoryStore,
    revision: u64,
) -> Result<(), RepositoryError> {
    let mut manifest = store.load_manifest()?;
    manifest.extra.insert(
        DATA_MODEL_REVISION_KEY.to_string(),
        serde_json::json!(revision),
    );
    store.save_manifest(&manifest)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetamodelV1_1_0MigrationResult {
    /// The revision the repository carried before this run.
    pub from_revision: u64,
    /// The revision stamped on the manifest (`METAMODEL_V1_1_0_REVISION`).
    pub to_revision: u64,
}

/// Whether this repository still needs migration #3.
pub fn metamodel_v1_1_0_migration_needed(
    store: &dyn RepositoryStore,
) -> Result<bool, RepositoryError> {
    Ok(data_model_revision(store)? < METAMODEL_V1_1_0_REVISION)
}

/// Apply migration #3: stamp `dataModelRevision: 3`.
///
/// A pure re-stamp — see `METAMODEL_V1_1_0_REVISION`'s doc comment for why no
/// content rewrite is needed. Requires the RFC-039 carrier migration (#2) to
/// have run first, so the ladder is climbed in order like #1/#2.
pub fn migrate_metamodel_v1_1_0(
    store: &dyn RepositoryStore,
) -> Result<MetamodelV1_1_0MigrationResult, RepositoryError> {
    let from_revision = data_model_revision(store)?;
    let required = crate::rfc039_carrier_migration_service::CARRIER_REVISION;
    if from_revision < required {
        return Err(RepositoryError::InvalidSnapshotData {
            message: format!(
                "metamodel-v1-1-0 migration requires data-model revision >= {required} \
                 (found {from_revision}): run `srs repo apply-migration --id rfc039-carrier` first \
                 (RFC-039, migration #2)"
            ),
        });
    }
    stamp_data_model_revision(store, METAMODEL_V1_1_0_REVISION)?;
    Ok(MetamodelV1_1_0MigrationResult {
        from_revision,
        to_revision: METAMODEL_V1_1_0_REVISION,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tier1RemovalMigrationResult {
    /// The revision the repository carried before this run.
    pub from_revision: u64,
    /// The revision stamped on the manifest (`TIER1_REMOVAL_REVISION`).
    pub to_revision: u64,
}

/// Whether this repository still needs migration #4.
pub fn tier1_removal_migration_needed(
    store: &dyn RepositoryStore,
) -> Result<bool, RepositoryError> {
    Ok(data_model_revision(store)? < TIER1_REMOVAL_REVISION)
}

/// Apply migration #4: retire Tier 1 (TypedRecord) and stamp
/// `dataModelRevision: 4`.
///
/// Requires migration #3 to have run first (ladder order, as #1/#2/#3).
/// Then verifies the repository carries zero Tier-1 instances — every
/// real corpus checked for srs PR #505 had none (Tier 1 was specified but
/// never instantiated outside test fixtures) — and aborts rather than
/// stamp a false claim if any are found. A repository with real Tier-1
/// content must graduate each one to a Tier-2 Record (`note graduate`'s
/// Tier-2 counterpart, or an equivalent authored Record) before this
/// migration can apply; this migration does not do that conversion for
/// you, since it would be a content decision (a Type + field mapping),
/// not a mechanical re-stamp.
///
/// **srs-rust#888 consequence:** Tier 1 (TypedRecord) is no longer an
/// admissible catalog shape at all — the code-removal pass that retired
/// `catalog::classify_instance_candidate`'s `TypedRecord` branch means a
/// repository that still carries real Tier-1 content now fails the
/// **checked** catalog seam ([R24] fatality, `store.catalog()`) for *every*
/// ordinary command, not just this one. This migration therefore reads the
/// **unchecked** seam instead (`store.catalog_unchecked()`, ADR-045's
/// repair path — the same one `repo validate` uses), so it remains usable
/// on exactly the repository it exists to unblock. Detection no longer
/// keys on `CatalogEntry.tier == Some(1)` (nothing classifies into that tier
/// any more — the count would always read zero, a false-clean result); it
/// instead counts `[R8] SHAPE_NO_MATCH` diagnostics located under a reserved
/// instance root (`catalog::INSTANCE_ROOT_NAMES`) — the population that,
/// with Tier 1 retired, can now only be residual Tier-1 (or otherwise
/// unclassifiable) content.
pub fn migrate_tier1_removal(
    store: &dyn RepositoryStore,
) -> Result<Tier1RemovalMigrationResult, RepositoryError> {
    let from_revision = data_model_revision(store)?;
    let required = METAMODEL_V1_1_0_REVISION;
    if from_revision < required {
        return Err(RepositoryError::InvalidSnapshotData {
            message: format!(
                "tier1-removal migration requires data-model revision >= {required} \
                 (found {from_revision}): run `srs repo apply-migration --id metamodel-v1-1-0` \
                 first (migration #3)"
            ),
        });
    }

    let catalog = store.catalog_unchecked()?;
    let leftover_locators: Vec<String> = catalog
        .diagnostics
        .iter()
        .filter(|d| d.code == crate::catalog::codes::SHAPE_NO_MATCH)
        .flat_map(|d| d.locators.iter().cloned())
        .filter(|locator| {
            locator
                .split('/')
                .any(|seg| crate::catalog::INSTANCE_ROOT_NAMES.contains(&seg))
        })
        .collect();
    if !leftover_locators.is_empty() {
        return Err(RepositoryError::InvalidSnapshotData {
            message: format!(
                "tier1-removal migration cannot apply: {} instance(s) under a reserved \
                 location no longer classify as Note or Record ({}). Tier 1 (TypedRecord) \
                 is retired (srs#448, rfc-decision-53635966) — graduate each one to a \
                 Tier-2 Record (or otherwise remove it) before running this migration.",
                leftover_locators.len(),
                leftover_locators.join(", ")
            ),
        });
    }

    stamp_data_model_revision(store, TIER1_REMOVAL_REVISION)?;
    Ok(Tier1RemovalMigrationResult {
        from_revision,
        to_revision: TIER1_REMOVAL_REVISION,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubstratePropertiesToMetaMigrationResult {
    /// Repository-owned RelationTypeDefinitions rewritten.
    pub relation_types_migrated: usize,
    /// RelationTypeDefinitions skipped because this repository does not own
    /// them (embedded core package, ADR-025).
    pub relation_types_skipped_not_owned: usize,
    /// Repository-owned Vocabularies rewritten (each carries zero or more Terms).
    pub vocabularies_migrated: usize,
    /// Vocabularies skipped because this repository does not own them.
    pub vocabularies_skipped_not_owned: usize,
    /// Repository-owned standalone Lifecycles rewritten.
    pub lifecycles_migrated: usize,
    /// Standalone Lifecycles skipped because this repository does not own them.
    pub lifecycles_skipped_not_owned: usize,
    /// Repository-owned Types carrying an inline `lifecycle` facet rewritten.
    pub types_with_inline_lifecycle_migrated: usize,
    /// Types with an inline `lifecycle` facet skipped because not owned.
    pub types_with_inline_lifecycle_skipped_not_owned: usize,
    /// The revision the repository carried before this run.
    pub from_revision: u64,
    /// The revision stamped on the manifest (`SUBSTRATE_META_REVISION`).
    pub to_revision: u64,
}

/// Whether this repository still needs migration #5.
pub fn substrate_properties_to_meta_migration_needed(
    store: &dyn RepositoryStore,
) -> Result<bool, RepositoryError> {
    Ok(data_model_revision(store)? < SUBSTRATE_META_REVISION)
}

/// Whether this repository still needs migration #6 (`composition-cutover`).
pub fn composition_cutover_migration_needed(
    store: &dyn RepositoryStore,
) -> Result<bool, RepositoryError> {
    Ok(data_model_revision(store)? < COMPOSITION_CUTOVER_REVISION)
}

/// Whether this repository still needs migration #9 (RFC-046).
pub fn rfc046_actor_provenance_migration_needed(
    store: &dyn RepositoryStore,
) -> Result<bool, RepositoryError> {
    Ok(data_model_revision(store)? < RFC046_ACTOR_PROVENANCE_REVISION)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rfc046ActorProvenanceMigrationResult {
    pub from_revision: u64,
    pub to_revision: u64,
}

/// Apply migration #9 (RFC-046 [R10]): re-stamp `dataModelRevision: 9`. Changes no
/// instance data — no pre-9 instance carries `createdBy` — and preserves every
/// existing instance exactly ([R6]). Requires revision 8 (`rfc043-container-entries`).
pub fn migrate_rfc046_actor_provenance(
    store: &dyn RepositoryStore,
) -> Result<Rfc046ActorProvenanceMigrationResult, RepositoryError> {
    let from_revision = data_model_revision(store)?;
    let required = RFC043_CONTAINER_ENTRIES_REVISION;
    if from_revision < required {
        return Err(RepositoryError::InvalidSnapshotData {
            message: format!(
                "rfc046-actor-provenance migration requires data-model revision >= {required} \
                 (found {from_revision}): run `srs repo apply-migration --id \
                 rfc043-container-entries` first (RFC-043, migration #8)"
            ),
        });
    }
    if from_revision < RFC046_ACTOR_PROVENANCE_REVISION {
        stamp_data_model_revision(store, RFC046_ACTOR_PROVENANCE_REVISION)?;
    }
    Ok(Rfc046ActorProvenanceMigrationResult {
        from_revision,
        to_revision: RFC046_ACTOR_PROVENANCE_REVISION,
    })
}

/// Whether this repository still needs migration #8 (RFC-043).
pub fn rfc043_container_entries_migration_needed(
    store: &dyn RepositoryStore,
) -> Result<bool, RepositoryError> {
    Ok(crate::rfc043_container_entries_migration_service::migration_needed(store))
}

/// Whether this repository still needs migration #7.
pub fn discovery_query_cutover_migration_needed(
    store: &dyn RepositoryStore,
) -> Result<bool, RepositoryError> {
    Ok(data_model_revision(store)? < DISCOVERY_QUERY_CUTOVER_REVISION)
}

/// Apply migration #5: rename the substrate escape bag `properties` -> `meta`
/// on every repository-owned `Term`, `RelationTypeDefinition`, standalone
/// `Lifecycle`, and `Type` with an inline `lifecycle` facet, then stamp
/// `dataModelRevision: 5`.
///
/// The typed model already reads either key (serde `alias`) and always
/// serializes `meta` — so, like migration #1, applying this migration is a
/// **persistence** step: read every owned definition through the loader
/// (which has already upgraded any lingering `properties` key in memory) and
/// write it back, making the rename durable on disk. A definition with no
/// escape bag at all, or one already keyed `meta`, reproduces byte for byte.
///
/// Requires migration #4 (tier1-removal) to have run first (ladder order).
pub fn migrate_substrate_properties_to_meta(
    store: &dyn RepositoryStore,
) -> Result<SubstratePropertiesToMetaMigrationResult, RepositoryError> {
    let from_revision = data_model_revision(store)?;
    let required = TIER1_REMOVAL_REVISION;
    if from_revision < required {
        return Err(RepositoryError::InvalidSnapshotData {
            message: format!(
                "substrate-properties-to-meta migration requires data-model revision >= \
                 {required} (found {from_revision}): run `srs repo apply-migration --id \
                 tier1-removal` first (migration #4)"
            ),
        });
    }

    let package = store.load_package()?;

    let mut relation_types_migrated = 0usize;
    let mut relation_types_skipped_not_owned = 0usize;
    for rtd in &package.relation_type_definitions {
        if crate::package_service::find_relation_type_path(store, &rtd.id)?.is_none() {
            relation_types_skipped_not_owned += 1;
            continue;
        }
        crate::package_service::update_relation_type(store, rtd.clone())?;
        relation_types_migrated += 1;
    }

    let mut vocabularies_migrated = 0usize;
    let mut vocabularies_skipped_not_owned = 0usize;
    for vocabulary in &package.vocabularies {
        match store.update_vocabulary(vocabulary) {
            Ok(()) => vocabularies_migrated += 1,
            Err(RepositoryError::NotFound { .. }) => vocabularies_skipped_not_owned += 1,
            Err(e) => return Err(e),
        }
    }

    let mut lifecycles_migrated = 0usize;
    let mut lifecycles_skipped_not_owned = 0usize;
    for lifecycle in &package.lifecycles {
        match store.update_lifecycle(lifecycle) {
            Ok(()) => lifecycles_migrated += 1,
            Err(RepositoryError::LifecycleNotFound { .. }) => lifecycles_skipped_not_owned += 1,
            Err(e) => return Err(e),
        }
    }

    let mut types_with_inline_lifecycle_migrated = 0usize;
    let mut types_with_inline_lifecycle_skipped_not_owned = 0usize;
    for record_type in &package.record_types {
        if record_type.lifecycle.is_none() {
            // No inline `Type.lifecycle` facet — nothing on this Type carries
            // the substrate escape bag.
            continue;
        }
        if crate::package_service::find_type_path(store, &record_type.id, None)?.is_none() {
            types_with_inline_lifecycle_skipped_not_owned += 1;
            continue;
        }
        crate::package_service::update_type_for_migration(store, record_type.clone())?;
        types_with_inline_lifecycle_migrated += 1;
    }

    stamp_data_model_revision(store, SUBSTRATE_META_REVISION)?;

    Ok(SubstratePropertiesToMetaMigrationResult {
        relation_types_migrated,
        relation_types_skipped_not_owned,
        vocabularies_migrated,
        vocabularies_skipped_not_owned,
        lifecycles_migrated,
        lifecycles_skipped_not_owned,
        types_with_inline_lifecycle_migrated,
        types_with_inline_lifecycle_skipped_not_owned,
        from_revision,
        to_revision: SUBSTRATE_META_REVISION,
    })
}

#[cfg(test)]
mod substrate_properties_to_meta_tests {
    use super::*;
    use crate::store::FileStore;

    /// Real file-tree fixture: a rev-4 repository whose single owned
    /// `RelationTypeDefinition` still carries the pre-rename `properties` key
    /// on disk, verbatim (not round-tripped through the typed model first —
    /// this is what a genuinely pre-#510 repository looks like).
    fn rev4_repo_with_legacy_properties_relation_type() -> tempfile::TempDir {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".srs")).unwrap();
        std::fs::write(
            temp.path().join("manifest.json"),
            serde_json::json!({
                "repositoryId": "00000000-0000-4000-8000-000000000001",
                "dataModelRevision": 4
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(temp.path().join("package/relation-types")).unwrap();
        std::fs::write(
            temp.path().join("package/package.json"),
            serde_json::json!({
                "id": "pkg",
                "namespace": "com.test",
                "name": "test",
                "version": "1.0.0",
                "fields": [],
                "types": [],
                "relationTypes": ["relation-types/probe.json"]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            temp.path().join("package/relation-types/probe.json"),
            serde_json::json!({
                "id": "a1000001-0000-4000-b000-000000000099",
                "version": 1,
                "relationType": "com.test/probe",
                "namespace": "com.test",
                "label": "Probe",
                "description": "A probe relation type.",
                "category": "association",
                "createdAt": "2026-01-01T00:00:00Z",
                "properties": {"color": "blue"}
            })
            .to_string(),
        )
        .unwrap();
        temp
    }

    #[test]
    fn substrate_properties_to_meta_requires_tier1_removal_first() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".srs")).unwrap();
        std::fs::write(
            temp.path().join("manifest.json"),
            serde_json::json!({
                "repositoryId": "00000000-0000-4000-8000-000000000002",
                "dataModelRevision": 3
            })
            .to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(temp.path().join("package")).unwrap();
        std::fs::write(
            temp.path().join("package/package.json"),
            serde_json::json!({
                "id": "pkg", "namespace": "com.test", "name": "test", "version": "1.0.0",
                "fields": [], "types": []
            })
            .to_string(),
        )
        .unwrap();
        let store = FileStore::new(temp.path());
        let err = migrate_substrate_properties_to_meta(&store).unwrap_err();
        assert_eq!(err.code(), "invalid-snapshot-data"); // generic bucket code: the message check below is the discriminator
        assert!(
            err.to_string().contains("tier1-removal"),
            "must name the missing prerequisite migration, got: {err}"
        );
        assert_eq!(data_model_revision(&store).unwrap(), 3);
    }

    /// Red-then-green proof for srs-rust#894: before the migration, the raw
    /// file on disk carries the legacy `properties` key and the manifest is
    /// stamped `dataModelRevision: 4`. Reverting `SUBSTRATE_META_REVISION`'s
    /// registration (or this function) reproduces that pre-fix state; after
    /// applying the migration, the on-disk file says `meta` (never
    /// `properties`) and the manifest is stamped `5`.
    #[test]
    fn substrate_properties_to_meta_rewrites_legacy_key_and_stamps_revision_5() {
        let temp = rev4_repo_with_legacy_properties_relation_type();
        let raw_before =
            std::fs::read_to_string(temp.path().join("package/relation-types/probe.json")).unwrap();
        assert!(
            raw_before.contains("\"properties\""),
            "fixture must start with the legacy key"
        );

        let store = FileStore::new(temp.path()).with_rfc038_exemption();
        assert_eq!(data_model_revision(&store).unwrap(), 4);

        let result = migrate_substrate_properties_to_meta(&store).unwrap();
        assert_eq!(result.from_revision, 4);
        assert_eq!(result.to_revision, 5);
        assert_eq!(result.relation_types_migrated, 1);
        // The embedded core package's canonical relation types (contains,
        // depends-on, supersedes, ...) are merged in at load (ADR-025) but
        // not owned by this repository — must be skipped, not rewritten.
        assert!(
            result.relation_types_skipped_not_owned > 0,
            "core-package relation types must be counted as skipped, not migrated"
        );

        assert_eq!(data_model_revision(&store).unwrap(), 5);

        let raw_after =
            std::fs::read_to_string(temp.path().join("package/relation-types/probe.json")).unwrap();
        assert!(
            raw_after.contains("\"meta\""),
            "the on-disk file must be rewritten to use `meta`: {raw_after}"
        );
        assert!(
            !raw_after.contains("\"properties\""),
            "the on-disk file must not retain the retired `properties` key: {raw_after}"
        );
    }

    #[test]
    fn substrate_properties_to_meta_is_idempotent() {
        let temp = rev4_repo_with_legacy_properties_relation_type();
        let store = FileStore::new(temp.path()).with_rfc038_exemption();
        migrate_substrate_properties_to_meta(&store).unwrap();

        // Re-running after the stamp is already at 5 is a no-op per the
        // registry's `status_fn` (AlreadyApplied), but calling the migration
        // function directly a second time must still leave the content
        // stable — same guarantee migration #1 (field-type) documents. (A
        // second `save_relation_type_definition` call reorders the
        // already-unrelated `$schema` key per its own injection helper, so
        // this asserts content stability, not full byte identity.)
        stamp_data_model_revision(&store, TIER1_REMOVAL_REVISION).unwrap();
        migrate_substrate_properties_to_meta(&store).unwrap();
        let raw_twice =
            std::fs::read_to_string(temp.path().join("package/relation-types/probe.json")).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw_twice).unwrap();
        assert_eq!(parsed["meta"]["color"], "blue");
        assert!(!raw_twice.contains("\"properties\""));
    }
}

#[cfg(test)]
mod assignment_repeatable_tests {
    use super::*;
    use crate::store::FileStore;

    const F_TAGS: &str = "a1000001-0000-4000-b000-0000000000a1";
    const F_TITLE: &str = "a1000001-0000-4000-b000-0000000000a2";
    const T_DOC: &str = "a1000001-0000-4000-b000-0000000000b1";

    fn write(temp: &tempfile::TempDir, rel: &str, v: serde_json::Value) {
        let p = temp.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, v.to_string()).unwrap();
    }

    fn legacy_field(id: &str, name: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id, "namespace": "com.test", "name": name, "version": 1,
            "valueType": "string", "description": "legacy", "createdAt": "2026-01-01T00:00:00Z"
        })
    }

    /// srs-rust#1409: a revision-0 repository whose only evidence that a Field is a list is an
    /// assignment-level `repeatable: true` must migrate that Field to `cardinality: "list"`,
    /// through `field-type` and on through `rfc039-carrier`, and leave the other Field single.
    #[test]
    fn assignment_level_repeatable_becomes_list_cardinality() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".srs")).unwrap();
        write(
            &temp,
            "manifest.json",
            serde_json::json!({"repositoryId": "00000000-0000-4000-8000-000000000001"}),
        );
        write(
            &temp,
            "package/package.json",
            serde_json::json!({
                "id": "pkg", "namespace": "com.test", "name": "test", "version": "1.0.0",
                "fields": ["fields/tags.json", "fields/title.json"],
                "types": ["types/doc.json"]
            }),
        );
        write(
            &temp,
            "package/fields/tags.json",
            legacy_field(F_TAGS, "tags"),
        );
        write(
            &temp,
            "package/fields/title.json",
            legacy_field(F_TITLE, "title"),
        );
        write(
            &temp,
            "package/types/doc.json",
            serde_json::json!({
                "id": T_DOC, "namespace": "com.test", "name": "doc", "version": 1,
                "description": "d", "createdAt": "2026-01-01T00:00:00Z",
                "fields": [
                    {"fieldId": F_TITLE, "order": 0, "required": true},
                    {"fieldId": F_TAGS, "order": 1, "required": false, "repeatable": true}
                ]
            }),
        );

        let store = FileStore::new(temp.path()).with_rfc038_exemption();
        migrate_field_types(&store).unwrap();
        crate::rfc039_carrier_migration_service::migrate_carrier(&store).unwrap();

        let card = |rel: &str| -> Option<String> {
            let raw = std::fs::read_to_string(temp.path().join(rel)).unwrap();
            let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
            v["fieldType"]["cardinality"].as_str().map(str::to_string)
        };
        assert_eq!(card("package/fields/tags.json").as_deref(), Some("list"));
        assert_eq!(card("package/fields/title.json"), None);
    }
}
