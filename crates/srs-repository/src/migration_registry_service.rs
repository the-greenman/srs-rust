use crate::error::RepositoryError;
use crate::store::RepositoryStore;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MigrationStatus {
    Needed,
    AlreadyApplied,
    NotApplicable,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationSummary {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: MigrationStatus,
    /// The data-model revision step this entry implements (`from` -> `to`), or `None` for a
    /// structural entry. A `needed` entry with a step must run before a client writes
    /// (RFC-052 [R7]); clients filter on it rather than keep their own id list (srs-rust#1466).
    pub revision_step: Option<MigrationRevisionStep>,
}

/// The revision step a registry entry implements, as reported by [`list_migrations`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationRevisionStep {
    pub from: u64,
    pub to: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationApplyResult {
    pub id: String,
    pub payload: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Projection struct for repo-upgrade apply_fn output (ADR-010: no json!())
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpgradePathsMigrationPayload {
    renames: Vec<crate::repository_portability::InstancePathRename>,
    total_instances: usize,
    already_canonical_count: usize,
}

// ---------------------------------------------------------------------------
// Registry definition (private)
// ---------------------------------------------------------------------------

struct MigrationDefinition {
    id: &'static str,
    title: &'static str,
    description: &'static str,
    status_fn: fn(&dyn RepositoryStore) -> Result<MigrationStatus, RepositoryError>,
    apply_fn: fn(&dyn RepositoryStore) -> Result<serde_json::Value, RepositoryError>,
    /// The data-model revision step this entry implements, with its Package Bundle form
    /// (RFC-003 [C6]); `None` for structural (not revision-keyed) entries. No default: a
    /// new revision entry must state its bundle form, so the next bump cannot register
    /// without deciding how a reader brings an older `.srspkg` across it (ADR-032
    /// amendment, srs-rust#1212). Describes the step only; never run by
    /// `list_migrations`/`apply_migration`.
    revision_step: Option<RevisionStep>,
}

/// One data-model revision step (`from` -> `to = from + 1`) and its bundle form.
pub(crate) struct RevisionStep {
    pub from: u64,
    pub to: u64,
    pub bundle: BundleForm,
}

/// How a `.srspkg` reader carries a bundle across one revision step (RFC-003 [C6]).
pub(crate) enum BundleForm {
    /// The spec names no bundle-form transformer for this step: a reader refuses a
    /// bundle that would have to cross it (RFC-003 [C6]).
    Unspecified,
    /// The step changes no shape a Package Bundle carries: set the stamp to `to` ([C6]).
    Restamp,
    /// Rewrite the bundle; returns non-fatal notes. `Err` = transformer refusal.
    Transform(fn(&mut serde_json::Value) -> Result<Vec<String>, RepositoryError>),
}

/// RFC-043's bundle-form transformer (7 -> 8), as a [`BundleForm::Transform`].
fn rfc043_bundle_form(v: &mut serde_json::Value) -> Result<Vec<String>, RepositoryError> {
    crate::rfc043_container_entries_migration_service::migrate_package_bundle_value(v)
        .map(|r| r.diagnostics)
}

/// RFC-006 Revision 9's bundle-form transformer (11 -> 12), as a [`BundleForm::Transform`].
fn rfc006_bundle_form(v: &mut serde_json::Value) -> Result<Vec<String>, RepositoryError> {
    crate::rfc006_lifecycle_state_identity_migration_service::migrate_package_bundle_value(v)
        .map(|_| Vec::new())
}

/// The registry entry whose revision step starts at `from` (its id + step).
pub(crate) fn revision_step_from(from: u64) -> Option<(&'static str, &'static RevisionStep)> {
    MIGRATIONS.iter().find_map(|m| {
        m.revision_step
            .as_ref()
            .filter(|s| s.from == from)
            .map(|s| (m.id, s))
    })
}

/// The revision-keyed registry entries a corpus declaring `declared` still needs, in the
/// order to apply them (RFC-052 [R7]: read from the declared revision alone).
pub(crate) fn pending_revision_steps(declared: u64) -> Vec<&'static str> {
    MIGRATIONS
        .iter()
        .filter(|m| m.revision_step.as_ref().is_some_and(|s| s.from >= declared))
        .map(|m| m.id)
        .collect()
}

/// The registry path forward for a corpus below the storage-generation floor
/// (decision f0c64ba4): the structural `rfc038-storage` entry, then every revision step.
/// `None` when no entry carries it, so `storage-generation-unsupported` stays for that case.
pub(crate) fn storage_generation_path(declared: u64) -> Option<Vec<&'static str>> {
    MIGRATIONS
        .iter()
        .any(|m| m.id == "rfc038-storage")
        .then(|| {
            std::iter::once("rfc038-storage")
                .chain(pending_revision_steps(declared))
                .collect()
        })
}

static MIGRATIONS: &[MigrationDefinition] = &[
    // First by necessity, not preference (srs-rust#896): every other entry in
    // this ladder — and almost every ordinary repository-store operation —
    // depends on `store.catalog()`, which [R24] makes fatal the moment any
    // single instance fails schema validation. A Note still carrying the
    // legacy `graduatedAt` field (retired from note.json at dataModelRevision
    // 4, srs PR #505) fails that validation unconditionally, regardless of
    // the repository's own stamped revision — which poisons the checked
    // catalog for the *entire* repository, not just that Note. Running this
    // repair first is what makes the rest of this ladder (in particular
    // `tier1-removal`'s catalog-backed Tier-1 count) usable at all on a
    // genuinely affected repository.
    MigrationDefinition {
        id: "graduated-at-cleanup",
        title: "Strip the retired legacy graduatedAt Note field",
        description: "Repairs Notes still carrying the graduatedAt field retired from \
                       note.json at dataModelRevision 4 (srs PR #505, additionalProperties: \
                       false) — schema validation rejects it unconditionally, which makes the \
                       whole repository's catalog unloadable ([R24]), not just that Note \
                       (srs-rust#896). For each such Note: if a derived-from relation already \
                       records the graduation, the field is dropped (nothing lost). If no such \
                       relation exists, the graduated-to Record id cannot be derived from any \
                       other repository data (the pre-srs-rust#884 write path recorded only the \
                       timestamp, never a target) — the field is left in place, and the \
                       migration reports that Note by name rather than guess or drop it \
                       silently. Structural, not revision-keyed (like rfc038-storage): the \
                       defect this repairs is not gated by dataModelRevision in the first \
                       place, so this migration stamps nothing. Not all-or-nothing like its \
                       siblings: every resolvable Note is repaired even when another Note in \
                       the same repository is not (honest partial failure over silent data \
                       loss) — reads and writes raw JSON directly rather than through \
                       `store.catalog()`, which this exact defect makes unusable.",
        revision_step: None,
        status_fn: |store| {
            if crate::graduated_at_migration_service::migration_needed(store) {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::graduated_at_migration_service::migrate_graduated_at(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize graduated-at-cleanup migration result: {e}"),
            })
        },
    },
    // Also raw-tree, also run early: a `.revisions.json` sidecar is no
    // longer a recognised sidecar (catalog.rs, srs-rust#866) — an unmigrated
    // one fails ordinary instance classification and takes the whole checked
    // catalog down with it ([R24]), the same `graduated-at-cleanup` reasoning
    // above. No ordering dependency between the two — both repair
    // independent file sets.
    MigrationDefinition {
        id: "revisions-sidecar-cleanup",
        title: "Delete orphaned revisions.json sidecars",
        description: "Deletes every `.revisions.json` sidecar file in the repository tree — \
                       the per-field Revision mechanism they backed was retired from the spec \
                       (rfc-decision-2a1e1590: zero corpus consumers, a RevisionAgent \
                       PascalCase wire-format leak, no implementation exercising the return- \
                       trigger chain) and srs-rust's one production write site \
                       (`transition_record_lifecycle`) is removed in this same change \
                       (srs-rust#866). A sidecar carries no spec-recognised meaning any more — \
                       no schema validates it, nothing reads it — so deletion loses nothing the \
                       spec recognizes. Unlike graduated-at-cleanup there is no underivable-\
                       target case to refuse honestly: a sidecar is either present (delete it) \
                       or absent (nothing to do), so this migration is the registry's default \
                       all-or-nothing, not a partial apply. Structural, not revision-keyed: the \
                       defect is not gated by dataModelRevision (a sidecar could be written by \
                       any binary since the #297 cutover regardless of the repository's stamped \
                       revision), so this migration stamps nothing. Reads and writes the raw \
                       file tree directly rather than through `store.catalog()`, which an \
                       unmigrated sidecar makes unusable.",
        revision_step: None,
        status_fn: |store| {
            if crate::revisions_sidecar_cleanup_service::migration_needed(store) {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result =
                crate::revisions_sidecar_cleanup_service::migrate_revisions_sidecars(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "failed to serialize revisions-sidecar-cleanup migration result: {e}"
                ),
            })
        },
    },
    MigrationDefinition {
        id: "field-type",
        title: "Adopt the RFC-032 fieldType model",
        description: "Rewrites every Field definition from the pre-RFC-032 `valueType` \
                       (+ contentFormat/allowedValues/vocabularyRef/validationRules) to the \
                       decomposed `fieldType`, and stamps `dataModelRevision: 1` on the \
                       manifest. This is RFC-033's migration #1 (revision 0 → 1). \
                       Idempotent — safe to run multiple times.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::FIELD_TYPE_REVISION - 1,
            to: crate::field_type_migration_service::FIELD_TYPE_REVISION,
            bundle: BundleForm::Unspecified,
        }),
        status_fn: |store| {
            if crate::field_type_migration_service::migration_needed(store)? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::field_type_migration_service::migrate_field_types(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize field-type migration result: {e}"),
            })
        },
    },
    MigrationDefinition {
        id: "rfc039-carrier",
        title: "Adopt the RFC-039 name-keyed fieldValues carrier",
        description: "Rewrites every Tier-2 fieldValues array into the name-keyed \
                       object carrier, converts FieldGroups into inline-composite \
                       Fields over minted range Types (Change E.2), strips the \
                       deprecated FieldAssignment repeatable/minItems/maxItems trio, \
                       replaces Tier-1 valueType with an inline fieldType, and stamps \
                       dataModelRevision: 2 on the manifest. This is data-model \
                       migration #2 (revision 1 -> 2). Aborts rather than skips; an \
                       abort rolls the store back (ADR-021). Does not stamp a \
                       repo-local package.json (srs-rust#985 dropped that write): \
                       `dataModelRevision` on a package manifest is a \
                       bundle-publication-only concern (srs#380's future reader), \
                       never something a repo-local migration or `repo create` \
                       writes — the manifest is the single source of generational \
                       truth on that path.",
        revision_step: Some(RevisionStep {
            from: crate::rfc039_carrier_migration_service::CARRIER_REVISION - 1,
            to: crate::rfc039_carrier_migration_service::CARRIER_REVISION,
            bundle: BundleForm::Unspecified,
        }),
        status_fn: |store| {
            if crate::rfc039_carrier_migration_service::migration_needed(store)? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::rfc039_carrier_migration_service::migrate_carrier(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize carrier migration result: {e}"),
            })
        },
    },
    MigrationDefinition {
        id: "metamodel-v1-1-0",
        title: "Adopt the RFC-040 metamodel v1.1.0 engine sync",
        description: "Stamps dataModelRevision: 3. This is data-model migration #3 \
                       (revision 2 -> 3). A pure re-stamp: the RFC-040 train's construct \
                       retirals (Field.defaultValue/deprecatedAt, \
                       SourceReference.relationType, SectionSource fixed-instances/ \
                       relation-query, ...) are enforced unconditionally at load \
                       regardless of the stamped revision, so a repository that still \
                       loads already carries none of them — there is no content left to \
                       rewrite, only the generation number to record. Requires the \
                       RFC-039 carrier migration (#2) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::METAMODEL_V1_1_0_REVISION - 1,
            to: crate::field_type_migration_service::METAMODEL_V1_1_0_REVISION,
            bundle: BundleForm::Unspecified,
        }),
        status_fn: |store| {
            if crate::field_type_migration_service::metamodel_v1_1_0_migration_needed(store)? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::field_type_migration_service::migrate_metamodel_v1_1_0(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize metamodel-v1-1-0 migration result: {e}"),
            })
        },
    },
    MigrationDefinition {
        id: "tier1-removal",
        title: "Retire Tier 1 (TypedRecord)",
        description: "Verifies the repository carries zero Tier-1 (TypedRecord) instances \
                       and stamps dataModelRevision: 4. This is data-model migration #4 \
                       (revision 3 -> 4), per srs#448 (rfc-decision-53635966) / srs PR #505: \
                       Tier 1 was specified but never instantiated outside test fixtures, so \
                       there is no mechanical content rewrite — only the generation number to \
                       record. Aborts, rather than silently stamping a false claim, if any \
                       Tier-1 instances remain (they must be graduated to Tier-2 Records \
                       first). Since srs-rust#888 (the deferred raw-JSON code-removal pass), \
                       Tier 1 is no longer an admissible catalog shape at any revision, so \
                       this migration reads the ADR-045 unchecked catalog seam — the same \
                       one `repo validate` uses — to still be able to see and name leftover \
                       Tier-1 content on a repository that now fails the checked seam. \
                       Requires the metamodel-v1-1-0 migration (#3) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::TIER1_REMOVAL_REVISION - 1,
            to: crate::field_type_migration_service::TIER1_REMOVAL_REVISION,
            bundle: BundleForm::Unspecified,
        }),
        status_fn: |store| {
            if crate::field_type_migration_service::tier1_removal_migration_needed(store)? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::field_type_migration_service::migrate_tier1_removal(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize tier1-removal migration result: {e}"),
            })
        },
    },
    MigrationDefinition {
        id: "substrate-properties-to-meta",
        title: "Rename the substrate escape bag properties -> meta",
        description: "Renames the substrate escape-bag key properties -> meta on every \
                       repository-owned Term, RelationTypeDefinition, standalone Lifecycle \
                       (its LifecycleState/LifecycleTransition entries), and Type carrying an \
                       inline lifecycle facet, then stamps dataModelRevision: 5. This is \
                       data-model migration #5 (revision 4 -> 5), per srs#433 \
                       (rfc-decision-6fc7e142, rfc-decision-628cf6c4) / srs PR #510. Unlike \
                       #3/#4 this is a real content transform: the properties key still \
                       loads (serde alias, monotonic support) but is never written again — \
                       applying this migration re-persists every owned definition so the \
                       rename lands on disk. A definition already keyed meta reproduces byte \
                       for byte. Requires the tier1-removal migration (#4) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::SUBSTRATE_META_REVISION - 1,
            to: crate::field_type_migration_service::SUBSTRATE_META_REVISION,
            bundle: BundleForm::Unspecified,
        }),
        status_fn: |store| {
            if crate::field_type_migration_service::substrate_properties_to_meta_migration_needed(
                store,
            )? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result =
                crate::field_type_migration_service::migrate_substrate_properties_to_meta(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "failed to serialize substrate-properties-to-meta migration result: {e}"
                ),
            })
        },
    },
    MigrationDefinition {
        id: "composition-cutover",
        title: "Adopt the Composition rename, semanticObjectType collapse, and packageDependencies fold",
        description: "Renames document-views/ -> compositions/ (directory, package.json key, \
                       $schema pointer, manifest.renderedPresentations[].viewId -> compositionId), \
                       strips the transitional semanticObjectType key from Type definitions, \
                       renames SectionSource.type-query's semanticObjectType -> typeKey, re-keys \
                       RelationTypeDefinition's E4 constraints (requireSameSemanticObjectType -> \
                       requireSameType; allowedSourceTypes/allowedTargetTypes dropped with no \
                       successor), renames package.json's dependencyRefs -> packageDependencies \
                       (srs-rust#873 fold), and stamps dataModelRevision: 6. This is data-model \
                       migration #6 (revision 5 -> 6), per srs-rust#910/#873 (srs#523/#524, \
                       rfc-decision-92d2da05, rfc-decision-c8704763) — one shared stamp for three \
                       riders composed in a single first-party cutover. Unlike #3/#4 this is a real \
                       content transform: none of these renames carry a serde alias, so an \
                       un-migrated rev-5 document fails the checked catalog outright rather than \
                       loading through a tolerant path — this migration reads and writes the raw \
                       file tree directly, the sole sanctioned reader of the old shapes. Requires \
                       the substrate-properties-to-meta migration (#5) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::COMPOSITION_CUTOVER_REVISION - 1,
            to: crate::field_type_migration_service::COMPOSITION_CUTOVER_REVISION,
            bundle: BundleForm::Unspecified,
        }),
        status_fn: |store| {
            if crate::field_type_migration_service::composition_cutover_migration_needed(store)? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result =
                crate::composition_cutover_migration_service::migrate_composition_cutover(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize composition-cutover migration result: {e}"),
            })
        },
    },
    MigrationDefinition {
        id: "discovery-query-cutover",
        title: "Adopt the SectionSource DiscoveryQuery collapse and ExportConfig unification",
        description: "Renames every Composition section's type-query source to discovery-query \
                       (typeKey splits into query.typeNamespace/typeName; lifecycleState/ \
                       lifecycleStates/excludeLifecycleStates fold onto query; containerIds/ \
                       containerScope arrangement is unchanged), moves every Composition's \
                       top-level format/preamble onto exportConfig (the same shape View already \
                       carries), and stamps dataModelRevision: 7. This is data-model migration #7 \
                       (revision 6 -> 7), per srs-rust#924 (srs#525, rfc-decision-cce3c00e, \
                       rfc-decision-9ee14517). Unlike #3/#4 this is a real content transform: \
                       neither rename carries a serde alias, so an un-migrated rev-6 document \
                       fails the checked catalog outright rather than loading through a tolerant \
                       path — this migration reads and writes the raw file tree directly, the \
                       sole sanctioned reader of the old shapes. Requires the composition-cutover \
                       migration (#6) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::DISCOVERY_QUERY_CUTOVER_REVISION - 1,
            to: crate::field_type_migration_service::DISCOVERY_QUERY_CUTOVER_REVISION,
            bundle: BundleForm::Unspecified,
        }),
        status_fn: |store| {
            if crate::field_type_migration_service::discovery_query_cutover_migration_needed(
                store,
            )? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::discovery_query_cutover_migration_service::migrate_discovery_query_cutover(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "failed to serialize discovery-query-cutover migration result: {e}"
                ),
            })
        },
    },
    // Ordered after `discovery-query-cutover` (it requires revision 7 first) and raw-tree: an
    // unmigrated manifest or container fails the revision-8 schemas on load (RFC-043 [R16]/[R17]).
    MigrationDefinition {
        id: "rfc043-container-entries",
        title: "Adopt RFC-043 ordered container entries and Composition ordering sources",
        description: "Rewrites every Container's memberInstanceIds (and the root container's) \
                       as ordered `{instanceId, depth?}` entries at depth 0, in the order in \
                       effect today (ids a Composition section's memberOrder names, then Rule \
                       [N+12]; the root container keeps its identity first and today's \
                       navigation order), folds rootInstanceIds[0] into anchorInstanceId where \
                       absent and removes rootInstanceIds, retires every Composition section's \
                       ordering.memberOrder (a container-subset section becomes \
                       ordering.source: \"arranged\"), and stamps dataModelRevision: 8. This is \
                       data-model migration #8 (revision 7 -> 8), per srs-rust#1141 (RFC-043, \
                       srs#849). Reads and writes the raw file tree — the sole sanctioned reader \
                       of the revision-7 container and Composition shapes (retired under \
                       srs-rust#1138). All-or-nothing: every refusal (a container named by two \
                       sections with different memberOrder lists, a memberOrder disagreeing with \
                       the root navigation order, memberOrder with containerScope subtree, a \
                       gate difference) is decided before the first write \
                       (`migration-memberorder-conflict`); every memberOrder id dropped because \
                       it is not a member is reported (`migration-memberorder-dropped`). \
                       Requires revision 7 (discovery-query-cutover) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::RFC043_CONTAINER_ENTRIES_REVISION - 1,
            to: crate::field_type_migration_service::RFC043_CONTAINER_ENTRIES_REVISION,
            bundle: BundleForm::Transform(rfc043_bundle_form),
        }),
        status_fn: |store| {
            if crate::field_type_migration_service::rfc043_container_entries_migration_needed(
                store,
            )? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result =
                crate::rfc043_container_entries_migration_service::migrate_rfc043_container_entries(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "failed to serialize rfc043-container-entries migration result: {e}"
                ),
            })
        },
    },
    MigrationDefinition {
        id: "rfc046-actor-provenance",
        title: "Adopt RFC-046 actor provenance (createdBy)",
        description: "Stamps dataModelRevision: 9. This is data-model migration #9 \
                       (revision 8 -> 9), per srs-rust#1171 (RFC-046, srs#850). A pure \
                       re-stamp: no existing instance carries `createdBy`, so no instance \
                       data changes and every existing instance is preserved exactly ([R6]). \
                       A corpus at revision 9 may contain `createdBy`; a session with an \
                       actor refuses to create in a corpus below revision 9 ([R11]). \
                       Requires the rfc043-container-entries migration (#8) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::RFC046_ACTOR_PROVENANCE_REVISION - 1,
            to: crate::field_type_migration_service::RFC046_ACTOR_PROVENANCE_REVISION,
            bundle: BundleForm::Restamp,
        }),
        status_fn: |store| {
            if crate::field_type_migration_service::rfc046_actor_provenance_migration_needed(
                store,
            )? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result =
                crate::field_type_migration_service::migrate_rfc046_actor_provenance(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "failed to serialize rfc046-actor-provenance migration result: {e}"
                ),
            })
        },
    },
    // Ordered after `rfc046-actor-provenance` (it requires revision 9) and raw-tree: a
    // revision-10 build refuses the embedded root on load (RFC-052 [R7]).
    MigrationDefinition {
        id: "rfc052-root-container",
        title: "Adopt RFC-052: the root container is stored in the container set",
        description: "Moves the root container from manifest.container to \
                       containers/<containerId>.json, replaces manifest.container with \
                       rootContainerId, and stamps dataModelRevision: 10 on the manifest and \
                       every stamped package manifest. This is data-model migration #10 \
                       (revision 9 -> 10), per srs-rust#1417 (RFC-052, srs#941). Reads and \
                       writes the raw file tree — the sole sanctioned reader of the embedded \
                       root. All-or-nothing: it refuses before any write when \
                       containers/<containerId>.json already exists \
                       (`migration-root-path-exists`), when a container file already declares \
                       the root's id (`migration-root-duplicate`), when the manifest names no \
                       root (`migration-root-missing`), or when the gate finds a difference \
                       (`migration-gate-failed`: navigation and identity, read the revision-9 \
                       way, and every Composition, rendered before and after on in-memory \
                       trees, must be identical). Requires revision 9 (rfc046-actor-provenance) \
                       first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::RFC052_ROOT_CONTAINER_REVISION - 1,
            to: crate::field_type_migration_service::RFC052_ROOT_CONTAINER_REVISION,
            // A Package Bundle carries no manifest and no container: nothing it carries
            // changes shape at this step (RFC-003 [C6]).
            bundle: BundleForm::Restamp,
        }),
        status_fn: |store| {
            if crate::rfc052_root_container_migration_service::migration_needed(store) {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result =
                crate::rfc052_root_container_migration_service::migrate_rfc052_root_container(
                    store,
                )?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize rfc052-root-container migration result: {e}"),
            })
        },
    },
    // Ordered after `rfc052-root-container` (it requires revision 10) and raw-tree: a
    // revision-11 build refuses a flat container file on load (RFC-051 [R13]).
    MigrationDefinition {
        id: "rfc051-container-entries",
        title: "Adopt RFC-051: each container is stored as a directory of one-line entry files",
        description: "Converts every flat container file (the root container included) to \
                       the directory containers/<containerId>/: a one-line head \
                       container.json (the container without memberInstanceIds) and one \
                       one-line entries/<instanceId>.json per member, carrying its parent \
                       (RFC-043 [R5]) and a fractional key, the next successive append among \
                       its siblings, so the result is deterministic. Stamps dataModelRevision: \
                       11 on the manifest and every stamped package manifest. This is \
                       data-model migration #11 (revision 10 -> 11), per srs-rust#1450 \
                       (RFC-051, srs#940). Reads and writes the raw file tree — the sole \
                       sanctioned reader of flat container files at revision 11, where it \
                       also converts any it finds. All-or-nothing: it refuses before any \
                       write an outline that breaks RFC-043 [R2] (its arrangement-* code), a \
                       container id that cannot name a directory (container-name-mismatch), \
                       or a gate difference (`migration-gate-failed`: every container, the \
                       navigation and every Composition render, unscoped and per container, \
                       read before and after on in-memory trees, must be identical); a failed \
                       write undoes the earlier ones, and a run cut short is finished by a \
                       re-run. Requires revision 10 (rfc052-root-container) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::RFC051_CONTAINER_ENTRIES_REVISION - 1,
            to: crate::field_type_migration_service::RFC051_CONTAINER_ENTRIES_REVISION,
            // A Package Bundle carries no container: nothing it carries changes shape at
            // this step (RFC-003 [C6]).
            bundle: BundleForm::Restamp,
        }),
        status_fn: |store| {
            if crate::rfc051_container_entries_migration_service::migration_needed(store) {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result =
                crate::rfc051_container_entries_migration_service::migrate_rfc051_container_entries(
                    store,
                )?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "failed to serialize rfc051-container-entries migration result: {e}"
                ),
            })
        },
    },
    // Ordered after `rfc051-container-entries` (it requires revision 11) and raw-tree: a
    // revision-12 build refuses a revision-11 corpus on load (RFC-006 Revision 9 [S3]).
    MigrationDefinition {
        id: "rfc006-lifecycle-state-identity",
        title: "Adopt RFC-006 Revision 9: lifecycle states carry full substrate identity",
        description: "Fills the absent identity fields of every lifecycle state, in a \
                       standalone Lifecycle and in an inline Type.lifecycle alike, leaving a \
                       present field as written: version = 1, namespace = the owning \
                       Lifecycle's or Type's namespace, id = the UUIDv5 whose namespace UUID \
                       is the owner's id and whose name is the state's key (RFC 4122 section \
                       4.3). Deterministic: it takes no value from an agent, a prompt or the \
                       clock, so two checkouts migrated apart converge. Stamps \
                       dataModelRevision: 12 on the manifest and every stamped package \
                       manifest. This is data-model migration #12 (revision 11 -> 12), per \
                       srs-rust#1638 (srs-programme decision 7324ac6f, srs#1025). Reads and \
                       writes the raw file tree. All-or-nothing: it refuses before any write \
                       when an owner carries no UUID id or no namespace \
                       (`migration-lifecycle-owner-incomplete`). Requires revision 11 \
                       (rfc051-container-entries) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::RFC006_LIFECYCLE_STATE_IDENTITY_REVISION - 1,
            to: crate::field_type_migration_service::RFC006_LIFECYCLE_STATE_IDENTITY_REVISION,
            // A bundle carries Lifecycles and Types: the same fill, over the bundled
            // definitions (RFC-003 [C6]).
            bundle: BundleForm::Transform(rfc006_bundle_form),
        }),
        status_fn: |store| {
            if crate::rfc006_lifecycle_state_identity_migration_service::migration_needed(store) {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::rfc006_lifecycle_state_identity_migration_service::migrate_rfc006_lifecycle_state_identity(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "failed to serialize rfc006-lifecycle-state-identity migration result: {e}"
                ),
            })
        },
    },
    MigrationDefinition {
        id: "rfc062-cross-repository-relations",
        title: "Adopt RFC-062: relations between records in different repositories",
        description: "Stamps dataModelRevision: 13 on the manifest and every stamped package \
                       manifest. This is data-model migration #13 (revision 12 -> 13), per \
                       srs-rust#1782 (RFC-062, srs#1106). A pure re-stamp: no relation \
                       changes, and an absent repository id keeps its meaning. It refuses \
                       before any write when a relation already carries sourceRepositoryId or \
                       targetRepositoryId (`schema-validation`). \
                       Requires revision 12 (rfc006-lifecycle-state-identity) first.",
        revision_step: Some(RevisionStep {
            from: crate::field_type_migration_service::RFC062_CROSS_REPOSITORY_RELATIONS_REVISION
                - 1,
            to: crate::field_type_migration_service::RFC062_CROSS_REPOSITORY_RELATIONS_REVISION,
            // A Package Bundle carries definitions, never relations (RFC-003 [C6]).
            bundle: BundleForm::Restamp,
        }),
        status_fn: |store| {
            if crate::rfc062_cross_repository_relations_migration_service::migration_needed(store) {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::rfc062_cross_repository_relations_migration_service::migrate_rfc062_cross_repository_relations(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "failed to serialize rfc062-cross-repository-relations migration result: {e}"
                ),
            })
        },
    },
    MigrationDefinition {
        id: "migrate-identity",
        title: "Graduate identity to purpose record",
        description: "Converts a Tier-0 note identity (or a container with no identity \
                       pointer) to a typed com.semanticops.core/purpose Tier-2 Record \
                       and repoints the root container's identityInstanceId. Satisfies RFC-018.",
        revision_step: None,
        status_fn: |store| {
            use crate::migrate_identity_service::IdentityMigrationStatus;
            match crate::migrate_identity_service::migration_status(store)? {
                IdentityMigrationStatus::Needed => Ok(MigrationStatus::Needed),
                IdentityMigrationStatus::AlreadyApplied => Ok(MigrationStatus::AlreadyApplied),
                IdentityMigrationStatus::NotApplicable => Ok(MigrationStatus::NotApplicable),
            }
        },
        apply_fn: |store| {
            let result = crate::migrate_identity_service::migrate_identity(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize migrate-identity result: {e}"),
            })
        },
    },
    MigrationDefinition {
        id: "repo-upgrade",
        title: "Normalise instance file paths",
        description: "Renames instance files to the canonical slug-id8 convention \
                       (e.g. title-a1b2c3d4.json). Idempotent — safe to run multiple times.",
        revision_step: None,
        status_fn: |store| {
            let needed = crate::repository_portability::check_path_upgrade_needed(store)?;
            if needed {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result = crate::upgrade_repository_paths(store)?;
            serde_json::to_value(UpgradePathsMigrationPayload {
                already_canonical_count: result.already_canonical_count,
                total_instances: result.total_instances,
                renames: result.renames,
            })
            .map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("failed to serialize repo-upgrade result: {e}"),
            })
        },
    },
    MigrationDefinition {
        id: "core-relation-type-reference-cleanup",
        title: "Remove redundant reference copies of core relation types",
        description: "RFC-048 ruling 8 / [R11]/[R14] (srs-rust#1341): core governs every \
                       relation-type key it defines. A repo's own local copy of a core key \
                       that is byte-for-byte identical to the governing core definition is a \
                       harmless but redundant reference copy — core already provides it \
                       implicitly (ADR-025) in every repository. Removing it is safe because \
                       relations reference relation types by bare key only, never by id, so \
                       no relation's resolution changes. Only an identical copy is ever \
                       removed; a copy that differs from core (the \
                       relation-type-core-key-shadow warning `repo validate` now reports) is \
                       left untouched, since replacing or deleting non-identical content is a \
                       human decision, not an automated one. Structural, not revision-keyed — \
                       this is not gated by dataModelRevision, so this migration stamps \
                       nothing. Idempotent: a repository with no such copies reports nothing \
                       to do.",
        revision_step: None,
        status_fn: |store| {
            if crate::core_relation_type_reference_cleanup_migration_service::migration_needed(
                store,
            )? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        apply_fn: |store| {
            let result =
                crate::core_relation_type_reference_cleanup_migration_service::migrate(store)?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!(
                    "core-relation-type-reference-cleanup result serialisation failed: {e}"
                ),
            })
        },
    },
    // Last by rule, not by accident: this transform must see the final state
    // of everything the other migrations write.
    MigrationDefinition {
        id: "rfc038-storage",
        title: "Adopt RFC-038 tree-authoritative storage",
        description: "Explodes every relations collection into one standalone object per \
                       relation at relations/<relationId>.json, and strips the retired \
                       manifest properties (instanceIndex, containerIndex, \
                       sourceDocumentIndex, relationsChecksums, relationsPath). A `.srsj` \
                       document is additionally bumped to srsj '2'. Instances are left \
                       where they are. Structural, not revision-keyed — RFC-038 forbids a \
                       data-model revision 3, so this migration stamps nothing. Idempotent; \
                       aborts rather than skips. Runs without staging: the repository \
                       must be under version control with a clean tree — git revert is \
                       the rollback (srs-rust#813).",
        // Truthful status — `NotApplicable` only for a store with no storage
        // layout to place (e.g. `MemoryStore`), `Needed`/`AlreadyApplied`
        // otherwise from the real probe. `NotApplicable` is a documented,
        // load-bearing status (srs-usage.md, ADR-032): "the migration makes no
        // sense for this repo" — it is not available to mean "applicable but
        // currently blocked." A client that renders an Apply action per
        // `needed` entry gets the same thing it already gets from any other
        // migration's apply failure: a clear, named error (below) — not a
        // silent, permanent misreport of repository state to every consumer
        // of `repo migrations` (dashboards, scripts, `srs-mcp`), which is what
        // an unconditional `NotApplicable` here would have been.
        revision_step: None,
        status_fn: |store| {
            if !store.is_file_tree_store() {
                return Ok(MigrationStatus::NotApplicable);
            }
            if crate::rfc038_storage_migration_service::migration_needed(store)? {
                Ok(MigrationStatus::Needed)
            } else {
                Ok(MigrationStatus::AlreadyApplied)
            }
        },
        // The registry apply path is the [R21] explicit opt-in — the caller
        // asserted a clean, version-controlled tree; git revert is the
        // rollback (srs-rust#813 ships only this guard's opt-in).
        apply_fn: |store| {
            let result = crate::rfc038_storage_migration_service::migrate_storage(
                store,
                &crate::rfc038_storage_migration_service::StorageMigrationOptions {
                    allow_non_atomic: true,
                },
            )?;
            serde_json::to_value(&result).map_err(|e| RepositoryError::InvalidSnapshotData {
                message: format!("rfc038-storage result serialisation failed: {e}"),
            })
        },
    },
];

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

pub fn list_migrations(
    store: &dyn RepositoryStore,
) -> Result<Vec<MigrationSummary>, RepositoryError> {
    MIGRATIONS
        .iter()
        .map(|m| {
            let status = match (m.status_fn)(store) {
                Ok(s) => s,
                // A migration's own status probe can read the checked
                // catalog (`store.catalog()`), which [R24] makes fatal the
                // moment ANY instance anywhere fails schema validation — not
                // just an instance this specific probe cares about. Demonstrated
                // by srs-rust#896: `migrate-identity`'s probe (fixed to use
                // `catalog_unchecked` directly) and `repo-upgrade`'s (which
                // still uses the checked catalog for its own, unrelated
                // reasons) were both taken down by an unrelated legacy
                // `graduatedAt` Note — exactly the repository state
                // `graduated-at-cleanup` exists to repair. One probe blocked
                // by a fault it has nothing to do with must not take the
                // entire listing down with it: report the conservative
                // `Needed` default (never a false `AlreadyApplied`/
                // `NotApplicable` claim when the check could not actually
                // run) instead of propagating. A non-catalog error (a
                // missing manifest, real I/O failure, ...) still propagates
                // unchanged.
                Err(RepositoryError::CatalogLoad { .. }) => MigrationStatus::Needed,
                // A manifest the load gate refuses (an embedded root below revision 10,
                // RFC-052 [R7]) or that does not parse: the typed-manifest probes cannot run,
                // so report the conservative `Needed` rather than failing the listing that
                // tells the user what to do.
                Err(
                    RepositoryError::ManifestParse { .. }
                    | RepositoryError::ContainerMigrationNeeded { .. },
                ) => MigrationStatus::Needed,
                Err(e) => return Err(e),
            };
            Ok(MigrationSummary {
                id: m.id.to_string(),
                title: m.title.to_string(),
                description: m.description.to_string(),
                status,
                revision_step: m.revision_step.as_ref().map(|s| MigrationRevisionStep {
                    from: s.from,
                    to: s.to,
                }),
            })
        })
        .collect()
}

/// Apply, in registry order, every revision-keyed entry the store still needs, reading each
/// status when the pass reaches it (an earlier step makes a later one applicable). The
/// in-memory pre-load transformer's path to the current revision (RFC-052 Change C).
pub(crate) fn apply_revision_ladder(
    store: &dyn RepositoryStore,
) -> Result<Vec<&'static str>, RepositoryError> {
    refuse_newer_corpus(store)?;
    let mut applied = Vec::new();
    for m in MIGRATIONS.iter().filter(|m| m.revision_step.is_some()) {
        let needed = match (m.status_fn)(store) {
            Ok(s) => s == MigrationStatus::Needed,
            Err(
                RepositoryError::CatalogLoad { .. }
                | RepositoryError::ManifestParse { .. }
                | RepositoryError::ContainerMigrationNeeded { .. },
            ) => true,
            Err(e) => return Err(e),
        };
        if needed {
            (m.apply_fn)(store)?;
            applied.push(m.id);
        }
    }
    Ok(applied)
}

/// No entry may run on a corpus newer than this build (srs-rust#1736). Several entries read
/// the manifest as raw text, which the load gate does not see, and restamp it; the refusal
/// is therefore made here, once, before any of them.
fn refuse_newer_corpus(store: &dyn RepositoryStore) -> Result<(), RepositoryError> {
    match store.load_manifest() {
        Err(e @ RepositoryError::DataModelRevisionTooNew { .. }) => Err(e),
        _ => Ok(()),
    }
}

/// What an apply of an already-applied entry reports (RFC-051 [R13]).
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AlreadyAppliedPayload {
    already_applied: bool,
}

pub fn apply_migration(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<MigrationApplyResult, RepositoryError> {
    let m =
        MIGRATIONS
            .iter()
            .find(|m| m.id == id)
            .ok_or_else(|| RepositoryError::InvalidInput {
                message: format!("unknown migration id: '{id}'"),
            })?;
    refuse_newer_corpus(store)?;
    // Consult the registry's own status first (srs-rust#1744): an entry that is not
    // `needed` is refused, so apply never writes more than it names and never stamps a
    // revision lower than the repository already has. A repository the status read
    // cannot load is, as in `apply_revision_ladder`, one that still needs migrating.
    match (m.status_fn)(store) {
        Ok(MigrationStatus::Needed) => {}
        // An applied entry is idempotent (RFC-051 [R13], one rule for every entry): ok,
        // `alreadyApplied`, nothing written, the stamp untouched.
        Ok(MigrationStatus::AlreadyApplied) => {
            return Ok(MigrationApplyResult {
                id: id.to_string(),
                payload: serde_json::to_value(AlreadyAppliedPayload {
                    already_applied: true,
                })
                .map_err(|e| RepositoryError::InvalidInput {
                    message: e.to_string(),
                })?,
            });
        }
        Ok(_) => {
            return Err(RepositoryError::InvalidInput {
                message: format!(
                    "migration '{id}' is not applicable to this repository; refusing to apply it"
                ),
            });
        }
        Err(
            RepositoryError::CatalogLoad { .. }
            | RepositoryError::ManifestParse { .. }
            | RepositoryError::ContainerMigrationNeeded { .. },
        ) => {}
        Err(e) => return Err(e),
    }
    let payload = (m.apply_fn)(store)?;
    Ok(MigrationApplyResult {
        id: id.to_string(),
        payload,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container_service::create_container;
    use crate::repository_portability::copy_repository;
    use crate::store::memory::MemoryStore;
    use crate::writer::{write_manifest, write_note};
    use srs_core::types::container::Container;
    use srs_core::types::note::{Note, NoteSection};

    fn bare_container(container_id: &str) -> Container {
        Container {
            container_id: container_id.to_string(),
            title: "Test Repo".to_string(),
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

    fn make_store_with_identity(
        note_id: &str,
        note_title: Option<&str>,
        sections: Vec<NoteSection>,
    ) -> (MemoryStore, String) {
        let store = MemoryStore::default();
        let container_id = "550e8400-e29b-41d4-a716-446655440000";

        let note = Note {
            created_by: None,
            instance_id: note_id.to_string(),
            title: note_title.map(|t| t.to_string()),
            sections,
            tags: None,
            graduated_at: None,
            source_refs: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        };
        let note_path = "records/notes/identity.json";
        write_note(&store, &note, note_path).unwrap();

        let mut manifest = store.load_manifest().unwrap();
        let mut root = bare_container(container_id);
        root.identity_instance_id = Some(note_id.to_string());
        crate::container_service::set_root_container(&store, &mut manifest, &root).unwrap();
        write_manifest(&store, &manifest).unwrap();

        (store, container_id.to_string())
    }

    fn one_section(content: &str) -> Vec<NoteSection> {
        vec![NoteSection {
            name: "body".to_string(),
            label: None,
            content: content.to_string(),
            content_hint: None,
            tags: None,
        }]
    }

    /// Store with a root container but no identity note; zero instances means repo-upgrade
    /// has nothing to rename (target state achieved = AlreadyApplied).
    fn make_store_with_container_no_identity() -> MemoryStore {
        let store = MemoryStore::default();
        let container_id = "770e8400-e29b-41d4-a716-446655440000";
        // Embed-only root container ([R1]): a physical containers/*.json file with the
        // same id as manifest.container would be a fatal duplicate-id.
        let mut manifest = store.load_manifest().unwrap();
        crate::container_service::set_root_container(
            &store,
            &mut manifest,
            &bare_container(container_id),
        )
        .unwrap();
        // This fixture models a PRE-migration repository: strip the
        // generation stamp MemoryStore now writes by default.
        manifest.extra.remove("dataModelRevision");
        write_manifest(&store, &manifest).unwrap();
        store
    }

    #[test]
    fn list_migrations_returns_every_entry_for_store_with_no_identity_note() {
        let store = make_store_with_container_no_identity();
        let migrations = list_migrations(&store).unwrap();
        assert_eq!(migrations.len(), 19);
        assert_eq!(migrations[0].id, "graduated-at-cleanup");
        assert_eq!(migrations[1].id, "revisions-sidecar-cleanup");
        assert_eq!(migrations[2].id, "field-type");
        assert_eq!(migrations[3].id, "rfc039-carrier");
        assert_eq!(migrations[4].id, "metamodel-v1-1-0");
        assert_eq!(migrations[5].id, "tier1-removal");
        assert_eq!(migrations[6].id, "substrate-properties-to-meta");
        assert_eq!(migrations[7].id, "composition-cutover");
        assert_eq!(migrations[8].id, "discovery-query-cutover");
        assert_eq!(migrations[9].id, "rfc043-container-entries");
        assert_eq!(migrations[10].id, "rfc046-actor-provenance");
        assert_eq!(migrations[11].id, "rfc052-root-container");
        assert_eq!(migrations[12].id, "rfc051-container-entries");
        assert_eq!(migrations[13].id, "rfc006-lifecycle-state-identity");
        assert_eq!(migrations[14].id, "rfc062-cross-repository-relations");
        assert_eq!(migrations[15].id, "migrate-identity");
        assert_eq!(migrations[16].id, "repo-upgrade");
        assert_eq!(migrations[17].id, "core-relation-type-reference-cleanup");
        assert_eq!(migrations[18].id, "rfc038-storage");
        // No legacy graduatedAt Notes → AlreadyApplied
        assert_eq!(migrations[0].status, MigrationStatus::AlreadyApplied);
        // No .revisions.json sidecars → AlreadyApplied
        assert_eq!(migrations[1].status, MigrationStatus::AlreadyApplied);
        // Unstamped manifest → field-type Needed
        assert_eq!(migrations[2].status, MigrationStatus::Needed);
        // Revision < 2 → rfc039-carrier Needed
        assert_eq!(migrations[3].status, MigrationStatus::Needed);
        // Revision < 3 → metamodel-v1-1-0 Needed
        assert_eq!(migrations[4].status, MigrationStatus::Needed);
        // Revision < 4 → tier1-removal Needed
        assert_eq!(migrations[5].status, MigrationStatus::Needed);
        // Revision < 5 → substrate-properties-to-meta Needed
        assert_eq!(migrations[6].status, MigrationStatus::Needed);
        // Revision < 6 → composition-cutover Needed
        assert_eq!(migrations[7].status, MigrationStatus::Needed);
        // Revision < 7 → discovery-query-cutover Needed
        assert_eq!(migrations[8].status, MigrationStatus::Needed);
        // Revision < 8 → rfc043-container-entries Needed
        assert_eq!(migrations[9].status, MigrationStatus::Needed);
        // Revision < 9 → rfc046-actor-provenance Needed
        assert_eq!(migrations[10].status, MigrationStatus::Needed);
        // Revision < 10 → rfc052-root-container Needed
        assert_eq!(migrations[11].status, MigrationStatus::Needed);
        // Revision < 11 → rfc051-container-entries Needed
        assert_eq!(migrations[12].status, MigrationStatus::Needed);
        // Revision < 12 → rfc006-lifecycle-state-identity Needed
        assert_eq!(migrations[13].status, MigrationStatus::Needed);
        assert_eq!(migrations[14].status, MigrationStatus::Needed);
        // Container exists but identity_instance_id is None → migrate-identity Needed
        assert_eq!(migrations[15].status, MigrationStatus::Needed);
        // Zero instances → all paths canonical → AlreadyApplied
        assert_eq!(migrations[16].status, MigrationStatus::AlreadyApplied);
        // No local relation-type definitions at all → nothing to clean up.
        assert_eq!(migrations[17].status, MigrationStatus::AlreadyApplied);
        // MemoryStore is not a file tree — there is no storage layout to place.
        assert_eq!(migrations[18].status, MigrationStatus::NotApplicable);
    }

    fn indexed_srsj_store() -> crate::store::FileStore {
        crate::srsj::open_srsj_for_migration(
            &serde_json::json!({
                "srsj": "2",
                // The stamped-but-unstripped transitional state (#242 Phase B):
                // exactly what the transform exists to clean up. A pre-carrier
                // (rev < 2) repository is refused by the [R21] ordering guard.
                "manifest": {
                    "srsVersion": "2.0-draft",
                    "dataModelRevision": 2,
                    "repositoryId": "00000000-0000-4000-8000-00000000aaaa",
                    "instanceIndex": [],
                    "packageRef": { "mode": "local", "path": "package" },
                },
                // A real package: the other registered migrations load it, and
                // a fixture without one fails before it reaches an assertion.
                "data": {
                    "package/package.json": {
                        "$schema": srs_schema::PACKAGE_MANIFEST_SCHEMA_ID,
                        "id": "00000000-0000-4000-8000-00000000bbbb",
                        "namespace": "com.semanticops.test",
                        "name": "primary",
                        "version": "1.0.0",
                        "title": "Test Package",
                        "description": "Registry fixture package.",
                        "status": "draft",
                        "createdAt": "2026-01-01T00:00:00Z",
                        "fields": [],
                        "types": [],
                    },
                },
            })
            .to_string(),
        )
        .unwrap()
        .with_rfc038_exemption()
    }

    fn status_of(store: &dyn RepositoryStore, id: &str) -> MigrationStatus {
        list_migrations(store)
            .unwrap()
            .into_iter()
            .find(|m| m.id == id)
            .unwrap_or_else(|| panic!("{id} must be registered"))
            .status
    }

    /// `rfc038-storage` reports truthful status — `Needed` on a repository
    /// that structurally needs it — and applies through the registry route
    /// (the [R21] explicit opt-in; srs-rust#828 closed by the schema change
    /// plus the Phase-6 field removal).
    #[test]
    fn rfc038_storage_reports_needed_and_applies_through_the_registry() {
        let store = indexed_srsj_store();
        assert_eq!(
            status_of(&store, "rfc038-storage"),
            MigrationStatus::Needed,
            "an index-carrying repository structurally needs the transform"
        );
        apply_migration(&store, "rfc038-storage").expect("apply must succeed post-#828");
        assert_eq!(
            status_of(&store, "rfc038-storage"),
            MigrationStatus::AlreadyApplied,
            "the applied repository no longer needs the transform"
        );
        assert!(
            store
                .load_instance_json("manifest.json")
                .unwrap()
                .get("instanceIndex")
                .is_none(),
            "the retired property is stripped"
        );
    }

    /// It is the last entry, so a client applying every `Needed` migration in
    /// order runs it after — never before — the migrations that write the
    /// manifest and would restore the index it strips.
    #[test]
    fn rfc038_storage_is_the_last_registered_migration() {
        let store = indexed_srsj_store();
        let migrations = list_migrations(&store).unwrap();
        assert_eq!(migrations.last().unwrap().id, "rfc038-storage");
    }

    /// The stripped `instanceIndex` must stay stripped — a later
    /// `save_manifest` from any other migration or service must not write the
    /// retired key straight back and undo this one.
    ///
    /// The tripwire for srs-rust#828: un-ignoring this test (and the
    /// `apply_fn`) is the completion signal for the manifest-schema change
    /// that makes `instanceIndex` optional. It drives the transform directly
    /// because the registry route is gated on the same issue.
    #[test]
    fn a_later_migration_does_not_restore_the_stripped_index() {
        let store = indexed_srsj_store();
        crate::rfc038_storage_migration_service::migrate_storage(
            &store,
            &crate::rfc038_storage_migration_service::StorageMigrationOptions {
                allow_non_atomic: true,
            },
        )
        .unwrap();
        // A migration the repository still needs (at revision 2, the next step).
        apply_migration(&store, "metamodel-v1-1-0").expect("metamodel-v1-1-0 must succeed");

        let manifest = store.load_instance_json("manifest.json").unwrap();
        assert!(
            manifest.get("instanceIndex").is_none(),
            "instanceIndex was written back by a later manifest save: {manifest}"
        );
        assert!(
            !crate::rfc038_storage_migration_service::migration_needed(&store).unwrap(),
            "the repository must still read as migrated"
        );
    }

    #[test]
    fn field_type_migration_stamps_the_manifest_and_a_rerun_is_already_applied() {
        use crate::field_type_migration_service::{data_model_revision, FIELD_TYPE_REVISION};
        let store = make_store_with_container_no_identity();
        assert_eq!(data_model_revision(&store).unwrap(), 0);

        // field-type is migration #1: it stamps ITS revision (1), not the
        // build's current revision (2 — that is rfc039-carrier's stamp).
        apply_migration(&store, "field-type").expect("first apply must succeed");
        assert_eq!(data_model_revision(&store).unwrap(), FIELD_TYPE_REVISION);
        assert_eq!(
            list_migrations(&store).unwrap()[0].status,
            MigrationStatus::AlreadyApplied
        );

        // Re-running is ok, reports alreadyApplied and changes nothing (RFC-051 [R13]).
        let again = apply_migration(&store, "field-type").unwrap();
        assert_eq!(again.payload["alreadyApplied"], true);
        assert_eq!(data_model_revision(&store).unwrap(), FIELD_TYPE_REVISION);
    }

    #[test]
    fn list_migrations_migrate_identity_already_applied() {
        use crate::repository_lifecycle::{
            create_repository_with_intent, InitializeRepositoryInput, PrimaryPackageMetadata,
            RepositoryMetadata,
        };
        let store = MemoryStore::uninitialized();
        let input = InitializeRepositoryInput {
            repository: RepositoryMetadata {
                repository_id: "c0000001-0000-4000-8000-000000000001".to_string(),
                namespace: "com.semanticops.test".to_string(),
                srs_version: "2.0-draft".to_string(),
                title: Some("My Repo".to_string()),
                description: Some("I build SRS.".to_string()),
            },
            primary_package: PrimaryPackageMetadata {
                id: "pkg-1".to_string(),
                namespace: "com.semanticops.test".to_string(),
                name: "primary".to_string(),
                version: "1.0.0".to_string(),
            },
        };
        create_repository_with_intent(&store, &input).unwrap();
        let migrations = list_migrations(&store).unwrap();
        let identity_migration = migrations
            .iter()
            .find(|m| m.id == "migrate-identity")
            .unwrap();
        assert_eq!(identity_migration.status, MigrationStatus::AlreadyApplied);
    }

    #[test]
    fn apply_migration_migrate_identity_succeeds() {
        let (store, _) = make_store_with_identity(
            "11111111-1111-4111-8111-111111111111",
            Some("My Repo"),
            one_section("I build SRS."),
        );
        let result = apply_migration(&store, "migrate-identity").unwrap();
        assert_eq!(result.id, "migrate-identity");
        assert!(result.payload.is_object(), "payload must be a JSON object");
        assert!(
            result.payload.get("newIdentityId").is_some(),
            "payload must contain newIdentityId"
        );
    }

    /// `list_migrations` (the `repo migrations` listing) must keep working on
    /// a repository that has both a root-container identity pointer set
    /// (`migrate-identity`'s status probe reads `store.catalog()`, checked)
    /// AND an unrelated legacy-graduated Note elsewhere — the realistic shape
    /// of an affected repository, since an RFC-013-conformant repository
    /// almost always has `identityInstanceId` set (srs-rust#896). Before this
    /// migration existed, discovering it via `repo migrations` on exactly
    /// such a repository would itself fail with `CatalogLoad`, leaving no
    /// visible path to `repo apply-migration --id graduated-at-cleanup` at
    /// all — `apply_migration` for one named id never calls another
    /// migration's status probe, so it is unaffected, but the listing is.
    #[test]
    fn list_migrations_survives_an_unrelated_legacy_graduated_note_alongside_an_identity_pointer() {
        let (store, _) = make_store_with_identity(
            "11111111-1111-4111-8111-111111111115",
            Some("My Repo"),
            one_section("I build SRS."),
        );
        // A second, unrelated Note carries the legacy field — [R24] would
        // otherwise poison `store.catalog()` for the whole repository,
        // including `migrate-identity`'s status probe.
        let legacy_note = Note {
            created_by: None,
            instance_id: "22222222-2222-4222-8222-222222222225".to_string(),
            title: Some("Legacy graduated note".to_string()),
            sections: one_section("hello"),
            tags: None,
            graduated_at: None,
            source_refs: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        };
        let legacy_path = "records/notes/legacy-unrelated.json";
        write_note(&store, &legacy_note, legacy_path).unwrap();
        let mut raw = store.load_instance_json(legacy_path).unwrap();
        raw.as_object_mut().unwrap().insert(
            "graduatedAt".to_string(),
            serde_json::json!("2026-01-01T00:00:00Z"),
        );
        store.save_instance_json(legacy_path, &raw).unwrap();

        let migrations = list_migrations(&store)
            .expect("list_migrations must not fail on an unrelated catalog-fatal Note");
        let graduated_at_cleanup = migrations
            .iter()
            .find(|m| m.id == "graduated-at-cleanup")
            .unwrap();
        assert_eq!(graduated_at_cleanup.status, MigrationStatus::Needed);
    }

    #[test]
    fn revision_steps_form_a_contiguous_chain_to_current() {
        use crate::field_type_migration_service::CURRENT_DATA_MODEL_REVISION;
        let steps: Vec<&RevisionStep> = MIGRATIONS
            .iter()
            .filter_map(|m| m.revision_step.as_ref())
            .collect();
        assert_eq!(steps.len() as u64, CURRENT_DATA_MODEL_REVISION);
        for from in 0..CURRENT_DATA_MODEL_REVISION {
            let n = steps.iter().filter(|s| s.from == from).count();
            assert_eq!(n, 1, "exactly one step must start at {from}");
            let (_, s) = revision_step_from(from).unwrap();
            assert_eq!(s.to, from + 1);
        }
        assert!(revision_step_from(CURRENT_DATA_MODEL_REVISION).is_none());
    }

    #[test]
    fn bundle_forms_are_the_ones_rfc003_c6_specifies() {
        for from in 0..7 {
            let (_, s) = revision_step_from(from).unwrap();
            assert!(matches!(s.bundle, BundleForm::Unspecified), "{from}");
        }
        let (id, s) = revision_step_from(7).unwrap();
        assert_eq!(id, "rfc043-container-entries");
        assert!(matches!(s.bundle, BundleForm::Transform(_)));
        let (id, s) = revision_step_from(8).unwrap();
        assert_eq!(id, "rfc046-actor-provenance");
        assert!(matches!(s.bundle, BundleForm::Restamp));
        let (id, s) = revision_step_from(10).unwrap();
        assert_eq!(id, "rfc051-container-entries");
        assert!(matches!(s.bundle, BundleForm::Restamp));
        assert_eq!(revision_step_from(0).unwrap().0, "field-type");
    }

    #[test]
    fn apply_migration_unknown_id_returns_error() {
        let (store, _) = make_store_with_identity(
            "11111111-1111-4111-8111-111111111112",
            Some("Repo"),
            one_section("Content."),
        );
        let err = apply_migration(&store, "no-such-migration").unwrap_err();
        assert!(
            matches!(&err, RepositoryError::InvalidInput { message } if message.contains("no-such-migration")),
            "expected InvalidInput with unknown id, got: {err:?}"
        );
    }

    #[test]
    fn apply_migration_repo_upgrade_succeeds() {
        // One instance at a non-canonical path so upgrade has work to do.
        let store = MemoryStore::default();
        let container_id = "880e8400-e29b-41d4-a716-446655440000";
        create_container(&store, bare_container(container_id)).unwrap();

        let instance_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let note = Note {
            created_by: None,
            instance_id: instance_id.to_string(),
            title: Some("My Note".to_string()),
            sections: one_section("content"),
            tags: None,
            graduated_at: None,
            source_refs: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        };
        // Write to a non-canonical path
        let old_path = "records/notes/old-name.json";
        write_note(&store, &note, old_path).unwrap();

        let result = apply_migration(&store, "repo-upgrade").unwrap();
        assert_eq!(result.id, "repo-upgrade");
        let renames = result.payload["renames"].as_array().unwrap();
        assert_eq!(renames.len(), 1, "expected 1 rename");
    }

    #[test]
    fn list_migrations_no_container_identity_not_applicable() {
        // MemoryStore::default() starts with no manifest.container
        let store = MemoryStore::default();
        let migrations = list_migrations(&store).unwrap();
        let identity_migration = migrations
            .iter()
            .find(|m| m.id == "migrate-identity")
            .unwrap();
        assert_eq!(identity_migration.status, MigrationStatus::NotApplicable);
    }

    #[test]
    fn cross_store_roundtrip_apply_migrate_identity() {
        let (source, _) = make_store_with_identity(
            "11111111-1111-4111-8111-111111111113",
            Some("Repo"),
            one_section("Content."),
        );
        apply_migration(&source, "migrate-identity").unwrap();

        let target = MemoryStore::uninitialized();
        copy_repository(&source, &target).unwrap();

        // copy_repository transfers instances, containers, AND manifest.container
        // (via snapshot.root_container). After migration the source's manifest.container
        // identityInstanceId points at the new purpose record; that pointer must survive
        // the roundtrip so migration_status returns AlreadyApplied on the target.
        // RFC-038: discoverability comes from the catalog, not manifest.instance_index.
        let cat = target.catalog().unwrap();
        let purpose_entries: Vec<_> = cat.instances.iter().filter(|e| e.tier == Some(2)).collect();
        assert_eq!(
            purpose_entries.len(),
            1,
            "exactly one Tier-2 purpose record must survive roundtrip"
        );
        let raw = target
            .load_instance_json(purpose_entries[0].locator.as_deref().unwrap())
            .unwrap();
        assert_eq!(
            raw["typeNamespace"].as_str(),
            Some(crate::core_purpose::PURPOSE_TYPE_NAMESPACE),
        );

        // manifest.container was transferred by copy_repository — no patching needed.
        let migrations = list_migrations(&target).unwrap();
        let id_migration = migrations
            .iter()
            .find(|m| m.id == "migrate-identity")
            .unwrap();
        assert_eq!(id_migration.status, MigrationStatus::AlreadyApplied);
    }

    #[test]
    fn apply_migrate_identity_then_list_shows_already_applied() {
        // After applying migrate-identity, list_migrations must report AlreadyApplied
        // without any store manipulation — the registry status_fn must detect the outcome.
        let (store, _) = make_store_with_identity(
            "11111111-1111-4111-8111-111111111114",
            Some("Repo"),
            one_section("Content."),
        );

        let before = list_migrations(&store).unwrap();
        let id_before = before.iter().find(|m| m.id == "migrate-identity").unwrap();
        assert_eq!(
            id_before.status,
            MigrationStatus::Needed,
            "must be Needed before apply"
        );

        apply_migration(&store, "migrate-identity").unwrap();

        let after = list_migrations(&store).unwrap();
        let id_after = after.iter().find(|m| m.id == "migrate-identity").unwrap();
        assert_eq!(
            id_after.status,
            MigrationStatus::AlreadyApplied,
            "must be AlreadyApplied after apply"
        );
    }

    /// Climb the ladder to just before tier1-removal (#4): field-type (#1),
    /// rfc039-carrier (#2), metamodel-v1-1-0 (#3) — the same three every
    /// other ladder-completion test (CLI `repo_apply_migration_field_type_...`)
    /// runs before it.
    fn climb_to_metamodel_v1_1_0(store: &MemoryStore) {
        apply_migration(store, "field-type").unwrap();
        apply_migration(store, "rfc039-carrier").unwrap();
        apply_migration(store, "metamodel-v1-1-0").unwrap();
    }

    #[test]
    fn tier1_removal_aborts_when_tier1_instances_remain() {
        let store = make_store_with_container_no_identity();
        climb_to_metamodel_v1_1_0(&store);
        assert_eq!(
            crate::field_type_migration_service::data_model_revision(&store).unwrap(),
            3
        );

        // A real Tier-1 (typed-record.json) instance, same fixture shape
        // discovery_service used before srs-rust#888 retired it. Tier 1 is no
        // longer an admissible catalog shape at all, so this migration reads
        // the unchecked catalog seam (ADR-045) to still be able to see it and
        // name it — see `migrate_tier1_removal`'s doc comment.
        let typed = serde_json::json!({
            "instanceId": "22222222-2222-4222-8222-222222222222",
            "title": "A typed record",
            "fields": []
        });
        store
            .save_instance_json("records/typed-records/typed-1.json", &typed)
            .unwrap();

        let err = apply_migration(&store, "tier1-removal").unwrap_err();
        assert_eq!(err.code(), "invalid-snapshot-data"); // generic bucket code: the message check below is the discriminator
        assert!(
            err.to_string().contains("1 instance(s)")
                && err
                    .to_string()
                    .contains("records/typed-records/typed-1.json"),
            "error must name the remaining count and locator, got: {err}"
        );
        assert_eq!(
            crate::field_type_migration_service::data_model_revision(&store).unwrap(),
            3,
            "a refused apply must not stamp the manifest"
        );
    }

    #[test]
    fn tier1_removal_succeeds_and_stamps_revision_4_when_no_tier1_instances_remain() {
        let store = make_store_with_container_no_identity();
        climb_to_metamodel_v1_1_0(&store);

        let result = apply_migration(&store, "tier1-removal").unwrap();
        assert_eq!(result.payload["fromRevision"], 3);
        assert_eq!(result.payload["toRevision"], 4);
        assert_eq!(
            crate::field_type_migration_service::data_model_revision(&store).unwrap(),
            4
        );
        assert_eq!(
            status_of(&store, "tier1-removal"),
            MigrationStatus::AlreadyApplied
        );
    }

    /// srs-rust#1744: applying an entry that is not `needed` to a repository already at
    /// the build's revision is refused, and the stamp is never lowered.
    #[test]
    fn apply_refuses_an_entry_that_is_not_needed_and_never_lowers_the_revision() {
        use crate::field_type_migration_service::{
            data_model_revision, CURRENT_DATA_MODEL_REVISION,
        };
        let store = MemoryStore::default();
        assert_eq!(
            data_model_revision(&store).unwrap(),
            CURRENT_DATA_MODEL_REVISION
        );
        for id in ["rfc043-container-entries", "tier1-removal"] {
            let status = status_of(&store, id);
            match apply_migration(&store, id) {
                Ok(r) => {
                    assert_eq!(status, MigrationStatus::AlreadyApplied, "{id}");
                    assert_eq!(r.payload["alreadyApplied"], true, "{id}");
                }
                Err(err) => {
                    assert_eq!(status, MigrationStatus::NotApplicable, "{id}");
                    assert_eq!(err.code(), "invalid-input", "{id}: {err}");
                }
            }
            assert_eq!(
                data_model_revision(&store).unwrap(),
                CURRENT_DATA_MODEL_REVISION,
                "a refused apply must not touch the stamp ({id})"
            );
        }
    }
}
