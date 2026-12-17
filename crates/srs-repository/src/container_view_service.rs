//! Structured container-view projection for editor member lists (issue #254, #256).
//!
//! `resolve_container_view` composes a Container, an optional Composition, and the
//! referenced View into a single read-only result the editor can render as an
//! interactive, selectable list: the container's root record, the ordered member
//! records (Tier-0 or Tier-2; full [`Record`] present only for Tier-2), and
//! the column/field spec resolved from the Composition. (Tier 1 / TypedRecord
//! was retired — srs#448/rfc-decision-53635966, srs-rust#888.)
//!
//! Tier-0 (Note) members carry `record: None` and a `display_label` sourced
//! from the manifest index entry's `title`. Clients that drive field-column
//! cells check `record.is_some()`; cells for non-Tier-2 rows are empty.
//!
//! This is a Layer-1 typed projection — all semantics live here so the CLI, the WASM
//! binding, and any future consumer get the same answer (see
//! `docs/architecture/capability-layering.md`). Clients add presentation only.

use crate::container_service;
use crate::diagnostic::{Diagnostic, Diagnostics};
use crate::error::RepositoryError;
use crate::record_label;
use crate::record_store;
use crate::relation_graph;
use crate::relation_service::load_relations;
use crate::repository_navigation_service;
use crate::store::RepositoryStore;
use crate::view_service::{self, GetCompositionResult, GetViewResult};
use serde::{Deserialize, Serialize};
use srs_core::types::record::Record;
use srs_core::types::view::{Composition, DocumentSection, SectionSource};
use std::collections::HashMap;

/// Input to [`resolve_container_view`]. Constructed from CLI args / binding params;
/// never crosses a serde boundary, so it derives only `Debug, Clone`.
#[derive(Debug, Clone)]
pub struct ResolveContainerViewInput {
    pub container_id: String,
    /// Optional Composition UUID override. When `None`, the Composition is matched
    /// from the container's root type binding (`compositions_for_container`).
    pub view_id: Option<String>,
}

/// One column in the member list, resolved from a `FieldView`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnSpec {
    pub field_id: String,
    /// Field `name` from the package (falls back to `field_id` if unresolved).
    pub field_name: String,
    /// `FieldView.display_label` when set, else `field_name`.
    pub display_label: String,
    /// `i32` to match `FieldView.order`.
    pub order: i32,
    pub required: bool,
    /// True when this column's `fieldId` is the effective `identityFieldId` shared by **all**
    /// Types in the Composition's `root_type_refs` — see ADR-023 (single-entry case) and
    /// ADR-027 (common-identity multi-entry extension). `false` whenever that resolution is
    /// absent, ambiguous, or any referenced Type disagrees. Never affects column order.
    pub is_identity_column: bool,
}

/// A resolved member (or root) of the container.
///
/// Tier-2 Records carry a full [`Record`] in `record`; Tier-0 (Note) members
/// carry `record: None` — their `display_label` is sourced from the manifest
/// index entry's `title`. Clients that render field-column cells check
/// `record.is_some()`; cells for non-Tier-2 rows are intentionally empty.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedMember {
    pub instance_id: String,
    /// Instance tier: 0 (Note) or 2 (Record) — Tier 1/TypedRecord is retired
    /// (srs#448/rfc-decision-53635966, srs-rust#888).
    pub tier: u8,
    /// Core-resolved label: `record_display_label` for Tier-2; manifest index `title`
    /// (falling back to `instance_id`) for Tier-0.
    pub display_label: String,
    /// `false` when this member's `lifecycleState` is in the container's authored
    /// `excludeLifecycleStates` list (ADR-020). `true` when the lifecycle state is absent
    /// or not in the exclusion list. Always `true` for Tier-0 (no lifecycle state).
    /// Clients use this to implement a "show all" toggle without re-querying.
    pub is_visible_by_default: bool,
    /// Present for Tier-2 Records; `None` for Tier-0. Serialized with
    /// `skip_serializing_if = "Option::is_none"` so the JSON field is absent (not `null`)
    /// for non-Tier-2 members.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<Record>,
    /// Descent hook (srs-rust#949): the container this member roots, when it
    /// roots one — same key as `NavigationNode.sectionContainerId`, so an agent
    /// can descend container → member → sub-container without listing every
    /// container. Absent (not `null`) when the member roots nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section_container_id: Option<String>,
}

/// The structured container view: root + ordered members + column spec.
///
/// `members` is the full deduped membership (RFC-043: in the governing section's order, or entry
/// order); when present, `root` is the container's anchor entry and also appears in `members`
/// wherever the arrangement puts it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerView {
    pub container_id: String,
    /// UUID of the resolved Composition, or `None` when none resolves (columns empty).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub composition_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<ResolvedMember>,
    pub members: Vec<ResolvedMember>,
    pub columns: Vec<ColumnSpec>,
    /// Authored default-hidden lifecycle states for this container's list, read from the
    /// **same** governing `DocumentSection` that drives `columns` (ADR-018 precedence). Empty
    /// unless that section is a `SectionSource::DiscoveryQuery` declaring `excludeLifecycleStates`.
    /// Clients forward these to `find` (`--exclude-lifecycle-state`) for the default-hidden
    /// list, dropping them for a "show all" toggle — see ADR-020. Clients MUST NOT re-derive
    /// them from the Composition source.
    pub exclude_lifecycle_states: Vec<String>,
    /// Non-fatal notes (skipped unknown-tier members, unresolved view/field references).
    pub diagnostics: Vec<String>,
    /// The same findings as structured entries (srs-rust#1491, ADR-057).
    #[serde(default)]
    pub diagnostics_structured: Vec<Diagnostic>,
}

/// Resolve a container into root + ordered members + Composition-driven column spec.
///
/// Column source follows the precedence in
/// [ADR-018](../../docs/adr/018-container-view-column-source-precedence.md), via
/// [`select_governing_section`]: the section whose `source` targets this container
/// (`ContainerSubset { container_id }` or `DiscoveryQuery { container_ids }`) and has a
/// `render_view_id` wins; otherwise the first section by `order` with a `render_view_id`;
/// otherwise the column spec is empty. The same governing section also supplies the authored
/// `exclude_lifecycle_states` ([ADR-020](../../docs/adr/020-resolve-view-authored-list-defaults.md)).
pub fn resolve_container_view(
    store: &dyn RepositoryStore,
    input: ResolveContainerViewInput,
) -> Result<ContainerView, RepositoryError> {
    let container_id = input.container_id.clone();
    let mut diagnostics = Diagnostics::new();

    // Validate the container exists and read its root binding directly. Composition
    // matching and member ordering below go through `compositions_for_container` and
    // `list_members`, which each re-load the container — an acceptable cost on
    // this Layer-1 read path in exchange for reusing the tested membership/matching logic
    // rather than duplicating it here.
    let container = container_service::get_container(store, &container_id)?;

    // ADR-044-consistent inline diagnostic (srs#446/I-145): once anchorInstanceId is a
    // declared field, treating the positional rootInstanceIds[0] read as equivalent for
    // typing-anchor resolution is the "misrepresent rather than merely select" transition
    // ADR-044 reserves as separately tracked work for this exact call chain
    // (`view_service::compositions_for_container`, invoked below via
    // `compositions_for_container`). Surface it here — the one caller with both an
    // already-loaded `container` and an existing `diagnostics` bag — rather than only via
    // a separate `repo validate` invocation the caller of this function may never make.

    // Build instance_id -> tier and instance_id -> display label lookups from one catalog
    // snapshot. The label index provides display labels for Tier-0 members (the entity
    // body's `title` field, catalog-derived — RFC-038 Change K retires the index column).
    // Tier-2 members use record_display_label instead; the label_by_id entry still exists
    // but is unused for them.
    let cat = store.catalog()?;
    let mut tier_by_id: HashMap<String, u8> = HashMap::new();
    let mut label_by_id: HashMap<String, String> = HashMap::new();
    for entry in &cat.instances {
        let id = entry.id.clone();
        let r = crate::store::catalog_instance_ref(store, entry)?;
        let label = r.title.unwrap_or_else(|| id.clone());
        tier_by_id.insert(id.clone(), entry.tier.unwrap_or(2));
        label_by_id.insert(id, label);
    }

    // Build the field_id -> field_name and (type_id, type_version) -> identityFieldId
    // indexes together, from a single Package load.
    let (field_name_index, identity_field_index) = record_label::build_label_indexes(store)?;

    // Resolve the Composition.
    let composition: Option<Composition> = match &input.view_id {
        Some(id) => match view_service::get_composition_by_id(store, id)? {
            GetCompositionResult::Found(dv) => Some(*dv),
            GetCompositionResult::NotFound => {
                diagnostics.warning(
                    "resolve-container-view/composition-not-found",
                    format!("resolve-container-view: composition {id} not found"),
                );
                None
            }
        },
        // Reuse the tested matcher rather than re-deriving the root type binding.
        None => view_service::compositions_for_container(store, &container_id)?
            .into_iter()
            .next(),
    };
    let composition_id = composition.as_ref().map(|dv| dv.id.clone());

    // Resolve columns from the chosen Composition.
    let columns = match &composition {
        Some(dv) => resolve_columns(
            store,
            dv,
            &container_id,
            &identity_field_index,
            &field_name_index,
            &mut diagnostics,
        )?,
        None => Vec::new(),
    };

    // The section that governs this container's list (ADR-018) — also the
    // source of authored ordering (RFC-015 [N+29]) below.
    let governing_section = composition
        .as_ref()
        .and_then(|dv| select_governing_section(dv, &container_id));

    // Authored default-hidden lifecycle states from the same governing section (ADR-020).
    let exclude_lifecycle_states = governing_section
        .map(section_exclude_lifecycle_states)
        .unwrap_or_default();

    // Resolve the root: the container's anchor entry (RFC-043 [R19]), if any.
    let mut root = match container.anchor_instance_id.as_ref() {
        Some(root_id) => resolve_member(
            store,
            root_id,
            &tier_by_id,
            &label_by_id,
            &identity_field_index,
            &field_name_index,
            &exclude_lifecycle_states,
            "root instance",
            &mut diagnostics,
        )?,
        None => None,
    };

    // Resolve ordered members (RFC-043 Change F: entry order only — the roots-first prefix is
    // gone). An `arranged` governing section keeps the container's entry order; otherwise the
    // authored fieldId+direction, else the [N+12] fallback, sourced from the governing section,
    // applies (#379). `type_filter: None` on that call — this projection's contract is "the
    // full membership, reordered", never narrowed (`ContainerView.members` doc comment).
    let member_ids = container_service::list_members(store, &container_id)?;
    // RFC-043 Change F: members are in entry order only — no roots-first prefix; the anchor
    // sits wherever the arrangement puts it.
    let tail_members = member_ids;

    let ordered_tail = match governing_section {
        Some(section) => {
            let package = store.load_package()?;
            let relations = load_relations(store)?;

            let mut instances = Vec::new();
            let mut unresolved_ids = Vec::new();
            for id in &tail_members {
                match record_store::get_instance_by_id(store, id)? {
                    Some(instance) => instances.push(instance),
                    // Left for `resolve_member` below to diagnose by id, so its
                    // existing "not in manifest index" / tier diagnostics are
                    // unaffected by this ordering step.
                    None => unresolved_ids.push(id.clone()),
                }
            }

            let mut ordered: Vec<String> = relation_graph::apply_section_ordering(
                instances,
                section.ordering.as_ref(),
                None,
                &package,
                &relations,
                &section.section_id,
                &mut diagnostics,
            )
            .into_iter()
            .map(|inst| inst.instance_id().to_string())
            .collect();
            ordered.extend(unresolved_ids);
            ordered
        }
        None => tail_members,
    };
    let ordered_member_ids: Vec<String> = ordered_tail;

    let mut members = Vec::new();
    for id in &ordered_member_ids {
        if let Some(m) = resolve_member(
            store,
            id,
            &tier_by_id,
            &label_by_id,
            &identity_field_index,
            &field_name_index,
            &exclude_lifecycle_states,
            "instance",
            &mut diagnostics,
        )? {
            members.push(m);
        }
    }

    // Descent hook: stamp the sub-container each member roots (srs-rust#949).
    let (section_containers, link_diagnostics) =
        repository_navigation_service::section_containers_by_root(store)?;
    diagnostics.extend(link_diagnostics);
    for m in members.iter_mut().chain(root.iter_mut()) {
        m.section_container_id = section_containers.get(&m.instance_id).cloned();
    }

    let (diagnostics, diagnostics_structured) = diagnostics.into_parts();
    Ok(ContainerView {
        container_id,
        composition_id,
        root,
        members,
        columns,
        exclude_lifecycle_states,
        diagnostics,
        diagnostics_structured,
    })
}

/// Load one instance as a [`ResolvedMember`].
///
/// - **Tier 2 (Record):** loads the full record, resolves `display_label` via
///   `record_display_label`, and sets `is_visible_by_default` from `lifecycleState`.
/// - **Tier 0 (Note):** sets `record: None`, uses the manifest index `title`
///   (falling back to `instance_id`) as `display_label`, and sets
///   `is_visible_by_default: true` (no lifecycle state on this tier).
/// - **Unknown tier:** emits a diagnostic and returns `None` (mirrors `tree_service`).
/// - **Not in manifest:** emits a diagnostic and returns `None`.
#[allow(clippy::too_many_arguments)]
fn resolve_member(
    store: &dyn RepositoryStore,
    id: &str,
    tier_by_id: &HashMap<String, u8>,
    label_by_id: &HashMap<String, String>,
    identity_field_index: &HashMap<(String, u32), String>,
    field_name_index: &HashMap<String, String>,
    exclude_lifecycle_states: &[String],
    kind: &str,
    diagnostics: &mut Diagnostics,
) -> Result<Option<ResolvedMember>, RepositoryError> {
    match tier_by_id.get(id) {
        Some(t @ 0) => {
            let display_label = label_by_id
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.to_string());
            Ok(Some(ResolvedMember {
                instance_id: id.to_string(),
                tier: *t,
                display_label,
                is_visible_by_default: true,
                record: None,
                section_container_id: None,
            }))
        }
        Some(2) => match record_store::get_record_by_id(store, id)? {
            Some(record) => {
                let display_label = record_label::record_display_label(
                    &record,
                    identity_field_index,
                    field_name_index,
                );
                let is_visible_by_default = record
                    .lifecycle_state
                    .as_deref()
                    .is_none_or(|s| !exclude_lifecycle_states.iter().any(|e| e == s));
                Ok(Some(ResolvedMember {
                    instance_id: id.to_string(),
                    tier: 2,
                    display_label,
                    is_visible_by_default,
                    record: Some(record),
                    section_container_id: None,
                }))
            }
            None => {
                diagnostics.warning(
                    "resolve-container-view/instance-unresolved",
                    format!("resolve-container-view: {kind} {id} does not resolve"),
                );
                Ok(None)
            }
        },
        Some(t) => {
            diagnostics.warning(
                "resolve-container-view/unknown-tier",
                format!("resolve-container-view: {kind} {id} has unknown tier {t} — skipped"),
            );
            Ok(None)
        }
        None => {
            diagnostics.warning(
                "resolve-container-view/not-in-manifest-index",
                format!("resolve-container-view: {kind} {id} not in manifest index — skipped"),
            );
            Ok(None)
        }
    }
}

/// Returns the common `identityFieldId` for a Composition's `root_type_refs` (ADR-027):
/// - `None` / empty: `None`
/// - 1 entry: same as ADR-023 — look up that Type in the index
/// - N > 1 entries: return the field only if ALL entries resolve to the *same* field ID;
///   `None` if any entry is absent from the index or disagrees.
fn common_identity_field<'a>(
    dv: &Composition,
    identity_field_index: &'a record_label::IdentityFieldIndex,
) -> Option<&'a String> {
    let refs = dv.root_type_refs.as_deref()?;
    if refs.is_empty() {
        return None;
    }
    let first = identity_field_index.get(&(refs[0].type_id.clone(), refs[0].type_version))?;
    let all_agree = refs[1..]
        .iter()
        .all(|r| identity_field_index.get(&(r.type_id.clone(), r.type_version)) == Some(first));
    if all_agree {
        Some(first)
    } else {
        None
    }
}

/// Resolve the column spec from a Composition, per the ADR-018 precedence.
///
/// `is_identity_column` (ADR-023, ADR-027, RFC-020) is derived via `common_identity_field` —
/// the same `(type_id, type_version) -> identityFieldId` index already built by
/// `resolve_container_view` for `record_display_label`. When all `root_type_refs` entries agree
/// on the same field ID (the single-entry case from ADR-023, or the common-identity multi-entry
/// case from ADR-027), that column is marked `true`; every other case — absent, empty, or any
/// disagreeing/absent Type — yields `is_identity_column: false`, which is a normal outcome, not
/// an error. This function never independently calls `Package::effective_identity_field_id`.
fn resolve_columns(
    store: &dyn RepositoryStore,
    dv: &Composition,
    container_id: &str,
    identity_field_index: &HashMap<(String, u32), String>,
    field_name_index: &HashMap<String, String>,
    diagnostics: &mut Diagnostics,
) -> Result<Vec<ColumnSpec>, RepositoryError> {
    let view_id = match select_column_view_id(dv, container_id) {
        Some(id) => id,
        None => return Ok(Vec::new()),
    };
    let view = match view_service::get_view_by_id(store, &view_id)? {
        GetViewResult::Found(v) => *v,
        GetViewResult::NotFound => {
            diagnostics.warning(
                "resolve-container-view/view-not-found",
                format!(
                    "resolve-container-view: view {view_id} referenced by composition {} not found",
                    dv.id
                ),
            );
            return Ok(Vec::new());
        }
    };

    let mut field_views: Vec<_> = view
        .field_views
        .iter()
        // RFC-041: a RecordPropertyView row has no Field.id and no column
        // form here — column resolution only concerns FieldView rows.
        .filter_map(|row| row.as_field())
        .filter(|fv| fv.visible != Some(false))
        .collect();
    field_views.sort_by_key(|fv| fv.order);

    let identity_field_id = common_identity_field(dv, identity_field_index);

    let mut columns = Vec::new();
    for fv in field_views {
        let field_name = match field_name_index.get(&fv.field_id) {
            Some(n) => n.clone(),
            None => {
                diagnostics.warning(
                    "resolve-container-view/field-not-in-package",
                    format!(
                        "resolve-container-view: field {} not in package index",
                        fv.field_id
                    ),
                );
                fv.field_id.clone()
            }
        };
        let display_label = fv
            .display_label
            .clone()
            .unwrap_or_else(|| field_name.clone());
        columns.push(ColumnSpec {
            field_id: fv.field_id.clone(),
            field_name,
            display_label,
            order: fv.order,
            required: fv.required.unwrap_or(false),
            is_identity_column: identity_field_id == Some(&fv.field_id),
        });
    }
    Ok(columns)
}

/// Pick the View UUID that drives the columns (ADR-018 precedence).
/// True when `source` explicitly targets `container_id` — either a `ContainerSubset` of this
/// container or a `DiscoveryQuery` whose `container_ids` includes it. The canonical decision-log
/// section is now a `DiscoveryQuery`, so the ADR-018 "targets this container" test (step 1) covers
/// both source shapes.
fn source_targets_container(source: &SectionSource, container_id: &str) -> bool {
    match source {
        SectionSource::ContainerSubset {
            container_id: cid, ..
        } => cid.as_deref() == Some(container_id),
        SectionSource::DiscoveryQuery {
            container_ids: Some(ids),
            ..
        } => ids.iter().any(|c| c == container_id),
        _ => false,
    }
}

/// Select the single `DocumentSection` that governs this container's list, per ADR-018
/// precedence: (1) a section that targets this container (any source shape) and has a
/// `render_view_id`; (2) otherwise the first section by `order` with a `render_view_id`;
/// (3) otherwise `None`. Both the column View (`render_view_id`) and the authored
/// `excludeLifecycleStates` (ADR-020) derive from this one selection. Tie-break: if both a
/// `ContainerSubset` and a `DiscoveryQuery` target the container, the lower-`order` one wins (the
/// sort below is stable; sections are visited in `order` ascending).
fn select_governing_section<'a>(
    dv: &'a Composition,
    container_id: &str,
) -> Option<&'a DocumentSection> {
    let mut sections: Vec<&DocumentSection> = dv.sections.iter().collect();
    sections.sort_by_key(|s| s.order);

    // 1. Section explicitly targeting this container, with a render_view_id.
    if let Some(s) = sections
        .iter()
        .find(|s| s.render_view_id.is_some() && source_targets_container(&s.source, container_id))
    {
        return Some(s);
    }
    // 2. First section by order with a render_view_id.
    sections.into_iter().find(|s| s.render_view_id.is_some())
}

/// Authored default-hidden lifecycle states declared on the governing section's source
/// (ADR-020). Empty for any non-`DiscoveryQuery` source or an absent list.
fn section_exclude_lifecycle_states(section: &DocumentSection) -> Vec<String> {
    match &section.source {
        SectionSource::DiscoveryQuery { query, .. } => query.exclude_lifecycle_states.clone(),
        _ => Vec::new(),
    }
}

fn select_column_view_id(dv: &Composition, container_id: &str) -> Option<String> {
    select_governing_section(dv, container_id).and_then(|s| s.render_view_id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container_service;
    use crate::manifest::Manifest;
    use crate::package::Package;
    use crate::store::memory::MemoryStore;
    use srs_core::types::container::Container;
    use srs_core::types::field::{AiGuidance, Field, FieldType};
    use srs_core::types::record::{FieldValues, Record};
    use srs_core::types::record_type::{FieldAssignment, RecordType};
    use srs_core::types::view::{
        Composition, DocumentSection, ExactTypeRef, FieldView, RecordProperty, RecordPropertyView,
        SectionOrdering, SectionSource, SortDirection, View, ViewRow,
    };
    use std::path::PathBuf;

    const TYPE_ID: &str = "00000000-0000-4000-8000-00000000aaaa";
    const TYPE_ID_2: &str = "00000000-0000-4000-8000-00000000bbbb";
    const VIEW_ID: &str = "view-decision-1";
    const DV_ID: &str = "dv-decision-1";
    const ALT_DV_ID: &str = "dv-alt-1";
    const CONTAINER_ID: &str = "550e8400-e29b-41d4-a716-446655440000";

    fn field(id: &str, name: &str) -> Field {
        Field {
            schema: None,
            id: id.to_string(),
            namespace: "com.test".to_string(),
            name: name.to_string(),
            version: 1,
            description: String::new(),
            instructions: None,
            ai_guidance: Some(AiGuidance {
                purpose: "Test guidance".to_string(),
                ..Default::default()
            }),
            field_type: FieldType::string(),
            editor_hint: None,
            tags: None,
            lineage: None,
            provenance: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    fn field_view(
        field_id: &str,
        order: i32,
        visible: Option<bool>,
        label: Option<&str>,
    ) -> ViewRow {
        ViewRow::Field(FieldView {
            display_hint: None,
            editor_hint_override: None,
            label_mode: None,
            composite_renderer: None,
            field_id: field_id.to_string(),
            order,
            required: None,
            visible,
            display_label: label.map(|s| s.to_string()),
        })
    }

    fn record_property_view(property: RecordProperty, order: i32) -> ViewRow {
        ViewRow::RecordProperty(RecordPropertyView {
            property,
            order,
            display_label: None,
            visible: None,
        })
    }

    fn view_with_fields(field_views: Vec<ViewRow>) -> View {
        View {
            schema: None,
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            id: VIEW_ID.to_string(),
            namespace: "com.test".to_string(),
            name: "decision-view".to_string(),
            version: 1,
            description: "decision view".to_string(),
            field_views,
            compatible_types: None,
            export_config: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    fn section(
        section_id: &str,
        order: i32,
        source: SectionSource,
        render_view_id: Option<&str>,
    ) -> DocumentSection {
        DocumentSection {
            composite_renderers: None,
            section_id: section_id.to_string(),
            title: None,
            description: None,
            order,
            source,
            render_view_id: render_view_id.map(|s| s.to_string()),
            type_dispatch: None,
            title_field_id: None,
            ordering: None,
            required: None,
            empty_behavior: None,
            relations_presentation: None,
        }
    }

    fn composition(id: &str, sections: Vec<DocumentSection>) -> Composition {
        Composition {
            schema: None,
            ai_guidance: None,
            lineage: None,
            provenance: None,
            updated_at: None,
            composite_renderers: None,
            id: id.to_string(),
            namespace: "com.test".to_string(),
            name: format!("dv-{id}"),
            version: 1,
            description: "test dv".to_string(),
            container_type: None,
            root_type_refs: Some(vec![srs_core::types::view::ExactTypeRef {
                type_id: TYPE_ID.to_string(),
                type_version: 1,
            }]),
            sections,
            navigation_links: None,
            export_config: None,
            depth_offset: None,
            theme_ref: None,
            theme_variants: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    fn record(instance_id: &str, title_field_name: &str, title: &str) -> Record {
        Record {
            created_by: None,
            field_meta: None,
            instance_id: instance_id.to_string(),
            type_id: TYPE_ID.to_string(),
            type_version: 1,
            type_namespace: "com.test".to_string(),
            type_name: "decision".to_string(),
            field_values: {
                let mut fv = FieldValues::new();
                fv.insert(title_field_name, serde_json::json!(title));
                fv
            },
            lifecycle_state: None,
            tags: None,
            created_at: None,
            updated_at: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    /// Build a store with the given fields, views, document views, and instances
    /// (id, tier, json). Instances are placed at `records/<id>.json`.
    fn build_store(
        fields: Vec<Field>,
        views: Vec<View>,
        compositions: Vec<Composition>,
        instances: Vec<(&str, u8, serde_json::Value)>,
    ) -> MemoryStore {
        build_store_with_types(fields, vec![], views, compositions, instances)
    }

    /// Like [`build_store`], but also installs the given `record_types` in the package —
    /// needed for `identityFieldId`/`isIdentityColumn` tests, which must resolve a Type by
    /// `(type_id, type_version)`.
    fn build_store_with_types(
        fields: Vec<Field>,
        record_types: Vec<RecordType>,
        views: Vec<View>,
        compositions: Vec<Composition>,
        instances: Vec<(&str, u8, serde_json::Value)>,
    ) -> MemoryStore {
        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: PathBuf::from("/memory"),
        };
        let package = Package {
            id: "31e62964-d37a-589f-aeee-af3a66522368".to_string(),
            namespace: "com.test".to_string(),
            name: "test".to_string(),
            version: "1.0.0".to_string(),
            fields,
            record_types,
            relation_type_definitions: vec![],
            views,
            compositions,
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        };
        let mut store = MemoryStore::new(manifest, package);
        for (id, _, json) in instances {
            store = store.with_data(&format!("records/{id}.json"), json);
        }
        store
    }

    fn make_container(roots: Vec<&str>, members: Vec<&str>) -> Container {
        Container {
            container_id: CONTAINER_ID.to_string(),
            title: "Decisions".to_string(),
            namespace: None,
            name: None,
            description: None,
            container_type: None,
            identity_instance_id: None,
            // RFC-043: a former root is the anchor entry; roots and members are one ordered
            // list (roots first, as the old projection listed them).
            anchor_instance_id: roots.first().map(|s| s.to_string()),
            member_instance_ids: {
                let all: Vec<&str> = roots.iter().chain(members.iter()).copied().collect();
                (!all.is_empty()).then(|| srs_core::types::container::entries(all))
            },
            child_container_ids: None,
            tags: None,
            created_at: None,
            updated_at: None,
            meta: None,
            extra: std::collections::BTreeMap::new(),
        }
    }

    /// Standard fixture: two fields (title, status), a view exposing both (status hidden
    /// in some tests), a document view targeting the container, and two Tier-2 records.
    fn standard_store(field_views: Vec<ViewRow>, sections: Vec<DocumentSection>) -> MemoryStore {
        let fields = vec![field("f-title", "title"), field("f-status", "status")];
        let view = view_with_fields(field_views);
        let dv = composition(DV_ID, sections);
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let member = record("c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7", "title", "Member Decision");
        build_store(
            fields,
            vec![view],
            vec![dv],
            vec![
                ("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap()),
                ("c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7", 2, serde_json::to_value(&member).unwrap()),
            ],
        )
    }

    fn input(view_id: Option<&str>) -> ResolveContainerViewInput {
        ResolveContainerViewInput {
            container_id: CONTAINER_ID.to_string(),
            view_id: view_id.map(|s| s.to_string()),
        }
    }

    #[test]
    fn resolve_container_view_returns_columns_from_matching_section() {
        let fvs = vec![
            field_view("f-status", 1, None, Some("Status")),
            field_view("f-title", 0, None, None),
            field_view("f-hidden", 2, Some(false), None),
        ];
        let sections = vec![section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        )];
        let store = standard_store(fvs, sections);
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7"]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        // visible:false excluded, ordered by `order` ascending.
        assert_eq!(result.columns.len(), 2);
        assert_eq!(result.columns[0].field_id, "f-title");
        assert_eq!(result.columns[0].field_name, "title");
        // display_label falls back to field name when no override.
        assert_eq!(result.columns[0].display_label, "title");
        assert_eq!(result.columns[1].field_id, "f-status");
        // display_label override applied.
        assert_eq!(result.columns[1].display_label, "Status");
        assert_eq!(result.composition_id.as_deref(), Some(DV_ID));
    }

    /// RFC-041: a RecordPropertyView row has no field-column form here — it
    /// must not become a column, and its presence must not perturb FieldView
    /// column ordering or resolution.
    #[test]
    fn resolve_container_view_excludes_record_property_rows_from_columns() {
        let rows = vec![
            record_property_view(RecordProperty::LifecycleState, 0),
            field_view("f-status", 2, None, Some("Status")),
            field_view("f-title", 1, None, None),
        ];
        let sections = vec![section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        )];
        let store = standard_store(rows, sections);
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        assert_eq!(
            result
                .columns
                .iter()
                .map(|column| column.field_id.as_str())
                .collect::<Vec<_>>(),
            vec!["f-title", "f-status"]
        );
        assert!(result
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.contains("lifecycleState")));
    }

    #[test]
    fn resolve_container_view_falls_back_to_first_section_with_view() {
        // No ContainerSubset matching this container; first section (by order) with a
        // render_view_id should drive columns.
        let fvs = vec![field_view("f-title", 0, None, None)];
        let sections = vec![
            section(
                "s-late",
                5,
                SectionSource::ContainerSubset {
                    container_id: Some("c1".to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            ),
            section(
                "s-early-noview",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some("c1".to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                None,
            ),
        ];
        let store = standard_store(fvs, sections);
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7"]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        assert_eq!(result.columns.len(), 1);
        assert_eq!(result.columns[0].field_id, "f-title");
    }

    #[test]
    fn resolve_container_view_view_id_override() {
        // Two document views; the override selects the alternate, whose section has no
        // render_view_id, so columns are empty but composition_id is the override.
        let fields = vec![field("f-title", "title")];
        let view = view_with_fields(vec![field_view("f-title", 0, None, None)]);
        let primary = composition(
            DV_ID,
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        let alt = composition(
            ALT_DV_ID,
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some("c1".to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                None,
            )],
        );
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root");
        let store = build_store(
            fields,
            vec![view],
            vec![primary, alt],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(Some(ALT_DV_ID))).unwrap();
        assert_eq!(result.composition_id.as_deref(), Some(ALT_DV_ID));
        assert!(result.columns.is_empty());
    }

    #[test]
    fn resolve_container_view_unknown_view_id_empty_columns_with_diagnostic() {
        let store = standard_store(
            vec![field_view("f-title", 0, None, None)],
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(Some("no-such-dv"))).unwrap();
        assert!(result.composition_id.is_none());
        assert!(result.columns.is_empty());
        assert!(result
            .diagnostics
            .iter()
            .any(|d| d.contains("composition no-such-dv not found")));
        crate::diagnostic::assert_parallel(&result.diagnostics, &result.diagnostics_structured);
        assert_eq!(
            result.diagnostics_structured[0].code,
            "resolve-container-view/composition-not-found"
        );
        // Members/root still returned.
        assert!(result.root.is_some());
    }

    #[test]
    fn resolve_container_view_no_composition_returns_members_only() {
        // Build a store with NO document views; columns empty, members present.
        let fields = vec![field("f-title", "title")];
        let view = view_with_fields(vec![field_view("f-title", 0, None, None)]);
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root");
        let member = record("c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7", "title", "Member");
        let store = build_store(
            fields,
            vec![view],
            vec![],
            vec![
                ("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap()),
                ("c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7", 2, serde_json::to_value(&member).unwrap()),
            ],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7"]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        assert!(result.composition_id.is_none());
        assert!(result.columns.is_empty());
        assert_eq!(result.members.len(), 2);
        assert!(result.root.is_some());
    }

    #[test]
    fn resolve_container_view_declared_anchor_no_fallback_diagnostic() {
        let fields = vec![field("f-title", "title")];
        let view = view_with_fields(vec![field_view("f-title", 0, None, None)]);
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root");
        let store = build_store(
            fields,
            vec![view],
            vec![],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        let mut container = make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]);
        container.anchor_instance_id = Some("32aa0afd-b033-56bd-998f-95af06b3ba4a".to_string());
        container_service::create_container(&store, container).unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        assert!(
            !result.diagnostics.iter().any(|d| d.contains("I-145")),
            "declared anchorInstanceId should not trigger the transitional-fallback diagnostic, got: {:?}",
            result.diagnostics
        );
    }

    // resolve_container_view_unknown_tier_member_skipped retired by RFC-038
    // Phase 3 (srs-rust#783): its scenario — a stored member whose tier is
    // outside 0/1/2 — cannot exist under the catalog model. Tier comes from
    // body shape classification (note/typed-record/record), and an object
    // matching none of those shapes is a fatal shape-no-match at
    // catalog build, so resolve_container_view can never see an
    // "unknown-tier" member to skip.

    /// Like [`build_store`], but each instance tuple includes an optional manifest index title.
    /// Use this when testing `display_label` for Tier-0 members where the title must be
    /// non-null; `build_store` always sets `title: None`.
    fn build_store_titled(
        fields: Vec<Field>,
        views: Vec<View>,
        compositions: Vec<Composition>,
        instances: Vec<(&str, u8, Option<&str>, serde_json::Value)>,
    ) -> MemoryStore {
        let manifest = Manifest {
            root_container_id: None,
            upstream_package: None,
            extra: std::collections::BTreeMap::new(),
            source_documents_path: None,
            root: PathBuf::from("/memory"),
        };
        let package = Package {
            id: "31e62964-d37a-589f-aeee-af3a66522368".to_string(),
            namespace: "com.test".to_string(),
            name: "test".to_string(),
            version: "1.0.0".to_string(),
            fields,
            record_types: vec![],
            relation_type_definitions: vec![],
            views,
            compositions,
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies: vec![],
            lifecycles: vec![],
        };
        let mut store = MemoryStore::new(manifest, package);
        for (id, _, _, json) in &instances {
            store = store.with_data(&format!("records/{id}.json"), json.clone());
        }
        store
    }

    #[test]
    fn resolve_container_view_includes_tier0_note_member() {
        // A Tier-0 member with a manifest index title must appear in members with
        // record: None and display_label sourced from the index title.
        let fields = vec![field("f-title", "title")];
        let view = view_with_fields(vec![field_view("f-title", 0, None, None)]);
        let dv = composition(
            DV_ID,
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        // RFC-038: shape classification is body-driven — a stray "tier" property
        // breaks note.json (additionalProperties: false), and the display title
        // must live in the body (the manifest index is no longer read).
        let note_json =
            serde_json::json!({ "instanceId": "8ab877bf-4676-5ae0-8e91-27868ebbaa20", "title": "My Note", "sections": [] });
        let store = build_store_titled(
            fields,
            vec![view],
            vec![dv],
            vec![
                ("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, None, serde_json::to_value(&root).unwrap()),
                ("8ab877bf-4676-5ae0-8e91-27868ebbaa20", 0, Some("My Note"), note_json),
            ],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["8ab877bf-4676-5ae0-8e91-27868ebbaa20"]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        assert_eq!(
            result.members.len(),
            2,
            "root + Tier-0 note must both appear"
        );
        let note = result
            .members
            .iter()
            .find(|m| m.instance_id == "8ab877bf-4676-5ae0-8e91-27868ebbaa20")
            .expect("Tier-0 note member must appear");
        assert_eq!(note.tier, 0);
        assert!(
            note.record.is_none(),
            "Tier-0 member must have record: None"
        );
        assert_eq!(note.display_label, "My Note");
        assert!(note.is_visible_by_default);
        // RFC-043 [R4]: the I-145 positional fallback (and its note) is gone.
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    }

    // resolve_container_view_includes_tier1_typed_record_member retired by
    // srs-rust#888 (Tier 1 / TypedRecord retirement, srs#448/rfc-decision-53635966):
    // its fixture — a `tier: 1` instance with a body-shape `typed-record.json`
    // requires — no longer classifies at catalog build (fatal [R8]
    // `SHAPE_NO_MATCH`, see `tier1_typed_record_shape_no_longer_classifies` in
    // `crates/srs-repository/tests/catalog.rs`), so `resolve_container_view`
    // can never see a Tier-1 member to resolve.

    #[test]
    fn resolve_container_view_tier0_label_falls_back_to_instance_id() {
        // When a Tier-0 member has no manifest index title, display_label falls back to
        // instance_id.
        let fields = vec![field("f-title", "title")];
        let view = view_with_fields(vec![field_view("f-title", 0, None, None)]);
        let dv = composition(
            DV_ID,
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let note_json = serde_json::json!({ "instanceId": "8ab877bf-4676-5ae0-8e91-27868ebbaa20", "sections": [] });
        let store = build_store_titled(
            fields,
            vec![view],
            vec![dv],
            vec![
                ("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, None, serde_json::to_value(&root).unwrap()),
                ("8ab877bf-4676-5ae0-8e91-27868ebbaa20", 0, None, note_json), // no title in body → fall back to instance_id
            ],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["8ab877bf-4676-5ae0-8e91-27868ebbaa20"]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        let note = result
            .members
            .iter()
            .find(|m| m.instance_id == "8ab877bf-4676-5ae0-8e91-27868ebbaa20")
            .expect("Tier-0 note member must appear");
        assert_eq!(note.tier, 0);
        assert_eq!(
            note.display_label, "8ab877bf-4676-5ae0-8e91-27868ebbaa20",
            "display_label falls back to instance_id"
        );
        assert!(note.record.is_none());
    }

    #[test]
    fn resolve_container_view_tier0_root_projects_correctly() {
        // A container whose root is a Tier-0 Note — root is resolved via the same
        // `resolve_member` path as members, so this guards against future special-casing.
        let fields = vec![field("f-title", "title")];
        let view = view_with_fields(vec![field_view("f-title", 0, None, None)]);
        let dv = composition(
            DV_ID,
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        let note_json =
            serde_json::json!({ "instanceId": "82852709-079d-53e2-97ba-47e73277fef2", "title": "Root Note", "sections": [] });
        let store = build_store_titled(
            fields,
            vec![view],
            vec![dv],
            vec![("82852709-079d-53e2-97ba-47e73277fef2", 0, Some("Root Note"), note_json)],
        );
        container_service::create_container(&store, make_container(vec!["82852709-079d-53e2-97ba-47e73277fef2"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        let root = result.root.as_ref().expect("root must be present");
        assert_eq!(root.tier, 0);
        assert!(root.record.is_none(), "Tier-0 root must have record: None");
        assert_eq!(root.display_label, "Root Note");
        assert!(root.is_visible_by_default);
        // RFC-043 [R4]: the I-145 positional fallback (and its note) is gone.
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    }

    #[test]
    fn resolve_container_view_root_and_member_labels() {
        let store = standard_store(
            vec![field_view("f-title", 0, None, None)],
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7"]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        assert_eq!(result.root.as_ref().unwrap().display_label, "Root Decision");
        // RFC-043 Change F: no roots-first prefix — members follow the section's rule order.
        let labels: Vec<&str> = result
            .members
            .iter()
            .map(|m| m.display_label.as_str())
            .collect();
        assert!(labels.contains(&"Root Decision") && labels.contains(&"Member Decision"));
        assert_eq!(result.members.len(), 2);
        assert_eq!(result.members[0].tier, 2);
    }

    /// Three-record variant of `standard_store`, for ordering tests that need
    /// more than one non-root member to distinguish "reordered" from
    /// "coincidentally already in order".
    fn store_with_three_records(sections: Vec<DocumentSection>) -> MemoryStore {
        let fields = vec![field("f-title", "title")];
        let view = view_with_fields(vec![field_view("f-title", 0, None, None)]);
        let dv = composition(DV_ID, sections);
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let mem_a = record("48587bcd-f77b-599e-a6ab-f205a64aef71", "title", "A-member");
        let mem_b = record("d6494243-a1d9-507b-91c2-11e726c88676", "title", "B-member");
        build_store(
            fields,
            vec![view],
            vec![dv],
            vec![
                ("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap()),
                ("48587bcd-f77b-599e-a6ab-f205a64aef71", 2, serde_json::to_value(&mem_a).unwrap()),
                ("d6494243-a1d9-507b-91c2-11e726c88676", 2, serde_json::to_value(&mem_b).unwrap()),
            ],
        )
    }

    /// RFC-043: an `arranged` governing section lists members in the container's own entry
    /// order (the arrangement), never re-sorted.
    #[test]
    fn resolve_container_view_arranged_section_keeps_entry_order() {
        let mut s = section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        );
        s.ordering = Some(SectionOrdering {
            field_id: None,
            direction: None,
            source: Some(srs_core::types::view::OrderingSource::Arranged),
        });
        let store = store_with_three_records(vec![s]);
        // The arrangement lists mem-b before mem-a.
        container_service::create_container(
            &store,
            make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["d6494243-a1d9-507b-91c2-11e726c88676", "48587bcd-f77b-599e-a6ab-f205a64aef71"]),
        )
        .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        let labels: Vec<&str> = result
            .members
            .iter()
            .map(|m| m.display_label.as_str())
            .collect();
        assert_eq!(labels, vec!["Root Decision", "B-member", "A-member"]);
    }

    /// #379's literal case: an authored `ordering.fieldId`+`direction` on the
    /// governing section must now be applied to the member list, not ignored.
    #[test]
    fn resolve_container_view_applies_field_id_ordering_to_non_root_members() {
        let mut s = section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        );
        s.ordering = Some(SectionOrdering {
            field_id: Some("f-title".to_string()),
            direction: Some(SortDirection::Desc),
            source: None,
        });
        let store = store_with_three_records(vec![s]);
        // Declared/authored order is mem-a then mem-b; desc-by-title reverses it.
        container_service::create_container(
            &store,
            make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["48587bcd-f77b-599e-a6ab-f205a64aef71", "d6494243-a1d9-507b-91c2-11e726c88676"]),
        )
        .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        let labels: Vec<&str> = result
            .members
            .iter()
            .map(|m| m.display_label.as_str())
            .collect();
        assert_eq!(labels, vec!["Root Decision", "B-member", "A-member"]);
    }

    /// RFC-043 Change F: the roots-first prefix is gone — the anchor entry sits wherever the
    /// arrangement puts it, and `root` still resolves to the anchor.
    #[test]
    fn resolve_container_view_anchor_sits_where_the_arrangement_puts_it() {
        let mut s = section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        );
        s.ordering = Some(SectionOrdering {
            field_id: None,
            direction: None,
            source: Some(srs_core::types::view::OrderingSource::Arranged),
        });
        let store = store_with_three_records(vec![s]);
        let mut c = make_container(vec![], vec!["d6494243-a1d9-507b-91c2-11e726c88676", "32aa0afd-b033-56bd-998f-95af06b3ba4a", "48587bcd-f77b-599e-a6ab-f205a64aef71"]);
        c.anchor_instance_id = Some("32aa0afd-b033-56bd-998f-95af06b3ba4a".to_string());
        container_service::create_container(&store, c).unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        assert_eq!(result.members[1].display_label, "Root Decision");
        assert_eq!(result.root.as_ref().unwrap().display_label, "Root Decision");
    }

    #[test]
    fn resolve_container_view_container_not_found_errors() {
        let store = standard_store(
            vec![field_view("f-title", 0, None, None)],
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some("c1".to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        // No container created.
        let err = resolve_container_view(&store, input(None)).unwrap_err();
        assert!(
            matches!(err, RepositoryError::ContainerNotFound { .. }),
            "expected ContainerNotFound, got {err:?}"
        );
    }

    #[test]
    fn resolve_container_view_roundtrip_stores() {
        // Cross-store roundtrip (memory -> file) per CLAUDE.md storage rules, covering
        // a mixed-tier container: two Tier-2 records + one Tier-0 note member.
        // The snapshot importer requires identifiers >= 8 chars, so this test uses
        // its own snapshot-compliant fixture rather than the short-id `standard_store`.
        const F_TITLE: &str = "f5e41269-b5be-5d08-a93f-c80557045fa2";
        const F_STATUS: &str = "585258b2-741f-5a60-a972-0d5a20564a35";
        const VIEW: &str = "07d3a05c-45f3-58ff-9aff-deaf00f03711";
        const DV: &str = "be5b4321-e32d-54fa-84a7-e9fbe00ee6b3";
        const ROOT: &str = "00000000-0000-4000-8000-0000000a0001";
        const MEM: &str = "00000000-0000-4000-8000-0000000a0002";
        const NOTE: &str = "00000000-0000-4000-8000-0000000a0003";

        let fields = vec![field(F_TITLE, "title"), field(F_STATUS, "status")];
        let view = View {
            id: VIEW.to_string(),
            ..view_with_fields(vec![
                field_view(F_TITLE, 0, None, None),
                field_view(F_STATUS, 1, None, Some("Status")),
            ])
        };
        let dv = Composition {
            id: DV.to_string(),
            sections: vec![section(
                "section-0001",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW),
            )],
            ..composition(DV, vec![])
        };
        let root = record(ROOT, "title", "Root Decision");
        let member = record(MEM, "title", "Member Decision");
        let note_json =
            serde_json::json!({ "instanceId": NOTE, "title": "Roundtrip Note", "sections": [] });
        let store = build_store_titled(
            fields,
            vec![view],
            vec![dv],
            vec![
                (ROOT, 2, None, serde_json::to_value(&root).unwrap()),
                (MEM, 2, None, serde_json::to_value(&member).unwrap()),
                (NOTE, 0, Some("Roundtrip Note"), note_json),
            ],
        );
        container_service::create_container(&store, make_container(vec![ROOT], vec![MEM, NOTE]))
            .unwrap();

        let from_memory = resolve_container_view(&store, input(None)).unwrap();

        // Verify the Tier-0 member is present with record: None.
        let note_mem = from_memory
            .members
            .iter()
            .find(|m| m.instance_id == NOTE)
            .expect("Tier-0 note must appear in memory result");
        assert_eq!(note_mem.tier, 0);
        assert!(
            note_mem.record.is_none(),
            "Tier-0 member must have record: None"
        );
        assert_eq!(note_mem.display_label, "Roundtrip Note");

        // Copy the whole repository memory -> file (FileStore) and re-run the service.
        let temp = tempfile::TempDir::new().unwrap();
        let file_store = crate::store::FileStore::new(temp.path());
        crate::repository_portability::copy_repository(&store, &file_store).unwrap();
        let from_file = resolve_container_view(&file_store, input(None)).unwrap();

        assert_eq!(from_memory.columns.len(), 2, "fixture sanity: two columns");
        assert_eq!(
            serde_json::to_value(&from_memory).unwrap(),
            serde_json::to_value(&from_file).unwrap(),
            "ContainerView must be identical across stores (memory -> file)"
        );
    }

    /// A `discovery-query` source targeting this container (the canonical decision-log
    /// shape) is recognised by `select_governing_section`, drives columns, and surfaces
    /// its authored `excludeLifecycleStates` on the payload (ADR-020).
    fn type_query_source(exclude: Option<Vec<&str>>) -> SectionSource {
        SectionSource::DiscoveryQuery {
            query: srs_core::types::discovery::DiscoveryQuery {
                type_namespace: Some("com.test".to_string()),
                type_name: Some("decision".to_string()),
                exclude_lifecycle_states: exclude
                    .map(|v| v.into_iter().map(|s| s.to_string()).collect())
                    .unwrap_or_default(),
                ..Default::default()
            },
            container_ids: Some(vec![CONTAINER_ID.to_string()]),
            container_scope: None,
        }
    }

    #[test]
    fn resolve_view_surfaces_type_query_exclude_lifecycle_states() {
        let fvs = vec![field_view("f-title", 0, None, None)];
        let sections = vec![section(
            "s1",
            0,
            type_query_source(Some(vec!["superseded", "closed"])),
            Some(VIEW_ID),
        )];
        let store = standard_store(fvs, sections);
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7"]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        assert_eq!(
            result.exclude_lifecycle_states,
            vec!["superseded".to_string(), "closed".to_string()]
        );
        // Columns still resolve from the same governing (type-query) section.
        assert_eq!(result.columns.len(), 1);
        assert_eq!(result.columns[0].field_id, "f-title");
        assert_eq!(result.composition_id.as_deref(), Some(DV_ID));
    }

    #[test]
    fn resolve_view_exclude_lifecycle_states_empty_for_container_subset() {
        let fvs = vec![field_view("f-title", 0, None, None)];
        let sections = vec![section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        )];
        let store = standard_store(fvs, sections);
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7"]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();
        assert!(result.exclude_lifecycle_states.is_empty());
    }

    #[test]
    fn resolve_view_columns_unchanged_after_exclude_states_addition() {
        // The governing-section refactor must not change column selection: a type-query
        // section and a container-subset section over the same View resolve identical columns
        // and composition_id (only exclude_lifecycle_states differs).
        let fvs = || {
            vec![
                field_view("f-title", 0, None, None),
                field_view("f-status", 1, None, Some("Status")),
            ]
        };
        let cs_store = standard_store(
            fvs(),
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        container_service::create_container(
            &cs_store,
            make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7"]),
        )
        .unwrap();
        let tq_store = standard_store(
            fvs(),
            vec![section(
                "s1",
                0,
                type_query_source(Some(vec!["closed"])),
                Some(VIEW_ID),
            )],
        );
        container_service::create_container(
            &tq_store,
            make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec!["c6e9993a-b3fa-55de-bc8c-99f2c0d1cfc7"]),
        )
        .unwrap();

        let cs = resolve_container_view(&cs_store, input(None)).unwrap();
        let tq = resolve_container_view(&tq_store, input(None)).unwrap();

        assert_eq!(
            serde_json::to_value(&cs.columns).unwrap(),
            serde_json::to_value(&tq.columns).unwrap(),
            "column resolution must be source-shape-agnostic"
        );
        assert_eq!(cs.composition_id, tq.composition_id);
        assert!(cs.exclude_lifecycle_states.is_empty());
        assert_eq!(tq.exclude_lifecycle_states, vec!["closed".to_string()]);
    }

    #[test]
    fn resolve_view_roundtrip_type_query_exclude_states() {
        // Cross-store roundtrip (memory -> file) over the path that actually populates
        // exclude_lifecycle_states (a type-query governing section). Snapshot importer needs
        // ids >= 8 chars, so this uses its own long-id fixture.
        const F_TITLE: &str = "f5e41269-b5be-5d08-a93f-c80557045fa2";
        const VIEW: &str = "07d3a05c-45f3-58ff-9aff-deaf00f03711";
        const DV: &str = "be5b4321-e32d-54fa-84a7-e9fbe00ee6b3";
        const ROOT: &str = "00000000-0000-4000-8000-0000000a0001";
        const MEM: &str = "00000000-0000-4000-8000-0000000a0002";

        let fields = vec![field(F_TITLE, "title")];
        let view = View {
            id: VIEW.to_string(),
            ..view_with_fields(vec![field_view(F_TITLE, 0, None, None)])
        };
        let dv = Composition {
            id: DV.to_string(),
            sections: vec![section(
                "section-0001",
                0,
                type_query_source(Some(vec!["superseded", "closed"])),
                Some(VIEW),
            )],
            ..composition(DV, vec![])
        };
        let root = record(ROOT, "title", "Root Decision");
        let member = record(MEM, "title", "Member Decision");
        let store = build_store(
            fields,
            vec![view],
            vec![dv],
            vec![
                (ROOT, 2, serde_json::to_value(&root).unwrap()),
                (MEM, 2, serde_json::to_value(&member).unwrap()),
            ],
        );
        container_service::create_container(&store, make_container(vec![ROOT], vec![MEM])).unwrap();

        let from_memory = resolve_container_view(&store, input(None)).unwrap();
        assert_eq!(
            from_memory.exclude_lifecycle_states,
            vec!["superseded".to_string(), "closed".to_string()]
        );

        let temp = tempfile::TempDir::new().unwrap();
        let file_store = crate::store::FileStore::new(temp.path());
        crate::repository_portability::copy_repository(&store, &file_store).unwrap();
        let from_file = resolve_container_view(&file_store, input(None)).unwrap();

        assert_eq!(
            serde_json::to_value(&from_memory).unwrap(),
            serde_json::to_value(&from_file).unwrap(),
            "ContainerView (incl. exclude_lifecycle_states) must survive memory -> file"
        );
    }

    #[test]
    fn resolve_view_is_visible_by_default_computed() {
        // Three members: no lifecycle state (→ true), "active" (→ true), "superseded" (→ false)
        // when the section declares excludeLifecycleStates: ["superseded", "abandoned"].
        const F_TITLE: &str = "f-title";

        let no_state = record("26ca0782-8382-5d72-ad1c-506cd2284c92", "title", "No State");

        let mut active = record("63c3db49-589b-5ed6-b9ea-41805a718acf", "title", "Active Record");
        active.lifecycle_state = Some("active".to_string());

        let mut superseded_rec = record("f71493e9-5d54-5757-8b01-019776cf845a", "title", "Superseded Record");
        superseded_rec.lifecycle_state = Some("superseded".to_string());

        let dv = composition(
            DV_ID,
            vec![section(
                "s1",
                0,
                type_query_source(Some(vec!["superseded", "abandoned"])),
                Some(VIEW_ID),
            )],
        );
        let store = build_store(
            vec![field(F_TITLE, "title")],
            vec![view_with_fields(vec![field_view(F_TITLE, 0, None, None)])],
            vec![dv],
            vec![
                ("26ca0782-8382-5d72-ad1c-506cd2284c92", 2, serde_json::to_value(&no_state).unwrap()),
                ("63c3db49-589b-5ed6-b9ea-41805a718acf", 2, serde_json::to_value(&active).unwrap()),
                (
                    "f71493e9-5d54-5757-8b01-019776cf845a",
                    2,
                    serde_json::to_value(&superseded_rec).unwrap(),
                ),
            ],
        );
        container_service::create_container(
            &store,
            make_container(vec!["26ca0782-8382-5d72-ad1c-506cd2284c92"], vec!["63c3db49-589b-5ed6-b9ea-41805a718acf", "f71493e9-5d54-5757-8b01-019776cf845a"]),
        )
        .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        // Root (no lifecycle state) is visible.
        assert!(
            result.root.as_ref().unwrap().is_visible_by_default,
            "None lifecycle state → visible by default"
        );
        // members order: roots-first (no-state), then active-1, superseded1.
        assert!(
            result.members[0].is_visible_by_default,
            "None lifecycle state → visible by default"
        );
        assert!(
            result.members[1].is_visible_by_default,
            "'active' not in exclusion list → visible by default"
        );
        assert!(
            !result.members[2].is_visible_by_default,
            "'superseded' in exclusion list → not visible by default"
        );
    }

    /// Cross-store roundtrip: `is_visible_by_default: false` must survive memory → file.
    #[test]
    fn resolve_view_roundtrip_is_visible_by_default_false() {
        const F_TITLE: &str = "f5e41269-b5be-5d08-a93f-c80557045fa2";
        const VIEW: &str = "07d3a05c-45f3-58ff-9aff-deaf00f03711";
        const DV: &str = "be5b4321-e32d-54fa-84a7-e9fbe00ee6b3";
        const ROOT: &str = "00000000-0000-4000-8000-0000000a0001";
        const SUPERSEDED: &str = "00000000-0000-4000-8000-0000000a0008";

        let fields = vec![field(F_TITLE, "title")];
        let view = View {
            id: VIEW.to_string(),
            ..view_with_fields(vec![field_view(F_TITLE, 0, None, None)])
        };
        let dv = Composition {
            id: DV.to_string(),
            sections: vec![section(
                "section-0001",
                0,
                type_query_source(Some(vec!["superseded", "abandoned"])),
                Some(VIEW),
            )],
            ..composition(DV, vec![])
        };
        let root = record(ROOT, "title", "Root Decision");
        let mut superseded_rec = record(SUPERSEDED, "title", "Superseded Decision");
        superseded_rec.lifecycle_state = Some("superseded".to_string());

        let store = build_store(
            fields,
            vec![view],
            vec![dv],
            vec![
                (ROOT, 2, serde_json::to_value(&root).unwrap()),
                (
                    SUPERSEDED,
                    2,
                    serde_json::to_value(&superseded_rec).unwrap(),
                ),
            ],
        );
        container_service::create_container(&store, make_container(vec![ROOT], vec![SUPERSEDED]))
            .unwrap();

        let from_memory = resolve_container_view(&store, input(None)).unwrap();
        // Sanity: root is visible, superseded member is not.
        assert!(from_memory.root.as_ref().unwrap().is_visible_by_default);
        let sup_mem = from_memory
            .members
            .iter()
            .find(|m| m.instance_id == SUPERSEDED)
            .expect("superseded member present");
        assert!(
            !sup_mem.is_visible_by_default,
            "memory: 'superseded' → not visible by default"
        );

        // Roundtrip through FileStore.
        let temp = tempfile::TempDir::new().unwrap();
        let file_store = crate::store::FileStore::new(temp.path());
        crate::repository_portability::copy_repository(&store, &file_store).unwrap();
        let from_file = resolve_container_view(&file_store, input(None)).unwrap();

        let sup_file = from_file
            .members
            .iter()
            .find(|m| m.instance_id == SUPERSEDED)
            .expect("superseded member present in file result");
        assert!(
            !sup_file.is_visible_by_default,
            "file: 'superseded' → not visible by default"
        );

        assert_eq!(
            serde_json::to_value(&from_memory).unwrap(),
            serde_json::to_value(&from_file).unwrap(),
            "is_visible_by_default must survive memory -> file roundtrip"
        );
    }

    // --- ADR-023 / RFC-020: ColumnSpec.is_identity_column ---

    fn record_type_with_identity(identity_field_id: Option<&str>) -> RecordType {
        RecordType {
            schema: None,
            ai_guidance: None,
            tags: None,
            id: TYPE_ID.to_string(),
            namespace: "com.test".to_string(),
            name: "decision".to_string(),
            version: 1,
            description: "test".to_string(),
            fields: vec![
                FieldAssignment {
                    field_id: "f-title".to_string(),
                    order: 0,
                    required: true,
                    display_label: None,
                    description: None,
                },
                FieldAssignment {
                    field_id: "f-status".to_string(),
                    order: 1,
                    required: false,
                    display_label: None,
                    description: None,
                },
            ],
            extends_type_id: None,
            extends_type_version: None,
            field_order: None,
            field_assignment_overrides: None,
            identity_field_id: identity_field_id.map(|s| s.to_string()),
            lifecycle: None,
            lifecycle_ref: None,
            validation_rules: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        }
    }

    fn record_type_with_identity_v2(identity_field_id: Option<&str>) -> RecordType {
        RecordType {
            schema: None,
            ai_guidance: None,
            tags: None,
            id: TYPE_ID_2.to_string(),
            namespace: "com.test".to_string(),
            name: "decision-b".to_string(),
            version: 1,
            description: "test".to_string(),
            fields: vec![
                FieldAssignment {
                    field_id: "f-title".to_string(),
                    order: 0,
                    required: true,
                    display_label: None,
                    description: None,
                },
                FieldAssignment {
                    field_id: "f-status".to_string(),
                    order: 1,
                    required: false,
                    display_label: None,
                    description: None,
                },
            ],
            extends_type_id: None,
            extends_type_version: None,
            field_order: None,
            field_assignment_overrides: None,
            identity_field_id: identity_field_id.map(|s| s.to_string()),
            lifecycle: None,
            lifecycle_ref: None,
            validation_rules: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        }
    }

    #[test]
    fn resolve_container_view_marks_identity_column_for_single_type_container() {
        let fvs = vec![
            field_view("f-title", 0, None, None),
            field_view("f-status", 1, None, None),
        ];
        let sections = vec![section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        )];
        let fields = vec![field("f-title", "title"), field("f-status", "status")];
        let view = view_with_fields(fvs);
        let dv = composition(DV_ID, sections);
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let store = build_store_with_types(
            fields,
            vec![record_type_with_identity(Some("f-title"))],
            vec![view],
            vec![dv],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        let title_col = result
            .columns
            .iter()
            .find(|c| c.field_id == "f-title")
            .unwrap();
        let status_col = result
            .columns
            .iter()
            .find(|c| c.field_id == "f-status")
            .unwrap();
        assert!(
            title_col.is_identity_column,
            "f-title must be marked as the identity column"
        );
        assert!(
            !status_col.is_identity_column,
            "f-status must not be marked as the identity column"
        );
    }

    #[test]
    fn resolve_container_view_no_identity_field_id_all_columns_false() {
        let fvs = vec![
            field_view("f-title", 0, None, None),
            field_view("f-status", 1, None, None),
        ];
        let sections = vec![section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        )];
        let fields = vec![field("f-title", "title"), field("f-status", "status")];
        let view = view_with_fields(fvs);
        let dv = composition(DV_ID, sections);
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let store = build_store_with_types(
            fields,
            vec![record_type_with_identity(None)],
            vec![view],
            vec![dv],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        assert!(
            result.columns.iter().all(|c| !c.is_identity_column),
            "no Type declares identityFieldId — every column must be false, got: {:?}",
            result.columns
        );
    }

    #[test]
    fn resolve_container_view_disagreeing_root_type_refs_all_columns_false() {
        // Two root_type_refs entries where the second (TYPE_ID_2) is absent from the identity
        // index (no RecordType installed for it) — types disagree/absent → all columns false.
        let fvs = vec![field_view("f-title", 0, None, None)];
        let sections = vec![section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        )];
        let fields = vec![field("f-title", "title")];
        let view = view_with_fields(fvs);
        let mut dv = composition(DV_ID, sections);
        dv.root_type_refs = Some(vec![
            ExactTypeRef {
                type_id: TYPE_ID.to_string(),
                type_version: 1,
            },
            ExactTypeRef {
                type_id: TYPE_ID_2.to_string(),
                type_version: 1,
            },
        ]);
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let store = build_store_with_types(
            fields,
            vec![record_type_with_identity(Some("f-title"))],
            vec![view],
            vec![dv],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        assert!(
            result.columns.iter().all(|c| !c.is_identity_column),
            "disagreeing root_type_refs (one Type absent from index) must yield no identity signal, got: {:?}",
            result.columns
        );
    }

    #[test]
    fn resolve_container_view_view_id_override_still_resolves_identity_column() {
        // The explicit view_id branch skips compositions_for_container entirely
        // (container_view_service.rs ~126-135) — this test proves is_identity_column still
        // resolves correctly via the explicitly-referenced Composition's own root_type_refs.
        let fields = vec![field("f-title", "title"), field("f-status", "status")];
        let view = view_with_fields(vec![
            field_view("f-title", 0, None, None),
            field_view("f-status", 1, None, None),
        ]);
        let primary = composition(
            DV_ID,
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        // The alt DV also targets TYPE_ID via `composition()`'s default root_type_refs, and
        // its own section carries a render_view_id so columns actually resolve.
        let alt = composition(
            ALT_DV_ID,
            vec![section(
                "s1",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some("c1".to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW_ID),
            )],
        );
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let store = build_store_with_types(
            fields,
            vec![record_type_with_identity(Some("f-title"))],
            vec![view],
            vec![primary, alt],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(Some(ALT_DV_ID))).unwrap();

        assert_eq!(result.composition_id.as_deref(), Some(ALT_DV_ID));
        let title_col = result
            .columns
            .iter()
            .find(|c| c.field_id == "f-title")
            .unwrap();
        assert!(
            title_col.is_identity_column,
            "identity column must resolve via the explicitly-referenced Composition, got: {:?}",
            result.columns
        );
    }

    // --- ADR-027: common-identity extension for multi-entry root_type_refs ---

    fn multi_type_dv(sections: Vec<DocumentSection>) -> Composition {
        let mut dv = composition(DV_ID, sections);
        dv.root_type_refs = Some(vec![
            ExactTypeRef {
                type_id: TYPE_ID.to_string(),
                type_version: 1,
            },
            ExactTypeRef {
                type_id: TYPE_ID_2.to_string(),
                type_version: 1,
            },
        ]);
        dv
    }

    fn two_col_sections() -> Vec<DocumentSection> {
        vec![section(
            "s1",
            0,
            SectionSource::ContainerSubset {
                container_id: Some(CONTAINER_ID.to_string()),
                container_type: None,
                type_filter: None,
                container_scope: None,
            },
            Some(VIEW_ID),
        )]
    }

    #[test]
    fn resolve_container_view_marks_identity_column_when_all_types_agree() {
        // ADR-027: two root_type_refs entries, both with identityFieldId "f-title" → common
        // identity → f-title column is true, f-status is false.
        let fields = vec![field("f-title", "title"), field("f-status", "status")];
        let view = view_with_fields(vec![
            field_view("f-title", 0, None, None),
            field_view("f-status", 1, None, None),
        ]);
        let dv = multi_type_dv(two_col_sections());
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let store = build_store_with_types(
            fields,
            vec![
                record_type_with_identity(Some("f-title")),
                record_type_with_identity_v2(Some("f-title")),
            ],
            vec![view],
            vec![dv],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        let title_col = result
            .columns
            .iter()
            .find(|c| c.field_id == "f-title")
            .unwrap();
        let status_col = result
            .columns
            .iter()
            .find(|c| c.field_id == "f-status")
            .unwrap();
        assert!(
            title_col.is_identity_column,
            "all types agree on f-title → must be marked identity column, got: {:?}",
            result.columns
        );
        assert!(
            !status_col.is_identity_column,
            "f-status must not be identity column, got: {:?}",
            result.columns
        );
    }

    #[test]
    fn resolve_container_view_no_signal_when_types_disagree_on_identity() {
        // ADR-027: two root_type_refs with different identityFieldIds → no common identity →
        // all columns false.
        let fields = vec![field("f-title", "title"), field("f-status", "status")];
        let view = view_with_fields(vec![
            field_view("f-title", 0, None, None),
            field_view("f-status", 1, None, None),
        ]);
        let dv = multi_type_dv(two_col_sections());
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let store = build_store_with_types(
            fields,
            vec![
                record_type_with_identity(Some("f-title")),
                record_type_with_identity_v2(Some("f-status")),
            ],
            vec![view],
            vec![dv],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        assert!(
            result.columns.iter().all(|c| !c.is_identity_column),
            "types disagree on identity field → every column must be false, got: {:?}",
            result.columns
        );
    }

    #[test]
    fn resolve_container_view_no_signal_when_one_type_has_no_identity() {
        // ADR-027: two root_type_refs where one has no identityFieldId → can't agree →
        // all columns false.
        let fields = vec![field("f-title", "title"), field("f-status", "status")];
        let view = view_with_fields(vec![
            field_view("f-title", 0, None, None),
            field_view("f-status", 1, None, None),
        ]);
        let dv = multi_type_dv(two_col_sections());
        let root = record("32aa0afd-b033-56bd-998f-95af06b3ba4a", "title", "Root Decision");
        let store = build_store_with_types(
            fields,
            vec![
                record_type_with_identity(Some("f-title")),
                record_type_with_identity_v2(None),
            ],
            vec![view],
            vec![dv],
            vec![("32aa0afd-b033-56bd-998f-95af06b3ba4a", 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec!["32aa0afd-b033-56bd-998f-95af06b3ba4a"], vec![]))
            .unwrap();

        let result = resolve_container_view(&store, input(None)).unwrap();

        assert!(
            result.columns.iter().all(|c| !c.is_identity_column),
            "one type has no identityFieldId → every column must be false, got: {:?}",
            result.columns
        );
    }

    /// Cross-store roundtrip: common-identity `is_identity_column: true` must survive memory → file.
    #[test]
    fn resolve_view_roundtrip_marks_identity_column_when_all_types_agree() {
        const F_TITLE: &str = "f5e41269-b5be-5d08-a93f-c80557045fa2";
        const F_STATUS: &str = "585258b2-741f-5a60-a972-0d5a20564a35";
        const VIEW: &str = "07d3a05c-45f3-58ff-9aff-deaf00f03711";
        const DV: &str = "be5b4321-e32d-54fa-84a7-e9fbe00ee6b3";
        const TYPE_A: &str = "type-decision-aaa1";
        const TYPE_B: &str = "type-decision-bbb1";
        const ROOT: &str = "00000000-0000-4000-8000-0000000a0001";

        let fields = vec![field(F_TITLE, "title"), field(F_STATUS, "status")];
        let view = View {
            id: VIEW.to_string(),
            ..view_with_fields(vec![
                field_view(F_TITLE, 0, None, None),
                field_view(F_STATUS, 1, None, None),
            ])
        };
        let dv = Composition {
            id: DV.to_string(),
            root_type_refs: Some(vec![
                ExactTypeRef {
                    type_id: TYPE_A.to_string(),
                    type_version: 1,
                },
                ExactTypeRef {
                    type_id: TYPE_B.to_string(),
                    type_version: 1,
                },
            ]),
            sections: vec![section(
                "section-0001",
                0,
                SectionSource::ContainerSubset {
                    container_id: Some(CONTAINER_ID.to_string()),
                    container_type: None,
                    type_filter: None,
                    container_scope: None,
                },
                Some(VIEW),
            )],
            ..composition(DV, vec![])
        };
        let make_rt = |id: &str| RecordType {
            schema: None,
            ai_guidance: None,
            tags: None,
            id: id.to_string(),
            namespace: "com.test".to_string(),
            name: id.to_string(),
            version: 1,
            description: "test".to_string(),
            fields: vec![FieldAssignment {
                field_id: F_TITLE.to_string(),
                order: 0,
                required: true,
                display_label: None,
                description: None,
            }],
            extends_type_id: None,
            extends_type_version: None,
            field_order: None,
            field_assignment_overrides: None,
            identity_field_id: Some(F_TITLE.to_string()),
            lifecycle: None,
            lifecycle_ref: None,
            validation_rules: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let root = Record {
            created_by: None,
            field_meta: None,
            instance_id: ROOT.to_string(),
            type_id: TYPE_A.to_string(),
            type_version: 1,
            type_namespace: "com.test".to_string(),
            type_name: "decision".to_string(),
            field_values: {
                let mut fv = FieldValues::new();
                fv.insert("title", serde_json::json!("Root Decision"));
                fv
            },
            lifecycle_state: None,
            tags: None,
            created_at: None,
            updated_at: None,
            extra: std::collections::BTreeMap::new(),
        };
        let store = build_store_with_types(
            fields,
            vec![make_rt(TYPE_A), make_rt(TYPE_B)],
            vec![view],
            vec![dv],
            vec![(ROOT, 2, serde_json::to_value(&root).unwrap())],
        );
        container_service::create_container(&store, make_container(vec![ROOT], vec![])).unwrap();

        let from_memory = resolve_container_view(&store, input(None)).unwrap();
        let title_col_mem = from_memory
            .columns
            .iter()
            .find(|c| c.field_id == F_TITLE)
            .unwrap();
        assert!(
            title_col_mem.is_identity_column,
            "memory: all types agree → f-title must be identity column"
        );

        let temp = tempfile::TempDir::new().unwrap();
        let file_store = crate::store::FileStore::new(temp.path());
        crate::repository_portability::copy_repository(&store, &file_store).unwrap();
        let from_file = resolve_container_view(&file_store, input(None)).unwrap();

        let title_col_file = from_file
            .columns
            .iter()
            .find(|c| c.field_id == F_TITLE)
            .unwrap();
        assert!(
            title_col_file.is_identity_column,
            "file: is_identity_column: true must survive memory → file roundtrip"
        );
        assert_eq!(
            serde_json::to_value(&from_memory).unwrap(),
            serde_json::to_value(&from_file).unwrap(),
            "full ContainerView must be identical across stores"
        );
    }
}
