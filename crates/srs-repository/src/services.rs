//! # Note Service
//!
//! Public API for note operations. This module is the sole entry point for
//! all note logic. CLI handlers and future API handlers must call these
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
//! let input: CreateNoteInput = serde_json::from_reader(io::stdin())?;
//! let result = note_service::create_note(store, input)?;
//! output::ok("note create", result)
//! ```

use crate::container_service;
use crate::error::RepositoryError;
use crate::index::InstanceQuery;
use crate::record_store::{create_record_in_context, CreateRecordInput};
use crate::relation_service::{self, ListRelationsFilter};
use crate::store::{RecordTier, RepositoryStore};
use crate::writer::new_instance_id;
use serde::{Deserialize, Serialize};
use srs_core::types::note::{Note, NoteSection};
use srs_core::types::record::Record;
use srs_core::types::relation::Relation;
use srs_core::validation::note::validate_note;
use srs_core::validation::relation::validate_relation_type_for_write;
use srs_schema::{SchemaRegistry, NOTE_SCHEMA_ID};

/// Summary of a note for list operations
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteSummary {
    pub instance_id: String,
    pub title: Option<String>,
    pub tags: Vec<String>,
}

/// Filter options for listing notes
#[derive(Debug, Clone, Default)]
pub struct ListNotesFilter {
    pub tag: Option<String>,
    /// If Some, only return notes that are members of this container.
    pub container_id: Option<String>,
}

/// Container-aware create input wrapping the existing Note
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateNoteInput {
    #[serde(flatten)]
    pub note: Note,
    pub container_id: Option<String>,
}

/// Pull the optional `containerId` off a raw note-create payload before the typed
/// `Note` parse strips it (`Note` has no `containerId` field, and parsing through
/// `CreateNoteInput`'s `#[serde(flatten)]` would lose the JSON-path-aware errors that
/// parse keeps — issue #511). Every front end accepting this payload shape (CLI stdin,
/// MCP tool arguments, WASM) shares this check rather than re-deriving it.
pub fn extract_note_container_id(
    raw: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<String>, RepositoryError> {
    match raw.get("containerId") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(RepositoryError::InvalidInput {
            message: format!(
                "Failed to parse note JSON at containerId: expected a string, got {other}"
            ),
        }),
    }
}

/// Refuse a raw note payload that carries a top-level or section key the Note schema does not
/// declare (rfc-decision-2e0cd70a, WRITE verb: a writer never silently discards what it
/// does not understand; srs-rust#1627). The typed `Note` parse drops unknown keys, so this
/// runs on the raw input before it. `also_allowed` names envelope keys the caller strips
/// itself (`containerId` on create). The key set is read from the bundled note schema.
/// Every front end accepting a raw note payload shares this check.
pub fn reject_unknown_note_keys(
    raw: &serde_json::Map<String, serde_json::Value>,
    also_allowed: &[&str],
) -> Result<(), RepositoryError> {
    let schema: serde_json::Value = srs_schema::schema_source(NOTE_SCHEMA_ID)
        .and_then(|src| serde_json::from_str(src).ok())
        .unwrap_or(serde_json::Value::Null);
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else {
        return Ok(());
    };
    // Section keys: the same check against `$defs.NoteSection`.
    if let (Some(sections), Some(sprops)) = (
        raw.get("sections").and_then(|s| s.as_array()),
        schema
            .pointer("/$defs/NoteSection/properties")
            .and_then(|p| p.as_object()),
    ) {
        for (i, sec) in sections.iter().enumerate() {
            for key in sec.as_object().into_iter().flat_map(|o| o.keys()) {
                if !sprops.contains_key(key) {
                    let mut expected: Vec<&str> = sprops.keys().map(String::as_str).collect();
                    expected.sort_unstable();
                    return Err(RepositoryError::InvalidInput {
                        message: format!(
                            "Failed to parse note JSON at sections[{i}].{key}: unknown field '{key}', expected one of {}",
                            expected.join(", ")
                        ),
                    });
                }
            }
        }
    }
    for key in raw.keys() {
        if !props.contains_key(key) && !also_allowed.contains(&key.as_str()) {
            let mut expected: Vec<&str> = props.keys().map(String::as_str).collect();
            expected.extend_from_slice(also_allowed);
            expected.sort_unstable();
            return Err(RepositoryError::InvalidInput {
                message: format!(
                    "Failed to parse note JSON at {key}: unknown field '{key}', expected one of {}",
                    expected.join(", ")
                ),
            });
        }
    }
    Ok(())
}

/// Explicit delete input with optional container scoping
#[derive(Debug)]
pub struct DeleteNoteInput {
    pub id: String,
    pub container_id: Option<String>,
    /// Delete even though Relations target the note, removing them with it.
    /// `false` refuses such a note (srs-rust#1486, as `record delete` does, #1025).
    pub cascade_inbound: bool,
}

/// Result of listing notes
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListNotesResult {
    pub notes: Vec<NoteSummary>,
}

/// Result of getting a note
#[derive(Debug, Clone)]
pub enum GetNoteResult {
    Found(Box<Note>),
    NotFound,
    NotANote { tier: u8 },
}

/// One instance read through a single entry point, tagged by tier (`kind`).
///
/// A Tier 0 Note carries `note`; a Tier 2 Record carries its `RecordSummary` fields. The
/// caller never has to know the tier before choosing a read call.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InstanceRead {
    #[serde(rename_all = "camelCase")]
    Note { note: Box<Note> },
    #[serde(rename_all = "camelCase")]
    Record {
        instance_id: String,
        display_label: String,
        record: Box<Record>,
    },
}

/// Result of creating a note
#[derive(Debug, Clone)]
pub struct CreateNoteResult {
    pub note: Note,
}

/// Result of adding a tag
#[derive(Debug, Clone)]
pub enum AddTagResult {
    Added { note: Note, tag: String },
    AlreadyPresent { note: Note, tag: String },
    NotFound,
}

/// Result of removing a tag
#[derive(Debug, Clone)]
pub enum RemoveTagResult {
    Removed { note: Note, tag: String },
    NotPresent { note: Note, tag: String },
    NotFound,
}

/// Result of updating a note
#[derive(Debug, Clone)]
pub struct UpdateNoteResult {
    pub note: Note,
}

/// Result of deleting a note
#[derive(Debug, Clone)]
pub struct DeleteNoteResult {
    pub instance_id: String,
    /// Every Relation this delete removed as its [R22] cascade, inbound and
    /// outbound alike (srs-rust#1486; the same contract as `DeleteRecordResult`).
    pub cascaded_relations: Vec<crate::relation_service::RelationSummary>,
}

/// Summary of a tag across all tier-0 notes (note-level only)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagSummary {
    pub tag: String,
    pub note_count: usize,
}

/// Result of listing note tags
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListNoteTagsResult {
    pub total_notes: usize,
    pub tags: Vec<TagSummary>,
}

/// Service: List notes with optional tag and container filter
pub fn list_notes(
    store: &dyn RepositoryStore,
    filter: ListNotesFilter,
) -> Result<ListNotesResult, RepositoryError> {
    // Resolve container members once if a container filter is set.
    let member_ids: Option<std::collections::HashSet<String>> =
        if let Some(ref cid) = filter.container_id {
            let members = container_service::list_members(store, cid)?;
            Some(members.into_iter().collect())
        } else {
            None
        };

    let refs = store.list_instances(&InstanceQuery {
        tier: Some(0),
        tag: None,
    })?;
    let mut notes = Vec::new();

    for r in refs {
        // Container membership filter
        if let Some(ref member_set) = member_ids {
            if !member_set.contains(&r.instance_id) {
                continue;
            }
        }

        match store.load_note_by_id(&r.instance_id) {
            Ok(note) => {
                if let Some(ref filter_tag) = filter.tag {
                    let has_tag = note
                        .tags
                        .as_ref()
                        .is_some_and(|tags| tags.contains(filter_tag));
                    if !has_tag {
                        continue;
                    }
                }
                notes.push(NoteSummary {
                    instance_id: r.instance_id.clone(),
                    title: r.title.clone(),
                    tags: note.tags.unwrap_or_default(),
                });
            }
            Err(_) if filter.tag.is_some() => continue,
            Err(_) => notes.push(NoteSummary {
                instance_id: r.instance_id.clone(),
                title: r.title.clone(),
                tags: Vec::new(),
            }),
        }
    }

    Ok(ListNotesResult { notes })
}

/// Service: List distinct tags used across tier-0 notes, with per-tag note counts.
///
/// One catalog snapshot, then one body read per note (RFC-038: tags are
/// catalog-derived — note-level tags only, section tags are not surfaced here).
/// Tags are returned sorted alphabetically. Container scoping is respected
/// when `container_id` is `Some`.
pub fn list_note_tags(
    store: &dyn RepositoryStore,
    container_id: Option<&str>,
) -> Result<ListNoteTagsResult, RepositoryError> {
    let member_ids: Option<std::collections::HashSet<String>> = if let Some(cid) = container_id {
        let members = container_service::list_members(store, cid)?;
        Some(members.into_iter().collect())
    } else {
        None
    };

    let cat = store.catalog()?;
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut total_notes = 0;

    for entry in &cat.instances {
        if entry.tier != Some(0) {
            continue;
        }
        if let Some(ref m) = member_ids {
            if !m.contains(entry.id.as_str()) {
                continue;
            }
        }
        let Some(locator) = entry.locator.as_deref() else {
            continue;
        };
        let Ok(body) = store.load_instance_json(locator) else {
            continue;
        };
        total_notes += 1;
        let r = crate::store::instance_ref_from_body(entry.id.clone(), 0, &body);
        for tag in r.tags {
            *counts.entry(tag).or_insert(0) += 1;
        }
    }

    let tags = counts
        .into_iter()
        .map(|(tag, note_count)| TagSummary { tag, note_count })
        .collect();

    Ok(ListNoteTagsResult { total_notes, tags })
}

/// Service: Create a note and optionally add it to a container atomically.
///
/// If `input.container_id` is Some, the container is verified to exist before
/// creating the note. If creation succeeds, the note is added to the container.
/// If the `add_member` step fails, best-effort rollback via `delete_note`. See
/// ADR-024 for the accepted limitations of this approach.
pub fn create_note_in_context(
    store: &dyn RepositoryStore,
    input: CreateNoteInput,
) -> Result<CreateNoteResult, RepositoryError> {
    if let Some(ref cid) = input.container_id {
        // Validate container exists before writing anything
        container_service::get_container(store, cid)?;
    }

    let result = create_note(store, input.note)?;

    if let Some(ref cid) = input.container_id {
        if let Err(e) =
            container_service::add_member(store, cid, &result.note.instance_id, None, None)
        {
            // Best-effort rollback — same caveats as ADR-024.
            // TODO: fault-injection test for this error arm pending a FailStore test double (see ADR-024).
            let _ = delete_note(store, &result.note.instance_id, true);
            return Err(e);
        }
    }

    Ok(result)
}

/// Service: Delete a note with optional container-scoped membership check.
///
/// If `input.container_id` is Some, the note must be a member of that container —
/// the scope is a *guard*, not a mutation. Removing the membership is
/// `delete_note`'s own cascade (srs-rust#834), which clears every container.
pub fn delete_note_in_context(
    store: &dyn RepositoryStore,
    input: DeleteNoteInput,
) -> Result<DeleteNoteResult, RepositoryError> {
    if let Some(ref cid) = input.container_id {
        if !container_service::is_member(store, cid, &input.id)? {
            return Err(RepositoryError::NotFound {
                path: std::path::PathBuf::from(format!(
                    "Instance '{}' is not a member of container '{}'",
                    input.id, cid
                )),
            });
        }
    }

    delete_note(store, &input.id, input.cascade_inbound)
}

/// Service: Update a note after validating that the ID in the body matches
/// the provided URL/command ID.
///
/// Moves the ID-mismatch check from CLI handlers into the service layer.
pub fn update_note_validated(
    store: &dyn RepositoryStore,
    id: &str,
    note: Note,
) -> Result<UpdateNoteResult, RepositoryError> {
    if note.instance_id != id {
        return Err(RepositoryError::InvalidRepositoryInitialization {
            message: format!(
                "Note ID in body ({}) does not match path ID ({})",
                note.instance_id, id
            ),
        });
    }
    update_note(store, note)
}

/// Input for `graduate_note`.
#[derive(Debug)]
pub struct GraduateNoteInput {
    /// The instance ID of the Tier-0 Note to graduate.
    pub note_id: String,
    /// Type reference in "namespace/name" format (passed to `create_record_in_context`).
    pub type_ref: String,
    /// Optional version pin for the type. None → latest.
    pub type_version: Option<u32>,
    /// Field values, group values, and tags for the new Record.
    pub record_input: CreateRecordInput,
    /// If Some, the new Record is added to this container after creation.
    pub container_id: Option<String>,
}

/// Result of `graduate_note`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraduateNoteResult {
    /// The graduated Note, unchanged by this call. `graduated_at` is never stamped
    /// (srs-rust#779 / srs PR #505: dataModelRevision 4 dropped the field from
    /// `note.json`'s schema — stamping it would write schema-invalid data). The
    /// `derived-from` relation below is the sole graduation-provenance record.
    pub note: Note,
    /// The newly created typed Record.
    pub record: Record,
}

/// The canonical relation type asserted from a graduated Record back to its
/// source Note (R11 — design-note 044; srs-rust#779). This is the sole
/// graduation-provenance mechanism: no `graduatedAt` field is written on any
/// dataModelRevision (rev-3 or rev-4). `pub(crate)`: reused by
/// `graduated_at_migration_service` (srs-rust#896) so the legacy-field
/// migration recognizes the exact same relation, rather than a second
/// literal of the same string.
pub(crate) const GRADUATION_RELATION_TYPE: &str = "derived-from";

/// Does `note_id` already carry a `derived-from` edge asserted by a prior
/// graduation (some Record --derived-from--> this Note)? Used, alongside the
/// legacy `graduated_at` field, so the already-graduated guard recognizes both
/// a relation-only graduation (current writer) and a field-only one (legacy
/// rev-3 data that predates this fix). `pub(crate)`: also the derivability
/// check `graduated_at_migration_service` (srs-rust#896) uses to decide
/// whether a legacy note's field can be dropped outright or must be left in
/// place as underivable.
pub(crate) fn note_has_graduation_relation(
    store: &dyn RepositoryStore,
    note_id: &str,
) -> Result<bool, RepositoryError> {
    let relations = relation_service::list_relations(
        store,
        ListRelationsFilter {
            target: Some(note_id.to_string()),
            relation_type: Some(GRADUATION_RELATION_TYPE.to_string()),
            ..Default::default()
        },
    )?;
    // A record in another repository may derive from this note without being its graduation
    // (RFC-062 [R9]): graduation writes the record here.
    Ok(relations.iter().any(|r| r.source_repository_id.is_none()))
}

/// Promote a Tier-0 Note to a typed Tier-2 Record in one atomic step: creates
/// the Record and asserts a `derived-from` Relation (record -> note) recording
/// the lineage — the flagship R11 transition (srs-rust#779). The Note itself is
/// never mutated: `graduated_at` is not stamped, on any dataModelRevision, since
/// the relation is now the sole graduation-provenance record.
pub fn graduate_note(
    store: &dyn RepositoryStore,
    input: GraduateNoteInput,
) -> Result<GraduateNoteResult, RepositoryError> {
    // Step 1: load and validate the note exists and is a Note (tier 0)
    let note = match get_note_by_id(store, &input.note_id)? {
        GetNoteResult::Found(n) => *n,
        GetNoteResult::NotFound => {
            return Err(RepositoryError::NoteNotFound {
                path: std::path::PathBuf::new(),
                id: input.note_id.clone(),
            })
        }
        GetNoteResult::NotANote { tier } => {
            return Err(RepositoryError::InvalidInput {
                message: format!(
                    "Instance '{}' is not a Note (tier {}); cannot graduate",
                    input.note_id, tier
                ),
            })
        }
    };

    // Step 2: guard against re-graduation (graduation is a one-way promotion).
    // Recognizes both signals: the legacy `graduated_at` field (data written
    // before this fix, still legal to read at any revision) OR an existing
    // `derived-from` edge from a prior graduation (the sole mechanism now).
    if note.graduated_at.is_some() || note_has_graduation_relation(store, &input.note_id)? {
        return Err(RepositoryError::InvalidInput {
            message: format!(
                "Note '{}' is already graduated; cannot graduate again",
                input.note_id
            ),
        });
    }

    // Step 3: pre-validate the relation type before writing the record, so an E1
    // failure (derived-from not installed / retired) surfaces as a clear
    // diagnostic and never leaves a Record with no lineage edge (issue #779
    // acceptance criterion) — same discipline create_record_successor uses.
    let definitions = store.load_package()?.relation_type_definitions;
    validate_relation_type_for_write(&definitions, GRADUATION_RELATION_TYPE).map_err(|e| {
        RepositoryError::RelationValidation {
            relation_id: String::new(),
            code: Some(e.code.as_code()),
            message: e.message,
        }
    })?;

    // Step 4: create the typed Record
    let create_result = create_record_in_context(
        store,
        &input.type_ref,
        input.type_version,
        input.record_input,
        input.container_id,
        None,
    )?;

    // Step 5: assert the derived-from lineage edge (record -> note), atomically
    // with the record creation. Best-effort rollback of the record on failure —
    // same pattern create_record_successor uses for its supersedes/refines edge.
    if let Err(e) = relation_service::create_relation(
        store,
        Relation {
            source_repository_id: None,
            target_repository_id: None,
            created_by: None,
            relation_id: String::new(),
            relation_type: GRADUATION_RELATION_TYPE.to_string(),
            source_instance_id: create_result.record.instance_id.clone(),
            target_instance_id: input.note_id.clone(),
            created_at: Some(chrono::Utc::now().to_rfc3339()),
            notes: None,
            source_refs: None,
            meta: None,
            extra: Default::default(),
        },
        &definitions,
    ) {
        // Best-effort rollback of the record this same call just wrote — see
        // srs-rust#1025's note on `attempt_rollback_delete` for why rollback
        // paths force cascade_inbound rather than hitting the refusal gate.
        let _ = crate::record_store::delete_record(store, &create_result.record.instance_id, true);
        return Err(e);
    }

    Ok(GraduateNoteResult {
        note,
        record: create_result.record,
    })
}

/// Service: Get a note by its instance ID
pub fn get_note_by_id(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<GetNoteResult, RepositoryError> {
    match store.find_instance(id)? {
        Some(r) if r.tier == 0 => Ok(GetNoteResult::Found(Box::new(store.load_note_by_id(id)?))),
        Some(r) => Ok(GetNoteResult::NotANote { tier: r.tier }),
        None => Ok(GetNoteResult::NotFound),
    }
}

/// Service: Read any instance (Note or Record) by its instance ID.
///
/// Returns `None` when no instance has that ID.
pub fn get_instance_by_id(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<Option<InstanceRead>, RepositoryError> {
    match store.find_instance(id)? {
        None => Ok(None),
        Some(r) if r.tier == 0 => Ok(Some(InstanceRead::Note {
            note: Box::new(store.load_note_by_id(id)?),
        })),
        Some(_) => Ok(
            crate::record_store::get_record_summary_by_id(store, id)?.map(|s| {
                InstanceRead::Record {
                    instance_id: s.instance_id,
                    display_label: s.display_label,
                    record: Box::new(s.record),
                }
            }),
        ),
    }
}

/// Service: Create a new note
pub fn create_note(
    store: &dyn RepositoryStore,
    mut note: Note,
) -> Result<CreateNoteResult, RepositoryError> {
    // RFC-046 [R3]/[R4]: the one place a new note is stamped; a request-supplied
    // createdBy is `actor-supplied`. Refuses before any write.
    note.created_by = crate::actor_service::creation_actor(store, note.created_by.is_some())?;
    if note.instance_id.is_empty() {
        note.instance_id = new_instance_id();
    }
    // srs-rust#1698: stamp creation time when the request omits it, as record
    // creation does; an explicit value is kept.
    if note.created_at.is_none() {
        note.created_at = Some(chrono::Utc::now().to_rfc3339());
    }

    // Schema validation before core validation
    let raw = serde_json::to_value(&note).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from("<stdin>"),
        source: e,
    })?;
    SchemaRegistry::global()
        .validate_tolerating_unknown_keys(NOTE_SCHEMA_ID, &raw)
        .map(|_| ())
        .map_err(|e| RepositoryError::SchemaValidation {
            path: std::path::PathBuf::from("<stdin>"),
            message: e.to_string(),
        })?;

    validate_note(&note).map_err(|e| RepositoryError::NoteValidation {
        path: std::path::PathBuf::from("<create>"),
        source: e,
    })?;

    store.save_note(&note)?;

    Ok(CreateNoteResult { note })
}

/// Service: Add a tag to a note
pub fn add_note_tag(
    store: &dyn RepositoryStore,
    id: &str,
    tag: &str,
) -> Result<AddTagResult, RepositoryError> {
    if store.find_instance(id)?.is_none() {
        return Ok(AddTagResult::NotFound);
    }

    let mut note = store.load_note_by_id(id)?;

    let tags = note.tags.get_or_insert_with(Vec::new);
    if tags.contains(&tag.to_string()) {
        return Ok(AddTagResult::AlreadyPresent {
            note,
            tag: tag.to_string(),
        });
    }
    tags.push(tag.to_string());

    store.save_note(&note)?;

    Ok(AddTagResult::Added {
        note,
        tag: tag.to_string(),
    })
}

/// Service: Remove a tag from a note
pub fn remove_note_tag(
    store: &dyn RepositoryStore,
    id: &str,
    tag: &str,
) -> Result<RemoveTagResult, RepositoryError> {
    if store.find_instance(id)?.is_none() {
        return Ok(RemoveTagResult::NotFound);
    }

    let mut note = store.load_note_by_id(id)?;

    let tags = note.tags.get_or_insert_with(Vec::new);
    if !tags.contains(&tag.to_string()) {
        return Ok(RemoveTagResult::NotPresent {
            note,
            tag: tag.to_string(),
        });
    }
    tags.retain(|t| t != tag);
    if tags.is_empty() {
        note.tags = None;
    }

    store.save_note(&note)?;

    Ok(RemoveTagResult::Removed {
        note,
        tag: tag.to_string(),
    })
}

/// Service: Update an existing note
pub fn update_note(
    store: &dyn RepositoryStore,
    mut note: Note,
) -> Result<UpdateNoteResult, RepositoryError> {
    if store.find_instance(&note.instance_id)?.is_none() {
        return Err(RepositoryError::NoteNotFound {
            path: std::path::PathBuf::from(store.record_tier_dir(RecordTier::Note)),
            id: note.instance_id.clone(),
        });
    }
    // RFC-046 [R5]: a whole-object update keeps the stored createdBy; an identical
    // one is allowed, a different/new one is `actor-changed`.
    let stored = store.load_note_by_id(&note.instance_id)?.created_by;
    note.created_by = crate::actor_service::check_update_actor(&note.created_by, &stored)?;

    // Schema validation before core validation
    let raw = serde_json::to_value(&note).map_err(|e| RepositoryError::Serialize {
        path: std::path::PathBuf::from(store.record_tier_dir(RecordTier::Note)),
        source: e,
    })?;
    SchemaRegistry::global()
        .validate_tolerating_unknown_keys(NOTE_SCHEMA_ID, &raw)
        .map(|_| ())
        .map_err(|e| RepositoryError::SchemaValidation {
            path: std::path::PathBuf::from(store.record_tier_dir(RecordTier::Note)),
            message: e.to_string(),
        })?;

    validate_note(&note).map_err(|e| RepositoryError::NoteValidation {
        path: std::path::PathBuf::from(store.record_tier_dir(RecordTier::Note)),
        source: e,
    })?;

    store.save_note(&note)?;

    Ok(UpdateNoteResult { note })
}

/// Authoring fields of a Note changed by `update_note_content`
/// (provenance/lifecycle fields are service-managed). Each is a patch
/// (srs-rust#847): `None` keeps the stored value. `title`: `Some(None)` clears.
/// `tags`/`sections`: `Some([])` clears, `Some([...])` replaces the list.
#[derive(Debug, Clone, Default)]
pub struct UpdateNoteContentInput {
    pub title: Option<Option<String>>,
    pub tags: Option<Vec<String>>,
    pub sections: Option<Vec<NoteSection>>,
}

/// Service: patch a note's authoring fields (title, tags, sections) while
/// preserving its stored `createdBy`, `createdAt`, `sourceRefs`, `meta` etc.
pub fn update_note_content(
    store: &dyn RepositoryStore,
    id: &str,
    input: UpdateNoteContentInput,
) -> Result<UpdateNoteResult, RepositoryError> {
    if store.find_instance(id)?.is_none() {
        return Err(RepositoryError::NoteNotFound {
            path: std::path::PathBuf::from(store.record_tier_dir(RecordTier::Note)),
            id: id.to_string(),
        });
    }
    let mut note = store.load_note_by_id(id)?;
    if input.title.is_none() && input.tags.is_none() && input.sections.is_none() {
        return Ok(UpdateNoteResult { note }); // nothing to change: write nothing
    }
    if let Some(title) = input.title {
        note.title = title;
    }
    if let Some(tags) = input.tags {
        note.tags = (!tags.is_empty()).then_some(tags);
    }
    if let Some(sections) = input.sections {
        note.sections = sections;
    }
    update_note(store, note)
}

/// Service: Delete a note by ID
///
/// RFC-038 Change F: the note's incident references are removed before the note
/// itself, so the delete never leaves a dangling reference behind. Container
/// membership goes first, outside the batch (srs-rust#834); the incident
/// Relations follow as [R22] cascade targets, batched with the note's own
/// removal. See `record_store::delete_record` for the full ordering rationale —
/// the two delete paths share it.
///
/// **Inbound-relations gate (srs-rust#1486).** As `record_store::delete_record`
/// (#1025): before any write, a note that is the **target** of Relations (the
/// provenance direction, e.g. records `derived-from` a vignette) is refused with
/// [`RepositoryError::RecordHasInboundRelations`] unless `cascade_inbound` is
/// `true`. With it, every removed Relation (both directions) comes back in
/// [`DeleteNoteResult::cascaded_relations`].
///
/// No manifest *index* is written: Phase 3 removed the service-layer
/// `instance_index` writes that ADR-007's index-first ordering used to govern.
/// No manifest write is reachable from here: a root-container membership is removed
/// from the root container's file in `containers/` (RFC-052 [R4]).
pub fn delete_note(
    store: &dyn RepositoryStore,
    id: &str,
    cascade_inbound: bool,
) -> Result<DeleteNoteResult, RepositoryError> {
    match store.find_instance(id)? {
        Some(r) if r.tier == 0 => {
            if !cascade_inbound {
                let inbound = crate::relation_service::inbound_relations_to(store, id)?;
                if !inbound.is_empty() {
                    return Err(RepositoryError::RecordHasInboundRelations {
                        instance_id: id.to_string(),
                        count: inbound.len(),
                        relations: inbound,
                    });
                }
            }

            // Change F: container membership is an *explicit container-membership
            // operation*, outside [R22]'s routine-write prohibition. Removed
            // before the instance so the repository stays loadable in every
            // interleaving — see `record_store::delete_record` for the full
            // ordering rationale (#834).
            container_service::remove_instance_from_all_containers(store, id)?;

            store.begin_batch();
            let write_result = crate::relation_service::delete_relations_incident_to(store, id)
                .and_then(|relations| store.delete_instance(id).map(|()| relations));
            let cascaded_relations = match write_result {
                Ok(relations) => {
                    store.commit_batch()?;
                    relations
                }
                Err(e) => {
                    let _ = store.abort_batch();
                    return Err(e);
                }
            };
            Ok(DeleteNoteResult {
                instance_id: id.to_string(),
                cascaded_relations,
            })
        }
        _ => Err(RepositoryError::NoteNotFound {
            path: std::path::PathBuf::from(store.record_tier_dir(RecordTier::Note)),
            id: id.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Manifest;
    use crate::store::memory::MemoryStore;
    use srs_core::types::note::NoteSection;
    use srs_core::types::record::FieldValues;
    use std::path::PathBuf;

    fn make_note(id: &str, title: &str) -> Note {
        Note {
            created_by: None,
            instance_id: id.to_string(),
            title: Some(title.to_string()),
            tags: Some(vec!["test".to_string(), "sample".to_string()]),
            sections: vec![NoteSection {
                name: "body".to_string(),
                label: None,
                content: "content".to_string(),
                content_hint: None,
                tags: None,
            }],
            graduated_at: None,
            source_refs: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        }
    }

    /// Build a MemoryStore pre-loaded with one note and the matching manifest entry.
    fn store_with_note(note: &Note, path: &str) -> MemoryStore {
        let note_val = {
            let mut v = serde_json::to_value(note).unwrap();
            v.as_object_mut().unwrap().insert(
                "$schema".to_string(),
                serde_json::json!("https://srs.semanticops.com/schema/2.0/note.json"),
            );
            v
        };
        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: PathBuf::from("/memory"),
        };
        MemoryStore::new(
            manifest,
            crate::package::Package {
                id: "test-pkg".to_string(),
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
        .with_data(path, note_val)
    }

    fn store_with_two_notes(
        note_a: &Note,
        path_a: &str,
        note_b: &Note,
        path_b: &str,
    ) -> MemoryStore {
        let make_val = |n: &Note| {
            let mut v = serde_json::to_value(n).unwrap();
            v.as_object_mut().unwrap().insert(
                "$schema".to_string(),
                serde_json::json!("https://srs.semanticops.com/schema/2.0/note.json"),
            );
            v
        };
        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: PathBuf::from("/memory"),
        };
        MemoryStore::new(
            manifest,
            crate::package::Package {
                id: "test-pkg".to_string(),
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
        .with_data(path_a, make_val(note_a))
        .with_data(path_b, make_val(note_b))
    }

    #[test]
    fn list_note_tags_empty_store() {
        let store = MemoryStore::default();
        let result = list_note_tags(&store, None).unwrap();
        assert_eq!(result.total_notes, 0);
        assert!(result.tags.is_empty());
    }

    #[test]
    fn list_note_tags_single_note() {
        let note = make_note("11111111-1111-4111-8111-111111111111", "Test");
        let store = store_with_note(&note, "records/notes/test.json");
        let result = list_note_tags(&store, None).unwrap();
        assert_eq!(result.total_notes, 1);
        // make_note sets tags ["test", "sample"] — sorted alphabetically
        assert_eq!(result.tags.len(), 2);
        assert_eq!(result.tags[0].tag, "sample");
        assert_eq!(result.tags[0].note_count, 1);
        assert_eq!(result.tags[1].tag, "test");
        assert_eq!(result.tags[1].note_count, 1);
    }

    #[test]
    fn list_note_tags_shared_tag_counts_correctly() {
        let mut note_a = make_note("aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa", "Alpha");
        note_a.tags = Some(vec!["shared".to_string(), "only-a".to_string()]);
        let mut note_b = make_note("bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb", "Beta");
        note_b.tags = Some(vec!["shared".to_string(), "only-b".to_string()]);

        let store = store_with_two_notes(
            &note_a,
            "records/notes/alpha.json",
            &note_b,
            "records/notes/beta.json",
        );
        let result = list_note_tags(&store, None).unwrap();
        assert_eq!(result.total_notes, 2);
        let shared = result.tags.iter().find(|t| t.tag == "shared").unwrap();
        assert_eq!(shared.note_count, 2);
        let only_a = result.tags.iter().find(|t| t.tag == "only-a").unwrap();
        assert_eq!(only_a.note_count, 1);
    }

    #[test]
    fn list_note_tags_note_with_no_tags_counted_in_total() {
        // RFC-038 [R1]: membership comes from the tree — write a real Note file
        // rather than a manifest.instanceIndex entry.
        let store = MemoryStore::default();
        store
            .save_instance_json(
                "records/notes/untagged.json",
                &serde_json::json!({
                    "instanceId": "11111111-1111-4111-8111-111111111111",
                    "title": "Untagged",
                    "sections": []
                }),
            )
            .unwrap();
        let result = list_note_tags(&store, None).unwrap();
        assert_eq!(result.total_notes, 1);
        assert!(result.tags.is_empty());
    }

    #[test]
    fn list_note_tags_non_note_entries_excluded() {
        // RFC-038 [R1]: membership comes from the tree — write real files rather
        // than manifest.instanceIndex entries.
        let store = MemoryStore::default();
        store
            .save_instance_json(
                "records/notes/note.json",
                &serde_json::json!({
                    "instanceId": "11111111-1111-4111-8111-111111111111",
                    "title": "Note",
                    "sections": []
                }),
            )
            .unwrap();
        // Tier-2 Record — Tier 1 (TypedRecord) is retired (srs-rust#888) and
        // its raw-JSON shape no longer classifies at catalog build, so a
        // Record is the only remaining "non-note" shape to exercise here.
        store
            .save_instance_json(
                "records/tier-2/record.json",
                &serde_json::json!({
                    "instanceId": "22222222-2222-4222-8222-222222222222",
                    "typeId": "33333333-3333-4333-8333-333333333333",
                    "typeVersion": 1,
                    "typeNamespace": "com.test",
                    "typeName": "thing",
                    "fieldValues": {},
                    "tags": ["not-counted"]
                }),
            )
            .unwrap();
        let result = list_note_tags(&store, None).unwrap();
        assert_eq!(result.total_notes, 1);
        assert!(!result.tags.iter().any(|t| t.tag == "not-counted"));
    }

    #[test]
    fn slugify_handles_punctuation_and_collapse() {
        use crate::writer::slugify_instance_name;
        assert_eq!(
            slugify_instance_name("AI-Native SRS Repositories"),
            "ai-native-srs-repositories"
        );
        assert_eq!(
            slugify_instance_name("Meaning: AI + Humans"),
            "meaning-ai-humans"
        );
        assert_eq!(slugify_instance_name("  spaces  "), "spaces");
    }

    #[test]
    fn slugify_caps_length_so_file_names_fit_the_file_system() {
        use crate::writer::slugify_instance_name;
        // srs-rust#1739: a 276-byte derived name failed with "File name too long".
        let long = "nearby ai needs communities ".repeat(20);
        let slug = slugify_instance_name(&long);
        assert!(slug.len() <= 200, "slug is {} bytes", slug.len());
        assert!(!slug.ends_with('-'));
        // Multi-byte characters are cut on a character boundary.
        let wide = "é".repeat(300);
        assert!(slugify_instance_name(&wide).len() <= 200);
        // A full-UUID name still fits in 255 bytes.
        let name = format!("{slug}-{}.json", "0".repeat(36));
        assert!(name.len() <= 255);
    }

    #[test]
    fn list_notes_returns_all_notes() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");
        let result = list_notes(&store, ListNotesFilter::default()).unwrap();
        assert_eq!(result.notes.len(), 1);
        assert_eq!(
            result.notes[0].instance_id,
            "11111111-1111-1111-8111-111111111111"
        );
    }

    #[test]
    fn list_notes_unfiltered_carries_tags() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");
        let result = list_notes(&store, ListNotesFilter::default()).unwrap();
        assert_eq!(result.notes[0].tags, vec!["test", "sample"]);
    }

    #[test]
    fn list_notes_filters_by_tag() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");

        let result = list_notes(
            &store,
            ListNotesFilter {
                tag: Some("test".to_string()),
                container_id: None,
            },
        )
        .unwrap();
        assert_eq!(result.notes.len(), 1);

        let result = list_notes(
            &store,
            ListNotesFilter {
                tag: Some("nonexistent".to_string()),
                container_id: None,
            },
        )
        .unwrap();
        assert_eq!(result.notes.len(), 0);
    }

    #[test]
    fn get_note_by_id_finds_note() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");
        let result = get_note_by_id(&store, "11111111-1111-1111-8111-111111111111").unwrap();
        match result {
            GetNoteResult::Found(n) => assert_eq!(n.title, Some("Test Note".to_string())),
            _ => panic!("Expected Found"),
        }
    }

    #[test]
    fn get_instance_by_id_reads_a_note_and_misses_cleanly() {
        let id = "11111111-1111-1111-8111-111111111111";
        let note = make_note(id, "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");
        match get_instance_by_id(&store, id).unwrap() {
            Some(InstanceRead::Note { note: n }) => assert_eq!(n.instance_id, id),
            other => panic!("expected a note, got {other:?}"),
        }
        assert!(get_instance_by_id(&store, "nonexistent-id")
            .unwrap()
            .is_none());
    }

    #[test]
    fn get_note_by_id_returns_not_found() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");
        let result = get_note_by_id(&store, "nonexistent-id").unwrap();
        match result {
            GetNoteResult::NotFound => {}
            _ => panic!("Expected NotFound"),
        }
    }

    #[test]
    fn get_note_by_id_refuses_non_note() {
        // RFC-038: tier comes from body shape classification, not the index —
        // a real Tier-2 record file makes the instance discoverable. (This
        // used to exercise a hand-authored Tier-1 typed-record file; Tier 1
        // is retired — srs#448/rfc-decision-53635966, srs-rust#888 — and its
        // raw-JSON shape no longer classifies at catalog build.)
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
                id: "test-pkg".to_string(),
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
        );
        store
            .save_instance_json(
                "records/spec.json",
                &serde_json::json!({
                    "instanceId": "22222222-2222-2222-8222-222222222222",
                    "typeId": "33333333-3333-4333-8333-333333333333",
                    "typeVersion": 1,
                    "typeNamespace": "com.test",
                    "typeName": "thing",
                    "fieldValues": {}
                }),
            )
            .unwrap();
        let result = get_note_by_id(&store, "22222222-2222-2222-8222-222222222222").unwrap();
        match result {
            GetNoteResult::NotANote { tier } => assert_eq!(tier, 2),
            _ => panic!("Expected NotANote"),
        }
    }

    #[test]
    fn create_note_mints_id_and_stores_note() {
        let store = MemoryStore::default();
        let note = Note {
            created_by: None,
            instance_id: "".to_string(),
            title: Some("My New Note".to_string()),
            tags: None,
            sections: vec![NoteSection {
                name: "intro".to_string(),
                label: None,
                content: "Hello world".to_string(),
                content_hint: None,
                tags: None,
            }],
            graduated_at: None,
            source_refs: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        };

        let result = create_note(&store, note).unwrap();
        assert!(!result.note.instance_id.is_empty());

        // Note should be loadable from store using slug-id8 path
        let expected_path = format!(
            "records/notes/my-new-note-{}.json",
            &result.note.instance_id[..8]
        );
        let stored = store.load_instance_json(&expected_path).unwrap();
        assert_eq!(
            stored["instanceId"].as_str(),
            Some(result.note.instance_id.as_str())
        );

        // Discoverable via the catalog (RFC-038 [R22]: no manifest index write).
        let found = store.find_instance(&result.note.instance_id).unwrap();
        assert!(found.is_some_and(|r| r.tier == 0));
    }

    #[test]
    fn note_create_no_title_produces_id_only_filename() {
        use srs_core::types::note::NoteSection;
        let store = MemoryStore::default();
        let note = Note {
            created_by: None,
            instance_id: "".to_string(),
            title: None,
            tags: None,
            sections: vec![NoteSection {
                name: "body".to_string(),
                label: None,
                content: "untitled".to_string(),
                content_hint: None,
                tags: None,
            }],
            graduated_at: None,
            source_refs: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        };

        let result = create_note(&store, note).unwrap();
        let expected_path = format!("records/notes/{}.json", &result.note.instance_id[..8]);
        store
            .load_instance_json(&expected_path)
            .expect("note with no title should use id-only filename");
    }

    #[test]
    fn add_note_tag_adds_tag() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");

        let result =
            add_note_tag(&store, "11111111-1111-1111-8111-111111111111", "new-tag").unwrap();

        match result {
            AddTagResult::Added { note, tag } => {
                assert_eq!(tag, "new-tag");
                assert!(note.tags.as_ref().unwrap().contains(&"new-tag".to_string()));
                assert!(note.tags.as_ref().unwrap().contains(&"test".to_string()));
            }
            _ => panic!("Expected Added"),
        }

        // The catalog-derived InstanceRef reflects the new tag ([R22]: tags come
        // from the note body, not a manifest index column).
        let entry_tags = store
            .find_instance("11111111-1111-1111-8111-111111111111")
            .unwrap()
            .unwrap()
            .tags;
        assert!(entry_tags.contains(&"new-tag".to_string()));
    }

    #[test]
    fn add_note_tag_returns_already_present() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");

        let result = add_note_tag(&store, "11111111-1111-1111-8111-111111111111", "test").unwrap();
        match result {
            AddTagResult::AlreadyPresent { .. } => {}
            _ => panic!("Expected AlreadyPresent"),
        }
    }

    #[test]
    fn add_note_tag_returns_not_found() {
        let store = MemoryStore::default();
        let result = add_note_tag(&store, "nonexistent-id", "tag").unwrap();
        match result {
            AddTagResult::NotFound => {}
            _ => panic!("Expected NotFound"),
        }
    }

    /// srs-rust#847: every authoring field is a patch — omitted keeps.
    #[test]
    fn update_note_content_keeps_what_is_omitted() {
        let id = "11111111-1111-1111-8111-111111111111";
        let note = make_note(id, "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");

        let retitled = update_note_content(
            &store,
            id,
            UpdateNoteContentInput {
                title: Some(Some("Retitled".to_string())),
                tags: Some(vec!["t".to_string()]),
                ..Default::default()
            },
        )
        .unwrap()
        .note;
        assert_eq!(retitled.title.as_deref(), Some("Retitled"));
        assert_eq!(retitled.sections, note.sections, "sections kept");

        let cleared = update_note_content(
            &store,
            id,
            UpdateNoteContentInput {
                title: Some(None),
                tags: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap()
        .note;
        assert_eq!(cleared.title, None);
        assert_eq!(cleared.tags, None);
        assert_eq!(cleared.sections, note.sections);

        // Nothing to change: the stored file is not rewritten.
        let before = store
            .load_instance_json("records/notes/test-note.json")
            .unwrap();
        let same = update_note_content(&store, id, UpdateNoteContentInput::default())
            .unwrap()
            .note;
        assert_eq!(same, cleared);
        assert_eq!(
            store
                .load_instance_json("records/notes/test-note.json")
                .unwrap(),
            before
        );
    }

    #[test]
    fn note_update_rewrites_and_updates_manifest() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");

        let updated = Note {
            created_by: None,
            instance_id: note.instance_id.clone(),
            title: Some("Updated Title".to_string()),
            tags: note.tags.clone(),
            sections: note.sections.clone(),
            graduated_at: None,
            source_refs: None,
            meta: None,
            created_at: None,
            updated_at: Some("2026-01-02T00:00:00Z".to_string()),
            extra: Default::default(),
        };

        let result = update_note(&store, updated).unwrap();
        assert_eq!(result.note.title, Some("Updated Title".to_string()));

        let stored = store
            .load_instance_json("records/notes/test-note.json")
            .unwrap();
        assert_eq!(stored["title"].as_str(), Some("Updated Title"));

        // Catalog-derived title reflects the update ([R22]).
        let title_val = store
            .find_instance(&note.instance_id)
            .unwrap()
            .unwrap()
            .title;
        assert_eq!(title_val.as_deref(), Some("Updated Title"));
    }

    #[test]
    fn note_delete_removes_and_updates_manifest() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");

        let result = delete_note(&store, "11111111-1111-1111-8111-111111111111", false).unwrap();
        assert_eq!(result.instance_id, "11111111-1111-1111-8111-111111111111");

        // No longer discoverable ([R22]: membership is tree-derived).
        assert!(store
            .find_instance("11111111-1111-1111-8111-111111111111")
            .unwrap()
            .is_none());
    }

    #[test]
    fn delete_note_removes_file_and_manifest_entry() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");

        delete_note(&store, "11111111-1111-1111-8111-111111111111", false).unwrap();

        assert!(
            store
                .load_instance_json("records/notes/test-note.json")
                .is_err(),
            "file should be removed after delete"
        );
        assert!(
            store
                .find_instance("11111111-1111-1111-8111-111111111111")
                .unwrap()
                .is_none(),
            "note must not be discoverable after delete ([R22])"
        );
    }

    #[test]
    fn delete_note_cascades_incident_relations() {
        // RFC-038 Change F / [R22]: deleting a note removes the Relations
        // incident to it — one collection resident, one standalone object —
        // and leaves non-incident relations alone.
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");
        // Relation endpoints must resolve in the instance set (RFC-038 [R13]).
        store
            .save_instance_json(
                "records/notes/other.json",
                &serde_json::json!({"instanceId": "other-instance", "sections": []}),
            )
            .unwrap();

        crate::store::write_relations_standalone_for_test(
            &store,
            &serde_json::json!({
                "relations": [
                    {
                        "relationId": "eeeeeeee-0000-4000-8000-000000000041",
                        "relationType": "evidences",
                        "sourceInstanceId": "11111111-1111-1111-8111-111111111111",
                        "targetInstanceId": "other-instance"
                    },
                    {
                        "relationId": "eeeeeeee-0000-4000-8000-000000000042",
                        "relationType": "evidences",
                        "sourceInstanceId": "other-instance",
                        "targetInstanceId": "other-instance"
                    }
                ]
            }),
        );
        store
            .save_relation(&srs_core::types::relation::Relation {
                source_repository_id: None,
                target_repository_id: None,
                created_by: None,
                relation_id: "dd000001-0000-4000-a000-000000000001".to_string(),
                relation_type: "evidences".to_string(),
                source_instance_id: "other-instance".to_string(),
                target_instance_id: "11111111-1111-1111-8111-111111111111".to_string(),
                created_at: None,
                notes: None,
                source_refs: None,
                meta: None,
                extra: Default::default(),
            })
            .unwrap();

        // srs-rust#1486: a target of inbound Relations is refused by default and
        // the tree is untouched.
        match delete_note(&store, "11111111-1111-1111-8111-111111111111", false).unwrap_err() {
            RepositoryError::RecordHasInboundRelations { count, .. } => assert_eq!(count, 1),
            other => panic!("expected RecordHasInboundRelations, got {other:?}"),
        }
        assert!(store
            .find_instance("11111111-1111-1111-8111-111111111111")
            .unwrap()
            .is_some());
        assert_eq!(
            crate::relation_service::load_relations(&store)
                .unwrap()
                .len(),
            3
        );

        let result = delete_note(&store, "11111111-1111-1111-8111-111111111111", true).unwrap();
        let mut cascaded: Vec<&str> = result
            .cascaded_relations
            .iter()
            .map(|r| r.relation_id.as_str())
            .collect();
        cascaded.sort();
        assert_eq!(
            cascaded,
            vec![
                "dd000001-0000-4000-a000-000000000001",
                "eeeeeeee-0000-4000-8000-000000000041"
            ],
            "cascade reports both directions"
        );

        let remaining = crate::relation_service::load_relations(&store).unwrap();
        assert_eq!(
            remaining
                .iter()
                .map(|r| r.relation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["eeeeeeee-0000-4000-8000-000000000042"],
            "cascade must remove exactly the incident relations"
        );
    }

    #[test]
    fn note_tag_remove_updates_note() {
        let note = make_note("11111111-1111-1111-8111-111111111111", "Test Note");
        let store = store_with_note(&note, "records/notes/test-note.json");

        // First add a removable tag
        add_note_tag(
            &store,
            "11111111-1111-1111-8111-111111111111",
            "removable-tag",
        )
        .unwrap();

        let result = remove_note_tag(
            &store,
            "11111111-1111-1111-8111-111111111111",
            "removable-tag",
        )
        .unwrap();

        match result {
            RemoveTagResult::Removed { note, tag } => {
                assert_eq!(tag, "removable-tag");
                assert!(!note
                    .tags
                    .as_ref()
                    .unwrap()
                    .contains(&"removable-tag".to_string()));
            }
            _ => panic!("Expected Removed"),
        }
    }

    // --- graduate_note tests ---

    /// MemoryStore with one Note AND a package containing one optional-field type
    /// `com.test/simple-type` (version 1). Lets graduate_note tests call
    /// create_record_in_context with empty field_values (no required fields).
    fn store_with_note_and_type(note: &Note, note_path: &str) -> MemoryStore {
        store_with_note_and_type_and_relations(note, note_path, vec![derived_from_def()])
    }

    /// The canonical `derived-from` RelationTypeDefinition, matching the core
    /// bundle's (`crates/srs-repository/assets/core-bundle.srspkg`) real definition.
    fn derived_from_def() -> srs_core::types::relation_type_definition::RelationTypeDefinition {
        use srs_core::types::relation_type_definition::{
            RelationTypeCategory, RelationTypeDefinition,
        };
        RelationTypeDefinition {
            schema: None,
            id: "b1c2d3e4-f5a6-4b7c-8d9e-0f1a2b3c4d5e".to_string(),
            version: 1,
            key: "derived-from".to_string(),
            namespace: "com.semanticops.srs".to_string(),
            label: "Derived from".to_string(),
            description:
                "Source instance was produced from or substantially informed by target instance."
                    .to_string(),
            category: RelationTypeCategory::Derivation,
            created_at: "2026-05-29T00:00:00Z".to_string(),
            canonical_direction: None,
            inverse_type: None,
            irreflexive: Some(true),
            require_same_type: None,
            status: None,
            updated_at: None,
            meta: None,
        }
    }

    /// Like `store_with_note_and_type`, but with an explicit relation-type-definition
    /// set — lets tests exercise the "derived-from not installed" diagnostic path.
    fn store_with_note_and_type_and_relations(
        note: &Note,
        note_path: &str,
        relation_type_definitions: Vec<
            srs_core::types::relation_type_definition::RelationTypeDefinition,
        >,
    ) -> MemoryStore {
        use crate::package::Package;
        use srs_core::types::field::{AiGuidance, Field, FieldType};
        use srs_core::types::record_type::{FieldAssignment, RecordType};

        let body_field = Field {
            schema: None,
            id: "field-body-00001".to_string(),
            namespace: "com.test".to_string(),
            name: "body".to_string(),
            version: 1,
            field_type: FieldType::string(),
            description: "Body field".to_string(),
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
        };
        let simple_type = RecordType {
            schema: None,
            ai_guidance: None,
            tags: None,
            id: "type-simple-00001".to_string(),
            namespace: "com.test".to_string(),
            name: "simple-type".to_string(),
            version: 1,
            description: "Simple test type".to_string(),
            fields: vec![FieldAssignment {
                field_id: "field-body-00001".to_string(),
                order: 0,
                required: false,
                display_label: None,
                description: None,
            }],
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
        };
        let note_val = {
            let mut v = serde_json::to_value(note).unwrap();
            v.as_object_mut().unwrap().insert(
                "$schema".to_string(),
                serde_json::json!("https://srs.semanticops.com/schema/2.0/note.json"),
            );
            v
        };
        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: PathBuf::from("/memory"),
        };
        let package = Package {
            id: "test-package-00001".to_string(),
            namespace: "com.test".to_string(),
            name: "test-package".to_string(),
            version: "1.0.0".to_string(),
            fields: vec![body_field],
            record_types: vec![simple_type],
            relation_type_definitions,
            views: vec![],
            compositions: vec![],
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        };
        MemoryStore::new(manifest, package).with_data(note_path, note_val)
    }

    #[test]
    fn graduate_note_asserts_derived_from_relation_and_never_stamps_graduated_at() {
        // srs-rust#779: graduation's sole provenance record is the derived-from
        // edge (record -> note); graduated_at is never written (rev-4 dropped the
        // field from note.json's schema — srs PR #505 — and this fix stops
        // writing it on any revision).
        let note = make_note("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "Graduate Me");
        let store = store_with_note_and_type(&note, "records/notes/graduate-me.json");

        let result = graduate_note(
            &store,
            GraduateNoteInput {
                note_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_string(),
                type_ref: "com.test/simple-type".to_string(),
                type_version: None,
                record_input: CreateRecordInput {
                    field_meta: None,
                    field_values: FieldValues::new(),
                    tags: None,
                    lifecycle_state: None,
                    extra: std::collections::BTreeMap::new(),
                },
                container_id: None,
            },
        )
        .unwrap();

        assert!(
            result.note.graduated_at.is_none(),
            "graduated_at must NOT be stamped — the relation is the sole provenance record"
        );
        assert!(
            !result.record.instance_id.is_empty(),
            "record must have an instance ID"
        );
        assert_ne!(
            result.note.instance_id, result.record.instance_id,
            "note and record must have distinct IDs"
        );
        assert_eq!(
            result.note.instance_id,
            "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
        );

        // The derived-from edge must exist: record --derived-from--> note.
        let relations = relation_service::list_relations(
            &store,
            ListRelationsFilter {
                source: Some(result.record.instance_id.clone()),
                target: Some(result.note.instance_id.clone()),
                relation_type: Some("derived-from".to_string()),
                container_id: None,
            },
        )
        .unwrap();
        assert_eq!(
            relations.len(),
            1,
            "graduate_note must assert exactly one derived-from edge (record -> note)"
        );
    }

    #[test]
    fn graduate_note_succeeds_despite_locally_retired_derived_from_because_core_governs() {
        // Originally (#779): a repo-declared Retired `derived-from` was the
        // reachable equivalent of "derived-from does not resolve for new
        // writes", because the pre-ruling-8 merge let a repo's own
        // declaration win by key outright (`merge_core_into_package`), so an
        // outright "missing" core-key definition could never occur but a
        // locally retired one could. RFC-048 ruling 8 / [R11] (srs-rust#1341)
        // forecloses that path too: core governs every key it defines, so a
        // local definition's `status` override — retired or otherwise — on a
        // core key no longer takes effect at all. Core's own `derived-from`
        // (active, no status) governs instead, and graduation succeeds. The
        // local Retired copy still exists on disk; `repo validate` reports it
        // as a `relation-type-core-key-shadow` (RFC-048 [R11]) rather than
        // honouring its status.
        let note = make_note("dddddddd-dddd-4ddd-8ddd-dddddddddddd", "No Relation Type");
        let mut retired_derived_from = derived_from_def();
        retired_derived_from.status =
            Some(srs_core::types::relation_type_definition::RelationTypeStatus::Retired);
        let store = store_with_note_and_type_and_relations(
            &note,
            "records/notes/no-relation-type.json",
            vec![retired_derived_from],
        );

        let result = graduate_note(
            &store,
            GraduateNoteInput {
                note_id: "dddddddd-dddd-4ddd-8ddd-dddddddddddd".to_string(),
                type_ref: "com.test/simple-type".to_string(),
                type_version: None,
                record_input: CreateRecordInput {
                    field_meta: None,
                    field_values: FieldValues::new(),
                    tags: None,
                    lifecycle_state: None,
                    extra: std::collections::BTreeMap::new(),
                },
                container_id: None,
            },
        )
        .expect("core's active derived-from governs; the local Retired shadow must not block it");

        // The derived-from edge must exist: record --derived-from--> note.
        let relations = relation_service::list_relations(
            &store,
            ListRelationsFilter {
                source: Some(result.record.instance_id.clone()),
                target: Some(result.note.instance_id.clone()),
                relation_type: Some("derived-from".to_string()),
                container_id: None,
            },
        )
        .unwrap();
        assert_eq!(
            relations.len(),
            1,
            "graduate_note must assert exactly one derived-from edge (record -> note)"
        );

        // The merged package resolves `derived-from` to core's own definition
        // (no status), never the local Retired shadow.
        let package = store.load_package().unwrap();
        let resolved = package
            .relation_type_definitions
            .iter()
            .find(|rt| rt.key == "derived-from")
            .expect("derived-from must resolve");
        assert_eq!(
            resolved.status, None,
            "core's active derived-from must govern, not the local Retired shadow"
        );
    }

    #[test]
    fn graduate_note_not_found_returns_error() {
        let store = MemoryStore::default();
        let err = graduate_note(
            &store,
            GraduateNoteInput {
                note_id: "nonexistent-id".to_string(),
                type_ref: "com.test/simple-type".to_string(),
                type_version: None,
                record_input: CreateRecordInput {
                    field_meta: None,
                    field_values: FieldValues::new(),
                    tags: None,
                    lifecycle_state: None,
                    extra: std::collections::BTreeMap::new(),
                },
                container_id: None,
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, RepositoryError::NoteNotFound { .. }),
            "expected NoteNotFound, got {:?}",
            err
        );
    }

    #[test]
    fn graduate_note_not_a_note_returns_error() {
        // Manufacture a store where a tier-2 Record exists, not a note
        // (RFC-038: tier comes from body shape, not the index).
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
                id: "test-pkg-00001".to_string(),
                namespace: "com.test".to_string(),
                name: "test-pkg".to_string(),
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
        );
        store
            .save_instance_json(
                "records/typed.json",
                &serde_json::json!({
                    "instanceId": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
                    "typeId": "type-simple-0001",
                    "typeVersion": 1,
                    "typeNamespace": "com.test",
                    "typeName": "simple-type",
                    "fieldValues": {}
                }),
            )
            .unwrap();
        let err = graduate_note(
            &store,
            GraduateNoteInput {
                note_id: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb".to_string(),
                type_ref: "com.test/simple-type".to_string(),
                type_version: None,
                record_input: CreateRecordInput {
                    field_meta: None,
                    field_values: FieldValues::new(),
                    tags: None,
                    lifecycle_state: None,
                    extra: std::collections::BTreeMap::new(),
                },
                container_id: None,
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, RepositoryError::InvalidInput { .. }),
            "expected InvalidInput for non-Note entity, got {:?}",
            err
        );
    }

    #[test]
    fn graduate_note_cross_store_roundtrip() {
        let note = make_note("cccccccc-cccc-4ccc-8ccc-cccccccccccc", "Roundtrip Note");
        let mem_store = store_with_note_and_type(&note, "records/notes/roundtrip-note.json");

        // Graduate on MemoryStore
        let result = graduate_note(
            &mem_store,
            GraduateNoteInput {
                note_id: "cccccccc-cccc-4ccc-8ccc-cccccccccccc".to_string(),
                type_ref: "com.test/simple-type".to_string(),
                type_version: None,
                record_input: CreateRecordInput {
                    field_meta: None,
                    field_values: FieldValues::new(),
                    tags: None,
                    lifecycle_state: None,
                    extra: std::collections::BTreeMap::new(),
                },
                container_id: None,
            },
        )
        .unwrap();

        assert!(
            result.note.graduated_at.is_none(),
            "graduated_at must NOT be stamped"
        );

        // Copy to FileStore and re-read — the note is untouched, and the
        // derived-from edge must survive the memory → file roundtrip.
        let temp = tempfile::TempDir::new().unwrap();
        let file_store = crate::store::FileStore::new(temp.path());
        crate::repository_portability::copy_repository(&mem_store, &file_store).unwrap();

        let reloaded = get_note_by_id(&file_store, "cccccccc-cccc-4ccc-8ccc-cccccccccccc").unwrap();
        match reloaded {
            GetNoteResult::Found(n) => {
                assert!(
                    n.graduated_at.is_none(),
                    "graduated_at must remain unset across the memory → file roundtrip"
                );
            }
            _ => panic!("Expected note to be found in file store after copy"),
        }

        let relations = relation_service::list_relations(
            &file_store,
            ListRelationsFilter {
                source: Some(result.record.instance_id.clone()),
                target: Some("cccccccc-cccc-4ccc-8ccc-cccccccccccc".to_string()),
                relation_type: Some("derived-from".to_string()),
                container_id: None,
            },
        )
        .unwrap();
        assert_eq!(
            relations.len(),
            1,
            "derived-from edge must survive the memory → file roundtrip"
        );
    }

    // ── rollback mechanism ─────────────────────────────────────────────────────

    #[test]
    fn create_then_delete_note_is_manifest_roundtrip() {
        // Verifies the building blocks used by the best-effort rollback in
        // create_note_in_context: that create_note followed by delete_note returns
        // the manifest instance index to its original length. This is the two-step
        // sequence the rollback error arm executes when add_member fails.
        //
        // Note: the error-path trigger (that add_member failure invokes this
        // sequence) is verified by code inspection of the error arm; fault-
        // injection integration testing is deferred (see ADR-024).
        use srs_core::types::note::NoteSection;
        let store = MemoryStore::default();
        // RFC-038 [R22]: membership is tree-derived — count via the catalog.
        let initial_len = store.catalog().unwrap().instances.len();

        let note = Note {
            created_by: None,
            instance_id: "".to_string(),
            title: Some("Rollback Test Note".to_string()),
            tags: None,
            sections: vec![NoteSection {
                name: "body".to_string(),
                label: None,
                content: "rollback content".to_string(),
                content_hint: None,
                tags: None,
            }],
            graduated_at: None,
            source_refs: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        };

        let result = create_note(&store, note).expect("create_note should succeed");

        let after_create_len = store.catalog().unwrap().instances.len();
        assert_eq!(
            after_create_len,
            initial_len + 1,
            "one more discoverable instance after create_note"
        );

        delete_note(&store, &result.note.instance_id, false).expect("delete_note should succeed");

        let after_delete_len = store.catalog().unwrap().instances.len();
        assert_eq!(
            after_delete_len, initial_len,
            "instance count must return to its original value after rollback delete"
        );
    }

    #[test]
    fn create_note_stamps_created_at_when_omitted() {
        // srs-rust#1698: a note created without createdAt (MCP note_create) was
        // left null; records are stamped, notes must be too. An explicit value stays.
        use srs_core::types::note::NoteSection;
        let store = MemoryStore::default();
        let mk = |created_at: Option<String>| Note {
            created_by: None,
            instance_id: String::new(),
            title: None,
            tags: None,
            sections: vec![NoteSection {
                name: "narrative".to_string(),
                label: None,
                content: "x".to_string(),
                content_hint: None,
                tags: None,
            }],
            graduated_at: None,
            source_refs: None,
            created_at,
            updated_at: None,
            meta: None,
            extra: Default::default(),
        };
        let stamped = create_note(&store, mk(None)).unwrap().note;
        assert!(stamped.created_at.is_some(), "createdAt must be stamped");
        let kept = create_note(&store, mk(Some("2020-01-01T00:00:00Z".to_string())))
            .unwrap()
            .note;
        assert_eq!(kept.created_at.as_deref(), Some("2020-01-01T00:00:00Z"));
    }

    #[test]
    fn create_note_in_context_container_branch_success() {
        // Regression test: the container branch of create_note_in_context must
        // continue to work after the rollback error arm was added. Note is created,
        // manifest grows by one, and the note is a member of the container.
        use srs_core::types::container::Container;
        use srs_core::types::note::NoteSection;
        let store = MemoryStore::default();

        let container = Container {
            container_id: "550e8400-e29b-41d4-a716-446655440099".to_string(),
            title: "Test Container".to_string(),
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
        let container_id = container_service::create_container(&store, container)
            .expect("container created")
            .container_id;

        // RFC-038 [R22]: membership is tree-derived — count via the catalog.
        let initial_len = store.catalog().unwrap().instances.len();

        let input = CreateNoteInput {
            note: Note {
                created_by: None,
                instance_id: "".to_string(),
                title: Some("Context Note".to_string()),
                tags: None,
                sections: vec![NoteSection {
                    name: "body".to_string(),
                    label: None,
                    content: "context content".to_string(),
                    content_hint: None,
                    tags: None,
                }],
                graduated_at: None,
                source_refs: None,
                created_at: None,
                updated_at: None,
                meta: None,
                extra: Default::default(),
            },
            container_id: Some(container_id.clone()),
        };

        let result = create_note_in_context(&store, input)
            .expect("create_note_in_context should succeed with valid container");

        let after_len = store.catalog().unwrap().instances.len();
        assert_eq!(
            after_len,
            initial_len + 1,
            "one more discoverable instance after successful create_note_in_context"
        );

        let members = container_service::list_members(&store, &container_id)
            .expect("list_members should succeed");
        assert!(
            members.contains(&result.note.instance_id),
            "note must be a member of the container after create_note_in_context"
        );
    }

    #[test]
    fn graduate_note_legacy_graduated_at_field_reaches_the_guard() {
        // Legacy rev-3 data: a Note graduated before this fix carries only the
        // `graduated_at` field (no derived-from edge). This guard's `graduated_at`
        // branch exists to recognize that shape — but `note.json`'s schema (srs
        // PR #505, dataModelRevision 4) sets `additionalProperties: false` and no
        // longer declares `graduatedAt` at all, and schema validation is enforced
        // unconditionally at catalog load, not gated by the repository's stamped
        // revision. So a store carrying this legacy shape now fails to load
        // before `graduate_note` ever runs — the guard's legacy-field branch is
        // unreachable via the normal validated path. Tracked, not fixed here
        // (needs a real strip-and-preserve-provenance migration): srs-rust#896.
        let mut note = make_note("eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee", "Already Graduated");
        note.graduated_at = Some("2026-01-01T00:00:00Z".to_string());
        let store = store_with_note_and_type(&note, "records/notes/already-graduated.json");
        let err = graduate_note(
            &store,
            GraduateNoteInput {
                note_id: "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee".to_string(),
                type_ref: "com.test/simple-type".to_string(),
                type_version: None,
                record_input: CreateRecordInput {
                    field_meta: None,
                    field_values: FieldValues::new(),
                    tags: None,
                    lifecycle_state: None,
                    extra: std::collections::BTreeMap::new(),
                },
                container_id: None,
            },
        )
        .unwrap_err();
        // RFC-038 Revision 18 [R7]: `graduatedAt` is not in note.json, so it is an
        // unrecognised top-level key: the note loads (with a warning) and the guard
        // is reachable again.
        assert!(
            matches!(&err, RepositoryError::InvalidInput { message } if message.contains("already graduated")),
            "expected the already-graduated guard, got {:?}",
            err
        );
    }

    #[test]
    fn graduate_note_already_graduated_guard_fires_from_relation_only() {
        // Current-writer data: no `graduated_at` field at all (rev-4 shape / this
        // fix's own output), but a prior derived-from edge already points at the
        // note. The guard must recognize this signal too (#779 scope extension).
        let note = make_note(
            "ffffffff-ffff-4fff-8fff-ffffffffffff",
            "Relation-Only Graduated",
        );
        let store = store_with_note_and_type(&note, "records/notes/relation-only.json");

        // A second, unrelated instance to stand in as the derived-from edge's
        // source (E2 requires both endpoints to resolve to known instances).
        let other = make_note("22222222-2222-4222-8222-222222222222", "Some Other Record");
        create_note(&store, other).unwrap();

        // Simulate a prior graduation: assert derived-from from that other
        // instance to this note, with graduated_at left unset.
        relation_service::create_relation(
            &store,
            Relation {
                source_repository_id: None,
                target_repository_id: None,
                created_by: None,
                relation_id: String::new(),
                relation_type: "derived-from".to_string(),
                source_instance_id: "22222222-2222-4222-8222-222222222222".to_string(),
                target_instance_id: "ffffffff-ffff-4fff-8fff-ffffffffffff".to_string(),
                created_at: Some("2026-01-01T00:00:00Z".to_string()),
                notes: None,
                source_refs: None,
                meta: None,
                extra: Default::default(),
            },
            &[derived_from_def()],
        )
        .unwrap();

        let err = graduate_note(
            &store,
            GraduateNoteInput {
                note_id: "ffffffff-ffff-4fff-8fff-ffffffffffff".to_string(),
                type_ref: "com.test/simple-type".to_string(),
                type_version: None,
                record_input: CreateRecordInput {
                    field_meta: None,
                    field_values: FieldValues::new(),
                    tags: None,
                    lifecycle_state: None,
                    extra: std::collections::BTreeMap::new(),
                },
                container_id: None,
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, RepositoryError::InvalidInput { .. }),
            "expected InvalidInput for a note already graduated via relation only, got {:?}",
            err
        );
    }

    // --- Fault-injection tests: ADR-007 delete-ordering invariant for delete_note ---

    // delete_note_index_first_manifest_fail_leaves_note_intact retired by
    // RFC-038 Phase 3 (srs-rust#783): delete_note no longer writes
    // manifest.json at all ([R22]), so the "manifest write fails mid-delete"
    // ordering it exercised cannot occur.

    #[test]
    fn delete_note_file_fail_leaves_note_discoverable() {
        // RFC-038 [R1]/[R22]: the file IS the membership. If the file delete
        // fails, delete_note fails and the note stays fully discoverable —
        // there is no index to get ahead of the file, so no dangling or
        // orphaned intermediate state exists (replaces the retired ADR-007
        // index-first ordering tests).
        use crate::store::memory::FailPoint;

        let note = make_note("cccccccc-cccc-4ccc-8ccc-cccccccccccc", "Fault Note C");
        let path = "records/notes/fault-note-c.json";
        let store = store_with_note(&note, path);
        let instance_id = &note.instance_id;

        store.arm_fail_at(FailPoint::DeleteInstanceFile);
        let result = delete_note(&store, instance_id, false);
        assert!(
            result.is_err(),
            "delete_note must fail when the file delete fails"
        );

        // File still present, note still discoverable — consistent state.
        assert!(store.load_instance_json(path).is_ok());
        assert!(
            store.find_instance(instance_id).unwrap().is_some(),
            "note must remain discoverable when the delete failed"
        );
    }
}
