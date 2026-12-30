//! # Relation Service
//!
//! Public API for relation operations. This module is the sole entry point for
//! all relation logic. CLI handlers and future API handlers must call these
//! functions; they must not call internal helpers directly.
//!
//! ## Service boundary contract (ADR-010)
//!
//! - Every public function takes a typed input struct and returns a typed result struct.
//! - All validation, container orchestration, and multi-step operations happen here.
//! - Functions marked `pub(crate)` are internal helpers; do not promote them to `pub`.
//!
//! ## Handler pattern
//!
//! ```rust,ignore
//! // CLI or API handler — this is the entire function body
//! let input: RelationListFilter = RelationListFilter { container_id: ctx.container_id };
//! let result = relation_service::list_relations(store, input)?;
//! output::ok("relation list", result)
//! ```

use crate::container_service;
use crate::cross_repository::{holder_of, Neighbours, TARGET_NOT_FOUND};
use crate::error::{RelationInverseFormDetail, RepositoryError};
use crate::record_label;
use crate::record_store;
use crate::relation_graph;
use crate::store::{relation_object_path, RepositoryStore};
use crate::writer::new_instance_id;
use srs_core::types::relation::{Relation, RelationEnd, RelationsCollection};
use srs_core::types::relation_type_definition::RelationTypeDefinition;
use srs_core::validation::relation::{validate_relation, RelationValidationContext};
use srs_schema::{SchemaRegistry, RELATION_SCHEMA_ID};
use std::collections::{HashMap, HashSet};

/// Summary for relation list operations
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationSummary {
    pub relation_id: String,
    pub relation_type: String,
    pub source_instance_id: String,
    pub target_instance_id: String,
    /// The repository holding `source_instance_id`, when that is not this one (RFC-062
    /// [R10]). Omitted for a local end.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source_repository_id: Option<String>,
    /// The repository holding `target_instance_id`, when that is not this one.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub target_repository_id: Option<String>,
    /// Display label for `source_instance_id`, resolved via `record_label` (RFC-020 Rule
    /// [N+36] for Tier-2, `Note.title` for Tier-0) — srs-rust#1046. `None` when
    /// the endpoint isn't an instance the label helper can resolve (a Container,
    /// a dangling reference, or an I/O error loading it) — a client falls back
    /// to `source_id` in that case, same as today.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    /// Display label for `target_instance_id` — see `source_label`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_label: Option<String>,
    /// RFC-046 creator of the stored relation (who asserted it), carried
    /// verbatim; omitted when the relation has none (srs-rust#1411, decision
    /// f3f7308e). Testimony, never authority.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub created_by: Option<srs_core::types::actor::Actor>,
}

impl RelationSummary {
    /// The summary of `r` as `holder` reads it, without labels: a caller that wants them adds
    /// them for the local ends (a delete cannot: the instance is on its way out).
    pub(crate) fn of(r: &Relation, holder: &str) -> Self {
        Self {
            relation_id: r.relation_id.clone(),
            relation_type: r.relation_type.clone(),
            source_repository_id: r.source_end(holder).repository_id,
            target_repository_id: r.target_end(holder).repository_id,
            source_instance_id: r.source_instance_id.clone(),
            target_instance_id: r.target_instance_id.clone(),
            source_label: None,
            target_label: None,
            created_by: r.created_by.clone(),
        }
    }

    /// Fill the labels of the local ends. A foreign end gets none: its id means nothing in
    /// this repository, even when a local instance has the same one.
    fn labelled(mut self, mut label_for: impl FnMut(&str) -> Option<String>) -> Self {
        if self.source_repository_id.is_none() {
            self.source_label = label_for(&self.source_instance_id);
        }
        if self.target_repository_id.is_none() {
            self.target_label = label_for(&self.target_instance_id);
        }
        self
    }
}

/// Resolve a relation endpoint's display label, reusing `record_label`'s
/// existing Tier-2 heuristic and falling back to `Note.title` for Tier-0 —
/// no new label logic (srs-rust#1046). Returns `None` for anything the label
/// helper can't handle: a Container id (never a relation endpoint per the
/// core invariant, but validation is advisory, not enforced here), a dangling
/// reference, or a load error — callers already treat a missing label as
/// "fall back to the bare id".
fn resolve_endpoint_label(
    store: &dyn RepositoryStore,
    instance_id: &str,
    field_name_index: &record_label::FieldNameIndex,
    identity_field_index: &record_label::IdentityFieldIndex,
) -> Option<String> {
    match record_store::get_instance_by_id(store, instance_id) {
        Ok(Some(record_store::LoadedInstance::Record(record))) => Some(
            record_label::record_display_label(&record, identity_field_index, field_name_index),
        ),
        Ok(Some(record_store::LoadedInstance::Note(note))) => {
            Some(note.title.unwrap_or(note.instance_id))
        }
        Ok(None) | Err(_) => None,
    }
}

/// Result for get_relation_by_id
#[derive(Debug, Clone)]
pub enum GetRelationResult {
    Found(Box<Relation>),
    NotFound,
}

/// Result for create_relation. Serialises as the relation itself, with the diagnostics beside
/// its own keys when there are any.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRelationResult {
    #[serde(flatten)]
    pub relation: Relation,
    /// Warnings about the end in another repository (RFC-062 [R6]): the relation is written,
    /// and this says what could not be checked. Empty for a relation inside one repository.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// The same warnings as structured entries (ADR-057); `code` is the outcome.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

/// Result for delete_relation
#[derive(Debug, Clone)]
pub struct DeleteRelationResult {
    pub relation_id: String,
    pub path: String,
}

/// Filter options for listing relations. An id names an instance of this repository, so an end
/// in another repository never matches one (RFC-062 [R9]).
#[derive(Debug, Clone, Default)]
pub struct ListRelationsFilter {
    pub source: Option<String>,
    pub target: Option<String>,
    pub relation_type: Option<String>,
    /// If Some, only return relations where BOTH source AND target are members of this container.
    pub container_id: Option<String>,
}

/// List all relations (standalone objects + transitional collection entries)
/// with optional filtering
pub fn list_relations(
    store: &dyn RepositoryStore,
    filter: ListRelationsFilter,
) -> Result<Vec<RelationSummary>, RepositoryError> {
    // Resolve container members once if container filter is set
    let member_ids: Option<HashSet<String>> = if let Some(ref cid) = filter.container_id {
        let members = container_service::list_members(store, cid)?;
        Some(members.into_iter().collect())
    } else {
        None
    };

    let relations = relations_snapshot(store)?;
    let holder = holder_of(store, &relations)?;

    // One package load for both label indexes, and a per-id cache so a busy
    // endpoint (e.g. a hub record with many relations) is resolved once, not
    // once per relation. build_label_indexes needs a loadable package; when it
    // doesn't (e.g. a corrupt package.json), every summary just falls back to
    // no labels rather than failing the whole listing.
    let label_indexes = record_label::build_label_indexes(store).ok();
    let mut label_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut label_for = |id: &str| -> Option<String> {
        if let Some(cached) = label_cache.get(id) {
            return cached.clone();
        }
        let label = label_indexes
            .as_ref()
            .and_then(|(fni, ifi)| resolve_endpoint_label(store, id, fni, ifi));
        label_cache.insert(id.to_string(), label.clone());
        label
    };

    let filtered: Vec<_> = relations
        .iter()
        .filter(|r| {
            let (source, target) = (r.source_end(&holder), r.target_end(&holder));
            // Container filter: both source AND target must be members
            if let Some(ref member_set) = member_ids {
                let member =
                    |end: &RelationEnd| end.local().is_some_and(|i| member_set.contains(i));
                if !member(&source) || !member(&target) {
                    return false;
                }
            }
            if let Some(ref source_filter) = filter.source {
                if !source.is_local(source_filter) {
                    return false;
                }
            }
            if let Some(ref target_filter) = filter.target {
                if !target.is_local(target_filter) {
                    return false;
                }
            }
            if let Some(ref type_filter) = filter.relation_type {
                if &r.relation_type != type_filter {
                    return false;
                }
            }
            true
        })
        .map(|r| RelationSummary::of(r, &holder).labelled(&mut label_for))
        .collect();

    Ok(filtered)
}

/// Parse a `relation create` request body into a [`Relation`].
///
/// Accepts either the bare shape (`Relation`'s own fields, no `$schema`) or
/// the canonical standalone `relation.json` carrier, which additionally
/// *requires* `$schema` pinned to [`crate::store::RELATION_OBJECT_SCHEMA_URL`]
/// (RFC-038 Change E, [R11]). A caller that already holds schema-valid
/// Relation JSON — round-tripped from `relation get`, or migration tooling —
/// can therefore submit it to `relation create` unmodified instead of
/// stripping `$schema` itself first (srs-rust#1021).
///
/// `$schema`, when present, must equal the canonical id or the input is
/// rejected; either way it plays no further part in the created `Relation` —
/// the *stored* standalone object's own `$schema` continues to be added and
/// checked separately, by `save_relation`/`load_relation` via
/// `relation_object_to_value`/`relation_object_from_value`.
pub fn parse_relation_input(mut value: serde_json::Value) -> Result<Relation, RepositoryError> {
    if let Some(obj) = value.as_object_mut() {
        if let Some(schema) = obj.remove("$schema") {
            if schema.as_str() != Some(crate::store::RELATION_OBJECT_SCHEMA_URL) {
                return Err(RepositoryError::InvalidInput {
                    message: format!(
                        "relation $schema must be '{}' if present, found {schema}",
                        crate::store::RELATION_OBJECT_SCHEMA_URL
                    ),
                });
            }
        }
    }
    let relation: Relation =
        serde_json::from_value(value).map_err(|e| RepositoryError::InvalidInput {
            message: format!("invalid relation JSON: {e}"),
        })?;
    // A stored relation carries an unknown key; a request may not. A misspelt
    // `targetRepositoryId` would otherwise state a relation to the local record of that id.
    if !relation.extra.is_empty() {
        let keys: Vec<&str> = relation.extra.keys().map(String::as_str).collect();
        return Err(RepositoryError::InvalidInput {
            message: format!("invalid relation JSON: unknown key(s) {}", keys.join(", ")),
        });
    }
    Ok(relation)
}

/// Create a relation, loading relation type definitions internally from the package.
///
/// This variant does not require the caller to supply definitions — the service
/// resolves them from the package. Use this from service-layer callers.
pub fn create_relation_auto(
    store: &dyn RepositoryStore,
    relation: Relation,
) -> Result<CreateRelationResult, RepositoryError> {
    let package = store.load_package()?;
    create_relation(store, relation, &package.relation_type_definitions)
}

/// Get a relation by its relation ID
pub fn get_relation_by_id(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetRelationResult, RepositoryError> {
    let relations = load_relations(store)?;

    match relations.into_iter().find(|r| r.relation_id == id) {
        Some(relation) => Ok(GetRelationResult::Found(Box::new(relation))),
        None => Ok(GetRelationResult::NotFound),
    }
}

/// Refusal for a relation that failed validation: the message lists every finding, the
/// wire code is the first finding's own code (RFC-062 [R6]; srs-rust#1794).
fn refused_by_findings(
    relation_id: &str,
    errors: &[srs_core::validation::relation::RelationValidationError],
) -> RepositoryError {
    RepositoryError::RelationValidation {
        relation_id: relation_id.to_string(),
        message: errors
            .iter()
            .map(|e| format!("{}: {}", e.code.as_code(), e.message))
            .collect::<Vec<_>>()
            .join(", "),
        code: errors.first().map(|e| e.code.as_code()),
    }
}

/// Build the owned data needed to construct a `RelationValidationContext`.
/// Shared by `create_relation` and `rebuild_precedes_chain` to avoid duplicating
/// the catalog-fetch + instance-set + semantic-type-map construction. One
/// catalog snapshot for both values (RFC-038: no manifest.instanceIndex).
fn load_validation_data(
    store: &dyn RepositoryStore,
) -> Result<(HashSet<String>, HashMap<String, String>), RepositoryError> {
    let cat = store.catalog()?;
    // Populate the type-id map so E4 (requireSameType) fires on the write path
    // exactly as it does in `repo validate` — previously this was an empty map,
    // so E4 was dead on create (#556).
    Ok(crate::writer::known_instances_and_type_ids(store, &cat))
}

/// Create a new relation with E1-E4 validation.
///
/// Writes exactly one standalone relation object at `relations/<relationId>.json`
/// (RFC-038 Change E) — never the transitional collection file.
pub fn create_relation(
    store: &dyn RepositoryStore,
    mut relation: Relation,
    definitions: &[RelationTypeDefinition],
) -> Result<CreateRelationResult, RepositoryError> {
    // RFC-062 [R6]: `relation-not-local` is the first refusal. [R3]: the holder's own id is
    // written as absent and another repository's in lower case, so one link has one form.
    let holder = holder_of(store, std::slice::from_ref(&relation))?;
    relation.source_repository_id = relation.source_end(&holder).repository_id;
    relation.target_repository_id = relation.target_end(&holder).repository_id;
    if relation.source_repository_id.is_some() && relation.target_repository_id.is_some() {
        return Err(RepositoryError::BoundaryRefused {
            code: "relation-not-local",
            message: "relation-not-local: both ends are in other repositories; one end must be \
                      an instance of the repository the relation is written to (RFC-062 [R2])"
                .to_string(),
        });
    }
    // RFC-046 [R3]/[R4]: the one place a created relation is stamped; a request-supplied
    // createdBy is `actor-supplied`. Refuses before any write.
    relation.created_by =
        crate::actor_service::creation_actor(store, relation.created_by.is_some())?;
    if relation.relation_id.trim().is_empty() {
        relation.relation_id = new_instance_id();
    }
    // #1246: stamp when absent (caller value wins, #511 convention).
    relation
        .created_at
        .get_or_insert_with(|| chrono::Utc::now().to_rfc3339());
    // R2 / T007 (srs-rust#559): refuse an edge asserted in a declared inverse form before
    // E1, so the caller gets the canonical type and flipped endpoints instead of a
    // generic unknown-type error (or a stored inverse edge if the inverse is installed).
    if let Some(canonical) = definitions.iter().find(|d| {
        d.key != relation.relation_type
            && d.inverse_type.as_deref() == Some(relation.relation_type.as_str())
    }) {
        return Err(RepositoryError::RelationInverseForm(Box::new(
            RelationInverseFormDetail {
                relation_id: relation.relation_id.clone(),
                relation_type: relation.relation_type.clone(),
                canonical_type: canonical.key.clone(),
                source_instance_id: relation.source_end(&holder).to_string(),
                target_instance_id: relation.target_end(&holder).to_string(),
            },
        )));
    }
    let (known_instance_ids, instance_type_ids) = load_validation_data(store)?;
    let ctx = RelationValidationContext {
        repository_id: &holder,
        definitions,
        known_instance_ids: &known_instance_ids,
        instance_type_ids: &instance_type_ids,
    };

    // Validate the relation (E1-E4 checks)
    validate_relation(&relation, &ctx, true)
        .map_err(|errors| refused_by_findings(&relation.relation_id, &errors))?;

    // Duplicate relationId check across every discovered relation object —
    // standalone files and transitional collection entries ([R12]).
    if load_relations_with_locators(store)?
        .iter()
        .any(|lr| lr.relation.relation_id == relation.relation_id)
    {
        return Err(RepositoryError::RelationValidation {
            relation_id: relation.relation_id.clone(),
            message: format!("Relation with id '{}' already exists", relation.relation_id),
            code: None,
        });
    }

    // JSON-schema gate preserved from the collection era, against `relation.json`.
    schema_validate_relation(&relation)?;

    // srs-rust#1680: an edge (source, type, target) that already exists is not written
    // twice. `repo validate` warns on a duplicate edge (srs-rust#557), so the write path
    // agrees: the create is idempotent and returns the stored relation unchanged.
    // `holder` is empty when the new relation names no repository; a stored one still might.
    let stored = load_relations(store)?;
    let holder = holder_of(store, &stored)?;
    let existing = stored
        .into_iter()
        .find(|existing| existing.same_edge(&relation, &holder));
    let is_new = existing.is_none();
    let relation = existing.unwrap_or(relation);

    // RFC-062 [R6]: last, the end in another repository. Only `target-not-found` refuses, and
    // only a write: a stored link stays valid when its target goes ([R4]).
    let mut diagnostics = crate::diagnostic::Diagnostics::new();
    if let Some(found) =
        Neighbours::default().check(store, &relation, &holder, definitions, &instance_type_ids)
    {
        if is_new && found.outcome == TARGET_NOT_FOUND {
            return Err(RepositoryError::BoundaryRefused {
                code: TARGET_NOT_FOUND,
                message: found.message,
            });
        }
        diagnostics.warning(found.outcome, found.message);
    }
    let (diagnostics, diagnostics_structured) = diagnostics.into_parts();

    // Write exactly one object — the relation's own file.
    if is_new {
        store.save_relation(&relation)?;
    }

    Ok(CreateRelationResult {
        relation,
        diagnostics,
        diagnostics_structured,
    })
}

/// Delete a relation by its relation ID.
///
/// A standalone relation object (`relations/<relationId>.json`) is deleted by
/// removing only its own file. Transitional: a relation that still lives in the
/// collection file is removed by rewriting that collection (removed at the
/// RFC-038 Phase-6 flip, when the collection form is retired).
pub fn delete_relation(
    store: &dyn RepositoryStore,
    relation_id: &str,
) -> Result<DeleteRelationResult, RepositoryError> {
    // [R12] fail-fast, consistent with load_relations: a cross-form duplicate
    // (same id as a standalone object AND a collection entry) is a diagnosable
    // error naming every locator — deleting through it by precedence would
    // silently leave the surviving copy re-enumerating.
    load_relations_with_locators(store)?;

    match store.load_relation(relation_id) {
        Ok(_) => {
            store.delete_relation(relation_id)?;
            return Ok(DeleteRelationResult {
                relation_id: relation_id.to_string(),
                path: relation_object_path(relation_id),
            });
        }
        // InvalidRelationId: legacy collection entries may carry non-UUID ids —
        // they cannot exist as standalone objects, so fall through to the
        // collection fallback below (exempt migration surface only, [R11]).
        Err(
            RepositoryError::RelationNotFound { .. } | RepositoryError::InvalidRelationId { .. },
        ) => {}
        Err(e) => return Err(e),
    }

    // Transitional collection fallback.
    let (relative_path, mut collection) = load_relations_collection(store)?;
    let pos = collection
        .relations
        .iter()
        .position(|r| r.relation_id == relation_id)
        .ok_or_else(|| RepositoryError::NotFound {
            path: std::path::PathBuf::from(&relative_path),
        })?;
    collection.relations.remove(pos);
    write_relations_collection(store, &relative_path, &collection)?;

    Ok(DeleteRelationResult {
        relation_id: relation_id.to_string(),
        path: relative_path,
    })
}

/// A discovered relation and the locator it was read from.
///
/// Transitional dual-read bookkeeping (RFC-038 Phase 2): locators are
/// `relations/<relationId>.json` for standalone objects and
/// `<collection-path>#relations[<i>]` for collection entries.
pub(crate) struct LocatedRelation {
    pub locator: String,
    pub relation: Relation,
}

/// Load every relation in the repository with its locator, enforcing [R12]
/// (duplicate `relationId` is an error naming every locator).
///
/// Since the Phase-6 flip, standalone `relations/<relationId>.json` objects
/// are the only live form ([R11]) — a collection file is an error for every
/// normal reader. The [R21]-exempt migration surface still merges collection
/// entries (their stored order) with standalone objects, because it reads the
/// pre-migration state by definition. Enumeration order carries no meaning;
/// `precedes` is the only ordering semantics.
// phase-3: route discovery and duplicate detection via RepositoryCatalog.
pub(crate) fn load_relations_with_locators(
    store: &dyn RepositoryStore,
) -> Result<Vec<LocatedRelation>, RepositoryError> {
    let (collection_path, collection) = load_relations_collection(store)?;
    let mut out: Vec<LocatedRelation> = collection
        .relations
        .into_iter()
        .enumerate()
        .map(|(i, relation)| LocatedRelation {
            locator: format!("{collection_path}#relations[{i}]"),
            relation,
        })
        .collect();
    for relation in store.list_relations()? {
        out.push(LocatedRelation {
            locator: relation_object_path(&relation.relation_id),
            relation,
        });
    }

    // [R12] duplicate detection across all discovered relation objects.
    let mut by_id: HashMap<&str, Vec<&str>> = HashMap::new();
    for lr in &out {
        by_id
            .entry(lr.relation.relation_id.as_str())
            .or_default()
            .push(lr.locator.as_str());
    }
    if let Some((id, locators)) = by_id.iter().find(|(_, l)| l.len() > 1) {
        return Err(RepositoryError::DuplicateRelationId {
            relation_id: (*id).to_string(),
            locators: locators.iter().map(|s| s.to_string()).collect(),
        });
    }

    Ok(out)
}

/// Load all relations in the repository (dual read: transitional collection
/// entries + standalone relation objects). See [`load_relations_with_locators`].
pub(crate) fn load_relations(
    store: &dyn RepositoryStore,
) -> Result<Vec<Relation>, RepositoryError> {
    // A store with no memo (one-shot paths) takes the parsed Vec without a second copy.
    let snapshot = relations_snapshot(store)?;
    Ok(std::rc::Rc::try_unwrap(snapshot).unwrap_or_else(|shared| (*shared).clone()))
}

/// [`load_relations`] as the store's shared snapshot (srs-rust#1649): parsed and
/// duplicate-checked once per write epoch, so a filtered read clones only its matches.
pub(crate) fn relations_snapshot(
    store: &dyn RepositoryStore,
) -> Result<std::rc::Rc<Vec<Relation>>, RepositoryError> {
    if let Some(hit) = store.read_memo().and_then(|m| m.borrow().relations.clone()) {
        return Ok(hit);
    }
    let all: std::rc::Rc<Vec<Relation>> = std::rc::Rc::new(
        load_relations_with_locators(store)?
            .into_iter()
            .map(|lr| lr.relation)
            .collect(),
    );
    if let Some(memo) = store.read_memo() {
        memo.borrow_mut().relations = Some(all.clone());
    }
    Ok(all)
}

/// The relations with both ends in this repository: what every traversal walks (RFC-062
/// [R7]). A relation into another repository gives no step, and its foreign id is never
/// mistaken for a local one ([R9]).
pub(crate) fn local_relations(
    store: &dyn RepositoryStore,
) -> Result<std::rc::Rc<Vec<Relation>>, RepositoryError> {
    let all = relations_snapshot(store)?;
    let holder = holder_of(store, &all)?;
    if all.iter().all(|r| r.foreign_end(&holder).is_none()) {
        return Ok(all);
    }
    Ok(std::rc::Rc::new(
        all.iter()
            .filter(|r| r.foreign_end(&holder).is_none())
            .cloned()
            .collect(),
    ))
}

/// Remove every relation matching `pred`, across both storage forms. `pred` gets the holder's
/// id, to read the ends as Addresses (RFC-062 [R9]).
///
/// Standalone objects are deleted file-by-file; collection residents are
/// removed via one collection rewrite (transitional). Returns the removed
/// relations. Batch scoping (`begin_batch`/`commit_batch`) is the caller's
/// responsibility so a cascade can group this with its other writes.
pub(crate) fn remove_relations_where(
    store: &dyn RepositoryStore,
    pred: impl Fn(&Relation, &str) -> bool,
) -> Result<Vec<Relation>, RepositoryError> {
    let mut removed = Vec::new();
    let standalone = store.list_relations()?;
    let holder = holder_of(store, &standalone)?;

    let (collection_path, mut collection) = load_relations_collection(store)?;
    let before = collection.relations.len();
    collection.relations.retain(|r| {
        if pred(r, &holder) {
            removed.push(r.clone());
            false
        } else {
            true
        }
    });
    if collection.relations.len() != before {
        write_relations_collection(store, &collection_path, &collection)?;
    }

    for relation in standalone {
        if pred(&relation, &holder) {
            store.delete_relation(&relation.relation_id)?;
            removed.push(relation);
        }
    }

    Ok(removed)
}

/// RFC-038 Change F / [R22] scoped cascade: remove every Relation incident to
/// `instance_id` (as source or target). Called from instance/container delete
/// paths so a delete never leaves dangling relation endpoints behind. The
/// incident relation files are declared targets of the same delete under
/// [R22]'s explicit cascade exception. Returns the removed relations in full
/// (srs-rust#1025 — callers report what was cascaded rather than swallowing it).
///
/// Batch scoping is the caller's responsibility (group with the instance
/// delete under `begin_batch`/`commit_batch`).
pub(crate) fn delete_relations_incident_to(
    store: &dyn RepositoryStore,
    instance_id: &str,
) -> Result<Vec<RelationSummary>, RepositoryError> {
    let removed = remove_relations_where(store, |r, holder| r.is_incident_to(holder, instance_id))?;
    let holder = holder_of(store, &removed)?;
    Ok(removed
        .iter()
        .map(|r| RelationSummary::of(r, &holder))
        .collect())
}

/// Relations where `instance_id` is the **target** — the provenance-carrying
/// direction (srs-rust#1025). Used to gate a record delete before any write:
/// deleting a record that other instances point *at* (e.g. a successor's
/// `derived-from` edge) would otherwise silently sever that provenance.
pub(crate) fn inbound_relations_to(
    store: &dyn RepositoryStore,
    instance_id: &str,
) -> Result<Vec<RelationSummary>, RepositoryError> {
    list_relations(
        store,
        ListRelationsFilter {
            target: Some(instance_id.to_string()),
            ..Default::default()
        },
    )
}

/// Validate one relation's JSON shape against the standalone `relation.json`
/// schema (the retired collection schema predates RFC-046's `createdBy`).
fn schema_validate_relation(relation: &Relation) -> Result<(), RepositoryError> {
    let path = relation_object_path(&relation.relation_id);
    let mut value = serde_json::to_value(relation).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(&path),
        source: e,
    })?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "$schema".to_string(),
            serde_json::Value::String(crate::store::RELATION_OBJECT_SCHEMA_URL.to_string()),
        );
    }
    SchemaRegistry::global()
        .validate_tolerating_unknown_keys(RELATION_SCHEMA_ID, &value)
        .map(|_| ())
        .map_err(|e| RepositoryError::SchemaValidation {
            path: std::path::PathBuf::from(&path),
            message: e.to_string(),
        })
}

/// Ordered, de-duplicated list of relative paths to try when locating the
/// repository's relations file:
/// 1. `relationsPath` declared in `manifest.json`
/// 2. `relations/relations-collection.json` (default write path)
/// 3. `relations/relations.json` (alternate convention)
///
/// This is the single source of truth for the relations-file resolution order.
/// `load_relations_collection`, `resolve_relations_source`, and
/// `analysis::summarize_relations` all consume it, so the write path and every
/// read path (including `repo validate`) agree on which file is authoritative (#548).
///
/// A missing/unreadable manifest yields no `relationsPath` (the two defaults are
/// still returned); any other manifest error propagates.
pub(crate) fn relations_candidate_paths(
    store: &dyn RepositoryStore,
) -> Result<Vec<String>, RepositoryError> {
    let manifest_path = match store.load_manifest() {
        Ok(m) => m
            .extra
            .get("relationsPath")
            .and_then(|v| v.as_str().map(|s| s.to_string())),
        Err(
            RepositoryError::Io { .. }
            | RepositoryError::NotFound { .. }
            | RepositoryError::ManifestMissing { .. },
        ) => None,
        Err(e) => return Err(e),
    };

    let mut seen = HashSet::new();
    let candidates: Vec<String> = [
        manifest_path,
        Some("relations/relations-collection.json".to_string()),
        Some("relations/relations.json".to_string()),
    ]
    .into_iter()
    .flatten()
    .filter(|p| seen.insert(p.clone()))
    .collect();
    Ok(candidates)
}

/// Resolve the authoritative relations file and return `(relative_path, parsed_json)`,
/// or `None` when no relations file exists.
///
/// Reads via [`RepositoryStore::load_relations_json`] (the same method the write path
/// and `analysis::summarize_relations` use) so resolution works uniformly across
/// `FileStore`, `MemoryStore`, and `FileStore` — the `.srsj`/WASM store behind srs-web.
/// `load_text_file` only surfaces `FileStore`'s on-disk text, so an object-backed store
/// would never find a relation written by `save_relations_json`, and `repo validate`
/// would silently skip every relation there (#548).
///
/// A missing file is skipped (`Io`/`NotFound`); a present-but-malformed file propagates
/// its error (`Serialize`) so the caller can surface it as a diagnostic rather than crash.
pub(crate) fn resolve_relations_source(
    store: &dyn RepositoryStore,
) -> Result<Option<(String, serde_json::Value)>, RepositoryError> {
    for relative_path in relations_candidate_paths(store)? {
        match store.load_relations_json(&relative_path) {
            Ok(value) => return Ok(Some((relative_path, value))),
            Err(RepositoryError::Io { .. } | RepositoryError::NotFound { .. }) => continue,
            Err(RepositoryError::Serialize { source, .. }) => {
                // A present-but-malformed file. The store reports an absolute path; re-attach
                // the relative candidate path so a caller (e.g. validate) can attribute the
                // diagnostic consistently with every other relative-path diagnostic.
                return Err(RepositoryError::Serialize {
                    path: std::path::PathBuf::from(&relative_path),
                    source,
                });
            }
            Err(e) => return Err(e),
        }
    }
    Ok(None)
}

/// Load the transitional relations collection, returning (relative_path, collection).
///
/// Layers typed parsing over [`resolve_relations_source`] (the single resolver), so the
/// candidate order and store-read method are shared. Returns an empty collection at the
/// default write path if no file is found.
///
/// Post-flip: readable only through the [R21]-exempt migration surface ([R11]);
/// read-and-shrink only — new relations are always standalone objects.
fn load_relations_collection(
    store: &dyn RepositoryStore,
) -> Result<(String, RelationsCollection), RepositoryError> {
    match resolve_relations_source(store)? {
        Some((relative_path, value)) => {
            // [R11], since the Phase-6 flip: only the [R21]-exempt migration
            // surface may still read a collection file — a normal reader
            // errors, matching the catalog's collection-retired.
            if !store.rfc038_exempt() {
                return Err(RepositoryError::InvalidSnapshotData {
                    message: format!(
                        "{relative_path}: relations-collection files are retired at \
                         dataModelRevision >= 2 ([R11]) — run the rfc038-storage migration"
                    ),
                });
            }
            let collection: RelationsCollection =
                serde_json::from_value(value).map_err(|e| RepositoryError::RecordLoad {
                    path: std::path::PathBuf::from(&relative_path),
                    source: e,
                })?;
            Ok((relative_path, collection))
        }
        None => {
            // Use the manifest's declared relationsPath as the write destination when
            // no file exists yet. relations_candidate_paths was already called by
            // resolve_relations_source above, so a second call cannot fail in any new
            // way; its first element is the declared path (or the default fallback if
            // no relationsPath is set). The vec is never empty (the default path is
            // an unconditional entry), so .next().expect() is safe.
            let write_path = relations_candidate_paths(store)?
                .into_iter()
                .next()
                .expect("relations_candidate_paths always returns at least one path");
            Ok((
                write_path,
                RelationsCollection {
                    schema: Some(
                        "https://srs.semanticops.com/schema/2.0/relations-collection.json"
                            .to_string(),
                    ),
                    relations: Vec::new(),
                },
            ))
        }
    }
}

/// Write the relations collection to the store.
fn write_relations_collection(
    store: &dyn RepositoryStore,
    relative_path: &str,
    collection: &RelationsCollection,
) -> Result<(), RepositoryError> {
    let dir = relative_path
        .rfind('/')
        .map(|i| &relative_path[..i])
        .unwrap_or("relations");
    store.ensure_relations_dir(dir)?;

    let value = serde_json::to_value(collection).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(relative_path),
        source: e,
    })?;
    store.save_relations_json(relative_path, &value)
}

/// Input for ordering a set of instance IDs by their `precedes` relation chain.
#[derive(Debug, Clone)]
pub struct OrderByPrecedesInput {
    pub instance_ids: Vec<String>,
}

/// Result of ordering instance IDs by their `precedes` relation chain.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderByPrecedesResult {
    pub ordered_ids: Vec<String>,
}

/// Order a set of instance IDs by following the `precedes` relation chain.
///
/// Loads all relations from the store, resolves each ID to a record for
/// `created_at` fallback ordering, then delegates to
/// `relation_graph::sort_by_precedes_chain`. IDs that do not resolve to
/// a known record are still included — they sort last by instance ID.
///
/// Returns `OrderByPrecedesResult { ordered_ids }` in chain order.
pub fn order_by_precedes(
    store: &dyn RepositoryStore,
    input: OrderByPrecedesInput,
) -> Result<OrderByPrecedesResult, RepositoryError> {
    if input.instance_ids.len() <= 1 {
        return Ok(OrderByPrecedesResult {
            ordered_ids: input.instance_ids,
        });
    }

    let relations = local_relations(store)?;

    let entries: Vec<PrecedesEntry> = input
        .instance_ids
        .iter()
        .map(|id| {
            let created_at = record_store::get_record_by_id(store, id)
                .ok()
                .flatten()
                .and_then(|r| r.created_at);
            PrecedesEntry {
                instance_id: id.clone(),
                created_at,
            }
        })
        .collect();

    let sorted = relation_graph::sort_by_precedes_chain(entries, &relations);

    Ok(OrderByPrecedesResult {
        ordered_ids: sorted.into_iter().map(|e| e.instance_id).collect(),
    })
}

#[derive(Clone)]
struct PrecedesEntry {
    instance_id: String,
    created_at: Option<String>,
}

impl relation_graph::PrecedesSortable for PrecedesEntry {
    fn precedes_instance_id(&self) -> &str {
        &self.instance_id
    }
    fn precedes_created_at(&self) -> Option<&str> {
        self.created_at.as_deref()
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebuildPrecedesChainInput {
    /// Desired linear order — edges created as instance_ids[0]→[1]→…→[n-1].
    pub instance_ids: Vec<String>,
    /// IDs whose existing `precedes` edges (source OR target) are deleted first.
    pub clear_ids: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RebuildPrecedesChainResult {
    pub created: Vec<RelationSummary>,
}

/// Rebuild a linear `precedes` chain as one batch operation.
///
/// Deletes all `precedes` edges where source OR target is in `clear_ids`
/// (standalone objects file-by-file, transitional collection residents via one
/// collection rewrite), then creates `n-1` new standalone relation objects
/// connecting `instance_ids[0]→[1]→…→[n-1]`. Validation (E1–E4) runs before any
/// write; the writes are grouped under the store's batch seam (a no-op on
/// FileStore until #813 — see RFC-038 Disagreement 8).
pub fn rebuild_precedes_chain(
    store: &dyn RepositoryStore,
    input: RebuildPrecedesChainInput,
) -> Result<RebuildPrecedesChainResult, RepositoryError> {
    let clear_ids_set: HashSet<String> = input.clear_ids.into_iter().collect();

    // Validate every new edge before touching anything.
    let new_relations: Vec<Relation> = if input.instance_ids.len() < 2 {
        Vec::new()
    } else {
        let package = store.load_package()?;
        let (known_instance_ids, instance_type_ids) = load_validation_data(store)?;
        let ctx = RelationValidationContext {
            // Chain edges are always local: they name no repository.
            repository_id: "",
            definitions: &package.relation_type_definitions,
            known_instance_ids: &known_instance_ids,
            instance_type_ids: &instance_type_ids,
        };
        let actor = crate::actor_service::creation_actor(store, false)?;
        let mut rels = Vec::with_capacity(input.instance_ids.len() - 1);
        for window in input.instance_ids.windows(2) {
            let relation = Relation {
                source_repository_id: None,
                target_repository_id: None,
                created_by: actor.clone(),
                relation_id: new_instance_id(),
                relation_type: "precedes".to_string(),
                source_instance_id: window[0].clone(),
                target_instance_id: window[1].clone(),
                created_at: None,
                notes: None,
                source_refs: None,
                meta: None,
                extra: Default::default(),
            };
            validate_relation(&relation, &ctx, true)
                .map_err(|errors| refused_by_findings(&relation.relation_id, &errors))?;
            schema_validate_relation(&relation)?;
            rels.push(relation);
        }
        rels
    };

    store.begin_batch();
    let write_result = (|| {
        // A link into another repository is no part of the local chain: rebuilding the chain
        // must not drop it (RFC-062 [R7], [R9]).
        remove_relations_where(store, |r, holder| {
            r.relation_type == "precedes"
                && r.foreign_end(holder).is_none()
                && (clear_ids_set.contains(&r.source_instance_id)
                    || clear_ids_set.contains(&r.target_instance_id))
        })?;
        for rel in &new_relations {
            store.save_relation(rel)?;
        }
        Ok(())
    })();
    match write_result {
        Ok(()) => store.commit_batch()?,
        Err(e) => {
            let _ = store.abort_batch();
            return Err(e);
        }
    }

    let label_indexes = record_label::build_label_indexes(store).ok();
    let created = new_relations
        .iter()
        .map(|r| {
            RelationSummary::of(r, "").labelled(|id| {
                label_indexes
                    .as_ref()
                    .and_then(|(fni, ifi)| resolve_endpoint_label(store, id, fni, ifi))
            })
        })
        .collect();
    Ok(RebuildPrecedesChainResult { created })
}

// ── Chain-local precedes splice (srs-rust#1124, Gap 2) ──────────────────────
//
// `rebuild_precedes_chain` needs the full desired id list, and
// `order_by_precedes` / `relation_graph::sort_by_precedes_chain` flatten
// disjoint chains into one — fine for rendering a single ordered sequence,
// wrong for an editor that wants to splice one item into (or out of, or
// within) ONE chain without disturbing sibling sub-chains (e.g. a homepage's
// feature-group items chain is disjoint from its features chain). These
// three services operate purely on the edges local to the affected node(s).

/// Input for [`insert_into_precedes_chain`]. Exactly one of `after_id` /
/// `before_id` must be set.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InsertIntoPrecedesChainInput {
    pub instance_id: String,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub before_id: Option<String>,
}

/// Input for [`remove_from_precedes_chain`].
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveFromPrecedesChainInput {
    pub instance_id: String,
}

/// Input for [`move_in_precedes_chain`]. Exactly one of `after_id` /
/// `before_id` must be set.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveInPrecedesChainInput {
    pub instance_id: String,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub before_id: Option<String>,
}

/// Result shared by all three chain-splice services.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrecedesChainSpliceResult {
    pub created: Vec<RelationSummary>,
    pub removed: Vec<RelationSummary>,
}

/// One `precedes` edge as tracked by the splice planner. `relation_id: None`
/// means the edge exists only in the in-memory plan (not yet persisted) —
/// produced by [`plan_remove_from_edges`]'s prev→next reconnection so a
/// following [`plan_insert`] call (in `move_in_precedes_chain`) can see and,
/// if the anchor happens to land on it, cancel it before it is ever written.
#[derive(Clone)]
struct PlanEdge {
    relation_id: Option<String>,
    source: String,
    target: String,
}

fn plan_edges_from_relations(relations: &[Relation]) -> Vec<PlanEdge> {
    relations
        .iter()
        .filter(|r| r.relation_type == "precedes")
        .map(|r| PlanEdge {
            relation_id: Some(r.relation_id.clone()),
            source: r.source_instance_id.clone(),
            target: r.target_instance_id.clone(),
        })
        .collect()
}

/// Remove `instance_id`'s incident precedes edges from `edges` in place,
/// reconnecting its predecessor to its successor (as a pending, not-yet-real
/// edge) when both existed. Returns the edges taken out of the plan — filter
/// to `relation_id.is_some()` for the ones that must actually be deleted.
fn plan_remove_from_edges(edges: &mut Vec<PlanEdge>, instance_id: &str) -> Vec<PlanEdge> {
    let mut removed = Vec::new();

    let prev_idx = edges.iter().position(|e| e.target == instance_id);
    let prev_source = prev_idx.map(|i| edges[i].source.clone());
    let next_idx = edges.iter().position(|e| e.source == instance_id);
    let next_target = next_idx.map(|i| edges[i].target.clone());

    if let Some(i) = prev_idx {
        removed.push(edges[i].clone());
    }
    if let Some(i) = next_idx {
        removed.push(edges[i].clone());
    }
    edges.retain(|e| e.source != instance_id && e.target != instance_id);

    if let (Some(p), Some(n)) = (prev_source, next_target) {
        edges.push(PlanEdge {
            relation_id: None,
            source: p,
            target: n,
        });
    }
    removed
}

/// Insert `instance_id` into `edges` at the position named by exactly one of
/// `after_id` / `before_id`. Returns (edges taken out of the plan — filter to
/// `relation_id.is_some()` for real deletes — and new (source, target) pairs
/// to create).
fn plan_insert(
    edges: &mut Vec<PlanEdge>,
    instance_id: &str,
    after_id: Option<&str>,
    before_id: Option<&str>,
) -> (Vec<PlanEdge>, Vec<(String, String)>) {
    let mut removed = Vec::new();
    let mut created = Vec::new();

    if let Some(after) = after_id {
        let old_idx = edges.iter().position(|e| e.source == after);
        created.push((after.to_string(), instance_id.to_string()));
        if let Some(i) = old_idx {
            let old = edges.remove(i);
            created.push((instance_id.to_string(), old.target.clone()));
            removed.push(old);
        }
    } else if let Some(before) = before_id {
        let old_idx = edges.iter().position(|e| e.target == before);
        if let Some(i) = old_idx {
            let old = edges.remove(i);
            created.push((old.source.clone(), instance_id.to_string()));
            removed.push(old);
        }
        created.push((instance_id.to_string(), before.to_string()));
    }

    (removed, created)
}

fn require_exactly_one_anchor(
    instance_id: &str,
    after_id: &Option<String>,
    before_id: &Option<String>,
) -> Result<(), RepositoryError> {
    if after_id.is_some() == before_id.is_some() {
        return Err(RepositoryError::RelationValidation {
            relation_id: instance_id.to_string(),
            message: "exactly one of afterId or beforeId is required".to_string(),
            code: None,
        });
    }
    Ok(())
}

fn require_no_existing_precedes_edges(
    relations: &[Relation],
    instance_id: &str,
) -> Result<(), RepositoryError> {
    let has_edge = relations.iter().any(|r| {
        r.relation_type == "precedes"
            && (r.source_instance_id == instance_id || r.target_instance_id == instance_id)
    });
    if has_edge {
        return Err(RepositoryError::RelationValidation {
            relation_id: instance_id.to_string(),
            message: format!(
                "'{instance_id}' already has precedes edges — remove it from its \
                 current chain before inserting it elsewhere"
            ),
            code: None,
        });
    }
    Ok(())
}

/// Validate every new edge (same E1-E4 gate as `rebuild_precedes_chain`), then
/// apply `removed_edges` (real ones only — a `relation_id: None` `PlanEdge` was
/// never persisted and is silently dropped) and `create_pairs` as one batch.
fn apply_precedes_splice(
    store: &dyn RepositoryStore,
    removed_edges: Vec<PlanEdge>,
    create_pairs: Vec<(String, String)>,
) -> Result<PrecedesChainSpliceResult, RepositoryError> {
    let real_removed: Vec<PlanEdge> = removed_edges
        .into_iter()
        .filter(|e| e.relation_id.is_some())
        .collect();

    let new_relations: Vec<Relation> = if create_pairs.is_empty() {
        Vec::new()
    } else {
        let package = store.load_package()?;
        let (known_instance_ids, instance_type_ids) = load_validation_data(store)?;
        let ctx = RelationValidationContext {
            // Chain edges are always local: they name no repository.
            repository_id: "",
            definitions: &package.relation_type_definitions,
            known_instance_ids: &known_instance_ids,
            instance_type_ids: &instance_type_ids,
        };
        let actor = crate::actor_service::creation_actor(store, false)?;
        let mut rels = Vec::with_capacity(create_pairs.len());
        for (source, target) in create_pairs {
            let relation = Relation {
                source_repository_id: None,
                target_repository_id: None,
                created_by: actor.clone(),
                relation_id: new_instance_id(),
                relation_type: "precedes".to_string(),
                source_instance_id: source,
                target_instance_id: target,
                created_at: None,
                notes: None,
                source_refs: None,
                meta: None,
                extra: Default::default(),
            };
            validate_relation(&relation, &ctx, true)
                .map_err(|errors| refused_by_findings(&relation.relation_id, &errors))?;
            schema_validate_relation(&relation)?;
            rels.push(relation);
        }
        rels
    };

    store.begin_batch();
    let write_result = (|| {
        for e in &real_removed {
            store.delete_relation(
                e.relation_id
                    .as_deref()
                    .expect("real_removed is filtered to Some above"),
            )?;
        }
        for rel in &new_relations {
            store.save_relation(rel)?;
        }
        Ok(())
    })();
    match write_result {
        Ok(()) => store.commit_batch()?,
        Err(e) => {
            let _ = store.abort_batch();
            return Err(e);
        }
    }

    let label_indexes = record_label::build_label_indexes(store).ok();
    let summarize = |relation_id: String, source: &str, target: &str| RelationSummary {
        relation_id,
        relation_type: "precedes".to_string(),
        source_label: label_indexes
            .as_ref()
            .and_then(|(fni, ifi)| resolve_endpoint_label(store, source, fni, ifi)),
        target_label: label_indexes
            .as_ref()
            .and_then(|(fni, ifi)| resolve_endpoint_label(store, target, fni, ifi)),
        source_repository_id: None,
        target_repository_id: None,
        source_instance_id: source.to_string(),
        target_instance_id: target.to_string(),
        created_by: None,
    };

    let removed = real_removed
        .into_iter()
        .map(|e| summarize(e.relation_id.unwrap(), &e.source, &e.target))
        .collect();
    let created = new_relations
        .into_iter()
        .map(|r| summarize(r.relation_id, &r.source_instance_id, &r.target_instance_id))
        .collect();

    Ok(PrecedesChainSpliceResult { created, removed })
}

/// Insert `instance_id` into a `precedes` chain right after `after_id` or
/// right before `before_id` (exactly one required). Chain-local: only edges
/// incident to the anchor and `instance_id` are touched — a disjoint sibling
/// chain is untouched. Errors if `instance_id` already has `precedes` edges
/// (remove it first, or use [`move_in_precedes_chain`]).
pub fn insert_into_precedes_chain(
    store: &dyn RepositoryStore,
    input: InsertIntoPrecedesChainInput,
) -> Result<PrecedesChainSpliceResult, RepositoryError> {
    let InsertIntoPrecedesChainInput {
        instance_id,
        after_id,
        before_id,
    } = input;
    require_exactly_one_anchor(&instance_id, &after_id, &before_id)?;

    let relations = local_relations(store)?;
    require_no_existing_precedes_edges(&relations, &instance_id)?;

    let mut edges = plan_edges_from_relations(&relations);
    let (removed, created) = plan_insert(
        &mut edges,
        &instance_id,
        after_id.as_deref(),
        before_id.as_deref(),
    );
    apply_precedes_splice(store, removed, created)
}

/// Remove `instance_id` from its `precedes` chain, reconnecting its
/// predecessor to its successor when both existed. Chain-local: a disjoint
/// sibling chain is untouched.
pub fn remove_from_precedes_chain(
    store: &dyn RepositoryStore,
    input: RemoveFromPrecedesChainInput,
) -> Result<PrecedesChainSpliceResult, RepositoryError> {
    let relations = local_relations(store)?;
    let mut edges = plan_edges_from_relations(&relations);
    let removed = plan_remove_from_edges(&mut edges, &input.instance_id);
    let created = edges
        .into_iter()
        .filter(|e| e.relation_id.is_none())
        .map(|e| (e.source, e.target))
        .collect();
    apply_precedes_splice(store, removed, created)
}

/// Move `instance_id` to a new position in a `precedes` chain in one batch:
/// remove it from its current position (reconnecting prev→next), then insert
/// it after `after_id` or before `before_id` (exactly one required). Chain-
/// local throughout — a disjoint sibling chain is untouched.
pub fn move_in_precedes_chain(
    store: &dyn RepositoryStore,
    input: MoveInPrecedesChainInput,
) -> Result<PrecedesChainSpliceResult, RepositoryError> {
    let MoveInPrecedesChainInput {
        instance_id,
        after_id,
        before_id,
    } = input;
    require_exactly_one_anchor(&instance_id, &after_id, &before_id)?;

    let relations = local_relations(store)?;
    let mut edges = plan_edges_from_relations(&relations);
    let mut removed = plan_remove_from_edges(&mut edges, &instance_id);
    let (removed2, mut created) = plan_insert(
        &mut edges,
        &instance_id,
        after_id.as_deref(),
        before_id.as_deref(),
    );
    removed.extend(removed2);
    created.extend(
        edges
            .into_iter()
            .filter(|e| e.relation_id.is_none())
            .map(|e| (e.source, e.target)),
    );
    apply_precedes_splice(store, removed, created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::memory::MemoryStore;
    use serde_json::json;

    fn make_store_with_relations() -> MemoryStore {
        let store = MemoryStore::default();
        // RFC-038 [R1]: membership comes from the tree — write real, minimal
        // Note files rather than a manifest.instanceIndex entry, so the
        // catalog's instance set (and [R13] reference resolution) sees them.
        for id in ["note-1", "note-2", "note-3", "note-4"] {
            store
                .save_instance_json(
                    &format!("records/notes/{id}.json"),
                    &json!({"instanceId": id, "sections": []}),
                )
                .unwrap();
        }

        let relations = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
            "relations": [
                {
                    "relationId": "aaaaaaaa-0000-4000-8000-000000000001",
                    "relationType": "contains",
                    "sourceInstanceId": "note-1",
                    "targetInstanceId": "note-2",
                    "createdAt": "2026-01-01T00:00:00Z"
                },
                {
                    "relationId": "aaaaaaaa-0000-4000-8000-000000000002",
                    "relationType": "references",
                    "sourceInstanceId": "note-2",
                    "targetInstanceId": "note-3",
                    "createdAt": "2026-01-01T00:00:00Z"
                },
                {
                    "relationId": "aaaaaaaa-0000-4000-8000-000000000003",
                    "relationType": "contains",
                    "sourceInstanceId": "note-1",
                    "targetInstanceId": "note-4",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "createdBy": {"kind": "ai", "id": "agent:test", "name": "Test agent"}
                }
            ]
        });
        crate::store::write_relations_standalone_for_test(&store, &relations);
        store
    }

    fn make_relation(id: &str, src: &str, tgt: &str, rel_type: &str) -> Relation {
        Relation {
            source_repository_id: None,
            target_repository_id: None,
            created_by: None,
            relation_id: id.to_string(),
            relation_type: rel_type.to_string(),
            source_instance_id: src.to_string(),
            target_instance_id: tgt.to_string(),
            created_at: Some("2026-01-02T00:00:00Z".to_string()),
            notes: None,
            source_refs: None,
            meta: None,
            extra: Default::default(),
        }
    }

    /// srs-rust#1021: the canonical standalone `relation.json` schema requires
    /// `$schema` — a producer holding schema-valid Relation JSON (e.g.
    /// round-tripped from `relation get`) must be able to submit it to
    /// `relation create` unmodified.
    #[test]
    fn parse_relation_input_accepts_canonical_schema_pointer() {
        let value = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
            "relationId": "aaaaaaaa-0000-4000-8000-000000000009",
            "relationType": "contains",
            "sourceInstanceId": "note-1",
            "targetInstanceId": "note-2",
            "createdAt": "2026-01-01T00:00:00Z"
        });
        let relation = parse_relation_input(value).expect("canonical carrier should parse");
        assert_eq!(relation.relation_id, "aaaaaaaa-0000-4000-8000-000000000009");
        assert_eq!(relation.relation_type, "contains");
    }

    #[test]
    fn parse_relation_input_still_accepts_bare_shape_without_schema() {
        let value = json!({
            "relationId": "aaaaaaaa-0000-4000-8000-00000000000a",
            "relationType": "contains",
            "sourceInstanceId": "note-1",
            "targetInstanceId": "note-2"
        });
        let relation = parse_relation_input(value).expect("bare shape should still parse");
        assert_eq!(relation.relation_id, "aaaaaaaa-0000-4000-8000-00000000000a");
    }

    #[test]
    fn parse_relation_input_rejects_mismatched_schema_pointer() {
        let value = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/note.json",
            "relationId": "aaaaaaaa-0000-4000-8000-00000000000b",
            "relationType": "contains",
            "sourceInstanceId": "note-1",
            "targetInstanceId": "note-2"
        });
        let err = parse_relation_input(value).expect_err("wrong $schema must be rejected");
        assert!(
            matches!(err, RepositoryError::InvalidInput { .. }),
            "expected InvalidInput, got {err:?}"
        );
        assert_eq!(err.code(), "invalid-input"); // generic bucket code: the message check below is the discriminator
        assert!(err.to_string().contains("$schema"));
    }

    #[test]
    fn parse_relation_input_does_not_leak_schema_field_into_relation() {
        // The parsed Relation must not itself carry `$schema` — the stored
        // object's `$schema` remains solely `store::relation_object_to_value`'s
        // responsibility, so create's schema-gate check
        // (`schema_validate_relation`) sees the same shape as before.
        let value = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
            "relationId": "aaaaaaaa-0000-4000-8000-00000000000c",
            "relationType": "contains",
            "sourceInstanceId": "note-1",
            "targetInstanceId": "note-2"
        });
        let relation = parse_relation_input(value).unwrap();
        let round_tripped = serde_json::to_value(&relation).unwrap();
        assert!(
            round_tripped.get("$schema").is_none(),
            "Relation must not re-serialize a $schema property: {round_tripped}"
        );
    }

    #[test]
    fn list_relations_resolves_note_labels_via_record_label() {
        // srs-rust#1046: sourceLabel/targetLabel reuse record_label's existing
        // Tier-2 heuristic / Tier-0 Note.title fallback — no new label logic.
        let store = MemoryStore::default();
        store
            .save_instance_json(
                "records/notes/note-1.json",
                &json!({"instanceId": "note-1", "title": "First Note", "sections": []}),
            )
            .unwrap();
        store
            .save_instance_json(
                "records/notes/note-2.json",
                &json!({"instanceId": "note-2", "sections": []}),
            )
            .unwrap();
        let relations = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
            "relations": [{
                "relationId": "aaaaaaaa-0000-4000-8000-000000000009",
                "relationType": "contains",
                "sourceInstanceId": "note-1",
                "targetInstanceId": "note-2",
                "createdAt": "2026-01-01T00:00:00Z"
            }]
        });
        crate::store::write_relations_standalone_for_test(&store, &relations);

        let result = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].source_label.as_deref(), Some("First Note"));
        // note-2 has no title — Note.title fallback is the instance id, same as
        // record_label's own no-title-field behaviour for a Note without a title.
        assert_eq!(result[0].target_label.as_deref(), Some("note-2"));
    }

    #[test]
    fn list_relations_endpoint_with_no_label_source_is_none() {
        // srs-rust#1046: an endpoint that isn't a loadable instance (a Container, a
        // dangling reference) must yield `None`, never panic or error the listing.
        let store = MemoryStore::default();
        store
            .save_instance_json(
                "records/notes/note-1.json",
                &json!({"instanceId": "note-1", "sections": []}),
            )
            .unwrap();
        let relations = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
            "relations": [{
                "relationId": "aaaaaaaa-0000-4000-8000-00000000000a",
                "relationType": "contains",
                "sourceInstanceId": "note-1",
                "targetInstanceId": "does-not-exist",
                "createdAt": "2026-01-01T00:00:00Z"
            }]
        });
        crate::store::write_relations_standalone_for_test(&store, &relations);

        let result = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].target_label, None);
    }

    /// srs-rust#1411 (decision f3f7308e): a list read carries each relation's
    /// stored `createdBy`, and omits the key when the relation has none.
    #[test]
    fn list_relations_carries_created_by_when_stored() {
        let store = make_store_with_relations();
        let result = list_relations(&store, ListRelationsFilter::default()).unwrap();
        let with: Vec<_> = result.iter().filter(|r| r.created_by.is_some()).collect();
        assert_eq!(with.len(), 1);
        assert_eq!(with[0].relation_id, "aaaaaaaa-0000-4000-8000-000000000003");
        assert_eq!(with[0].created_by.as_ref().unwrap().id, "agent:test");
        let json = serde_json::to_value(&result).unwrap();
        let with_key = json
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v.get("createdBy").is_some())
            .count();
        assert_eq!(with_key, 1, "createdBy omitted when absent");
    }

    #[test]
    fn list_relations_returns_all() {
        let store = make_store_with_relations();
        let result = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn list_relations_filters_by_source() {
        let store = make_store_with_relations();
        let filter = ListRelationsFilter {
            source: Some("note-1".to_string()),
            target: None,
            relation_type: None,
            container_id: None,
        };
        let result = list_relations(&store, filter).unwrap();
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|r| r.source_instance_id == "note-1"));
    }

    #[test]
    fn list_relations_filters_by_target() {
        let store = make_store_with_relations();
        let filter = ListRelationsFilter {
            source: None,
            target: Some("note-2".to_string()),
            relation_type: None,
            container_id: None,
        };
        let result = list_relations(&store, filter).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].relation_id,
            "aaaaaaaa-0000-4000-8000-000000000001"
        );
    }

    #[test]
    fn list_relations_filters_by_type() {
        let store = make_store_with_relations();
        let filter = ListRelationsFilter {
            source: None,
            target: None,
            relation_type: Some("contains".to_string()),
            container_id: None,
        };
        let result = list_relations(&store, filter).unwrap();
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|r| r.relation_type == "contains"));
    }

    #[test]
    fn get_relation_by_id_finds_relation() {
        let store = make_store_with_relations();
        let result = get_relation_by_id(&store, "aaaaaaaa-0000-4000-8000-000000000002").unwrap();
        match result {
            GetRelationResult::Found(relation) => {
                assert_eq!(relation.relation_type, "references");
                assert_eq!(relation.source_instance_id, "note-2");
            }
            GetRelationResult::NotFound => panic!("Should have found relation"),
        }
    }

    #[test]
    fn get_relation_by_id_not_found() {
        let store = make_store_with_relations();
        let result = get_relation_by_id(&store, "nonexistent").unwrap();
        match result {
            GetRelationResult::Found(_) => panic!("Should not have found relation"),
            GetRelationResult::NotFound => (),
        }
    }

    #[test]
    fn list_relations_empty_when_no_file() {
        let store = MemoryStore::default();
        let result = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn relation_create_appends() {
        let store = make_store_with_relations();
        let new_relation = make_relation(
            "d0000004-0000-4000-a000-000000000004",
            "note-3",
            "note-4",
            "contains",
        );
        let definitions = vec![RelationTypeDefinition {
            schema: None,
            id: "00000000-0000-0000-0000-000000000099".to_string(),
            version: 1,
            key: "contains".to_string(),
            namespace: "com.test".to_string(),
            label: "Contains".to_string(),
            description: "A contains B".to_string(),
            category: srs_core::types::relation_type_definition::RelationTypeCategory::Composition,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            status: None,
            updated_at: None,
            meta: None,
        }];
        let result = create_relation(&store, new_relation, &definitions).unwrap();
        assert_eq!(
            result.relation.relation_id,
            "d0000004-0000-4000-a000-000000000004"
        );

        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert_eq!(all.len(), 4);
    }

    /// A store with two Tier-2 Records bound to the given Type ids, for E4-on-create
    /// tests (#556, re-keyed onto the Type system by srs-rust#910's semanticObjectType
    /// collapse — srs#372/#383/#524). Written through the typed `save_record` seam
    /// (ADR-042) rather than raw JSON, so the fixtures are real catalog-valid Records.
    fn make_store_with_typed_instances(src_type_id: &str, tgt_type_id: &str) -> MemoryStore {
        use srs_core::types::record::{FieldValues, Record};
        let store = MemoryStore::default();
        store
            .save_record(&Record {
                created_by: None,
                field_meta: None,
                instance_id: "00000000-0000-4000-8000-00000000005c".to_string(),
                type_id: src_type_id.to_string(),
                type_version: 1,
                type_namespace: "com.test".to_string(),
                type_name: "src-type".to_string(),
                field_values: FieldValues::new(),
                lifecycle_state: None,
                tags: None,
                created_at: Some("2026-01-01T00:00:00Z".to_string()),
                updated_at: None,
                extra: std::collections::BTreeMap::new(),
            })
            .unwrap();
        store
            .save_record(&Record {
                created_by: None,
                field_meta: None,
                instance_id: "00000000-0000-4000-8000-00000000007c".to_string(),
                type_id: tgt_type_id.to_string(),
                type_version: 1,
                type_namespace: "com.test".to_string(),
                type_name: "tgt-type".to_string(),
                field_values: FieldValues::new(),
                lifecycle_state: None,
                tags: None,
                created_at: Some("2026-01-01T00:00:00Z".to_string()),
                updated_at: None,
                extra: std::collections::BTreeMap::new(),
            })
            .unwrap();
        store
    }

    /// A relation type definition keyed `com.test/links` with the given `requireSameType`.
    fn links_def(require_same: Option<bool>) -> RelationTypeDefinition {
        use srs_core::types::relation_type_definition::RelationTypeCategory;
        RelationTypeDefinition {
            schema: None,
            id: "11111111-1111-4111-8111-111111111111".to_string(),
            version: 1,
            key: "com.test/links".to_string(),
            namespace: "com.test".to_string(),
            label: "Links".to_string(),
            description: "source links to target".to_string(),
            category: RelationTypeCategory::Association,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: require_same,
            status: None,
            updated_at: None,
            meta: None,
        }
    }

    #[test]
    fn create_relation_rejects_declared_inverse_form() {
        // srs-rust#559 (R2/T007): `part-of` is the declared inverse of `contains`.
        let store = make_store_with_typed_instances("type-one", "type-one");
        let mut def = links_def(None);
        def.inverse_type = Some("com.test/linked-by".to_string());
        let rel = make_relation(
            "d0000007-0000-4000-a000-000000000007",
            "00000000-0000-4000-8000-00000000005c",
            "00000000-0000-4000-8000-00000000007c",
            "com.test/linked-by",
        );
        let err = create_relation(&store, rel, &[def]).unwrap_err();
        assert_eq!(err.code(), "relation-inverse-form");
        match err {
            RepositoryError::RelationInverseForm(d) => {
                let RelationInverseFormDetail {
                    canonical_type,
                    source_instance_id,
                    target_instance_id,
                    ..
                } = *d;
                assert_eq!(canonical_type, "com.test/links");
                assert_eq!(source_instance_id, "00000000-0000-4000-8000-00000000005c");
                assert_eq!(target_instance_id, "00000000-0000-4000-8000-00000000007c");
            }
            other => panic!("expected RelationInverseForm, got {other:?}"),
        }
        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert!(
            all.is_empty(),
            "rejected inverse-form edge must not persist"
        );
    }

    #[test]
    fn create_relation_accepts_canonical_form_of_declared_inverse() {
        let store = make_store_with_typed_instances("type-one", "type-one");
        let mut def = links_def(None);
        def.inverse_type = Some("com.test/linked-by".to_string());
        let rel = make_relation(
            "d0000008-0000-4000-a000-000000000008",
            "00000000-0000-4000-8000-00000000005c",
            "00000000-0000-4000-8000-00000000007c",
            "com.test/links",
        );
        create_relation(&store, rel, &[def]).expect("canonical form is accepted");
    }

    #[test]
    fn create_relation_refusal_carries_the_findings_own_code() {
        // srs-rust#1794: unknown type and unknown endpoint each come
        // back under their own code; `report()` carries the same code on the wire.
        let store = make_store_with_typed_instances("type-one", "type-one");
        let a = "00000000-0000-4000-8000-00000000005c";
        let b = "00000000-0000-4000-8000-00000000007c";
        let missing = "00000000-0000-4000-8000-0000000000ff";
        let cases = [
            (
                "d0000a01-0000-4000-a000-000000000a01",
                a,
                b,
                "com.test/not-installed",
                "relation-type-unknown",
            ),
            (
                "d0000a02-0000-4000-a000-000000000a02",
                a,
                missing,
                "com.test/links",
                "relation-endpoint-unknown",
            ),
        ];
        for (id, src, tgt, ty, want) in cases {
            let err = create_relation(&store, make_relation(id, src, tgt, ty), &[links_def(None)])
                .unwrap_err();
            assert_eq!(err.code(), want, "{err:?}");
            assert_eq!(err.report().code, want);
        }
    }

    #[test]
    fn create_relation_enforces_e4_require_same_type() {
        // Regression for #556 (re-keyed by srs-rust#910): E4 was dead on create because
        // the type-id map was empty, so a mismatched-type relation was accepted.
        let store = make_store_with_typed_instances("type-one", "type-two");
        let def = links_def(Some(true));
        let rel = make_relation(
            "d0000006-0000-4000-a000-000000000006",
            "00000000-0000-4000-8000-00000000005c",
            "00000000-0000-4000-8000-00000000007c",
            "com.test/links",
        );
        let err = create_relation(&store, rel, &[def]).unwrap_err();
        // srs-rust#1794: the finding's own code is the wire code, not a generic bucket.
        assert_eq!(err.code(), "relation-type-constraint");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("E4"),
            "expected an E4 type-constraint error, got: {msg}"
        );
        // The offending relation must NOT have been persisted.
        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert!(all.is_empty(), "relation must not be written on E4 failure");
    }

    #[test]
    fn create_relation_allows_same_type_under_require_same_type() {
        let store = make_store_with_typed_instances("type-one", "type-one");
        let def = links_def(Some(true));
        let rel = make_relation(
            "d0000007-0000-4000-a000-000000000007",
            "00000000-0000-4000-8000-00000000005c",
            "00000000-0000-4000-8000-00000000007c",
            "com.test/links",
        );
        let result = create_relation(&store, rel, &[def]);
        assert!(
            result.is_ok(),
            "matching types must not trip E4: {result:?}"
        );
    }

    #[test]
    fn create_relation_allows_untyped_endpoints_under_constrained_type() {
        // Endpoints carry NO typeId (Tier-0 Notes), so E4 must stay a no-op even under a
        // constrained type — proves the fix doesn't over-reject (the `if let Some` guard holds).
        let store = MemoryStore::default();
        store
            .save_instance_json(
                "records/notes/src.json",
                &json!({ "instanceId": "00000005-5c00-4000-8000-000000000005", "sections": [] }),
            )
            .unwrap();
        store
            .save_instance_json(
                "records/notes/tgt.json",
                &json!({ "instanceId": "00000005-7960-4000-8000-000000000005", "sections": [] }),
            )
            .unwrap();

        let def = links_def(Some(true));
        let rel = make_relation(
            "d0000005-0000-4000-a000-000000000005",
            "00000005-5c00-4000-8000-000000000005",
            "00000005-7960-4000-8000-000000000005",
            "com.test/links",
        );
        let result = create_relation(&store, rel, &[def]);
        assert!(
            result.is_ok(),
            "untyped endpoints must not trip E4: {result:?}"
        );
    }

    #[test]
    fn load_relations_denies_declared_relations_path_collection() {
        let store = MemoryStore::default();
        let mut manifest = store.load_manifest().unwrap();
        manifest
            .extra
            .insert("relationsPath".to_string(), json!("relations/custom.json"));
        store.save_manifest(&manifest).unwrap();

        let relations = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
            "relations": [
                {
                    "relationId": "rc1",
                    "relationType": "precedes",
                    "sourceInstanceId": "a",
                    "targetInstanceId": "b",
                    "createdAt": "2026-01-01T00:00:00Z"
                }
            ]
        });
        store
            .save_relations_json("relations/custom.json", &relations)
            .unwrap();

        // Post-flip: a declared relationsPath collection is denied for a
        // normal reader ([R11]); only the exempt migration surface reads it.
        let err = load_relations(&store).unwrap_err();
        assert_eq!(err.code(), "invalid-snapshot-data"); // generic bucket code: the message check below is the discriminator
        assert!(
            err.to_string().contains("[R11]"),
            "declared-path collection denied: {err}"
        );
    }

    #[test]
    fn create_relation_writes_standalone_object_never_the_collection() {
        // RFC-038 Change E: create writes exactly one standalone relation object,
        // never the transitional collection — even when a manifest relationsPath
        // is declared (supersedes the #560 collection-era behavior).
        let store = MemoryStore::default();
        let mut manifest = store.load_manifest().unwrap();
        manifest
            .extra
            .insert("relationsPath".to_string(), json!("relations/custom.json"));
        store.save_manifest(&manifest).unwrap();
        // RFC-038 [R1]/[R13]: relation endpoints must resolve to real discovered
        // instances — write minimal Note files rather than a manifest index entry.
        for id in ["src-1", "tgt-1"] {
            store
                .save_instance_json(
                    &format!("records/notes/{id}.json"),
                    &json!({"instanceId": id, "sections": []}),
                )
                .unwrap();
        }

        let def = links_def(None);
        let rel = make_relation(
            "da000001-0000-4000-a000-000000000001",
            "src-1",
            "tgt-1",
            "com.test/links",
        );
        create_relation(&store, rel, &[def]).unwrap();

        let raw = store
            .load_relations_json("relations/da000001-0000-4000-a000-000000000001.json")
            .expect("relation must be written as a standalone object");
        assert_eq!(
            raw.get("$schema").and_then(|v| v.as_str()),
            Some(crate::store::RELATION_OBJECT_SCHEMA_URL),
            "standalone object must carry the pinned $schema"
        );
        assert!(
            store.load_relations_json("relations/custom.json").is_err(),
            "create must not write the manifest-declared collection"
        );
        assert!(
            store
                .load_relations_json("relations/relations-collection.json")
                .is_err(),
            "create must not write the default collection"
        );
    }

    #[test]
    fn create_relation_writes_only_its_own_file() {
        // Pre-existing standalone relation files are left byte-for-byte
        // untouched by create ([R11]: one object per file, no shared writes).
        let store = make_store_with_relations();
        let sibling = "relations/aaaaaaaa-0000-4000-8000-000000000001.json";
        let before = store.load_relations_json(sibling).unwrap();

        let def = links_def(None);
        let rel = make_relation(
            "da000002-0000-4000-a000-000000000002",
            "note-1",
            "note-3",
            "com.test/links",
        );
        create_relation(&store, rel, &[def]).unwrap();

        let after = store.load_relations_json(sibling).unwrap();
        assert_eq!(before, after, "sibling relation file untouched by create");
        assert!(store
            .load_relations_json("relations/da000002-0000-4000-a000-000000000002.json")
            .is_ok());

        // Dual read enumerates both forms.
        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert_eq!(all.len(), 4);
        assert!(all
            .iter()
            .any(|r| r.relation_id == "da000002-0000-4000-a000-000000000002"));
    }

    #[test]
    fn delete_relation_standalone_touches_only_its_file() {
        let store = make_store_with_relations();
        let def = links_def(None);
        create_relation(
            &store,
            make_relation(
                "da000002-0000-4000-a000-000000000002",
                "note-1",
                "note-3",
                "com.test/links",
            ),
            &[def],
        )
        .unwrap();
        let sibling = "relations/aaaaaaaa-0000-4000-8000-000000000001.json";
        let before = store.load_relations_json(sibling).unwrap();

        let result = delete_relation(&store, "da000002-0000-4000-a000-000000000002").unwrap();
        assert_eq!(
            result.path,
            "relations/da000002-0000-4000-a000-000000000002.json"
        );
        let after = store.load_relations_json(sibling).unwrap();
        assert_eq!(
            before, after,
            "sibling relation file untouched by standalone delete"
        );
        assert!(store
            .load_relations_json("relations/da000002-0000-4000-a000-000000000002.json")
            .is_err());
    }

    #[test]
    fn duplicate_relation_id_names_all_locators() {
        // [R12] across forms survives only on the [R21]-exempt migration
        // surface — a normal reader is denied at the collection itself ([R11]).
        let dup_id = "dd00d0d0-0000-4000-a000-00000000dddd";
        let doc = serde_json::json!({
            "srsj": "2",
            "manifest": { "dataModelRevision": 2 },
            "data": {
                "relations/relations-collection.json": {
                    "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
                    "relations": [{
                        "relationId": dup_id,
                        "relationType": "contains",
                        "sourceInstanceId": "note-1",
                        "targetInstanceId": "note-2",
                        "createdAt": "2026-01-01T00:00:00Z"
                    }]
                }
            }
        });
        let exempt = crate::srsj::open_srsj_for_migration(&doc.to_string()).unwrap();
        exempt
            .save_relation(&make_relation(dup_id, "note-1", "note-2", "contains"))
            .unwrap();

        // Exempt surface: the duplicate is detected and names both locators.
        let err = load_relations(&exempt).unwrap_err();
        match &err {
            RepositoryError::DuplicateRelationId {
                relation_id,
                locators,
            } => {
                assert_eq!(relation_id, dup_id);
                assert_eq!(locators.len(), 2);
                assert!(locators
                    .iter()
                    .any(|l| l == "relations/relations-collection.json#relations[0]"));
                assert!(locators
                    .iter()
                    .any(|l| l == &format!("relations/{dup_id}.json")));
            }
            other => panic!("expected DuplicateRelationId, got {other:?}"),
        }

        // Normal reader: the collection itself is the error ([R11]). A normal reader opens
        // only revision 10 (RFC-052 [R7]), and the ladder refuses a collection, so the
        // collection is placed into a corpus laddered without it.
        let mut bare = doc.clone();
        let collection = bare["data"]
            .as_object_mut()
            .unwrap()
            .remove("relations/relations-collection.json")
            .unwrap();
        let mut laddered: serde_json::Value =
            serde_json::from_str(&crate::validation::fixture_ladder::srsj(&bare.to_string()))
                .unwrap();
        laddered["data"]["relations/relations-collection.json"] = collection;
        let normal = crate::srsj::open_srsj(&laddered.to_string()).unwrap();
        let err = load_relations(&normal).unwrap_err();
        assert_eq!(err.code(), "invalid-snapshot-data"); // generic bucket code: the message check below is the discriminator
        assert!(
            err.to_string().contains("[R11]"),
            "normal reader is denied at the collection: {err}"
        );
    }
    /// srs-rust#1680: creating an edge that already exists is idempotent. The second
    /// create returns the stored relation unchanged and writes nothing, so the write
    /// path agrees with `repo validate`'s duplicate-edge check (srs-rust#557).
    #[test]
    fn create_relation_is_idempotent_for_an_existing_edge() {
        let store = make_store_with_relations();
        let def = links_def(None);
        let first = create_relation(
            &store,
            make_relation(
                "da000004-0000-4000-a000-000000000004",
                "note-3",
                "note-4",
                "com.test/links",
            ),
            std::slice::from_ref(&def),
        )
        .unwrap();
        let before = load_relations(&store).unwrap().len();
        // Same edge, a different relationId (and a blank one, as a re-run writer sends).
        for id in ["da000005-0000-4000-a000-000000000005", ""] {
            let again = create_relation(
                &store,
                make_relation(id, "note-3", "note-4", "com.test/links"),
                std::slice::from_ref(&def),
            )
            .unwrap();
            assert_eq!(
                again.relation, first.relation,
                "returns the existing relation"
            );
        }
        let after = load_relations(&store).unwrap();
        assert_eq!(after.len(), before, "nothing written");
        let edge_count = after
            .iter()
            .filter(|r| {
                r.source_instance_id == "note-3"
                    && r.target_instance_id == "note-4"
                    && r.relation_type == "com.test/links"
            })
            .count();
        assert_eq!(edge_count, 1);
    }

    #[test]
    fn create_relation_refuses_duplicate_id() {
        let store = make_store_with_relations();
        let def = links_def(None);
        create_relation(
            &store,
            make_relation(
                "da000003-0000-4000-a000-000000000003",
                "note-1",
                "note-2",
                "com.test/links",
            ),
            std::slice::from_ref(&def),
        )
        .unwrap();
        let err = create_relation(
            &store,
            make_relation(
                "da000003-0000-4000-a000-000000000003",
                "note-2",
                "note-3",
                "com.test/links",
            ),
            &[def],
        )
        .unwrap_err();
        assert!(
            matches!(&err, RepositoryError::RelationValidation { relation_id, message, .. }
                if relation_id == "da000003-0000-4000-a000-000000000003" && message.contains("already exists")),
            "expected duplicate-id refusal, got {err:?}"
        );
    }

    #[test]
    fn two_branch_independent_relation_merge_is_clean() {
        // RFC-038 acceptance test 2 (two-store simulation): two branches from a
        // common base each create one relation; a git merge unions the two
        // standalone files with no textual conflict. Simulated by replaying each
        // branch's file into the base store and asserting both enumerate cleanly.
        let def = links_def(None);

        let branch_a = make_store_with_relations();
        create_relation(
            &branch_a,
            make_relation(
                "da00000a-0000-4000-a000-00000000000a",
                "note-1",
                "note-3",
                "com.test/links",
            ),
            std::slice::from_ref(&def),
        )
        .unwrap();

        let branch_b = make_store_with_relations();
        create_relation(
            &branch_b,
            make_relation(
                "da00000b-0000-4000-a000-00000000000b",
                "note-2",
                "note-4",
                "com.test/links",
            ),
            &[def],
        )
        .unwrap();

        // "Merge": union of the two branches' relation files on top of the base.
        let merged = make_store_with_relations();
        for (branch, path) in [
            (
                &branch_a,
                "relations/da00000a-0000-4000-a000-00000000000a.json",
            ),
            (
                &branch_b,
                "relations/da00000b-0000-4000-a000-00000000000b.json",
            ),
        ] {
            let raw = branch.load_relations_json(path).unwrap();
            merged.save_relations_json(path, &raw).unwrap();
        }

        let all = list_relations(&merged, ListRelationsFilter::default()).unwrap();
        assert_eq!(all.len(), 5, "3 base + 1 from each branch");
        assert!(all
            .iter()
            .any(|r| r.relation_id == "da00000a-0000-4000-a000-00000000000a"));
        assert!(all
            .iter()
            .any(|r| r.relation_id == "da00000b-0000-4000-a000-00000000000b"));
        // No duplicate-id error, and the base relation files are untouched.
        let base = make_store_with_relations();
        for id in [
            "aaaaaaaa-0000-4000-8000-000000000001",
            "aaaaaaaa-0000-4000-8000-000000000002",
            "aaaaaaaa-0000-4000-8000-000000000003",
        ] {
            let path = format!("relations/{id}.json");
            assert_eq!(
                base.load_relations_json(&path).unwrap(),
                merged.load_relations_json(&path).unwrap(),
                "merge touched no shared file"
            );
        }
    }

    #[test]
    fn load_relations_returns_empty_when_no_file() {
        let store = MemoryStore::default();
        let result = load_relations(&store).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn relation_delete_removes() {
        let store = make_store_with_relations();
        let result = delete_relation(&store, "aaaaaaaa-0000-4000-8000-000000000002").unwrap();
        assert_eq!(result.relation_id, "aaaaaaaa-0000-4000-8000-000000000002");
        assert_eq!(
            result.path,
            "relations/aaaaaaaa-0000-4000-8000-000000000002.json"
        );

        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert_eq!(all.len(), 2);
        assert!(!all
            .iter()
            .any(|r| r.relation_id == "aaaaaaaa-0000-4000-8000-000000000002"));
    }

    #[test]
    fn relation_delete_denies_declared_relations_path_collection() {
        let store = MemoryStore::default();
        let mut manifest = store.load_manifest().unwrap();
        manifest
            .extra
            .insert("relationsPath".to_string(), json!("relations/custom.json"));
        store.save_manifest(&manifest).unwrap();

        let relations = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
            "relations": [{
                "relationId": "r-custom",
                "relationType": "precedes",
                "sourceInstanceId": "a",
                "targetInstanceId": "b",
                "createdAt": "2026-01-01T00:00:00Z"
            }]
        });
        store
            .save_relations_json("relations/custom.json", &relations)
            .unwrap();

        // Post-flip the declared-path collection is denied ([R11]) — the
        // delete fails on the collection rather than rewriting the retired
        // form.
        let err = delete_relation(&store, "r-custom").unwrap_err();
        assert_eq!(err.code(), "invalid-snapshot-data"); // generic bucket code: the message check below is the discriminator
        assert!(
            err.to_string().contains("[R11]"),
            "collection delete path denied: {err}"
        );
    }

    #[test]
    fn load_relations_propagates_manifest_parse_error() {
        // A broken manifest (ManifestParse) must not be silently swallowed —
        // load_relations should return the error rather than falling through
        // to default candidate paths.
        use crate::error::RepositoryError;
        use crate::manifest::Manifest;
        use crate::package::Package;
        use crate::repository_lifecycle::{CreateRepositoryResult, InitializeRepositoryInput};
        use crate::store::{RecordTier, RepositoryStore};

        struct BrokenManifestStore;

        impl RepositoryStore for BrokenManifestStore {
            fn repository_root(&self) -> std::path::PathBuf {
                unimplemented!()
            }
            fn repository_exists(&self) -> Result<bool, RepositoryError> {
                unimplemented!()
            }
            fn initialize_repository(
                &self,
                _: &InitializeRepositoryInput,
            ) -> Result<CreateRepositoryResult, RepositoryError> {
                unimplemented!()
            }
            fn load_manifest(&self) -> Result<Manifest, RepositoryError> {
                Err(RepositoryError::ManifestParse {
                    path: std::path::PathBuf::from("manifest.json"),
                    source: serde_json::from_str::<serde_json::Value>("not json").unwrap_err(),
                })
            }
            fn save_manifest(&self, _: &Manifest) -> Result<(), RepositoryError> {
                Ok(())
            }
            fn begin_batch(&self) {
                unimplemented!()
            }
            fn commit_batch(&self) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn abort_batch(&self) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn supports_batch_rollback(&self) -> bool {
                unimplemented!()
            }
            fn load_package(&self) -> Result<Package, RepositoryError> {
                unimplemented!()
            }
            fn load_package_json(&self) -> Result<serde_json::Value, RepositoryError> {
                unimplemented!()
            }
            fn save_package_json(&self, _: &serde_json::Value) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn load_instance_json(&self, _: &str) -> Result<serde_json::Value, RepositoryError> {
                unimplemented!()
            }
            fn save_instance_json(
                &self,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn delete_instance_file(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn ensure_instance_dir(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn list_instance_files(&self, _: &str) -> Result<Vec<String>, RepositoryError> {
                unimplemented!()
            }
            fn record_tier_dir(&self, _tier: RecordTier) -> &'static str {
                unreachable!("record_tier_dir not expected in BrokenManifestStore tests")
            }
            fn save_record(
                &self,
                _: &srs_core::types::record::Record,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn save_note(&self, _: &srs_core::types::note::Note) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn load_record_by_id(
                &self,
                _: &str,
            ) -> Result<srs_core::types::record::Record, RepositoryError> {
                unimplemented!()
            }
            fn load_note_by_id(
                &self,
                _: &str,
            ) -> Result<srs_core::types::note::Note, RepositoryError> {
                unimplemented!()
            }
            fn delete_instance(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn find_instance(
                &self,
                _: &str,
            ) -> Result<Option<crate::index::InstanceRef>, RepositoryError> {
                unimplemented!()
            }
            fn list_instances(
                &self,
                _: &crate::index::InstanceQuery,
            ) -> Result<Vec<crate::index::InstanceRef>, RepositoryError> {
                unimplemented!()
            }
            fn load_relations_json(&self, _: &str) -> Result<serde_json::Value, RepositoryError> {
                unimplemented!()
            }
            fn save_relations_json(
                &self,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn ensure_relations_dir(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn delete_relations_json(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn load_container(
                &self,
                _: &str,
            ) -> Result<srs_core::types::container::Container, RepositoryError> {
                unimplemented!()
            }
            fn save_container(
                &self,
                _: &srs_core::types::container::Container,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn delete_container(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn list_container_summaries(&self) -> Result<Vec<(String, String)>, RepositoryError> {
                unimplemented!()
            }
            #[allow(deprecated)]
            fn load_container_json(&self, _: &str) -> Result<serde_json::Value, RepositoryError> {
                unimplemented!()
            }
            #[allow(deprecated)]
            fn save_container_json(
                &self,
                _: &str,
                _: &serde_json::Value,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            #[allow(deprecated)]
            fn delete_container_file(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            #[allow(deprecated)]
            fn ensure_containers_dir(&self) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn list_files_recursive(&self, _: &str) -> Vec<String> {
                unimplemented!()
            }
            fn load_text_file(&self, _: &str) -> Result<String, RepositoryError> {
                unimplemented!()
            }
            fn save_text_file(&self, _: &str, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn load_binary_file(&self, _: &str) -> Result<Vec<u8>, RepositoryError> {
                unimplemented!()
            }
            fn save_binary_file(&self, _: &str, _: &[u8]) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn delete_source_file(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn validate_package_ref_path(&self, _: &str) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn list_package_boundaries(
                &self,
            ) -> Result<Vec<crate::package_types::PackageBoundary>, RepositoryError> {
                unimplemented!()
            }
            fn load_package_boundary(
                &self,
                _: &crate::package_types::PackageSelector,
            ) -> Result<crate::package_types::PackageBoundary, RepositoryError> {
                unimplemented!()
            }
            fn save_package_boundary_metadata(
                &self,
                _: &crate::package_types::PackageBoundary,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn register_package_boundary(
                &self,
                _: &crate::package_types::PackageSelector,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn add_definition_to_boundary(
                &self,
                _: &crate::package_types::PackageSelector,
                _: crate::package_types::DefinitionKind,
                _: &str,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn remove_definition_from_boundary(
                &self,
                _: &crate::package_types::PackageSelector,
                _: crate::package_types::DefinitionKind,
                _: &str,
            ) -> Result<(), RepositoryError> {
                unimplemented!()
            }
            fn resolve_definition_owner(
                &self,
                _: &str,
                _: crate::package_types::DefinitionKind,
            ) -> Result<crate::package_types::PackageSelector, RepositoryError> {
                unimplemented!()
            }
        }

        let result = load_relations(&BrokenManifestStore);
        assert!(
            matches!(result, Err(RepositoryError::ManifestParse { .. })),
            "expected ManifestParse to propagate, got {:?}",
            result
        );
    }

    fn make_store_with_precedes() -> MemoryStore {
        let store = MemoryStore::default();
        let relations = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
            "relations": [
                {
                    "relationId": "eeeeeeee-0000-4000-8000-000000000051",
                    "relationType": "precedes",
                    "sourceInstanceId": "sec-a",
                    "targetInstanceId": "sec-b",
                    "createdAt": "2026-01-01T00:00:00Z"
                },
                {
                    "relationId": "eeeeeeee-0000-4000-8000-000000000052",
                    "relationType": "precedes",
                    "sourceInstanceId": "sec-b",
                    "targetInstanceId": "sec-c",
                    "createdAt": "2026-01-01T00:00:00Z"
                }
            ]
        });
        crate::store::write_relations_standalone_for_test(&store, &relations);
        store
    }

    #[test]
    fn order_by_precedes_follows_chain() {
        let store = make_store_with_precedes();
        // Input is deliberately out of chain order
        let input = OrderByPrecedesInput {
            instance_ids: vec!["sec-c".into(), "sec-a".into(), "sec-b".into()],
        };
        let result = order_by_precedes(&store, input).unwrap();
        assert_eq!(result.ordered_ids, vec!["sec-a", "sec-b", "sec-c"]);
    }

    #[test]
    fn order_by_precedes_singleton_returns_unchanged() {
        let store = make_store_with_precedes();
        let input = OrderByPrecedesInput {
            instance_ids: vec!["sec-a".into()],
        };
        let result = order_by_precedes(&store, input).unwrap();
        assert_eq!(result.ordered_ids, vec!["sec-a"]);
    }

    #[test]
    fn order_by_precedes_empty_returns_empty() {
        let store = make_store_with_precedes();
        let input = OrderByPrecedesInput {
            instance_ids: vec![],
        };
        let result = order_by_precedes(&store, input).unwrap();
        assert!(result.ordered_ids.is_empty());
    }

    #[test]
    fn order_by_precedes_unknown_ids_included_not_dropped() {
        let store = make_store_with_precedes();
        // "orphan" has no precedes relations but must not be dropped.
        // No records in the store → created_at = None for all. Tiebreak is
        // instance_id ascending: "orphan" < "sec-a" < "sec-b", so orphan is
        // the first head, then sec-a starts the chain.
        let input = OrderByPrecedesInput {
            instance_ids: vec!["sec-b".into(), "sec-a".into(), "orphan".into()],
        };
        let result = order_by_precedes(&store, input).unwrap();
        assert_eq!(result.ordered_ids.len(), 3, "all IDs must be in output");
        // sec-a → sec-b is a chain; orphan is a standalone head
        assert!(result.ordered_ids.contains(&"sec-a".to_string()));
        assert!(result.ordered_ids.contains(&"sec-b".to_string()));
        assert!(result.ordered_ids.contains(&"orphan".to_string()));
        let a = result
            .ordered_ids
            .iter()
            .position(|x| x == "sec-a")
            .unwrap();
        let b = result
            .ordered_ids
            .iter()
            .position(|x| x == "sec-b")
            .unwrap();
        assert!(a < b, "sec-a must precede sec-b in the output");
    }

    fn make_store_for_rebuild_chain(ids: &[&str]) -> MemoryStore {
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };
        let store = MemoryStore::default();
        // RFC-038 [R1]/[R13]: relation endpoints must resolve to real discovered
        // instances — write minimal Note files rather than a manifest index entry.
        for id in ids {
            store
                .save_instance_json(
                    &format!("records/notes/{id}.json"),
                    &json!({"instanceId": id, "sections": []}),
                )
                .unwrap();
        }
        store
            .save_relation_type_definition(
                &None,
                &RelationTypeDefinition {
                    schema: None,
                    id: "00000000-0000-0000-0000-000000000001".to_string(),
                    version: 1,
                    key: "precedes".to_string(),
                    namespace: "com.semanticops.srs".to_string(),
                    label: "Precedes".to_string(),
                    description: "Source precedes target".to_string(),
                    category: RelationTypeCategory::Association,
                    created_at: "2026-01-01T00:00:00Z".to_string(),
                    canonical_direction: None,
                    inverse_type: None,
                    irreflexive: None,
                    require_same_type: None,
                    status: None,
                    updated_at: None,
                    meta: None,
                },
            )
            .unwrap();
        store
    }

    #[test]
    fn test_rebuild_precedes_chain_creates_n_minus_1_edges() {
        let store = make_store_for_rebuild_chain(&["id-a", "id-b", "id-c"]);
        let result = rebuild_precedes_chain(
            &store,
            RebuildPrecedesChainInput {
                instance_ids: vec!["id-a".into(), "id-b".into(), "id-c".into()],
                clear_ids: vec![],
            },
        )
        .unwrap();
        assert_eq!(result.created.len(), 2, "3 ids → 2 edges");
        assert_eq!(result.created[0].source_instance_id, "id-a");
        assert_eq!(result.created[0].target_instance_id, "id-b");
        assert_eq!(result.created[1].source_instance_id, "id-b");
        assert_eq!(result.created[1].target_instance_id, "id-c");
        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert_eq!(
            all.iter().filter(|r| r.relation_type == "precedes").count(),
            2
        );
    }

    #[test]
    fn test_rebuild_precedes_chain_clears_existing_precedes() {
        let store = make_store_for_rebuild_chain(&["id-a", "id-b", "id-c"]);
        // Pre-populate with old precedes edges (b→c and c→a — wrong order)
        crate::store::write_relations_standalone_for_test(
            &store,
            &json!({
                "relations": [
                    {
                        "relationId": "eeeeeeee-0000-4000-8000-00000000ff01",
                        "relationType": "precedes",
                        "sourceInstanceId": "id-b",
                        "targetInstanceId": "id-c",
                        "createdAt": "2026-01-01T00:00:00Z"
                    },
                    {
                        "relationId": "eeeeeeee-0000-4000-8000-00000000ff02",
                        "relationType": "precedes",
                        "sourceInstanceId": "id-c",
                        "targetInstanceId": "id-a",
                        "createdAt": "2026-01-01T00:00:00Z"
                    }
                ]
            }),
        );
        let result = rebuild_precedes_chain(
            &store,
            RebuildPrecedesChainInput {
                instance_ids: vec!["id-a".into(), "id-b".into(), "id-c".into()],
                clear_ids: vec!["id-a".into(), "id-b".into(), "id-c".into()],
            },
        )
        .unwrap();
        assert_eq!(result.created.len(), 2);
        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        let precedes: Vec<_> = all
            .iter()
            .filter(|r| r.relation_type == "precedes")
            .collect();
        assert_eq!(precedes.len(), 2, "old edges replaced by new edges");
        assert!(
            !precedes
                .iter()
                .any(|r| r.relation_id == "eeeeeeee-0000-4000-8000-00000000ff01"),
            "old-1 must be removed"
        );
        assert!(
            !precedes
                .iter()
                .any(|r| r.relation_id == "eeeeeeee-0000-4000-8000-00000000ff02"),
            "old-2 must be removed"
        );
        assert_eq!(result.created[0].source_instance_id, "id-a");
        assert_eq!(result.created[0].target_instance_id, "id-b");
        assert_eq!(result.created[1].source_instance_id, "id-b");
        assert_eq!(result.created[1].target_instance_id, "id-c");
    }

    #[test]
    fn test_rebuild_precedes_chain_empty_instance_ids() {
        let store = make_store_for_rebuild_chain(&["id-a"]);
        let result = rebuild_precedes_chain(
            &store,
            RebuildPrecedesChainInput {
                instance_ids: vec![],
                clear_ids: vec![],
            },
        )
        .unwrap();
        assert!(result.created.is_empty(), "empty input → no edges created");
        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert!(all.is_empty());
    }

    #[test]
    fn test_rebuild_precedes_chain_single_instance_id() {
        let store = make_store_for_rebuild_chain(&["id-a"]);
        let result = rebuild_precedes_chain(
            &store,
            RebuildPrecedesChainInput {
                instance_ids: vec!["id-a".into()],
                clear_ids: vec![],
            },
        )
        .unwrap();
        assert!(result.created.is_empty(), "single id → no edges created");
        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert!(all.is_empty());
    }

    #[test]
    fn test_rebuild_precedes_chain_does_not_clear_non_precedes() {
        let store = make_store_for_rebuild_chain(&["id-a", "id-b"]);
        // Pre-populate with a non-precedes edge involving id-a (should survive)
        // and a precedes edge (should be cleared)
        crate::store::write_relations_standalone_for_test(
            &store,
            &json!({
                "relations": [
                    {
                        "relationId": "eeeeeeee-0000-4000-8000-00000000fe01",
                        "relationType": "contains",
                        "sourceInstanceId": "id-a",
                        "targetInstanceId": "id-b",
                        "createdAt": "2026-01-01T00:00:00Z"
                    },
                    {
                        "relationId": "eeeeeeee-0000-4000-8000-00000000fe02",
                        "relationType": "precedes",
                        "sourceInstanceId": "id-a",
                        "targetInstanceId": "id-b",
                        "createdAt": "2026-01-01T00:00:00Z"
                    }
                ]
            }),
        );
        let result = rebuild_precedes_chain(
            &store,
            RebuildPrecedesChainInput {
                instance_ids: vec!["id-a".into(), "id-b".into()],
                clear_ids: vec!["id-a".into(), "id-b".into()],
            },
        )
        .unwrap();
        assert_eq!(result.created.len(), 1);
        let all = list_relations(&store, ListRelationsFilter::default()).unwrap();
        assert_eq!(all.len(), 2, "non-precedes edge must survive");
        assert!(
            all.iter()
                .any(|r| r.relation_id == "eeeeeeee-0000-4000-8000-00000000fe01"),
            "contains edge must be preserved"
        );
        assert!(
            !all.iter()
                .any(|r| r.relation_id == "eeeeeeee-0000-4000-8000-00000000fe02"),
            "old precedes edge must be removed"
        );
    }

    #[test]
    fn test_rebuild_precedes_chain_roundtrip_json_store() {
        let srsj = serde_json::json!({
            "srsj": "2",
            "manifest": { "dataModelRevision": 2 },
            "data": {
                "package/package.json": {
                    "id": "00000000-0000-0000-0000-000000000099",
                    "namespace": "com.test",
                    "name": "test-package",
                    "version": "1",
                    "relationTypes": ["relation-types/precedes.json"]
                },
                "package/relation-types/precedes.json": {
                    "id": "00000000-0000-0000-0000-000000000001",
                    "version": 1,
                    "namespace": "com.semanticops.srs",
                    "key": "precedes",
                    "label": "Precedes",
                    "description": "Source precedes target",
                    "category": "association",
                    "createdAt": "2026-01-01T00:00:00Z"
                },
                // RFC-038: catalog-backed E2 endpoint resolution needs a real
                // (schema-valid) instance body at each declared path — the old
                // manifest.instance_index-only fixture no longer suffices.
                "records/id-a.json": {"instanceId": "id-a", "sections": []},
                "records/id-b.json": {"instanceId": "id-b", "sections": []},
                "records/id-c.json": {"instanceId": "id-c", "sections": []}
            }
        })
        .to_string();
        let store = crate::validation::fixture_ladder::open_srsj(&srsj).unwrap();
        rebuild_precedes_chain(
            &store,
            RebuildPrecedesChainInput {
                instance_ids: vec!["id-a".into(), "id-b".into(), "id-c".into()],
                clear_ids: vec![],
            },
        )
        .unwrap();
        let exported = crate::srsj::to_srsj_string(&store).unwrap();
        let store2 = crate::validation::fixture_ladder::open_srsj(&exported).unwrap();
        let all = list_relations(&store2, ListRelationsFilter::default()).unwrap();
        let precedes: Vec<_> = all
            .iter()
            .filter(|r| r.relation_type == "precedes")
            .collect();
        assert_eq!(
            precedes.len(),
            2,
            "exactly 2 precedes edges after roundtrip"
        );
        // Enumeration order carries no meaning (RFC-038); assert the edge set.
        assert!(precedes
            .iter()
            .any(|r| r.source_instance_id == "id-a" && r.target_instance_id == "id-b"));
        assert!(precedes
            .iter()
            .any(|r| r.source_instance_id == "id-b" && r.target_instance_id == "id-c"));
    }

    // ── Chain-local splice (srs-rust#1124, Gap 2) ─────────────────────────────

    fn precedes_def() -> RelationTypeDefinition {
        use srs_core::types::relation_type_definition::RelationTypeCategory;
        RelationTypeDefinition {
            schema: None,
            id: "22222222-2222-4222-8222-222222222222".to_string(),
            version: 1,
            key: "precedes".to_string(),
            namespace: "com.semanticops.srs".to_string(),
            label: "Precedes".to_string(),
            description: "source precedes target".to_string(),
            category: RelationTypeCategory::Association,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            status: None,
            updated_at: None,
            meta: None,
        }
    }

    /// A store whose package carries an installed `precedes` RelationTypeDefinition
    /// (so a new precedes edge validates), with a Note file for each of `ids` and
    /// standalone `precedes` relation objects for each `edges` pair.
    fn store_with_precedes_chains(ids: &[&str], edges: &[(&str, &str)]) -> MemoryStore {
        use crate::manifest::Manifest;
        use crate::package::Package;

        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: std::path::PathBuf::from("/memory"),
        };
        let package = Package {
            id: "test-pkg".to_string(),
            namespace: "com.test".to_string(),
            name: "test".to_string(),
            version: "1.0.0".to_string(),
            fields: vec![],
            record_types: vec![],
            relation_type_definitions: vec![precedes_def()],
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

        for id in ids {
            store
                .save_instance_json(
                    &format!("records/notes/{id}.json"),
                    &json!({"instanceId": id, "sections": []}),
                )
                .unwrap();
        }

        let relations: Vec<serde_json::Value> = edges
            .iter()
            .enumerate()
            .map(|(i, (src, tgt))| {
                json!({
                    "relationId": format!("cccccccc-0000-4000-8000-{i:012}"),
                    "relationType": "precedes",
                    "sourceInstanceId": src,
                    "targetInstanceId": tgt,
                    "createdAt": "2026-01-01T00:00:00Z"
                })
            })
            .collect();
        crate::store::write_relations_standalone_for_test(
            &store,
            &json!({
                "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
                "relations": relations
            }),
        );
        store
    }

    fn precedes_edges(store: &MemoryStore) -> Vec<(String, String)> {
        let mut edges: Vec<(String, String)> = load_relations(store)
            .unwrap()
            .into_iter()
            .filter(|r| r.relation_type == "precedes")
            .map(|r| (r.source_instance_id, r.target_instance_id))
            .collect();
        edges.sort();
        edges
    }

    #[test]
    fn insert_into_precedes_chain_requires_exactly_one_anchor() {
        let store = store_with_precedes_chains(&["a", "b"], &[("a", "b")]);
        let err = insert_into_precedes_chain(
            &store,
            InsertIntoPrecedesChainInput {
                instance_id: "m".to_string(),
                after_id: None,
                before_id: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, RepositoryError::RelationValidation { .. }));

        let err2 = insert_into_precedes_chain(
            &store,
            InsertIntoPrecedesChainInput {
                instance_id: "m".to_string(),
                after_id: Some("a".to_string()),
                before_id: Some("b".to_string()),
            },
        )
        .unwrap_err();
        assert!(matches!(err2, RepositoryError::RelationValidation { .. }));
    }

    #[test]
    fn insert_into_precedes_chain_rejects_instance_already_in_a_chain() {
        let store = store_with_precedes_chains(&["a", "b", "c"], &[("a", "b")]);
        let err = insert_into_precedes_chain(
            &store,
            InsertIntoPrecedesChainInput {
                instance_id: "b".to_string(),
                after_id: Some("c".to_string()),
                before_id: None,
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, RepositoryError::RelationValidation { .. }),
            "expected RelationValidation, got {err:?}"
        );
    }

    #[test]
    fn insert_into_precedes_chain_after_splices_in_the_middle_only_touching_that_chain() {
        // Two disjoint chains: a->b->c and x->y. Insert m after b in chain 1.
        let store = store_with_precedes_chains(
            &["a", "b", "c", "x", "y", "m"],
            &[("a", "b"), ("b", "c"), ("x", "y")],
        );
        let result = insert_into_precedes_chain(
            &store,
            InsertIntoPrecedesChainInput {
                instance_id: "m".to_string(),
                after_id: Some("b".to_string()),
                before_id: None,
            },
        )
        .unwrap();

        assert_eq!(result.removed.len(), 1);
        assert_eq!(result.removed[0].source_instance_id, "b");
        assert_eq!(result.removed[0].target_instance_id, "c");
        assert_eq!(result.created.len(), 2);

        let edges = precedes_edges(&store);
        assert_eq!(
            edges,
            vec![
                ("a".to_string(), "b".to_string()),
                ("b".to_string(), "m".to_string()),
                ("m".to_string(), "c".to_string()),
                ("x".to_string(), "y".to_string()),
            ]
        );
    }

    #[test]
    fn insert_into_precedes_chain_before_head_of_chain() {
        let store = store_with_precedes_chains(&["a", "b", "m"], &[("a", "b")]);
        insert_into_precedes_chain(
            &store,
            InsertIntoPrecedesChainInput {
                instance_id: "m".to_string(),
                after_id: None,
                before_id: Some("a".to_string()),
            },
        )
        .unwrap();

        assert_eq!(
            precedes_edges(&store),
            vec![
                ("a".to_string(), "b".to_string()),
                ("m".to_string(), "a".to_string()),
            ]
        );
    }

    #[test]
    fn remove_from_precedes_chain_reconnects_neighbours_leaving_sibling_chain_untouched() {
        let store = store_with_precedes_chains(
            &["a", "b", "c", "x", "y"],
            &[("a", "b"), ("b", "c"), ("x", "y")],
        );
        let result = remove_from_precedes_chain(
            &store,
            RemoveFromPrecedesChainInput {
                instance_id: "b".to_string(),
            },
        )
        .unwrap();

        assert_eq!(result.removed.len(), 2, "both incident edges removed");
        assert_eq!(result.created.len(), 1, "reconnect edge created");
        assert_eq!(result.created[0].source_instance_id, "a");
        assert_eq!(result.created[0].target_instance_id, "c");

        assert_eq!(
            precedes_edges(&store),
            vec![
                ("a".to_string(), "c".to_string()),
                ("x".to_string(), "y".to_string()),
            ]
        );
    }

    #[test]
    fn remove_from_precedes_chain_at_head_only_drops_the_outgoing_edge() {
        let store = store_with_precedes_chains(&["a", "b", "c"], &[("a", "b"), ("b", "c")]);
        let result = remove_from_precedes_chain(
            &store,
            RemoveFromPrecedesChainInput {
                instance_id: "a".to_string(),
            },
        )
        .unwrap();

        assert_eq!(result.removed.len(), 1);
        assert!(result.created.is_empty(), "no predecessor to reconnect");
        assert_eq!(
            precedes_edges(&store),
            vec![("b".to_string(), "c".to_string())]
        );
    }

    #[test]
    fn move_in_precedes_chain_moves_across_disjoint_chains_in_one_batch() {
        // chain1: a->b->c, chain2: x->y. Move c to be after y (into chain2).
        let store = store_with_precedes_chains(
            &["a", "b", "c", "x", "y"],
            &[("a", "b"), ("b", "c"), ("x", "y")],
        );
        move_in_precedes_chain(
            &store,
            MoveInPrecedesChainInput {
                instance_id: "c".to_string(),
                after_id: Some("y".to_string()),
                before_id: None,
            },
        )
        .unwrap();

        assert_eq!(
            precedes_edges(&store),
            vec![
                ("a".to_string(), "b".to_string()),
                ("x".to_string(), "y".to_string()),
                ("y".to_string(), "c".to_string()),
            ]
        );
    }

    #[test]
    fn move_in_precedes_chain_within_same_chain_reorders_correctly() {
        // a->b->c->d. Move b to be after c: a->c->b->d.
        let store = store_with_precedes_chains(
            &["a", "b", "c", "d"],
            &[("a", "b"), ("b", "c"), ("c", "d")],
        );
        move_in_precedes_chain(
            &store,
            MoveInPrecedesChainInput {
                instance_id: "b".to_string(),
                after_id: Some("c".to_string()),
                before_id: None,
            },
        )
        .unwrap();

        // precedes_edges sorts lexicographically for a stable assertion.
        assert_eq!(
            precedes_edges(&store),
            vec![
                ("a".to_string(), "c".to_string()),
                ("b".to_string(), "d".to_string()),
                ("c".to_string(), "b".to_string()),
            ]
        );
    }
}
