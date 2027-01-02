//! # CLI Payload Types
//!
//! This module defines the authoritative payload shapes for every CLI command output.
//! All command handlers must serialize their results through these types rather than
//! constructing anonymous `json!({...})` literals.
//!
//! ## Contract
//!
//! - Each struct is the single source of truth for what a command's `payload` field contains.
//! - `#[serde(rename_all = "camelCase")]` on every struct ensures JSON keys are camelCase.
//! - Structs that wrap existing service types (e.g. `NotePayload`) produce identical JSON
//!   to the previous `json!({ "note": note })` literals.
//! - Structs with explicit sub-types (e.g. `NoteListEntry`) preserve the exact field subset
//!   that was previously emitted; they do NOT expose internal service fields not in the
//!   previous output.
//! - `#[derive(JsonSchema)]` on every struct powers Phase 2 golden schema generation and CI.
//!   External embedded types that do not implement `JsonSchema` are annotated with
//!   `#[schemars(with = "serde_json::Value")]` so the outer wrapper schema is still generated.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use srs_core::types::view::RecordProperty as SvcRecordProperty;
use srs_core::types::{
    container::Container,
    field::FieldType,
    lifecycle::Lifecycle,
    note::Note,
    record::Record,
    record_type::RecordType,
    relation::Relation,
    relation_type_definition::RelationTypeDefinition,
    term::Term,
    theme::Theme,
    view::{Composition, View},
    vocabulary::Vocabulary,
};
use srs_repository::navigation_outline_service::{NavigationCoverage, RepositoryOutline};
use srs_repository::render_service as svc_render;
use srs_repository::{
    agent_index_service::AgentIndex,
    analysis::{FoundationNoteSet, MigrationPacket, RepoMap, TagAudit},
    container_service::ContainerSummary,
    container_view_service::ContainerView,
    context_query_service::{
        ContextFocus, EdgeDirection, NeighbourEdge, NeighbourSummary, NeighboursResult, ReachGroup,
        ReachResult, ReachVia, ReachedInstance,
    },
    discovery_service::{
        DiscoveryFacets, DiscoveryHit, DiscoveryResult, FacetCount, FacetCounts, FieldFacet,
    },
    protocol_run_service::RunSummary,
    record_store::{
        AllowedLifecycleTransitionsResult, LifecycleTransitionOption, ListRecordTagsResult,
        RecordSummary, RecordTagSummary,
    },
    relation_service::RelationSummary,
    repository_navigation_service::RepositoryNavigation,
    services::{InstanceRead, ListNoteTagsResult, NoteSummary, TagSummary},
    theme_service::ThemeSummary,
    validation::{RepositoryValidationReport, ValidationSummary},
    view_service::{CompositionSummary, ViewSummary},
    vocabulary_service::TagSetEntry,
};
use std::collections::BTreeMap;
use std::path::PathBuf;

// ── Canonical entity schemas ──────────────────────────────────────────────────

/// Base of the published canonical entity schemas (`srs/docs/schema/2.0/`, mirrored in
/// `srs-schema`). Embedded core entities `$ref` these `$id`s instead of encoding `{}`.
const ENTITY_SCHEMA_BASE: &str = "https://srs.semanticops.com/schema/2.0/";

fn entity_ref(file: &str) -> schemars::schema::Schema {
    schemars::schema::Schema::Object(schemars::schema::SchemaObject {
        reference: Some(format!("{ENTITY_SCHEMA_BASE}{file}.json")),
        ..Default::default()
    })
}

fn entity_list(file: &str) -> schemars::schema::Schema {
    let mut obj = schemars::schema::SchemaObject {
        instance_type: Some(schemars::schema::InstanceType::Array.into()),
        ..Default::default()
    };
    obj.array().items = Some(entity_ref(file).into());
    schemars::schema::Schema::Object(obj)
}

fn entity_opt(file: &str) -> schemars::schema::Schema {
    let mut obj = schemars::schema::SchemaObject::default();
    obj.subschemas().any_of = Some(vec![
        entity_ref(file),
        schemars::schema::Schema::Object(schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::Null.into()),
            ..Default::default()
        }),
    ]);
    schemars::schema::Schema::Object(obj)
}

macro_rules! entity_schemas {
    ($($name:ident, $list:ident, $opt:ident => $file:literal;)*) => {$(
        fn $name(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema { entity_ref($file) }
        #[allow(dead_code)]
        fn $list(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema { entity_list($file) }
        #[allow(dead_code)]
        fn $opt(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema { entity_opt($file) }
    )*};
}

entity_schemas! {
    entity_note, entity_note_list, entity_note_opt => "note";
    entity_record, entity_record_list, entity_record_opt => "record";
    entity_relation, entity_relation_list, entity_relation_opt => "relation";
    entity_container, entity_container_list, entity_container_opt => "container";
    entity_term, entity_term_list, entity_term_opt => "term";
    entity_vocabulary, entity_vocabulary_list, entity_vocabulary_opt => "vocabulary";
    entity_lifecycle, entity_lifecycle_list, entity_lifecycle_opt => "lifecycle";
    entity_view, entity_view_list, entity_view_opt => "view";
    entity_composition, entity_composition_list, entity_composition_opt => "composition";
    entity_theme, entity_theme_list, entity_theme_opt => "theme";
    entity_relation_type, entity_relation_type_list, entity_relation_type_opt => "relation-type";
    entity_type, entity_type_list, entity_type_opt => "type";
    entity_field, entity_field_list, entity_field_opt => "field";
}

// ── Output envelope ───────────────────────────────────────────────────────────

/// The envelope every command prints: `ok`, `command`, `version`, then `payload` on success
/// or `diagnostics` and `errors` on failure. Mirrors `OutputDTO`; `payload` is the
/// per-command schema named `<command>.json` beside this file.
#[derive(Debug, Serialize, JsonSchema)]
pub struct OutputEnvelopePayload {
    pub ok: bool,
    pub command: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<ErrorReportPayload>>,
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// A single entry in a note list — only `instanceId` and `title` are exposed.
/// The full `NoteSummary` type is an internal service detail.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteListEntry {
    pub instance_id: String,
    pub title: String,
}

impl From<NoteSummary> for NoteListEntry {
    fn from(s: NoteSummary) -> Self {
        Self {
            instance_id: s.instance_id,
            title: s.title.unwrap_or_default(),
        }
    }
}

/// A single entry in a field list — the subset of `FieldSummary` exposed by the CLI.
/// (Omits `description`, which was never in the prior output. Carries `fieldType`
/// — the RFC-032 successor of `valueType` — so the discovery ladder's list step
/// can resolve a field set without a `field get` per field; srs-rust#958.)
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FieldListEntry {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    /// `schemars` cannot derive through `srs-core` (which must not depend on
    /// it), so the payload schema types this as an object; its shape is
    /// `$defs/FieldType` in `field.json` (same convention as `BriefField`).
    #[schemars(with = "serde_json::Value")]
    pub field_type: FieldType,
    pub source_package: Option<String>,
}

/// A single entry in a type list — the subset of `TypeSummary` exposed by the CLI.
/// (Omits `description` which was never in the prior output. Carries
/// `identityFieldId` and `lifecycleRef` so the discovery ladder's list step can
/// tell whether a type has an identity field or a bound lifecycle without a
/// `type get` per type; srs-rust#958.)
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypeListEntry {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    pub field_count: usize,
    pub identity_field_id: Option<String>,
    pub lifecycle_ref: Option<String>,
    pub source_package: Option<String>,
}

/// A single entry in a protocol list.
/// Maps `ProtocolSummary` fields with the renaming that the prior handler applied
/// (e.g. `protocol_namespace` → `namespace`, `protocol_version` → `version`).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolListEntry {
    pub protocol_id: String,
    pub namespace: String,
    pub name: String,
    pub version: i32,
    pub target_type: String,
    pub stage_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_package: Option<String>,
}

/// A single entry in a protocol stages list.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolStageEntry {
    pub stage_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub order: i32,
    pub depends_on: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contributes_to: Option<Vec<FieldRef>>,
    #[schemars(with = "Option<serde_json::Value>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_guidance: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_type: Option<String>,
}

/// A single entry in a blueprint list.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintListEntry {
    pub blueprint_id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    pub description: String,
    pub root_type_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_package: Option<String>,
}

/// A single entry in a blueprint structure list (RelationSpec).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationSpecEntry {
    pub relation_type: String,
    pub source_type_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_type_name: Option<String>,
    pub target_type_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_type_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cardinality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

/// A single entry in a package list.
/// Maps `PackageBoundaryInfo` with `boundary_path` renamed to `boundaryPath`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageListEntry {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
    pub boundary_path: Option<String>,
    pub field_count: usize,
    pub type_count: usize,
}

/// A single entry in a package refs list (enable/disable output).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageRefEntry {
    pub mode: String,
    pub path: String,
}

/// A single tag entry in a note-tag list.
/// Mirrors `TagSummary` from srs-repository with a local type for JsonSchema derivation.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteTagEntry {
    pub tag: String,
    pub note_count: usize,
}

impl From<TagSummary> for NoteTagEntry {
    fn from(t: TagSummary) -> Self {
        Self {
            tag: t.tag,
            note_count: t.note_count,
        }
    }
}

/// Summary row in a repo validate payload.
/// Mirrors `ValidationSummary` from srs-repository with a local type for JsonSchema.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoValidateSummary {
    pub checked: usize,
    pub errors: usize,
    pub warnings: usize,
    /// Advisory diagnostics (advice only), a subset of `warnings`.
    pub advisories: usize,
}

impl From<ValidationSummary> for RepoValidateSummary {
    fn from(s: ValidationSummary) -> Self {
        Self {
            checked: s.checked,
            errors: s.errors,
            warnings: s.warnings,
            advisories: s.advisories,
        }
    }
}

// ── Note payloads ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteListPayload {
    pub notes: Vec<NoteListEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NotePayload {
    #[schemars(schema_with = "entity_note")]
    pub note: Note,
}

/// Shared by note/tag/extension delete (all use `instanceId`).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeletedPayload {
    pub instance_id: String,
}

/// `record delete` (srs-rust#1025). Extends `DeletedPayload`'s shape with
/// every relation the delete cascaded away — inbound or outbound — so a
/// caller can see what provenance was removed instead of discovering a
/// missing edge later. Empty when the deleted record had no incident
/// relations.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordDeletePayload {
    pub instance_id: String,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub cascaded_relations: Vec<RelationSummary>,
}

/// `note delete` (srs-rust#1486): the same contract as `record delete`, so a
/// caller sees every Relation the delete cascaded away.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteDeletePayload {
    pub instance_id: String,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub cascaded_relations: Vec<RelationSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteTagAddPayload {
    #[schemars(schema_with = "entity_note")]
    pub note: Note,
    pub tag: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteTagRemovePayload {
    #[schemars(schema_with = "entity_note")]
    pub note: Note,
    pub tag: String,
    pub removed: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteTagListPayload {
    pub total_notes: usize,
    pub tags: Vec<NoteTagEntry>,
}

impl From<ListNoteTagsResult> for NoteTagListPayload {
    fn from(r: ListNoteTagsResult) -> Self {
        Self {
            total_notes: r.total_notes,
            tags: r.tags.into_iter().map(NoteTagEntry::from).collect(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteTagMapPayload {
    #[schemars(with = "serde_json::Value")]
    pub tag_audit: TagAudit,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteFoundationsPayload {
    #[schemars(with = "serde_json::Value")]
    pub foundation_notes: FoundationNoteSet,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoteGraduatePayload {
    #[schemars(schema_with = "entity_note")]
    pub note: Note,
    #[schemars(schema_with = "entity_record")]
    pub record: Record,
}

// ── Record payloads ───────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordListPayload {
    /// Each entry is a `RecordSummary` — the full `Record` plus its core-resolved
    /// `displayLabel` (same resolution `srs tree` uses). Embedded opaquely as JSON
    /// since `RecordSummary` lives in `srs-repository` and is not `JsonSchema`.
    #[schemars(with = "Vec<serde_json::Value>")]
    pub records: Vec<RecordSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordPayload {
    #[schemars(schema_with = "entity_record")]
    pub record: Record,
}

/// Payload for `record get` — the full `Record` plus its core-resolved `displayLabel`.
/// Shape mirrors `RecordSummary` from srs-repository.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordGetPayload {
    pub instance_id: String,
    pub display_label: String,
    #[schemars(schema_with = "entity_record")]
    pub record: Record,
}

impl From<RecordSummary> for RecordGetPayload {
    fn from(s: RecordSummary) -> Self {
        Self {
            instance_id: s.instance_id,
            display_label: s.display_label,
            record: s.record,
        }
    }
}

/// Payload for `instance get` — any instance read through one entry point, tagged by tier.
///
/// `kind` is `"note"` (carries `note`) or `"record"` (carries `instanceId`, `displayLabel`,
/// `record`, the same shape as `record get`).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstanceGetPayload {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "entity_note_opt")]
    pub note: Option<Note>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "entity_record_opt")]
    pub record: Option<Record>,
}

impl From<InstanceRead> for InstanceGetPayload {
    fn from(r: InstanceRead) -> Self {
        match r {
            InstanceRead::Note { note } => Self {
                kind: "note".into(),
                note: Some(*note),
                instance_id: None,
                display_label: None,
                record: None,
            },
            InstanceRead::Record {
                instance_id,
                display_label,
                record,
            } => Self {
                kind: "record".into(),
                note: None,
                instance_id: Some(instance_id),
                display_label: Some(display_label),
                record: Some(*record),
            },
        }
    }
}

/// Payload for `record successor` — the new Record and the Relation to the predecessor.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordSuccessorPayload {
    #[schemars(schema_with = "entity_record")]
    pub record: Record,
    #[schemars(schema_with = "entity_relation")]
    pub relation: Relation,
}

/// Payload for `record transition` — the updated record and any non-fatal warnings
/// (e.g., LIFECYCLE_FINAL_STATE). Envelope `diagnostics` is reserved for `ok: false` errors;
/// non-fatal operational signals on a successful response belong in the typed payload per ADR-011.
/// When the transition was fulfilled (RFC-022), `successor` / `relation` carry the artifacts.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordTransitionPayload {
    #[schemars(schema_with = "entity_record")]
    pub record: Record,
    pub warnings: Vec<String>,
    /// `warnings` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "entity_record_opt")]
    pub successor: Option<Record>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "entity_relation_opt")]
    pub relation: Option<Relation>,
}

/// One allowed lifecycle transition for `record allowed-transitions`.
/// `requiresRelation` (RFC-022) is the target state's relation obligation, when declared.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AllowedTransitionEntry {
    pub name: String,
    pub to: String,
    pub to_is_final: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub requires_relation: Option<srs_core::types::lifecycle::RequiresRelation>,
}

impl From<LifecycleTransitionOption> for AllowedTransitionEntry {
    fn from(t: LifecycleTransitionOption) -> Self {
        Self {
            name: t.name,
            to: t.to,
            to_is_final: t.to_is_final,
            requires_relation: t.requires_relation,
        }
    }
}

/// Payload for `record allowed-transitions` — current lifecycle state, permitted next
/// transitions, and whether the record is in a final (immutable) state.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordAllowedTransitionsPayload {
    pub current_state: String,
    pub transitions: Vec<AllowedTransitionEntry>,
    pub is_immutable: bool,
}

impl From<AllowedLifecycleTransitionsResult> for RecordAllowedTransitionsPayload {
    fn from(r: AllowedLifecycleTransitionsResult) -> Self {
        Self {
            current_state: r.current_state,
            transitions: r
                .transitions
                .into_iter()
                .map(AllowedTransitionEntry::from)
                .collect(),
            is_immutable: r.is_immutable,
        }
    }
}

/// Payload for `record tag add` and `record tag remove`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordTagAddPayload {
    #[schemars(schema_with = "entity_record")]
    pub record: Record,
    pub tag: String,
}

/// Per-tag count entry for `record tag list`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordTagEntry {
    pub tag: String,
    pub record_count: usize,
}

impl From<RecordTagSummary> for RecordTagEntry {
    fn from(s: RecordTagSummary) -> Self {
        Self {
            tag: s.tag,
            record_count: s.record_count,
        }
    }
}

/// Payload for `record tag list`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordTagListPayload {
    pub total_records: usize,
    pub tags: Vec<RecordTagEntry>,
}

impl From<ListRecordTagsResult> for RecordTagListPayload {
    fn from(r: ListRecordTagsResult) -> Self {
        Self {
            total_records: r.total_records,
            tags: r.tags.into_iter().map(RecordTagEntry::from).collect(),
        }
    }
}

// ── Relation payloads ─────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationListPayload {
    /// Uses `RelationSummary` directly — its `serde(rename_all = "camelCase")` produces
    /// `{ "relationId", "relationType", "sourceInstanceId", "targetInstanceId" }`, plus `sourceLabel`/
    /// `targetLabel` when the endpoint resolves to a display label (srs-rust#1046;
    /// omitted, not null, when it doesn't) and `sourceRepositoryId`/`targetRepositoryId` when
    /// that end is in another repository (RFC-062).
    #[schemars(with = "Vec<serde_json::Value>")]
    pub relations: Vec<RelationSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationPayload {
    #[schemars(schema_with = "entity_relation")]
    pub relation: Relation,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationCreatePayload {
    #[schemars(schema_with = "entity_relation")]
    pub relation: Relation,
    /// Warnings about ends in other repositories that could not be checked (RFC-062 [R6]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationDeletePayload {
    pub relation_id: String,
    pub path: String,
}

/// Shared by `relation chain-insert`, `relation chain-remove`, `relation
/// chain-move` (srs-rust#1124) — chain-local `precedes` splice operations.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PrecedesChainSplicePayload {
    #[schemars(with = "Vec<serde_json::Value>")]
    pub created: Vec<RelationSummary>,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub removed: Vec<RelationSummary>,
}

// ── Relation-type payloads ────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationTypeListPayload {
    #[schemars(schema_with = "entity_relation_type_list")]
    pub relation_type_definitions: Vec<RelationTypeDefinition>,
}

/// Shared by relation-type get, create, and update (identical shapes).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationTypePayload {
    #[schemars(schema_with = "entity_relation_type")]
    pub relation_type_definition: RelationTypeDefinition,
}

/// Uses `id` (not `instanceId`) — relation-type definitions are package definitions,
/// not instance-index members (ADR-009).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationTypeDeletePayload {
    pub id: String,
    /// Notes, e.g., when the deleted definition's key remains resolvable through
    /// another installed definition or the embedded core package (srs-rust#995).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

// ── Container payloads ────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerListPayload {
    #[schemars(with = "Vec<serde_json::Value>")]
    pub containers: Vec<ContainerSummary>,
}

/// Payload for `container copy` (srs-rust#1136): the new container plus the anchor fork.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerCopyPayload {
    #[schemars(schema_with = "entity_container")]
    pub container: Container,
    /// `[{ originalId, forkId }]` — the anchor fork (empty when the source had no anchor).
    #[schemars(with = "serde_json::Value")]
    pub forks: Vec<srs_repository::fork_service::ForkPair>,
    #[schemars(with = "serde_json::Value")]
    pub relations: Vec<Relation>,
}

/// Payload for `record duplicate` (srs-rust#1505).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordDuplicatePayload {
    pub original_id: String,
    pub duplicate_id: String,
    /// The `derived-from` relation (copy -> source).
    #[schemars(with = "serde_json::Value")]
    pub relation: Relation,
    /// Relations recreated on the copy (omitted when none).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub carried_relations: Vec<Relation>,
    /// Warnings about ends in other repositories that could not be checked (RFC-062 [R6]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
    /// The container the copy was added to (omitted when none was asked for).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
}

/// Payload for `record fork` (srs-rust#1136).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordForkPayload {
    pub container_id: String,
    #[schemars(with = "serde_json::Value")]
    pub forks: Vec<srs_repository::fork_service::ForkPair>,
    #[schemars(with = "serde_json::Value")]
    pub relations: Vec<Relation>,
    /// Relations carried onto the forks by `--carry-relations` (omitted when none);
    /// each fork lists its own ids in `forks[].carriedRelationIds`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub carried_relations: Vec<Relation>,
    /// Warnings about ends in other repositories that could not be checked (RFC-062 [R6]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerPayload {
    #[schemars(schema_with = "entity_container")]
    pub container: Container,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerDeletePayload {
    pub container_id: String,
}

/// Payload for `container delete-plan` (srs-rust#1436): what deleting the containers takes with
/// them, and whether `--apply` carried it out.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerDeletePlanPayload {
    /// The requested containers that exist (deleted when applied).
    pub container_ids: Vec<String>,
    /// Requested ids naming no container.
    pub missing_container_ids: Vec<String>,
    /// The instances only these containers hold (deleted with them when applied).
    pub instance_ids: Vec<String>,
    /// `[{ instanceId, reason: "held-elsewhere" | "lineage" }]`: members that stay.
    #[schemars(with = "serde_json::Value")]
    pub kept: Vec<srs_repository::container_service::KeptInstance>,
    pub applied: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerMembersPayload {
    pub container_id: String,
    /// RFC-043 [R15]: the arrangement — `{instanceId, depth?}` entries in order.
    #[schemars(with = "Vec<serde_json::Value>")]
    pub members: Vec<srs_core::types::container::ContainerEntry>,
}

/// Issue #1156: the derived outline — `entries` is the whole arrangement and `body` the
/// document body (anchor and identity entries set aside), each entry carrying
/// `{instanceId, depth, parentInstanceId, hasChildren, runSize, runEnd}`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerMembersOutlinePayload {
    pub container_id: String,
    pub anchor_instance_id: Option<String>,
    pub identity_instance_id: Option<String>,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub entries: Vec<srs_core::arrangement::OutlineEntry>,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub body: Vec<srs_core::arrangement::OutlineEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerMembersMutatePayload {
    pub container_id: String,
    /// The entry the operation addressed (absent for `repair`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub members: Vec<srs_core::types::container::ContainerEntry>,
    /// Entries whose depth a promoting removal lowered ([R7]).
    pub promoted: Vec<String>,
    /// Entries the operation removed.
    pub removed: Vec<String>,
    /// RFC-051 [R11]: detached entries (orphans, loop breaks) `repair` re-attached at the end
    /// of the top level. Absent when there were none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reattached: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerValidatePayload {
    pub ok: bool,
    pub errors: Vec<String>,
    /// `errors` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

/// Payload for `container resolve-view` (issue #254, #256).
///
/// Carries the structured container view: the container root record, ordered member
/// records (Tier-0, Tier-1, or Tier-2; full `Record` present only for Tier-2), the
/// Composition-driven column spec, and non-fatal diagnostics.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContainerViewPayload {
    #[schemars(with = "serde_json::Value")]
    pub container_view: ContainerView,
}

/// Severity of a [`DiagnosticPayload`]. Mirrors `validation::DiagnosticSeverity`.
#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverityPayload {
    Error,
    Warning,
    Info,
}

impl From<srs_repository::validation::DiagnosticSeverity> for DiagnosticSeverityPayload {
    fn from(s: srs_repository::validation::DiagnosticSeverity) -> Self {
        use srs_repository::validation::DiagnosticSeverity as S;
        match s {
            S::Error => Self::Error,
            S::Warning => Self::Warning,
            S::Info => Self::Info,
        }
    }
}

/// One structured finding, beside the text `diagnostics` list on the render, find,
/// container view, blueprint, navigation and type_schema surfaces (srs-rust#1491,
/// ADR-057). Mirrors `diagnostic::Diagnostic`. `message` is the text-list entry verbatim.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticPayload {
    pub severity: DiagnosticSeverityPayload,
    /// The stable rule identifier, in today's spelling.
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
}

impl From<srs_repository::diagnostic::Diagnostic> for DiagnosticPayload {
    fn from(d: srs_repository::diagnostic::Diagnostic) -> Self {
        let srs_repository::diagnostic::Diagnostic {
            severity,
            code,
            message,
            instance_id,
        } = d;
        Self {
            severity: severity.into(),
            code,
            message,
            instance_id,
        }
    }
}

/// Payload for `find` — `ext:discovery` results: ordered hits, total, diagnostics.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FindPayload {
    pub result: DiscoveryResultPayload,
}

/// Payload for `relation neighbours` — a bounded page of an instance's edges, `total` before paging.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NeighboursPayload {
    pub result: NeighboursResultPayload,
}

/// Payload for `relation reach` — an n-hop walk grouped by arriving relation type, each hit with
/// its shortest path's last step; `totalReached` counts every match before `--limit` (srs-rust#1413).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReachPayload {
    pub result: ReachResultPayload,
}

// Declared twins of the service types (ADR-011: schemars stays out of srs-repository; ADR-048
// rule 3). Field changes break the exhaustive `From` destructuring below; serde-attribute
// drift is caught by `tests/payload_mirror_fidelity.rs`.

/// Mirrors `discovery_service::DiscoveryResult`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryResultPayload {
    pub hits: Vec<DiscoveryHitPayload>,
    pub total: usize,
    /// Absent unless asked for (#1286); never `null`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default, with = "DiscoveryFacetsPayload")]
    pub facets: Option<DiscoveryFacetsPayload>,
    pub diagnostics: Vec<String>,
    /// The same findings as structured entries (srs-rust#1491).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

impl From<DiscoveryResult> for DiscoveryResultPayload {
    fn from(r: DiscoveryResult) -> Self {
        let DiscoveryResult {
            hits,
            total,
            facets,
            diagnostics,
            diagnostics_structured,
        } = r;
        Self {
            hits: hits.into_iter().map(Into::into).collect(),
            total,
            facets: facets.map(Into::into),
            diagnostics,
            diagnostics_structured: diagnostics_structured.into_iter().map(Into::into).collect(),
        }
    }
}

/// Mirrors `discovery_service::DiscoveryHit`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryHitPayload {
    pub instance_id: String,
    pub uri: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_id: Option<String>,
    /// `full` projection only (#1286); absent, never `null`, otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default, with = "Vec<String>")]
    pub container_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifecycle_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    /// `full` projection only (#1286); absent, never `null`, otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(default, with = "Vec<String>")]
    pub matched_fields: Option<Vec<String>>,
    /// The values of the requested `fields`, keyed by `Field.name`; absent without `--fields`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(
        default,
        with = "std::collections::BTreeMap<String, serde_json::Value>"
    )]
    pub field_values: Option<serde_json::Map<String, serde_json::Value>>,
}

impl From<DiscoveryHit> for DiscoveryHitPayload {
    fn from(h: DiscoveryHit) -> Self {
        let DiscoveryHit {
            instance_id,
            uri,
            label,
            type_id,
            container_ids,
            type_namespace,
            type_name,
            lifecycle_state,
            score,
            snippet,
            matched_fields,
            field_values,
        } = h;
        Self {
            instance_id,
            uri,
            label,
            type_id,
            container_ids,
            type_namespace,
            type_name,
            lifecycle_state,
            score,
            snippet,
            matched_fields,
            field_values,
        }
    }
}

/// Mirrors `discovery_service::DiscoveryFacets`; empty/zero parts are omitted.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryFacetsPayload {
    #[serde(default, skip_serializing_if = "FacetCountsPayload::is_empty")]
    pub by_type: FacetCountsPayload,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub notes: usize,
    #[serde(default, skip_serializing_if = "FacetCountsPayload::is_empty")]
    pub tags: FacetCountsPayload,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldFacetPayload>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl From<DiscoveryFacets> for DiscoveryFacetsPayload {
    fn from(f: DiscoveryFacets) -> Self {
        let DiscoveryFacets {
            by_type,
            notes,
            tags,
            fields,
        } = f;
        Self {
            by_type: by_type.into(),
            notes,
            tags: tags.into(),
            fields: fields.into_iter().map(Into::into).collect(),
        }
    }
}

/// Mirrors `discovery_service::FacetCounts`.
#[derive(Debug, Default, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FacetCountsPayload {
    pub values: Vec<FacetCountPayload>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub other: usize,
}

impl FacetCountsPayload {
    fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

impl From<FacetCounts> for FacetCountsPayload {
    fn from(c: FacetCounts) -> Self {
        let FacetCounts { values, other } = c;
        Self {
            values: values.into_iter().map(Into::into).collect(),
            other,
        }
    }
}

/// Mirrors `discovery_service::FacetCount`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FacetCountPayload {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_id: Option<String>,
    pub count: usize,
}

impl From<FacetCount> for FacetCountPayload {
    fn from(c: FacetCount) -> Self {
        let FacetCount {
            value,
            type_id,
            count,
        } = c;
        Self {
            value,
            type_id,
            count,
        }
    }
}

/// Mirrors `discovery_service::FieldFacet` (counts flattened into the object).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FieldFacetPayload {
    pub field_id: String,
    pub field: String,
    #[serde(flatten)]
    pub counts: FacetCountsPayload,
}

impl From<FieldFacet> for FieldFacetPayload {
    fn from(f: FieldFacet) -> Self {
        let FieldFacet {
            field_id,
            field,
            counts,
        } = f;
        Self {
            field_id,
            field,
            counts: counts.into(),
        }
    }
}

/// Mirrors `context_query_service::NeighboursResult`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NeighboursResultPayload {
    pub instance_id: String,
    pub total: usize,
    pub neighbours: Vec<NeighbourEdgePayload>,
    pub diagnostics: Vec<String>,
    /// The same findings as structured entries (ADR-057).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

impl From<NeighboursResult> for NeighboursResultPayload {
    fn from(r: NeighboursResult) -> Self {
        let NeighboursResult {
            instance_id,
            total,
            neighbours,
            diagnostics,
            diagnostics_structured,
        } = r;
        Self {
            instance_id,
            total,
            neighbours: neighbours.into_iter().map(Into::into).collect(),
            diagnostics,
            diagnostics_structured: diagnostics_structured.into_iter().map(Into::into).collect(),
        }
    }
}

/// Mirrors `context_query_service::NeighbourEdge`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NeighbourEdgePayload {
    pub direction: EdgeDirectionPayload,
    pub relation_id: String,
    pub relation_type: String,
    pub neighbour: NeighbourSummaryPayload,
}

impl From<NeighbourEdge> for NeighbourEdgePayload {
    fn from(e: NeighbourEdge) -> Self {
        let NeighbourEdge {
            direction,
            relation_id,
            relation_type,
            neighbour,
        } = e;
        Self {
            direction: direction.into(),
            relation_id,
            relation_type,
            neighbour: neighbour.into(),
        }
    }
}

/// Mirrors `context_query_service::EdgeDirection`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum EdgeDirectionPayload {
    Out,
    In,
}

impl From<EdgeDirection> for EdgeDirectionPayload {
    fn from(d: EdgeDirection) -> Self {
        match d {
            EdgeDirection::Out => Self::Out,
            EdgeDirection::In => Self::In,
        }
    }
}

/// Mirrors `context_query_service::NeighbourSummary`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NeighbourSummaryPayload {
    pub instance_id: String,
    /// The repository holding the instance, when that is not this one (RFC-062 [R10]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
}

impl From<NeighbourSummary> for NeighbourSummaryPayload {
    fn from(n: NeighbourSummary) -> Self {
        // `lifecycle_state`/`summary` are set only by a context card projection (#1285),
        // never by `relation neighbours`, so this payload does not carry them.
        let NeighbourSummary {
            instance_id,
            repository_id,
            uri,
            label,
            type_namespace,
            type_name,
            lifecycle_state: _,
            summary: _,
        } = n;
        Self {
            instance_id,
            repository_id,
            uri,
            label,
            type_namespace,
            type_name,
        }
    }
}

/// Mirrors `context_query_service::ReachResult`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReachResultPayload {
    pub start_ids: Vec<String>,
    pub max_hops: usize,
    pub total_reached: usize,
    pub truncated: bool,
    pub reached: Vec<ReachedInstancePayload>,
    pub by_type: Vec<ReachGroupPayload>,
    pub diagnostics: Vec<String>,
    /// The same findings as structured entries (ADR-057).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

impl From<ReachResult> for ReachResultPayload {
    fn from(r: ReachResult) -> Self {
        let ReachResult {
            start_ids,
            max_hops,
            total_reached,
            truncated,
            reached,
            by_type,
            diagnostics,
            diagnostics_structured,
        } = r;
        Self {
            start_ids,
            max_hops,
            total_reached,
            truncated,
            reached: reached.into_iter().map(Into::into).collect(),
            by_type: by_type.into_iter().map(Into::into).collect(),
            diagnostics,
            diagnostics_structured: diagnostics_structured.into_iter().map(Into::into).collect(),
        }
    }
}

/// Mirrors `context_query_service::ReachedInstance`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReachedInstancePayload {
    pub neighbour: NeighbourSummaryPayload,
    pub hops: usize,
    pub via: ReachViaPayload,
}

impl From<ReachedInstance> for ReachedInstancePayload {
    fn from(r: ReachedInstance) -> Self {
        let ReachedInstance {
            neighbour,
            hops,
            via,
        } = r;
        Self {
            neighbour: neighbour.into(),
            hops,
            via: via.into(),
        }
    }
}

/// Mirrors `context_query_service::ReachVia`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReachViaPayload {
    pub from: String,
    pub relation_type: String,
    pub relation_id: String,
    pub dir: EdgeDirectionPayload,
}

impl From<ReachVia> for ReachViaPayload {
    fn from(v: ReachVia) -> Self {
        let ReachVia {
            from,
            relation_type,
            relation_id,
            dir,
        } = v;
        Self {
            from,
            relation_type,
            relation_id,
            dir: dir.into(),
        }
    }
}

/// Mirrors `context_query_service::ReachGroup`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReachGroupPayload {
    pub relation_type: String,
    pub count: usize,
    pub instance_ids: Vec<String>,
}

impl From<ReachGroup> for ReachGroupPayload {
    fn from(g: ReachGroup) -> Self {
        let ReachGroup {
            relation_type,
            count,
            instance_ids,
        } = g;
        Self {
            relation_type,
            count,
            instance_ids,
        }
    }
}

/// Payload for `record validate` — no-write record input validation (preflight).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordValidatePayload {
    pub ok: bool,
    pub errors: Vec<String>,
    /// `errors` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

// ── Tag payloads ──────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TagListPayload {
    #[schemars(schema_with = "entity_term_list")]
    pub terms: Vec<Term>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TagPayload {
    #[schemars(schema_with = "entity_term")]
    pub term: Term,
}

// ── Vocabulary payloads ───────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VocabularyListPayload {
    #[schemars(schema_with = "entity_vocabulary_list")]
    pub vocabularies: Vec<Vocabulary>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", tag = "result")]
pub enum VocabularyGetPayload {
    #[serde(rename = "found")]
    Found {
        #[schemars(with = "serde_json::Value")]
        vocabulary: Box<Vocabulary>,
    },
    #[serde(rename = "not_found")]
    NotFound { id: String },
}

/// Payload for `vocabulary create`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VocabularyCreatePayload {
    #[schemars(schema_with = "entity_vocabulary")]
    pub vocabulary: Vocabulary,
}

/// Payload for `vocabulary term-create`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TermCreatePayload {
    #[schemars(schema_with = "entity_term")]
    pub term: Term,
    #[schemars(schema_with = "entity_vocabulary")]
    pub vocabulary: Vocabulary,
}

// ── Lifecycle payloads ────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleListPayload {
    #[schemars(schema_with = "entity_lifecycle_list")]
    pub lifecycles: Vec<Lifecycle>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", tag = "result")]
pub enum LifecycleGetPayload {
    #[serde(rename = "found")]
    Found {
        #[schemars(with = "serde_json::Value")]
        lifecycle: Box<Lifecycle>,
    },
    #[serde(rename = "not_found")]
    NotFound { id: String },
}

/// Payload for `lifecycle create`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleCreatePayload {
    #[schemars(schema_with = "entity_lifecycle")]
    pub lifecycle: Lifecycle,
}

/// Payload for `lifecycle update` (RFC-028 [R6]).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleUpdatePayload {
    #[schemars(schema_with = "entity_lifecycle")]
    pub lifecycle: Lifecycle,
}

// ── Term payloads (RFC-006) ───────────────────────────────────────────────────

/// Payload for `term list`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TermListPayload {
    #[schemars(schema_with = "entity_term_list")]
    pub terms: Vec<Term>,
}

/// Payload for `term get`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", tag = "result")]
pub enum TermGetPayload {
    #[serde(rename = "found")]
    Found {
        #[schemars(with = "serde_json::Value")]
        term: Box<Term>,
    },
    #[serde(rename = "not_found")]
    NotFound { id: String },
}

/// Payload for `vocabulary promote`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromoteVocabularyPayload {
    #[schemars(schema_with = "entity_vocabulary")]
    pub vocabulary: Vocabulary,
}

/// Error payload for `vocabulary promote` when the V10 pre-flight blocks promotion.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromoteVocabularyBlockedPayload {
    pub vocabulary_id: String,
    pub unresolvable_keys: Vec<String>,
}

/// Payload for `vocabulary derive-tag-set`.
///
/// Lists every in-use tag key and classifies it against the vocabulary's
/// effective terms (V10 pre-flight), so an author can inspect the live usage
/// state of an open vocabulary before promoting it.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VocabularyDeriveTagSetPayload {
    #[schemars(schema_with = "entity_vocabulary")]
    pub vocabulary: Vocabulary,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub entries: Vec<TagSetEntry>,
}

// ── Field payloads ────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FieldListPayload {
    pub fields: Vec<FieldListEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FieldPayload {
    #[schemars(schema_with = "entity_field")]
    pub field: srs_core::types::field::Field,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FieldDeletePayload {
    pub id: String,
}

// ── Type payloads ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypeListPayload {
    pub types: Vec<TypeListEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypePayload {
    /// Serialized as `"type"` in JSON.
    #[serde(rename = "type")]
    #[schemars(rename = "type")]
    #[schemars(schema_with = "entity_type")]
    pub record_type: RecordType,
}

/// One Type in a `type subtypes` closure (latest version per id).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypeRefEntry {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypeSubtypesPayload {
    pub type_id: String,
    /// Sorted by type id.
    pub subtypes: Vec<TypeRefEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypeDeletePayload {
    pub id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypeSchemaPayload {
    /// A draft-07 JSON Schema describing a record's `fieldValues` for this Type.
    /// Dynamic shape; emitted opaquely (see ADR-011 for the dynamic-value convention).
    #[schemars(with = "serde_json::Value")]
    pub schema: serde_json::Value,
    /// Non-fatal findings as structured entries (srs-rust#1491); the same findings
    /// the envelope's `diagnostics` list carries as text.
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

// ── Protocol payloads ─────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolListPayload {
    pub protocols: Vec<ProtocolListEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolPayload {
    pub protocol: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolStagesPayload {
    pub stages: Vec<ProtocolStageEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolValidatePayload {
    pub protocol_id: String,
    pub valid: bool,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolDeletePayload {
    pub protocol_id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolFindByTargetTypePayload {
    pub protocol_id: String,
    pub protocol_name: String,
    pub stages: Vec<ProtocolStageEntry>,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

// ── Protocol run payloads ─────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolRunListEntry {
    pub run_id: String,
    pub protocol_id: String,
    pub container_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_stage_id: Option<String>,
    pub started_at: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolRunListPayload {
    pub runs: Vec<ProtocolRunListEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolRunPayload {
    #[schemars(with = "serde_json::Value")]
    pub run: serde_json::Value,
}

impl From<RunSummary> for ProtocolRunListEntry {
    fn from(s: RunSummary) -> Self {
        Self {
            run_id: s.run_id,
            protocol_id: s.protocol_id,
            container_id: s.container_id,
            status: s.status,
            current_stage_id: s.current_stage_id,
            started_at: s.started_at,
        }
    }
}

// ── Blueprint payloads ────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintListPayload {
    pub blueprints: Vec<BlueprintListEntry>,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintPayload {
    #[schemars(with = "serde_json::Value")]
    pub blueprint: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintDeletePayload {
    pub id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintValidatePayload {
    pub id: String,
    pub valid: bool,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintStructurePayload {
    pub relation_specs: Vec<RelationSpecEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintSchemaPayload {
    /// A nested draft-07 JSON Schema for the whole multi-record document.
    #[schemars(with = "serde_json::Value")]
    pub schema: serde_json::Value,
    /// Non-fatal projection diagnostics (unresolvable types, unparseable cardinality, etc.).
    pub diagnostics: Vec<String>,
    /// The same findings as structured entries (srs-rust#1491).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

/// `srs type json-schema` — the RFC-035 standards projection of one Type.
///
/// Two views of the same projection, because they answer different needs:
///
/// * `schema` — the structured object, for a consumer that wants to read it.
///   **Its keys are sorted**: the envelope routes every payload through
///   `serde_json::Value`, whose `Map` is `BTreeMap`-backed (ADR-017).
/// * `canonicalJson` — the exact bytes `projection-rules.md` pins, with the
///   required key ordering. This is what a generator writes to disk and what
///   byte-parity is defined against. Without it the CLI could expose the
///   projection but never be used to *produce* the artifact.
///
/// `schemars` cannot derive through `srs-projection` (whose shapes exist to pin
/// key order), so the payload schema types `schema` as an object; its shape is
/// normative in `docs/schema/2.0/projection-rules.md`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TypeJsonSchemaPayload {
    #[schemars(with = "serde_json::Value")]
    pub schema: srs_projection::json_schema::EntitySchema,
    pub canonical_json: String,
}

/// `srs schema generate` — the RFC-035 bundle envelope. Same two views as
/// [`TypeJsonSchemaPayload`], for the same reason.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SchemaGeneratePayload {
    #[schemars(with = "serde_json::Value")]
    pub bundle: srs_projection::json_schema::SchemaBundle,
    pub canonical_json: String,
}

/// `srs schema sql` — the relational projection (srs-rust#1603). `sql` is the
/// DDL (and inserts with `--data`), one statement per line; `tables` maps each
/// generated table to the Type it projects. What SQL could not carry arrives
/// in the envelope's `diagnostics`, as `inexpressible` does for `schema generate`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SchemaSqlPayload {
    pub sql: String,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub tables: Vec<srs_projection::SqlTable>,
    #[schemars(with = "serde_json::Value")]
    pub rows: srs_projection::SqlRowCounts,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BriefField {
    pub field_id: String,
    pub name: String,
    pub order: u32,
    pub required: bool,
    /// RFC-032 `fieldType`, carried whole. `schemars` cannot derive through
    /// `srs-core` (which must not depend on it), so the payload schema types
    /// this as an object; its shape is `$defs/FieldType` in `field.json`.
    #[schemars(with = "serde_json::Value")]
    pub field_type: srs_core::types::field::FieldType,
    #[schemars(with = "Option<serde_json::Value>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_guidance: Option<serde_json::Value>,
    /// Active terms of the field's `vocabularyRef` Vocabulary (srs-rust#1714).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub vocabulary_terms: Vec<BriefTerm>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BriefTerm {
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BriefType {
    pub type_id: String,
    pub namespace: String,
    pub name: String,
    #[schemars(with = "Option<serde_json::Value>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_guidance: Option<serde_json::Value>,
    pub fields: Vec<BriefField>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BriefRelationSpec {
    pub relation_type: String,
    pub source_type_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_type_name: Option<String>,
    pub target_type_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_type_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cardinality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

/// Payload mirror of `srs_core::types::protocol::FieldRef`.
/// Separate struct because payload types must derive `JsonSchema`; srs-core must not
/// depend on schemars (ADR-011).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FieldRef {
    pub field_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BriefStage {
    pub stage_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub order: i32,
    pub depends_on: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contributes_to: Option<Vec<FieldRef>>,
    #[schemars(with = "Option<serde_json::Value>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_guidance: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_type: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BriefProtocol {
    pub protocol_id: String,
    pub protocol_name: String,
    pub stages: Vec<BriefStage>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintBriefPayload {
    /// Markdown prose in AI guidance composition order. Always populated.
    pub rendered: String,
    pub blueprint_id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    #[schemars(with = "Option<serde_json::Value>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_guidance: Option<serde_json::Value>,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub required_types: Vec<serde_json::Value>,
    pub types: Vec<BriefType>,
    pub structure: Vec<BriefRelationSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<BriefProtocol>,
    pub diagnostics: Vec<String>,
    /// The same findings as structured entries (srs-rust#1491).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

// ── View payloads ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ViewListPayload {
    #[schemars(with = "Vec<serde_json::Value>")]
    pub views: Vec<ViewSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ViewPayload {
    #[schemars(schema_with = "entity_view")]
    pub view: View,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ViewDeletePayload {
    pub id: String,
}

// ── Document-view payloads ────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompositionListPayload {
    #[schemars(with = "Vec<serde_json::Value>")]
    pub compositions: Vec<CompositionSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompositionPayload {
    #[schemars(schema_with = "entity_composition")]
    pub composition: Composition,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompositionDeletePayload {
    pub id: String,
}

/// Payload for `composition list-for-container <container-id>`.
///
/// Returns the Compositions whose `rootTypeRefs` match the type bound to
/// the container's first root instance. Empty when the root instance has no
/// type binding or when no Compositions match.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompositionsForContainerPayload {
    pub container_id: String,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub compositions: Vec<CompositionSummary>,
}

/// Payload for `composition shown-in <id>`: the Compositions that show a container or an
/// instance, resolved without rendering (type-bound `rootTypeRefs` and fixed-container
/// `container-subset` sections).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompositionsShownInPayload {
    pub target_id: String,
    /// `container` or `instance`.
    pub target_kind: String,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub compositions: Vec<CompositionSummary>,
}

// ── Theme payloads ────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThemeListPayload {
    #[schemars(with = "Vec<serde_json::Value>")]
    pub themes: Vec<ThemeSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThemePayload {
    #[schemars(schema_with = "entity_theme")]
    pub theme: Theme,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThemeDeletePayload {
    pub id: String,
}

// ── Render payloads ───────────────────────────────────────────────────────────

/// A single target instance in a projected relation row.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedRelationTarget {
    pub instance_id: String,
    pub display_label: String,
}

/// Whether a `ProjectedRelationRow` presents the record as the source
/// (`forward`) or target (`inverse`) of its listed edges (RFC-027).
#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ProjectedRelationDirection {
    Forward,
    Inverse,
}

/// A single labelled row of relation targets in a projected record's links block.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedRelationRow {
    pub relation_type: String,
    pub direction: ProjectedRelationDirection,
    pub label: String,
    pub targets: Vec<ProjectedRelationTarget>,
}

/// RFC-041 Change B — the closed vocabulary of top-level Record properties a
/// `RecordPropertyView` row may present.
#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ProjectedRecordProperty {
    LifecycleState,
    Tags,
    CreatedAt,
    UpdatedAt,
}

/// A `RecordPropertyView` row's resolved value: `lifecycleState`/`createdAt`/
/// `updatedAt` are a single string, `tags` is a string array (RFC-041 Change C).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum ProjectedPropertyValue {
    Scalar(String),
    List(Vec<String>),
}

/// RFC-041 [R8] — one resolved `RecordPropertyView` row in the JSON
/// projection, `{ property, label, value }`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedPropertyRow {
    pub property: ProjectedRecordProperty,
    pub label: String,
    pub value: ProjectedPropertyValue,
}

/// A single record in a JSON projection section.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedRecord {
    pub instance_id: String,
    pub type_id: String,
    /// `Record.typeVersion` (RFC-032/RFC-039) — the authoritative half of the
    /// record-to-type PINNED binding alongside `typeId`.
    pub type_version: u32,
    pub type_namespace: String,
    pub type_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_heading: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preamble: Option<String>,
    /// RFC-039 [R11]: keyed by Field.name; composites recurse under their key.
    pub fields: serde_json::Value,
    /// Field.name keys in FieldAssignment.order.
    pub ordered_field_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<ProjectedRelationRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<Vec<ProjectedPropertyRow>>,
    /// srs-rust#1127: this record's `contains` children, nested recursively,
    /// same order/condition as the markdown/html/adoc renderer's structured
    /// heading recursion. Omitted when the section has no `titleFieldId`, or
    /// the record has no `contains` children.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ProjectedRecord>,
    /// RFC-043 [R11]: the effective arrangement depth, present when above 0
    /// (arranged sections only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
}

/// A single section in a JSON projection document.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectedSection {
    pub section_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub order: i32,
    pub records: Vec<ProjectedRecord>,
    /// RFC-042 Revision 5 [R25]: nested sections produced by a
    /// `container-subset` source with `containerScope: "subtree"`. Omitted
    /// (never flattened into `records`) when this section renders no
    /// nested section.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<ProjectedSection>,
}

/// The top-level JSON projection object for a rendered Composition.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompositionProjection {
    #[serde(rename = "$schema")]
    #[schemars(rename = "$schema")]
    pub schema: String,
    pub composition_id: String,
    pub container_id: Option<String>,
    pub generated_at: String,
    pub container_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preamble: Option<String>,
    pub sections: Vec<ProjectedSection>,
}

// ── Render projection mirrors (ADR-048 rule 3; fidelity: payload_mirror_fidelity.rs) ──

impl From<svc_render::ProjectedRelationTarget> for ProjectedRelationTarget {
    fn from(t: svc_render::ProjectedRelationTarget) -> Self {
        let svc_render::ProjectedRelationTarget {
            instance_id,
            display_label,
        } = t;
        Self {
            instance_id,
            display_label,
        }
    }
}

impl From<svc_render::ProjectedRelationDirection> for ProjectedRelationDirection {
    fn from(d: svc_render::ProjectedRelationDirection) -> Self {
        match d {
            svc_render::ProjectedRelationDirection::Forward => Self::Forward,
            svc_render::ProjectedRelationDirection::Inverse => Self::Inverse,
        }
    }
}

impl From<svc_render::ProjectedRelationRow> for ProjectedRelationRow {
    fn from(r: svc_render::ProjectedRelationRow) -> Self {
        let svc_render::ProjectedRelationRow {
            relation_type,
            direction,
            label,
            targets,
        } = r;
        Self {
            relation_type,
            direction: direction.into(),
            label,
            targets: targets.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<SvcRecordProperty> for ProjectedRecordProperty {
    fn from(p: SvcRecordProperty) -> Self {
        match p {
            SvcRecordProperty::LifecycleState => Self::LifecycleState,
            SvcRecordProperty::Tags => Self::Tags,
            SvcRecordProperty::CreatedAt => Self::CreatedAt,
            SvcRecordProperty::UpdatedAt => Self::UpdatedAt,
        }
    }
}

impl From<svc_render::ProjectedPropertyValue> for ProjectedPropertyValue {
    fn from(v: svc_render::ProjectedPropertyValue) -> Self {
        match v {
            svc_render::ProjectedPropertyValue::Scalar(s) => Self::Scalar(s),
            svc_render::ProjectedPropertyValue::List(l) => Self::List(l),
        }
    }
}

impl From<svc_render::ProjectedPropertyRow> for ProjectedPropertyRow {
    fn from(r: svc_render::ProjectedPropertyRow) -> Self {
        let svc_render::ProjectedPropertyRow {
            property,
            label,
            value,
        } = r;
        Self {
            property: property.into(),
            label,
            value: value.into(),
        }
    }
}

impl From<svc_render::ProjectedRecord> for ProjectedRecord {
    fn from(r: svc_render::ProjectedRecord) -> Self {
        let svc_render::ProjectedRecord {
            instance_id,
            type_id,
            type_version,
            type_namespace,
            type_name,
            record_heading,
            preamble,
            fields,
            ordered_field_keys,
            relations,
            properties,
            children,
            depth,
            view_id: _, // serde(skip): published as `recordViews`
        } = r;
        Self {
            instance_id,
            type_id,
            type_version,
            type_namespace,
            type_name,
            record_heading,
            preamble,
            fields,
            ordered_field_keys,
            relations: relations.map(|v| v.into_iter().map(Into::into).collect()),
            properties: properties.map(|v| v.into_iter().map(Into::into).collect()),
            children: children.into_iter().map(Into::into).collect(),
            depth,
        }
    }
}

impl From<svc_render::ProjectedSection> for ProjectedSection {
    fn from(s: svc_render::ProjectedSection) -> Self {
        let svc_render::ProjectedSection {
            section_id,
            title,
            order,
            records,
            sections,
        } = s;
        Self {
            section_id,
            title,
            order,
            records: records.into_iter().map(Into::into).collect(),
            sections: sections.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<svc_render::CompositionProjection> for CompositionProjection {
    fn from(p: svc_render::CompositionProjection) -> Self {
        let svc_render::CompositionProjection {
            schema,
            composition_id,
            container_id,
            generated_at,
            container_title,
            preamble,
            sections,
        } = p;
        Self {
            schema,
            composition_id,
            container_id,
            generated_at,
            container_title,
            preamble,
            sections: sections.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RenderCompositionPayload {
    pub rendered: String,
    pub diagnostics: Vec<String>,
    /// The same findings as structured entries (srs-rust#1491).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projection: Option<CompositionProjection>,
    /// srs-rust#1553 (`--view-format json`): `sectionId -> instanceId -> viewId`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub record_views: BTreeMap<String, BTreeMap<String, String>>,
    /// The field rows, in order, of each View named in `recordViews`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub view_fields: BTreeMap<String, Vec<ViewFieldHint>>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ViewFieldHint {
    pub name: String,
    pub visible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_hint: Option<String>,
}

impl From<svc_render::ViewFieldHint> for ViewFieldHint {
    fn from(h: svc_render::ViewFieldHint) -> Self {
        let svc_render::ViewFieldHint {
            name,
            visible,
            display_hint,
        } = h;
        Self {
            name,
            visible,
            display_hint,
        }
    }
}

// ── Repo payloads ─────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoCreatePayload {
    pub repo_root: PathBuf,
    pub repository_id: String,
    pub package_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_instance_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMapPayload {
    #[schemars(with = "serde_json::Value")]
    pub repo_map: RepoMap,
}

/// Payload for `srs migrate packet`: the handoff packet itself, unwrapped.
/// `transparent` keeps the wire shape identical to `MigrationPacket`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct MigratePacketPayload(#[schemars(with = "serde_json::Value")] pub MigrationPacket);

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoNavigationPayload {
    #[schemars(with = "serde_json::Value")]
    pub navigation: RepositoryNavigation,
    /// `--format text`: the container-order outline (srs-rust#1490), with its indented `text`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub outline: Option<RepositoryOutline>,
    /// `--coverage`: containers with no path from the root and instances in no container.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub coverage: Option<NavigationCoverage>,
    /// `--coverage` as indented text, for the text format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_text: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoAgentIndexPayload {
    #[schemars(with = "serde_json::Value")]
    pub agent_index: AgentIndex,
    pub rendered: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoCopyPayload {
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffSummary {
    pub instances_added: usize,
    pub instances_removed: usize,
    pub instances_modified: usize,
    pub relations_added: usize,
    pub relations_removed: usize,
    pub relations_modified: usize,
    pub fields_added: usize,
    pub fields_removed: usize,
    pub fields_modified: usize,
    pub record_types_added: usize,
    pub record_types_removed: usize,
    pub record_types_modified: usize,
    pub blueprints_added: usize,
    pub blueprints_removed: usize,
    pub blueprints_modified: usize,
    pub compositions_added: usize,
    pub compositions_removed: usize,
    pub compositions_modified: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffManifest {
    pub namespace_changed: bool,
    pub srs_version_changed: bool,
    pub extensions_added: Vec<String>,
    pub extensions_removed: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffInstanceAdded {
    pub instance_id: String,
    pub tier: u8,
    #[schemars(with = "serde_json::Value")]
    pub value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffInstanceRemoved {
    pub instance_id: String,
    pub tier: u8,
    #[schemars(with = "serde_json::Value")]
    pub value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffInstanceModified {
    pub instance_id: String,
    pub tier: u8,
    #[schemars(with = "serde_json::Value")]
    pub from_value: serde_json::Value,
    #[schemars(with = "serde_json::Value")]
    pub to_value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffInstances {
    pub added: Vec<RepoDiffInstanceAdded>,
    pub removed: Vec<RepoDiffInstanceRemoved>,
    pub modified: Vec<RepoDiffInstanceModified>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffRelationAdded {
    pub relation_id: String,
    #[schemars(with = "serde_json::Value")]
    pub value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffRelationRemoved {
    pub relation_id: String,
    #[schemars(with = "serde_json::Value")]
    pub value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffRelationModified {
    pub relation_id: String,
    #[schemars(with = "serde_json::Value")]
    pub from_value: serde_json::Value,
    #[schemars(with = "serde_json::Value")]
    pub to_value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffRelations {
    pub added: Vec<RepoDiffRelationAdded>,
    pub removed: Vec<RepoDiffRelationRemoved>,
    pub modified: Vec<RepoDiffRelationModified>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffPackageItemAdded {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    #[schemars(with = "serde_json::Value")]
    pub value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffPackageItemRemoved {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    #[schemars(with = "serde_json::Value")]
    pub value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffPackageItemModified {
    pub id: String,
    pub namespace: String,
    pub name: String,
    #[schemars(with = "serde_json::Value")]
    pub from_value: serde_json::Value,
    #[schemars(with = "serde_json::Value")]
    pub to_value: serde_json::Value,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffPackageCategory {
    pub added: Vec<RepoDiffPackageItemAdded>,
    pub removed: Vec<RepoDiffPackageItemRemoved>,
    pub modified: Vec<RepoDiffPackageItemModified>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffPackage {
    pub fields: RepoDiffPackageCategory,
    pub record_types: RepoDiffPackageCategory,
    pub blueprints: RepoDiffPackageCategory,
    pub compositions: RepoDiffPackageCategory,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDiffPayload {
    pub from: PathBuf,
    pub to: PathBuf,
    pub summary: RepoDiffSummary,
    pub manifest: RepoDiffManifest,
    pub instances: RepoDiffInstances,
    pub relations: RepoDiffRelations,
    pub package: RepoDiffPackage,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoValidatePayload {
    /// Diagnostic entries serialized from `ValidationDiagnostic` objects.
    /// Each entry contains `severity` (`error`, `warning` or `info`; `info` is
    /// counted in neither summary total), `path`, `schemaId?`, and `message`, plus `advisory: true` on advice-only
    /// diagnostics (the severity is unchanged) and `code?`, the stable rule identifier where the engine
    /// has one (the message text is unchanged).
    pub diagnostics: Vec<serde_json::Value>,
    pub summary: RepoValidateSummary,
}

impl From<RepositoryValidationReport> for RepoValidatePayload {
    fn from(r: RepositoryValidationReport) -> Self {
        let diagnostics = r
            .diagnostics
            .into_iter()
            .map(|d| serde_json::to_value(d).unwrap_or(serde_json::Value::Null))
            .collect();
        Self {
            diagnostics,
            summary: r.summary.into(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoExtensionsPayload {
    pub extensions: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoExtensionsMutatePayload {
    pub extension_id: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoExtensionsConformancePayload {
    pub declared: Vec<String>,
    pub supported: Vec<String>,
    pub declared_but_unsupported: Vec<String>,
    pub used_but_undeclared: Vec<String>,
}

impl From<srs_repository::manifest_service::DeclaredExtensionsReport>
    for RepoExtensionsConformancePayload
{
    fn from(r: srs_repository::manifest_service::DeclaredExtensionsReport) -> Self {
        Self {
            declared: r.declared,
            supported: r.supported,
            declared_but_unsupported: r.declared_but_unsupported,
            used_but_undeclared: r.used_but_undeclared,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoSetRootContainerPayload {
    pub container_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_instance_id: Option<String>,
    pub title: String,
    pub member_instance_ids: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoUnsetRootContainerPayload {
    pub container_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_instance_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoPresentationEntry {
    pub composition_id: String,
    pub format: Option<String>,
    pub output_path: Option<String>,
    pub is_default: Option<bool>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoPresentationsPayload {
    pub presentations: Vec<RepoPresentationEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoPresentationMutatePayload {
    pub composition_id: String,
    pub presentations: Vec<RepoPresentationEntry>,
}

/// `repo guidance get` / `repo guidance set` (srs-rust#1668).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoGuidancePayload {
    /// `manifest.aiGuidance`; `null` when the manifest has none.
    pub ai_guidance: Option<RepoAiGuidance>,
}

/// Mirror of `srs_repository::agent_index_service::AiGuidance`. A field is absent or holds
/// a value, never `null` (as the manifest schema), so each is schema'd as its value type.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoAiGuidance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub summary: Option<String>,
    /// Instance file paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Vec<String>")]
    pub suggested_entry_points: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub navigation_hints: Option<String>,
}

impl From<Option<srs_repository::agent_index_service::AiGuidance>> for RepoGuidancePayload {
    fn from(g: Option<srs_repository::agent_index_service::AiGuidance>) -> Self {
        Self {
            // Exhaustive: a field added to the core type fails to compile here.
            ai_guidance: g.map(
                |srs_repository::agent_index_service::AiGuidance {
                     summary,
                     suggested_entry_points,
                     navigation_hints,
                 }| RepoAiGuidance {
                    summary,
                    suggested_entry_points,
                    navigation_hints,
                },
            ),
        }
    }
}

// ── Package payloads ──────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageListPayload {
    pub packages: Vec<PackageListEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageCreatePayload {
    pub id: String,
    pub boundary_path: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageImportPayload {
    pub selector: Option<String>,
    pub id: String,
    pub namespace: String,
    pub name: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageUpdatePayload {
    pub selector: Option<String>,
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
}

/// `package move` (srs-rust#1639): each version that moved (or would, with `dryRun`) and the
/// source boundary's definition files that still mention the id. Mirrors `MoveDefinitionOutput`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageMovePayload {
    pub moved: Vec<PackageMovedEntry>,
    pub referenced_by: Vec<String>,
    /// Definition files outside the target that the moved definition mentions: a `standalone`
    /// export of the target leaves them out.
    pub references: Vec<String>,
    pub dry_run: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageMovedEntry {
    /// The `package.json` list it sits in (`fields`, `relationTypes`, ...).
    pub kind: String,
    pub id: String,
    pub version: u64,
    /// Source boundary path (`package` for the primary).
    pub from: String,
    /// Target boundary path.
    pub to: String,
    /// The file's path relative to the boundary.
    pub path: String,
}

impl From<srs_repository::package_move_service::MoveDefinitionOutput> for PackageMovePayload {
    fn from(o: srs_repository::package_move_service::MoveDefinitionOutput) -> Self {
        Self {
            moved: o
                .moved
                .into_iter()
                .map(|m| PackageMovedEntry {
                    kind: m.kind,
                    id: m.id,
                    version: m.version,
                    from: m.from,
                    to: m.to,
                    path: m.path,
                })
                .collect(),
            referenced_by: o.referenced_by,
            references: o.references,
            dry_run: o.dry_run,
        }
    }
}

/// `package dependency list|add|remove|check` (RFC-044, srs-rust#1168): the
/// requiring boundary's `packageDependencies` after the operation (for
/// `check`, the stdin requirement list), each with its consumer-check
/// outcome. Mirrors `PackageDependenciesResult`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageDependenciesPayload {
    /// Requiring boundary path; `null` for the primary package and for `check`.
    pub selector: Option<String>,
    /// The requiring package's own `id` (for `check`, the input's, possibly empty).
    pub package_id: String,
    /// `added` | `updated` | `repaired` | `removed`; `null` for `list` and `check`.
    pub action: Option<String>,
    pub dependencies: Vec<PackageDependencyEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageDependencyEntry {
    /// The required package's `id`; `null` for a legacy entry ([R11]).
    pub package_id: Option<String>,
    /// Display label.
    pub namespace: String,
    /// Display label.
    pub name: String,
    /// SemVer 2.0.0 requirement (RFC-044 [R3]).
    pub version: String,
    pub satisfied: bool,
    /// One of `no-package-id`, `self-requirement`, `missing`,
    /// `version-unknown`, `incompatible`, `prerelease-excluded`,
    /// `version-too-low`; `null` when satisfied.
    pub reason: Option<String>,
    /// Installed version of each candidate (`null` = unknown).
    pub candidate_versions: Vec<Option<String>>,
    /// Candidate `namespace/name` labels that differ from the entry's.
    pub mismatched_labels: Vec<String>,
}

impl From<srs_repository::package_install_service::UpgradeDependencyWarning>
    for PackageDependencyEntry
{
    fn from(d: srs_repository::package_install_service::UpgradeDependencyWarning) -> Self {
        Self {
            package_id: d.package_id,
            namespace: d.namespace,
            name: d.name,
            version: d.version,
            satisfied: d.satisfied,
            reason: d.reason,
            candidate_versions: d.candidate_versions,
            mismatched_labels: d.mismatched_labels,
        }
    }
}

impl From<srs_repository::package_dependency_service::PackageDependencyStatus>
    for PackageDependencyEntry
{
    fn from(d: srs_repository::package_dependency_service::PackageDependencyStatus) -> Self {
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

impl From<srs_repository::package_dependency_service::PackageDependenciesResult>
    for PackageDependenciesPayload
{
    fn from(r: srs_repository::package_dependency_service::PackageDependenciesResult) -> Self {
        let text = |v: serde_json::Value| v.as_str().map(str::to_string);
        Self {
            selector: r.selector,
            package_id: r.package_id,
            action: r
                .action
                .and_then(|a| serde_json::to_value(a).ok().and_then(text)),
            dependencies: r
                .dependencies
                .into_iter()
                .map(PackageDependencyEntry::from)
                .collect(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageRefPayload {
    pub path: String,
    pub packages: Vec<PackageRefEntry>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageInstallPayload {
    /// Boundary the package was installed into (or already registered at).
    pub boundary_path: String,
    /// Upstream package identity (provenance echo).
    pub package_id: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
    /// Provenance stamp; preserved across idempotent re-runs.
    pub installed_at: String,
    /// Total definitions written by this run.
    pub installed: usize,
    /// Identical-UUID definitions skipped because they already exist in the repo.
    pub skipped_identical: usize,
    /// Same-key/different-UUID collisions (skipped, not silently duplicated).
    pub conflicts: Vec<PackageInstallConflictEntry>,
    /// Per-kind breakdown for kinds present in the source package.
    pub kinds: Vec<PackageInstallKindEntry>,
    /// Non-fatal `.srspkg` pre-load transformer notes (RFC-043
    /// `migration-memberorder-dropped`, ...); always empty for a directory install.
    pub notes: Vec<String>,
    /// `notes` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

impl From<srs_repository::package_install_service::InstallPackageResult> for PackageInstallPayload {
    fn from(r: srs_repository::package_install_service::InstallPackageResult) -> Self {
        Self {
            boundary_path: r.boundary_path,
            package_id: r.package_id,
            namespace: r.namespace,
            name: r.name,
            version: r.version,
            installed_at: r.installed_at,
            installed: r.installed,
            skipped_identical: r.skipped_identical,
            conflicts: r
                .conflicts
                .into_iter()
                .map(|c| PackageInstallConflictEntry {
                    kind: c.kind,
                    key: c.key,
                    source_id: c.source_id,
                    existing_id: c.existing_id,
                })
                .collect(),
            kinds: r
                .kinds
                .into_iter()
                .map(|k| PackageInstallKindEntry {
                    kind: k.kind,
                    installed: k.installed,
                    skipped_identical: k.skipped_identical,
                    conflicts: k.conflicts,
                })
                .collect(),
            notes: r.notes,
            diagnostics_structured: r
                .diagnostics_structured
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// `srs package upgrade` (#1152): the upgrade plan / outcome. Lists hold
/// `{kind, id, version, name}`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageUpgradePayload {
    pub package_id: String,
    pub name: String,
    pub previous_version: String,
    pub version: String,
    /// The boundary version was (dry run: would be) bumped.
    pub upgraded: bool,
    pub dry_run: bool,
    /// New definition UUIDs.
    pub added: Vec<PackageUpgradeItem>,
    /// New versions of an installed UUID, installed alongside the old ones.
    pub new_versions: Vec<PackageUpgradeItem>,
    /// Same UUID and version, changed upstream, local copy clean: overwritten.
    pub updated: Vec<PackageUpgradeItem>,
    /// Unproven (`no-reference-copy`) definitions overwritten because `--adopt` named them.
    pub adopted: Vec<PackageUpgradeItem>,
    /// Content already current (including a local edit upstream did not change).
    pub unchanged: Vec<PackageUpgradeItem>,
    /// Content current but its reference copy or import record was missing or wrong; rewritten.
    pub repaired: Vec<PackageUpgradeItem>,
    /// Not written: `local-edit`, `no-reference-copy` or `key-collision`. Adoptable via
    /// `--adopt` exactly when `conflictKind == "no-reference-copy"`.
    pub conflicts: Vec<PackageUpgradeConflict>,
    /// Installed from this package but absent from the bundle; kept, never deleted.
    pub removed_upstream: Vec<PackageUpgradeItem>,
    /// Unsatisfied RFC-044 requirements of the bundle; never blocking.
    pub dependency_warnings: Vec<PackageDependencyEntry>,
    pub notes: Vec<String>,
    /// `notes` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageUpgradeItem {
    /// Definition kind (`field`, `type`, `relationType`, ...).
    pub kind: String,
    pub id: String,
    pub version: u32,
    pub name: String,
    /// `updated` only: the prior bundle version that proved the installed content clean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proven_by: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageUpgradeConflict {
    #[serde(flatten)]
    pub item: PackageUpgradeItem,
    pub conflict_kind: String,
}

impl From<srs_repository::package_install_service::UpgradeItem> for PackageUpgradeItem {
    fn from(i: srs_repository::package_install_service::UpgradeItem) -> Self {
        Self {
            kind: i.kind,
            id: i.id,
            version: i.version,
            name: i.name,
            proven_by: i.proven_by,
        }
    }
}

impl From<srs_repository::package_install_service::UpgradePackageResult> for PackageUpgradePayload {
    fn from(r: srs_repository::package_install_service::UpgradePackageResult) -> Self {
        let items = |v: Vec<srs_repository::package_install_service::UpgradeItem>| {
            v.into_iter().map(PackageUpgradeItem::from).collect()
        };
        Self {
            package_id: r.package_id,
            name: r.name,
            previous_version: r.previous_version,
            version: r.version,
            upgraded: r.upgraded,
            dry_run: r.dry_run,
            added: items(r.added),
            new_versions: items(r.new_versions),
            updated: items(r.updated),
            adopted: items(r.adopted),
            unchanged: items(r.unchanged),
            repaired: items(r.repaired),
            conflicts: r
                .conflicts
                .into_iter()
                .map(|c| PackageUpgradeConflict {
                    item: c.item.into(),
                    conflict_kind: c.conflict_kind,
                })
                .collect(),
            removed_upstream: items(r.removed_upstream),
            dependency_warnings: r
                .dependency_warnings
                .into_iter()
                .map(PackageDependencyEntry::from)
                .collect(),
            notes: r.notes,
            diagnostics_structured: r
                .diagnostics_structured
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

/// `srs package export` (ADR-050): the written `.srspkg` and its summary.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageExportPayload {
    /// Path the `.srspkg` was written to.
    pub output_path: String,
    pub package_id: String,
    pub package_namespace: String,
    pub package_name: String,
    pub package_version: String,
    /// The `dataModelRevision` stamped into the bundle: the repository's own stamp.
    pub data_model_revision: u64,
    /// The bundle's `publishedAt`; part of the bytes, so a reproducible sha256
    /// needs a fixed `--published-at`.
    pub published_at: String,
    /// `sha256:<64 lowercase hex>` of the written file's bytes.
    pub sha256: String,
    pub byte_length: usize,
    pub definition_count: usize,
    /// Ids carried from other package boundaries by the closure (sorted); core
    /// definitions are listed, never carried.
    pub inlined: Vec<String>,
    /// Per-kind counts, install order, non-empty kinds only.
    pub kinds: Vec<PackageExportKindEntry>,
    /// Entries in the bundle's `dependencyRefs` (every reached definition).
    pub dependency_ref_count: usize,
    /// The bundle's `mode`: `bundled` or `standalone`.
    pub mode: String,
    /// Non-fatal export notes (e.g. `bundle-below-reader-floor`).
    pub notes: Vec<String>,
    /// `notes` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageExportKindEntry {
    pub kind: String,
    pub count: usize,
}

impl PackageExportPayload {
    pub fn new(
        output_path: String,
        s: srs_repository::package_bundle::PackageExportSummary,
    ) -> Self {
        Self {
            output_path,
            package_id: s.package_id,
            package_namespace: s.package_namespace,
            package_name: s.package_name,
            package_version: s.package_version,
            data_model_revision: s.data_model_revision,
            published_at: s.published_at,
            sha256: s.sha256,
            byte_length: s.byte_length,
            definition_count: s.definition_count,
            inlined: s.inlined,
            kinds: s
                .kinds
                .into_iter()
                .map(|k| PackageExportKindEntry {
                    kind: k.kind,
                    count: k.count,
                })
                .collect(),
            dependency_ref_count: s.dependency_ref_count,
            mode: s.mode.as_str().to_string(),
            notes: s.notes,
            diagnostics_structured: s
                .diagnostics_structured
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageInstallConflictEntry {
    pub kind: String,
    pub key: String,
    pub source_id: String,
    pub existing_id: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageInstallKindEntry {
    pub kind: String,
    pub installed: usize,
    pub skipped_identical: usize,
    pub conflicts: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageImportRecordEntry {
    pub definition_id: String,
    pub definition_type: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    pub mode: String,
    pub imported_at: String,
    pub source_package_id: String,
    pub source_package_name: String,
    pub source_package_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_known_upstream_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_detected_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_edited_at: Option<String>,
}

impl From<srs_core::extensions::import_tracking::ImportRecord> for PackageImportRecordEntry {
    fn from(r: srs_core::extensions::import_tracking::ImportRecord) -> Self {
        Self {
            definition_id: r.definition_id,
            definition_type: r.definition_type.to_string(),
            namespace: r.namespace,
            name: r.name,
            version: r.version,
            mode: r.mode.to_string(),
            imported_at: r.imported_at,
            source_package_id: r.source_package_id,
            source_package_name: r.source_package_name,
            source_package_version: r.source_package_version,
            latest_known_upstream_version: r.latest_known_upstream_version,
            update_available: r.update_available,
            update_checked_at: r.update_checked_at,
            conflict_state: r.conflict_state.map(|s| s.to_string()),
            conflict_detected_at: r.conflict_detected_at,
            local_version: r.local_version,
            local_edited_at: r.local_edited_at,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageImportsPayload {
    pub generated_at: String,
    pub fields: Vec<PackageImportRecordEntry>,
    pub types: Vec<PackageImportRecordEntry>,
    pub views: Vec<PackageImportRecordEntry>,
    pub blueprints: Vec<PackageImportRecordEntry>,
    pub protocols: Vec<PackageImportRecordEntry>,
    pub relation_types: Vec<PackageImportRecordEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_definitions: Vec<String>,
    /// `skippedDefinitions` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

impl From<srs_core::extensions::import_tracking::ImportSummary> for PackageImportsPayload {
    fn from(s: srs_core::extensions::import_tracking::ImportSummary) -> Self {
        Self {
            generated_at: s.generated_at,
            fields: s
                .fields
                .into_iter()
                .map(PackageImportRecordEntry::from)
                .collect(),
            types: s
                .types
                .into_iter()
                .map(PackageImportRecordEntry::from)
                .collect(),
            views: s
                .views
                .into_iter()
                .map(PackageImportRecordEntry::from)
                .collect(),
            blueprints: s
                .blueprints
                .into_iter()
                .map(PackageImportRecordEntry::from)
                .collect(),
            protocols: s
                .protocols
                .into_iter()
                .map(PackageImportRecordEntry::from)
                .collect(),
            relation_types: s
                .relation_types
                .into_iter()
                .map(PackageImportRecordEntry::from)
                .collect(),
            diagnostics_structured:
                srs_repository::package_service::skipped_definition_diagnostics(
                    &s.skipped_definitions,
                )
                .into_iter()
                .map(Into::into)
                .collect(),
            skipped_definitions: s.skipped_definitions,
        }
    }
}

// ── Tree ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TreePayload {
    pub roots: Vec<TreeNodePayload>,
    pub text: String,
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TreeNodePayload {
    pub instance_id: String,
    pub label: String,
    pub type_namespace: String,
    pub type_name: String,
    pub lifecycle_state: Option<String>,
    pub depth: u32,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub children: Vec<TreeNodePayload>,
    pub cycle_pruned: bool,
    pub already_expanded: bool,
}

// ── Repo init-new payload ─────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoInitNewPayload {
    pub repository_id: String,
    pub namespace: String,
    pub package_id: String,
    pub package_version: String,
}

// ── Repo upgrade payload ──────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstancePathRename {
    pub instance_id: String,
    pub from_path: String,
    pub to_path: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoUpgradePayload {
    pub renames: Vec<InstancePathRename>,
    pub total_instances: usize,
    pub already_canonical_count: usize,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMigrateIdentityPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_identity_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_identity_tier: Option<u8>,
    pub new_identity_id: String,
    pub statement: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl From<srs_repository::migrate_identity_service::MigrateIdentityResult>
    for RepoMigrateIdentityPayload
{
    fn from(r: srs_repository::migrate_identity_service::MigrateIdentityResult) -> Self {
        Self {
            old_identity_id: r.old_identity_id,
            old_identity_tier: r.old_identity_tier,
            new_identity_id: r.new_identity_id,
            statement: r.statement,
            title: r.title,
        }
    }
}

// ── migration registry payloads ───────────────────────────────────────────────

/// Status of a migration for a specific repository.
/// Contract: exactly one of the three booleans is `true`. This invariant is
/// guaranteed by the `From<MigrationStatus>` impl below and must be preserved
/// for any future `MigrationStatus` variant.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MigrationStatusPayload {
    pub needed: bool,
    pub already_applied: bool,
    pub not_applicable: bool,
}

impl From<srs_repository::migration_registry_service::MigrationStatus> for MigrationStatusPayload {
    fn from(s: srs_repository::migration_registry_service::MigrationStatus) -> Self {
        use srs_repository::migration_registry_service::MigrationStatus;
        Self {
            needed: matches!(s, MigrationStatus::Needed),
            already_applied: matches!(s, MigrationStatus::AlreadyApplied),
            not_applicable: matches!(s, MigrationStatus::NotApplicable),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MigrationSummaryPayload {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: MigrationStatusPayload,
    /// The data-model revision step this entry implements, or `null` for a structural entry.
    /// A `needed` entry with a step must be applied (in registry order) before writing.
    pub revision_step: Option<RevisionStepPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RevisionStepPayload {
    pub from: u64,
    pub to: u64,
}

impl From<srs_repository::migration_registry_service::MigrationSummary>
    for MigrationSummaryPayload
{
    fn from(m: srs_repository::migration_registry_service::MigrationSummary) -> Self {
        Self {
            id: m.id,
            title: m.title,
            description: m.description,
            status: MigrationStatusPayload::from(m.status),
            revision_step: m.revision_step.map(|s| RevisionStepPayload {
                from: s.from,
                to: s.to,
            }),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMigrationsPayload {
    pub migrations: Vec<MigrationSummaryPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoApplyMigrationPayload {
    pub id: String,
    #[schemars(with = "serde_json::Value")]
    pub payload: serde_json::Value,
}

/// One `repo doctor` finding — srs-rust#857. `class` and `outcome` are the
/// kebab-case names of [`srs_repository::doctor_service::DoctorClass`] /
/// [`srs_repository::doctor_service::DoctorOutcome`] (e.g.
/// `"duplicate-instance-id"`, `"repaired"`).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDoctorFinding {
    pub class: String,
    pub locators: Vec<String>,
    pub message: String,
    pub outcome: String,
    pub detail: String,
}

impl From<srs_repository::doctor_service::DoctorFinding> for RepoDoctorFinding {
    fn from(f: srs_repository::doctor_service::DoctorFinding) -> Self {
        Self {
            class: enum_kebab_name(&f.class),
            locators: f.locators,
            message: f.message,
            outcome: enum_kebab_name(&f.outcome),
            detail: f.detail,
        }
    }
}

/// Serializes a unit-variant enum (`#[serde(rename_all = "kebab-case")]`) to
/// its wire name — avoids a duplicate `DoctorClass`/`DoctorOutcome` match arm
/// list living in both `doctor_service` and this payload module.
fn enum_kebab_name(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        _ => "unknown".to_string(),
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoDoctorPayload {
    pub fix_applied: bool,
    pub findings: Vec<RepoDoctorFinding>,
    pub repaired: usize,
    pub remaining: usize,
}

impl From<srs_repository::doctor_service::DoctorReport> for RepoDoctorPayload {
    fn from(r: srs_repository::doctor_service::DoctorReport) -> Self {
        Self {
            fix_applied: r.fix_applied,
            findings: r
                .findings
                .into_iter()
                .map(RepoDoctorFinding::from)
                .collect(),
            repaired: r.repaired,
            remaining: r.remaining,
        }
    }
}

#[cfg(test)]
mod migration_payload_tests {
    use super::*;
    use srs_repository::migration_registry_service::MigrationStatus;

    #[test]
    fn migration_status_payload_always_sets_exactly_one_bool() {
        for status in [
            MigrationStatus::Needed,
            MigrationStatus::AlreadyApplied,
            MigrationStatus::NotApplicable,
        ] {
            let p = MigrationStatusPayload::from(status);
            let count = [p.needed, p.already_applied, p.not_applicable]
                .iter()
                .filter(|&&b| b)
                .count();
            assert_eq!(count, 1, "exactly one bool must be true, got {p:?}");
        }
    }
}

// ── ext:registry payloads ─────────────────────────────────────────────────────

/// Returned by `srs registry list` (RFC-049): the catalog fields (all optional),
/// the entries that loaded and matched the filter, each with its `kind`, and the
/// per-entry load outcomes ([R15]) of the entries that did not load.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RegistryListPayload {
    pub registry_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub entries: Vec<srs_core::extensions::registry::RegistryEntry>,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub outcomes: Vec<srs_core::extensions::registry::EntryOutcome>,
    pub total_count: usize,
    pub filtered_count: usize,
}

/// Returned by `srs registry get`: discovery by `packageName`, so every package
/// entry with that name (one per version). The service returns
/// `RegistryEntryNotFound` (an error envelope) when none matches.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RegistryGetPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
    #[schemars(with = "Vec<serde_json::Value>")]
    pub entries: Vec<srs_core::extensions::registry::PackageEntry>,
}

// ── Context query payloads ────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextFieldPayload {
    pub record_id: String,
    pub field_id: String,
    pub field_name: Option<String>,
    pub field_namespace: Option<String>,
    pub ai_guidance: Option<serde_json::Value>,
    pub current_value: Option<serde_json::Value>,
    pub tagged_chunks: Vec<serde_json::Value>,
}

/// Payload for `context record --markdown` (#1285): the record's context as compact markdown.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextRecordMarkdownPayload {
    pub record_id: String,
    pub rendered: String,
}

/// The focus of `context record`, tagged by tier (srs-rust#1659): a Tier 2 Record's type and
/// values, or a Tier 0 `note`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ContextFocusPayload {
    #[serde(rename_all = "camelCase")]
    Record {
        type_id: String,
        type_name: String,
        type_namespace: String,
        display_label: String,
        /// RFC-039 carrier: object keyed by Field.name ([R2b]).
        #[schemars(with = "serde_json::Value")]
        field_values: srs_core::types::record::FieldValues,
    },
    #[serde(rename_all = "camelCase")]
    Note {
        display_label: String,
        #[schemars(schema_with = "entity_note")]
        note: Box<Note>,
    },
}

impl From<ContextFocus> for ContextFocusPayload {
    fn from(f: ContextFocus) -> Self {
        match f {
            ContextFocus::Record {
                type_id,
                type_name,
                type_namespace,
                display_label,
                field_values,
            } => Self::Record {
                type_id,
                type_name,
                type_namespace,
                display_label,
                field_values,
            },
            ContextFocus::Note {
                display_label,
                note,
            } => Self::Note {
                display_label,
                note,
            },
        }
    }
}

/// Payload for `context record`: a record's or note's content, tagged by `kind`, and every
/// edge touching it.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextRecordPayload {
    pub record_id: String,
    #[serde(flatten)]
    pub focus: ContextFocusPayload,
    /// BEHAVIOUR CHANGE (#1134): formerly outbound only. Consumers that assumed
    /// `sourceInstanceId == recordId` must check `direction`. Both directions; each entry is a RelationSummary plus `direction` (out|in), the
    /// other endpoint inline as `neighbour`, and the relation's own optional `createdAt` / `createdBy` (#1246).
    /// With `--projection card|label` (#1285) each `neighbour` is a `{kind: "card", instanceId, uri, label,
    /// typeNamespace?, typeName?, lifecycleState?, summary?}` card (no `summary` for `label`) and the edge
    /// drops its endpoint labels and provenance.
    #[schemars(with = "Vec<serde_json::Value>")]
    pub relations: Vec<srs_repository::context_query_service::ContextRelation>,
    /// Present with the global `--container`: the container the arrangement was read from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    /// This record's outline entry in `container_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<serde_json::Value>")]
    pub entry: Option<srs_core::arrangement::OutlineEntry>,
    /// Descendant outline entries of `entry`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<Vec<serde_json::Value>>")]
    pub subtree: Option<Vec<srs_core::arrangement::OutlineEntry>>,
    pub tagged_chunks: Vec<serde_json::Value>,
    pub protocol_run_history: Vec<serde_json::Value>,
}

/// Payload for `context comment-state` (srs-rust#1527): a comment's current state.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextCommentStatePayload {
    /// `{commentId, kind?, task?: {state: open|done|rejected, reason?, by?, at?}, verdicts: {<actorId>: agree|disagree}}`;
    /// `task` only on a `task` comment; verdicts under `""` are responses with no `createdBy`.
    #[schemars(with = "serde_json::Value")]
    pub state: srs_repository::comment_state_service::CommentState,
}

/// Payload for `context comments` (srs-rust#1527): a target's comments, oldest first.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextCommentsOnPayload {
    pub target_id: String,
    /// Each `{text, createdAt?, createdBy?}` plus the fields of `context comment-state`.
    #[schemars(with = "Vec<serde_json::Value>")]
    pub comments: Vec<srs_repository::comment_state_service::CommentOn>,
}

// ── Attachment payloads ───────────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentEntry {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_checksum: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidecar_checksum: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

impl From<srs_repository::attachment_service::AttachmentEntry> for AttachmentEntry {
    fn from(e: srs_repository::attachment_service::AttachmentEntry) -> Self {
        Self {
            path: e.path,
            document_id: e.document_id,
            title: e.title,
            content_checksum: e.content_checksum,
            sidecar_checksum: e.sidecar_checksum,
            size_bytes: e.size_bytes,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentListPayload {
    pub source_documents_path: String,
    pub entries: Vec<AttachmentEntry>,
}

impl From<srs_repository::attachment_service::ListAttachmentsResult> for AttachmentListPayload {
    fn from(r: srs_repository::attachment_service::ListAttachmentsResult) -> Self {
        Self {
            source_documents_path: r.source_documents_path,
            entries: r.entries.into_iter().map(AttachmentEntry::from).collect(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentAddPayload {
    pub document_id: String,
    pub content_path: String,
    pub sidecar_path: String,
    pub source_documents_path: String,
    pub content_checksum: String,
    pub sidecar_checksum: String,
}

impl From<srs_repository::attachment_service::AddAttachmentResult> for AttachmentAddPayload {
    fn from(r: srs_repository::attachment_service::AddAttachmentResult) -> Self {
        Self {
            document_id: r.document_id,
            content_path: r.content_path,
            sidecar_path: r.sidecar_path,
            source_documents_path: r.source_documents_path,
            content_checksum: r.content_checksum,
            sidecar_checksum: r.sidecar_checksum,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentLinkPayload {
    pub instance_id: String,
    pub document_id: String,
    pub source_refs_count: usize,
    /// `true` when the pair was already linked and nothing was written.
    pub already_linked: bool,
}

impl From<srs_repository::attachment_service::LinkAttachmentResult> for AttachmentLinkPayload {
    fn from(r: srs_repository::attachment_service::LinkAttachmentResult) -> Self {
        Self {
            instance_id: r.instance_id,
            document_id: r.document_id,
            source_refs_count: r.source_refs_count,
            already_linked: r.already_linked,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentUnlinkPayload {
    pub instance_id: String,
    pub document_id: String,
    pub refs_removed: usize,
    pub already_unlinked: bool,
}

impl From<srs_repository::attachment_service::UnlinkAttachmentResult> for AttachmentUnlinkPayload {
    fn from(r: srs_repository::attachment_service::UnlinkAttachmentResult) -> Self {
        Self {
            instance_id: r.instance_id,
            document_id: r.document_id,
            refs_removed: r.refs_removed,
            already_unlinked: r.already_unlinked,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRemovePayload {
    pub document_id: String,
    pub content_path: String,
    pub refs_removed: usize,
}

impl From<srs_repository::attachment_service::RemoveAttachmentResult> for AttachmentRemovePayload {
    fn from(r: srs_repository::attachment_service::RemoveAttachmentResult) -> Self {
        Self {
            document_id: r.document_id,
            content_path: r.content_path,
            refs_removed: r.refs_removed,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentUpdatePayload {
    pub document_id: String,
    pub sidecar_path: String,
    pub content_path: String,
    pub updated: Vec<String>,
    pub sidecar_checksum: String,
}

impl From<srs_repository::attachment_service::UpdateAttachmentResult> for AttachmentUpdatePayload {
    fn from(r: srs_repository::attachment_service::UpdateAttachmentResult) -> Self {
        Self {
            document_id: r.document_id,
            sidecar_path: r.sidecar_path,
            content_path: r.content_path,
            updated: r.updated,
            sidecar_checksum: r.sidecar_checksum,
        }
    }
}

// ── Resolve view attachments payloads ─────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAttachmentPayload {
    pub document_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidecar_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_checksum: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidecar_checksum: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

impl From<srs_repository::attachment_service::ResolvedAttachment> for ResolvedAttachmentPayload {
    fn from(a: srs_repository::attachment_service::ResolvedAttachment) -> Self {
        Self {
            document_id: a.document_id,
            content_path: a.content_path,
            sidecar_path: a.sidecar_path,
            title: a.title,
            content_checksum: a.content_checksum,
            sidecar_checksum: a.sidecar_checksum,
            size_bytes: a.size_bytes,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordAttachmentsPayload {
    pub instance_id: String,
    pub attachments: Vec<ResolvedAttachmentPayload>,
}

impl From<srs_repository::attachment_service::RecordAttachments> for RecordAttachmentsPayload {
    fn from(r: srs_repository::attachment_service::RecordAttachments) -> Self {
        Self {
            instance_id: r.instance_id,
            attachments: r
                .attachments
                .into_iter()
                .map(ResolvedAttachmentPayload::from)
                .collect(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolveViewAttachmentsPayload {
    pub source_documents_path: String,
    pub records: Vec<RecordAttachmentsPayload>,
}

impl From<srs_repository::attachment_service::ResolveCompositionAttachmentsResult>
    for ResolveViewAttachmentsPayload
{
    fn from(r: srs_repository::attachment_service::ResolveCompositionAttachmentsResult) -> Self {
        Self {
            source_documents_path: r.source_documents_path,
            records: r
                .records
                .into_iter()
                .map(RecordAttachmentsPayload::from)
                .collect(),
        }
    }
}

// ── Get record attachments payload ────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordGetAttachmentsPayload {
    pub instance_id: String,
    pub source_documents_path: String,
    pub attachments: Vec<ResolvedAttachmentPayload>,
}

impl From<srs_repository::attachment_service::GetRecordAttachmentsResult>
    for RecordGetAttachmentsPayload
{
    fn from(r: srs_repository::attachment_service::GetRecordAttachmentsResult) -> Self {
        Self {
            instance_id: r.instance_id,
            source_documents_path: r.source_documents_path,
            attachments: r
                .attachments
                .into_iter()
                .map(ResolvedAttachmentPayload::from)
                .collect(),
        }
    }
}

// ── Attachment policy payload ──────────────────────────────────────────────────

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentPolicyPayload {
    pub policy_record_present: bool,
    /// Present only when two or more `repo_settings` records exist (I-111: policy treated as absent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_policy_records: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_mime_types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_per_file_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_doc_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_total_bytes: Option<u64>,
}

impl From<srs_repository::attachment_policy_service::ReadAttachmentPolicyResult>
    for AttachmentPolicyPayload
{
    fn from(r: srs_repository::attachment_policy_service::ReadAttachmentPolicyResult) -> Self {
        Self {
            policy_record_present: r.policy_record_present,
            duplicate_policy_records: (r.duplicate_policy_records > 0)
                .then_some(r.duplicate_policy_records),
            allowed_mime_types: r.policy.allowed_mime_types,
            max_per_file_bytes: r.policy.max_per_file_bytes,
            max_doc_bytes: r.policy.max_doc_bytes,
            max_total_bytes: r.policy.max_total_bytes,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExportBundlePayload {
    pub rendered_filename: String,
    pub attachment_count: usize,
    pub output_path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OkfBundlePayload {
    pub file_count: usize,
    pub output_dir: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    /// `diagnostics` as structured findings, entry for entry (ADR-057, srs-rust#1339).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<DiagnosticPayload>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RenderMarkdownPayload {
    /// Safe HTML (raw HTML escaped, link/image URLs restricted); injectable with innerHTML.
    pub html: String,
}

// ── Archive payloads ──────────────────────────────────────────────────────────

/// Payload for `srs archive pack`.
/// Output format is `.srs` (SRSzip, deterministic ZIP). Re-packing the same
/// repository state produces byte-identical output. See ADR-033, ADR-036.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArchivePackPayload {
    pub output_path: String,
    pub file_size_bytes: u64,
}

/// Payload for `srs slice export` (RFC-026 container slice, ADR-051).
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SliceExportPayload {
    pub output_path: String,
    pub file_size_bytes: u64,
    pub container_id: String,
    pub slice_repository_id: String,
    pub origin_repository_id: String,
    pub exported_at: String,
    pub instance_count: usize,
    pub relation_count: usize,
    pub container_count: usize,
    pub source_document_count: usize,
    pub package_count: usize,
    pub external_relation_ref_count: usize,
}

/// Payload for `srs archive unpack`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveUnpackPayload {
    pub target_dir: String,
    pub repository_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brief_stage_none_fields_absent_from_json() {
        let stage = BriefStage {
            stage_id: "s1".to_string(),
            name: "Stage One".to_string(),
            purpose: None,
            order: 1,
            depends_on: vec![],
            question: None,
            completion_criteria: None,
            contributes_to: None,
            ai_guidance: None,
            output_type: None,
        };
        let json = serde_json::to_string(&stage).unwrap();
        assert!(
            !json.contains("purpose"),
            "purpose should be absent, got: {json}"
        );
        assert!(
            !json.contains("question"),
            "question should be absent, got: {json}"
        );
        assert!(
            !json.contains("completionCriteria"),
            "completionCriteria should be absent, got: {json}"
        );
        assert!(
            !json.contains("contributesTo"),
            "contributesTo should be absent, got: {json}"
        );
        assert!(
            !json.contains("aiGuidance"),
            "aiGuidance should be absent, got: {json}"
        );
        assert!(
            !json.contains("outputType"),
            "outputType should be absent, got: {json}"
        );
        assert!(
            !json.contains("null"),
            "no null values should appear, got: {json}"
        );
    }

    #[test]
    fn brief_field_ai_guidance_none_absent_from_json() {
        let field = BriefField {
            field_id: "f1".to_string(),
            name: "Title".to_string(),
            order: 0,
            required: true,
            field_type: srs_core::types::field::FieldType::text(),
            ai_guidance: None,
            vocabulary_terms: vec![],
        };
        let json = serde_json::to_string(&field).unwrap();
        assert!(
            !json.contains("aiGuidance"),
            "aiGuidance should be absent, got: {json}"
        );
    }

    #[test]
    fn blueprint_brief_payload_none_fields_absent_from_json() {
        let payload = BlueprintBriefPayload {
            rendered: "# Brief".to_string(),
            blueprint_id: "bp1".to_string(),
            namespace: "com.example".to_string(),
            name: "MyBlueprint".to_string(),
            version: 1,
            ai_guidance: None,
            required_types: vec![],
            types: vec![],
            structure: vec![],
            protocol: None,
            diagnostics: vec![],
            diagnostics_structured: vec![],
        };
        let json = serde_json::to_string(&payload).unwrap();
        assert!(
            !json.contains("aiGuidance"),
            "aiGuidance should be absent, got: {json}"
        );
        assert!(
            !json.contains("protocol"),
            "protocol should be absent, got: {json}"
        );
    }
}

// ── Error envelope ────────────────────────────────────────────────────────────

/// One entry of the top-level `errors[]` on an `ok:false` envelope (ADR-053).
/// Deliberate mirror of `srs_repository::ErrorReport`: schemars is not a
/// dependency of srs-repository (ADR-011).
///
/// The published schema is a discriminated union on `code` for the codes a client
/// acts on (ADR-053 §4, decision 01cfb06e option (d), srs-rust#1342); every other
/// code keeps the open `details` object. The wire is unchanged.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorReportPayload {
    /// Stable kebab-case error code (ADR-048 rule 6).
    pub code: String,
    /// Human-readable message; equals the aligned `diagnostics[i]`.
    pub message: String,
    /// Open object of variant-specific fields, when the error has any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// `details` of `lifecycle-not-defined` (srs-web#512). Mirrors
/// `RepositoryError::LifecycleNotDefined`; pinned by a round-trip test.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleNotDefinedDetails {
    /// The record whose Type declares no lifecycle.
    pub id: String,
}

/// `details` of `cannot-delete-in-use` (srs-vscode#131). Mirrors
/// `RepositoryError::CannotDeleteInUse`; pinned by a round-trip test.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CannotDeleteInUseDetails {
    pub entity_type: String,
    pub id: String,
    /// Ids of the definitions still referencing the entity.
    pub used_by: Vec<String>,
}

/// `details` of `successor-relation-type-undetermined` (srs-rust#1247). Mirrors
/// `RepositoryError::SuccessorRelationTypeUndetermined`; pinned by a round-trip test.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SuccessorRelationTypeUndeterminedDetails {
    /// Relation types the lifecycle would accept; empty when it names none.
    pub candidates: Vec<String>,
}

impl JsonSchema for ErrorReportPayload {
    fn schema_name() -> String {
        "ErrorReportPayload".to_string()
    }

    fn json_schema(gen: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
        error_report_schema(gen)
    }
}

/// Schema of [`ErrorReportPayload`]: one branch per typed code (`code` a const,
/// `details` required and typed), then a fallback branch for every other code
/// with the open `details` object. A validator accepts a typed code only through
/// its own branch, so a client switching on `code` narrows `details`.
fn error_report_schema(gen: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
    use schemars::schema::Schema;
    let typed = [
        (
            "lifecycle-not-defined",
            gen.subschema_for::<LifecycleNotDefinedDetails>(),
        ),
        (
            "cannot-delete-in-use",
            gen.subschema_for::<CannotDeleteInUseDetails>(),
        ),
        (
            "successor-relation-type-undetermined",
            gen.subschema_for::<SuccessorRelationTypeUndeterminedDetails>(),
        ),
    ];
    let message = serde_json::json!({
        "description": "Human-readable message; equals the aligned `diagnostics[i]`.",
        "type": "string"
    });
    let mut branches: Vec<serde_json::Value> = typed
        .iter()
        .map(|(code, details)| {
            serde_json::json!({
                "type": "object",
                "required": ["code", "details", "message"],
                "properties": {
                    "code": {"const": code},
                    "details": details,
                    "message": message,
                }
            })
        })
        .collect();
    let typed_codes: Vec<&str> = typed.iter().map(|(c, _)| *c).collect();
    branches.push(serde_json::json!({
        "description": "Any other code: `details` is an open object of variant-specific fields, when the error has any.",
        "type": "object",
        "required": ["code", "message"],
        "properties": {
            "code": {
                "description": "Stable kebab-case error code (ADR-048 rule 6).",
                "type": "string",
                "not": {"enum": typed_codes}
            },
            "details": {"type": "object"},
            "message": message,
        }
    }));
    serde_json::from_value::<Schema>(serde_json::json!({ "oneOf": branches }))
        .expect("error report schema is well formed")
}

/// Payload for `srs repo merge-preview` and `srs repo merge-apply` (srs-rust#1580): a mirror
/// of `merge_service::MergeReport`, guarded by `payload_mirror_fidelity`.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergePayload {
    pub repository_id: String,
    pub applied: bool,
    pub source_migrations: Vec<String>,
    pub bring: RepoMergeItems,
    pub differ: Vec<RepoMergeItemRef>,
    pub held_back: Vec<RepoMergeHeldBack>,
    pub not_chosen: Vec<RepoMergeItemRef>,
    pub unavailable: Vec<RepoMergeItemRef>,
    pub orphaned_entries: Vec<RepoMergeEntryId>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeItems {
    pub instances: Vec<RepoMergeInstance>,
    pub relations: Vec<RepoMergeRelation>,
    pub containers: Vec<RepoMergeContainer>,
    pub container_entries: Vec<RepoMergeEntry>,
    pub attachments: Vec<RepoMergeAttachment>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeInstance {
    pub instance_id: String,
    pub tier: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<serde_json::Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeRelation {
    pub relation_id: String,
    pub relation_type: String,
    pub source_instance_id: String,
    pub target_instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_repository_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_repository_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeContainer {
    pub container_id: String,
    pub title: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeEntry {
    pub container_id: String,
    pub instance_id: String,
    pub depth: u32,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeAttachment {
    pub document_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeItemRef {
    pub kind: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeHeldBack {
    pub kind: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMergeEntryId {
    pub container_id: String,
    pub instance_id: String,
}

impl From<srs_repository::merge_service::MergeItemRef> for RepoMergeItemRef {
    fn from(i: srs_repository::merge_service::MergeItemRef) -> Self {
        Self {
            kind: i.kind,
            id: i.id,
            container_id: i.container_id,
        }
    }
}

impl From<srs_repository::merge_service::MergeReport> for RepoMergePayload {
    fn from(r: srs_repository::merge_service::MergeReport) -> Self {
        fn refs(v: Vec<srs_repository::merge_service::MergeItemRef>) -> Vec<RepoMergeItemRef> {
            v.into_iter().map(Into::into).collect()
        }
        Self {
            repository_id: r.repository_id,
            applied: r.applied,
            source_migrations: r.source_migrations,
            bring: RepoMergeItems {
                instances: r
                    .bring
                    .instances
                    .into_iter()
                    .map(|i| RepoMergeInstance {
                        instance_id: i.instance_id,
                        tier: i.tier,
                        title: i.title,
                        created_by: i.created_by,
                    })
                    .collect(),
                relations: r
                    .bring
                    .relations
                    .into_iter()
                    .map(|x| RepoMergeRelation {
                        relation_id: x.relation_id,
                        relation_type: x.relation_type,
                        source_instance_id: x.source_instance_id,
                        target_instance_id: x.target_instance_id,
                        source_repository_id: x.source_repository_id,
                        target_repository_id: x.target_repository_id,
                    })
                    .collect(),
                containers: r
                    .bring
                    .containers
                    .into_iter()
                    .map(|c| RepoMergeContainer {
                        container_id: c.container_id,
                        title: c.title,
                    })
                    .collect(),
                container_entries: r
                    .bring
                    .container_entries
                    .into_iter()
                    .map(|e| RepoMergeEntry {
                        container_id: e.container_id,
                        instance_id: e.instance_id,
                        depth: e.depth,
                    })
                    .collect(),
                attachments: r
                    .bring
                    .attachments
                    .into_iter()
                    .map(|a| RepoMergeAttachment {
                        document_id: a.document_id,
                        title: a.title,
                    })
                    .collect(),
            },
            differ: refs(r.differ),
            held_back: r
                .held_back
                .into_iter()
                .map(|h| RepoMergeHeldBack {
                    kind: h.item.kind,
                    id: h.item.id,
                    container_id: h.item.container_id,
                    reason: h.reason,
                })
                .collect(),
            not_chosen: refs(r.not_chosen),
            unavailable: refs(r.unavailable),
            orphaned_entries: r
                .orphaned_entries
                .into_iter()
                .map(|e| RepoMergeEntryId {
                    container_id: e.container_id,
                    instance_id: e.instance_id,
                })
                .collect(),
        }
    }
}
