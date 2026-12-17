//! `blueprint brief` composition service.
//!
//! Assembles, for one Blueprint, the full layered guidance context in the spec's recommended
//! AI guidance composition order:
//!
//! 1. Blueprint `aiGuidance` + `requiredTypes`
//! 2. For each root Type: Type `aiGuidance`, then each Field in `order` with its guidance
//! 3. `structure[]` RelationSpecs
//! 4. First Protocol whose `targetType` matches a root Type (if any)
//!
//! Also provides `render_brief_markdown` for human/LLM-readable prose output.

use crate::blueprint_service::{get_blueprint_by_id, GetBlueprintResult};
use crate::diagnostic::{Diagnostic, Diagnostics};
use crate::error::RepositoryError;
use crate::package_service::{
    get_field_by_id, get_type_by_id, get_type_by_id_latest, GetFieldResult, GetTypeResult,
};
use crate::protocol_service::find_protocol_by_target_type;
use crate::store::RepositoryStore;
use crate::vocabulary_service::get_vocabulary_by_id;
use srs_core::types::blueprint::TypeRef;
use srs_core::types::field::FieldType;
use srs_core::types::protocol::{FieldRef, ProtocolStage};

// ---------------------------------------------------------------------------
// Input / output types
// ---------------------------------------------------------------------------

pub struct BlueprintBriefInput {
    pub blueprint_id: String,
}

#[derive(Debug, Clone)]
pub struct BriefFieldResult {
    pub field_id: String,
    pub name: String,
    pub order: u32,
    pub required: bool,
    pub field_type: FieldType,
    pub ai_guidance: Option<serde_json::Value>,
    /// The allowed terms of the field's closed vocabulary (srs-rust#1714): the
    /// active terms of its `vocabularyRef` Vocabulary. Empty when the field
    /// has no vocabulary reference (inline `allowedValues` already travel in
    /// `field_type`) or the reference does not resolve.
    pub vocabulary_terms: Vec<BriefTermResult>,
}

#[derive(Debug, Clone)]
pub struct BriefTermResult {
    pub key: String,
    pub label: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BriefTypeResult {
    pub type_id: String,
    pub namespace: String,
    pub name: String,
    pub ai_guidance: Option<serde_json::Value>,
    pub fields: Vec<BriefFieldResult>,
}

#[derive(Debug, Clone)]
pub struct BriefRelationSpecResult {
    pub relation_type: String,
    pub source_type_id: String,
    /// `namespace/name` for `source_type_id`, when it resolves in the package
    /// (srs-rust#1046).
    pub source_type_name: Option<String>,
    pub target_type_id: String,
    /// `namespace/name` for `target_type_id`, when it resolves in the package.
    pub target_type_name: Option<String>,
    pub cardinality: Option<String>,
    pub required: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct BriefStageResult {
    pub stage_id: String,
    pub name: String,
    pub purpose: Option<String>,
    pub order: i32,
    pub depends_on: Vec<String>,
    pub question: Option<String>,
    pub completion_criteria: Option<String>,
    pub contributes_to: Option<Vec<FieldRef>>,
    pub ai_guidance: Option<serde_json::Value>,
    pub output_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BriefProtocolResult {
    pub protocol_id: String,
    pub protocol_name: String,
    pub stages: Vec<BriefStageResult>,
}

#[derive(Debug, Clone)]
pub struct BlueprintBriefResult {
    pub blueprint_id: String,
    pub namespace: String,
    pub name: String,
    pub version: u32,
    pub ai_guidance: Option<serde_json::Value>,
    /// Raw TypeRef values passed through for the payload.
    pub required_types: Vec<serde_json::Value>,
    pub types: Vec<BriefTypeResult>,
    pub structure: Vec<BriefRelationSpecResult>,
    pub protocol: Option<BriefProtocolResult>,
    pub diagnostics: Vec<String>,
    /// The same findings as structured entries (srs-rust#1491, ADR-057).
    pub diagnostics_structured: Vec<Diagnostic>,
    /// `type id -> namespace/name` for every type the brief reaches, so the
    /// rendered text can print names where it has ids (srs-rust#1714).
    pub type_names: std::collections::BTreeMap<String, String>,
}

// ---------------------------------------------------------------------------
// Public service functions
// ---------------------------------------------------------------------------

/// Compose the full layered guidance context for one Blueprint.
///
/// Returns `Err(RepositoryError::BlueprintNotFound)` when the blueprint cannot be resolved.
/// All other failures (unresolvable type refs, missing fields) are non-fatal and reported
/// in `result.diagnostics`.
pub fn blueprint_brief(
    store: &dyn RepositoryStore,
    input: BlueprintBriefInput,
) -> Result<BlueprintBriefResult, RepositoryError> {
    let blueprint = match get_blueprint_by_id(store, &input.blueprint_id)? {
        GetBlueprintResult::Found(bp) => *bp,
        GetBlueprintResult::NotFound => {
            return Err(RepositoryError::BlueprintNotFound {
                blueprint_id: input.blueprint_id,
            })
        }
    };

    let mut diagnostics = Diagnostics::new();
    let mut types: Vec<BriefTypeResult> = Vec::new();

    for type_ref in &blueprint.root_types {
        if let Some(brief_type) = resolve_brief_type(store, type_ref, &mut diagnostics, true)? {
            types.push(brief_type);
        }
    }

    // srs-rust#1714: every other type the Blueprint reaches (required types,
    // structure endpoints, stage output types) gets its own description and
    // field table after the roots, once each. A miss is not diagnostic-worthy
    // here: structure entries may name types outside the package.
    let mut extra_refs: Vec<TypeRef> = blueprint.required_types.clone();
    for rs in &blueprint.structure {
        extra_refs.push(rs.source_type.clone());
        extra_refs.push(rs.target_type.clone());
    }

    let mut structure = Vec::with_capacity(blueprint.structure.len());
    for rs in &blueprint.structure {
        structure.push(BriefRelationSpecResult {
            relation_type: rs.relation_type.clone(),
            source_type_id: rs.source_type.type_id.clone(),
            source_type_name: resolve_type_ref_name(store, &rs.source_type)?,
            target_type_id: rs.target_type.type_id.clone(),
            target_type_name: resolve_type_ref_name(store, &rs.target_type)?,
            cardinality: rs.cardinality.clone(),
            required: rs.required,
        });
    }

    let required_types = blueprint
        .required_types
        .iter()
        .filter_map(|tr| serde_json::to_value(tr).ok())
        .collect();

    let protocol = find_protocol_for_roots(store, &blueprint.root_types, &mut diagnostics)?;
    if let Some(p) = &protocol {
        for stage in &p.stages {
            if let Some(out) = &stage.output_type {
                extra_refs.push(TypeRef {
                    type_id: out.clone(),
                    type_version: Some(1),
                });
            }
        }
    }
    for type_ref in &extra_refs {
        if types.iter().any(|t| t.type_id == type_ref.type_id) {
            continue;
        }
        if let Some(brief_type) = resolve_brief_type(store, type_ref, &mut diagnostics, false)? {
            types.push(brief_type);
        }
    }
    let type_names = type_name_index(&types, &structure);

    let (diagnostics, diagnostics_structured) = diagnostics.into_parts();
    Ok(BlueprintBriefResult {
        blueprint_id: blueprint.id,
        namespace: blueprint.namespace,
        name: blueprint.name,
        version: blueprint.version,
        ai_guidance: blueprint.ai_guidance,
        required_types,
        types,
        structure,
        protocol,
        diagnostics,
        diagnostics_structured,
        type_names,
    })
}

/// Render a `BlueprintBriefResult` as human/LLM-readable markdown.
pub fn render_brief_markdown(result: &BlueprintBriefResult) -> String {
    let mut out = String::new();

    out.push_str(&format!(
        "# Blueprint: {}/{} v{}\n\n",
        result.namespace, result.name, result.version
    ));

    if let Some(guidance) = &result.ai_guidance {
        out.push_str(&format_guidance_prose(guidance));
        out.push('\n');
    }

    if !result.required_types.is_empty() {
        out.push_str("**Required types:**\n");
        for rt in &result.required_types {
            if let Some(id) = rt.get("typeId").and_then(|v| v.as_str()) {
                out.push_str(&format!("- `{}`\n", display_type(result, id)));
            }
        }
        out.push('\n');
    }

    for t in &result.types {
        out.push_str(&format!("## Type: {}/{}\n\n", t.namespace, t.name));
        if let Some(guidance) = &t.ai_guidance {
            out.push_str(&format_guidance_prose(guidance));
            out.push('\n');
        }
        if !t.fields.is_empty() {
            out.push_str(
                "| Field | Type | Required | Purpose | Extraction | Negative | Examples |\n",
            );
            out.push_str("|---|---|---|---|---|---|---|\n");
            for f in &t.fields {
                let purpose = extract_str_field(&f.ai_guidance, "purpose");
                let extraction = extract_str_field(&f.ai_guidance, "extraction");
                let negative = extract_str_field(&f.ai_guidance, "negativeGuidance");
                let examples = extract_str_field(&f.ai_guidance, "examples");
                let required = if f.required { "yes" } else { "no" };
                out.push_str(&format!(
                    "| `{}` | {} | {} | {} | {} | {} | {} |\n",
                    f.name,
                    f.field_type.describe(),
                    required,
                    purpose,
                    extraction,
                    negative,
                    examples
                ));
            }
            out.push('\n');
            for f in &t.fields {
                if f.vocabulary_terms.is_empty() {
                    continue;
                }
                out.push_str(&format!("**Allowed values for `{}`:**\n", f.name));
                for term in &f.vocabulary_terms {
                    let detail = term
                        .description
                        .as_deref()
                        .or(term.label.as_deref())
                        .map(|d| format!(": {d}"))
                        .unwrap_or_default();
                    out.push_str(&format!("- `{}`{}\n", term.key, detail));
                }
                out.push('\n');
            }
        }
    }

    if !result.structure.is_empty() {
        out.push_str("## Structure\n\n");
        for rs in &result.structure {
            let card = rs
                .cardinality
                .as_deref()
                .map(|c| format!(" ({c})"))
                .unwrap_or_default();
            out.push_str(&format!(
                "- `{}` → `{}` via `{}`{}\n",
                rs.source_type_name
                    .clone()
                    .unwrap_or_else(|| display_type(result, &rs.source_type_id)),
                rs.target_type_name
                    .clone()
                    .unwrap_or_else(|| display_type(result, &rs.target_type_id)),
                rs.relation_type,
                card
            ));
        }
        out.push('\n');
    }

    if let Some(proto) = &result.protocol {
        out.push_str(&format!("## Protocol: {}\n\n", proto.protocol_name));
        for stage in &proto.stages {
            out.push_str(&format!("### {}. {}\n\n", stage.order, stage.name));
            // purpose is structural metadata (epistemic label); not rendered — question is the prose entry point
            if let Some(q) = &stage.question {
                out.push_str(&format!("**Question:** {q}\n\n"));
            }
            if let Some(cc) = &stage.completion_criteria {
                out.push_str(&format!("**Done when:** {cc}\n\n"));
            }
            if let Some(ct) = &stage.contributes_to {
                if !ct.is_empty() {
                    let labels: Vec<String> = ct
                        .iter()
                        .map(|r| match &r.type_id {
                            Some(tid) => format!("{}/{}", display_type(result, tid), r.field_id),
                            None => r.field_id.clone(),
                        })
                        .collect();
                    out.push_str(&format!("**Contributes to:** {}\n\n", labels.join(", ")));
                }
            }
            if let Some(dep) = stage.ai_guidance.as_ref() {
                out.push_str(&format_guidance_prose(dep));
                out.push('\n');
            }
        }
    }

    out
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Resolve a `TypeRef` to its `namespace/name`, `None` when it doesn't resolve
/// (srs-rust#1046). Same version-optional resolution as `resolve_brief_type`,
/// which this can't reuse directly — `resolve_brief_type` returns the full
/// resolved Type plus its fields (and pushes a diagnostic on miss); a
/// `structure[]` entry referencing a type outside `root_types` is common and
/// not itself diagnostic-worthy.
fn resolve_type_ref_name(
    store: &dyn RepositoryStore,
    type_ref: &TypeRef,
) -> Result<Option<String>, RepositoryError> {
    let found = match type_ref.type_version {
        Some(v) => get_type_by_id(store, &type_ref.type_id, v)?,
        None => get_type_by_id_latest(store, &type_ref.type_id)?,
    };
    Ok(match found {
        GetTypeResult::Found(rt) => Some(format!("{}/{}", rt.namespace, rt.name)),
        GetTypeResult::NotFound => None,
    })
}

/// A type id as prose: `namespace/name` when the brief resolved it, else the id.
fn display_type(result: &BlueprintBriefResult, id: &str) -> String {
    result
        .type_names
        .get(id)
        .cloned()
        .unwrap_or_else(|| id.to_string())
}

fn type_name_index(
    types: &[BriefTypeResult],
    structure: &[BriefRelationSpecResult],
) -> std::collections::BTreeMap<String, String> {
    let mut names = std::collections::BTreeMap::new();
    for t in types {
        names.insert(t.type_id.clone(), format!("{}/{}", t.namespace, t.name));
    }
    for rs in structure {
        if let Some(n) = &rs.source_type_name {
            names.entry(rs.source_type_id.clone()).or_insert(n.clone());
        }
        if let Some(n) = &rs.target_type_name {
            names.entry(rs.target_type_id.clone()).or_insert(n.clone());
        }
    }
    names
}

fn resolve_brief_type(
    store: &dyn RepositoryStore,
    type_ref: &TypeRef,
    diagnostics: &mut Diagnostics,
    warn_on_miss: bool,
) -> Result<Option<BriefTypeResult>, RepositoryError> {
    let record_type = match type_ref.type_version {
        Some(v) => match get_type_by_id(store, &type_ref.type_id, v)? {
            GetTypeResult::Found(rt) => rt,
            GetTypeResult::NotFound => {
                if warn_on_miss {
                    diagnostics.warning(
                        "root-type-version-not-found",
                        format!("root type {} v{} not found in package", type_ref.type_id, v),
                    );
                }
                return Ok(None);
            }
        },
        None => match get_type_by_id_latest(store, &type_ref.type_id)? {
            GetTypeResult::Found(rt) => rt,
            GetTypeResult::NotFound => {
                if warn_on_miss {
                    diagnostics.warning(
                        "root-type-not-found",
                        format!("root type {} not found in package", type_ref.type_id),
                    );
                }
                return Ok(None);
            }
        },
    };

    let ai_guidance = record_type.ai_guidance.clone();

    let mut field_assignments = record_type.fields.clone();
    field_assignments.sort_by_key(|fa| fa.order);

    let mut fields = Vec::new();
    for fa in &field_assignments {
        match get_field_by_id(store, &fa.field_id)? {
            GetFieldResult::Found(field) => {
                let field_ai = field
                    .ai_guidance
                    .as_ref()
                    .filter(|g| !g.purpose.is_empty())
                    .and_then(|g| serde_json::to_value(g).ok());
                let field_type = field.field_type.clone();
                let vocabulary_terms = match field.vocabulary_ref() {
                    Some(vocab_id) => get_vocabulary_by_id(store, vocab_id)?
                        .map(|v| {
                            v.terms
                                .iter()
                                .filter(|t| t.accepts_new_writes())
                                .map(|t| BriefTermResult {
                                    key: t.key.clone(),
                                    label: t.label.clone(),
                                    description: t.description.clone(),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    None => Vec::new(),
                };
                fields.push(BriefFieldResult {
                    field_id: field.id.clone(),
                    name: field.name.clone(),
                    order: fa.order,
                    required: fa.required,
                    field_type,
                    ai_guidance: field_ai,
                    vocabulary_terms,
                });
            }
            GetFieldResult::NotFound => {
                diagnostics.warning(
                    "field-not-found",
                    format!("field {} not found in package", fa.field_id),
                );
            }
        }
    }

    Ok(Some(BriefTypeResult {
        type_id: record_type.id.clone(),
        namespace: record_type.namespace.clone(),
        name: record_type.name.clone(),
        ai_guidance,
        fields,
    }))
}

fn validate_contributes_to(
    store: &dyn RepositoryStore,
    contributes_to: &Option<Vec<FieldRef>>,
    diagnostics: &mut Diagnostics,
) -> Result<(), RepositoryError> {
    if let Some(refs) = contributes_to {
        for field_ref in refs {
            if let GetFieldResult::NotFound = get_field_by_id(store, &field_ref.field_id)? {
                diagnostics.warning(
                    "contributes-to-field-not-found",
                    format!(
                        "contributesTo field {} not found in package",
                        field_ref.field_id
                    ),
                );
            }
            if let Some(type_id) = &field_ref.type_id {
                if let GetTypeResult::NotFound = get_type_by_id_latest(store, type_id)? {
                    diagnostics.warning(
                        "contributes-to-type-not-found",
                        format!("contributesTo type {} not found in package", type_id),
                    );
                }
            }
        }
    }
    Ok(())
}

fn find_protocol_for_roots(
    store: &dyn RepositoryStore,
    root_types: &[TypeRef],
    diagnostics: &mut Diagnostics,
) -> Result<Option<BriefProtocolResult>, RepositoryError> {
    for type_ref in root_types {
        match find_protocol_by_target_type(store, &type_ref.type_id)? {
            Some(proto_raw) => {
                for d in proto_raw.diagnostics {
                    diagnostics.warning("protocol-diagnostic", d);
                }
                let mut stages: Vec<BriefStageResult> = Vec::new();
                for stage in proto_raw.stages {
                    let brief_stage = BriefStageResult::from(stage);
                    validate_contributes_to(store, &brief_stage.contributes_to, diagnostics)?;
                    stages.push(brief_stage);
                }
                stages.sort_by_key(|s| s.order);
                return Ok(Some(BriefProtocolResult {
                    protocol_id: proto_raw.protocol_id,
                    protocol_name: proto_raw.protocol_name,
                    stages,
                }));
            }
            None => continue,
        }
    }
    Ok(None)
}

impl From<ProtocolStage> for BriefStageResult {
    fn from(stage: ProtocolStage) -> Self {
        Self {
            stage_id: stage.stage_id,
            name: stage.name,
            purpose: stage.purpose,
            order: stage.order,
            depends_on: stage.depends_on,
            question: stage.question,
            completion_criteria: stage.completion_criteria,
            contributes_to: stage.contributes_to,
            ai_guidance: stage
                .ai_guidance
                .as_ref()
                .map(|g| serde_json::to_value(g).unwrap_or_default()),
            output_type: stage.output_type,
        }
    }
}

fn format_guidance_prose(guidance: &serde_json::Value) -> String {
    if let Some(s) = guidance.as_str() {
        return format!("{s}\n");
    }
    let mut out = String::new();
    if let Some(purpose) = guidance.get("purpose").and_then(|v| v.as_str()) {
        out.push_str(&format!("{purpose}\n"));
    }
    if let Some(extraction) = guidance.get("extraction").and_then(|v| v.as_str()) {
        out.push_str(&format!("\n**Extraction:** {extraction}\n"));
    }
    if let Some(neg) = guidance.get("negativeGuidance").and_then(|v| v.as_str()) {
        out.push_str(&format!("\n**Avoid:** {neg}\n"));
    }
    out
}

fn extract_str_field(guidance: &Option<serde_json::Value>, key: &str) -> String {
    guidance
        .as_ref()
        .and_then(|g| g.get(key))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blueprint_service::create_blueprint;
    use crate::manifest::Manifest;
    use crate::package::Package;
    use crate::protocol_service::{import_protocol, ImportProtocolInput};
    use crate::store::memory::MemoryStore;
    use srs_core::types::blueprint::{Blueprint, RelationSpec, TypeRef};
    use srs_core::types::field::{AiGuidance, Field, FieldType};
    use srs_core::types::record_type::{FieldAssignment, RecordType};
    use std::path::PathBuf;

    /// Build a MemoryStore pre-populated with two fields and one type.
    fn make_package_store(fields: Vec<Field>, record_types: Vec<RecordType>) -> MemoryStore {
        make_package_store_with_vocab(fields, record_types, vec![])
    }

    fn make_package_store_with_vocab(
        fields: Vec<Field>,
        record_types: Vec<RecordType>,
        vocabularies: Vec<srs_core::types::vocabulary::Vocabulary>,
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
            namespace: "test.ns".to_string(),
            name: "test".to_string(),
            version: "1.0.0".to_string(),
            fields,
            record_types,
            relation_type_definitions: vec![],
            views: vec![],
            compositions: vec![],
            themes: vec![],
            blueprints: vec![],
            protocols: vec![],
            root: PathBuf::from("/memory"),
            package_dependencies: vec![],
            vocabularies,
            lifecycles: vec![],
        };
        let store = MemoryStore::new(manifest, package);
        store.register_package_boundary(&None).unwrap();
        store
    }

    fn make_field(id: &str, name: &str, vt: FieldType) -> Field {
        Field {
            schema: None,
            id: id.to_string(),
            namespace: "test.ns".to_string(),
            name: name.to_string(),
            version: 1,
            description: format!("A {name}"),
            instructions: None,
            ai_guidance: Some(AiGuidance {
                purpose: format!("captures the {name}"),
                ..Default::default()
            }),
            field_type: vt.clone(),
            editor_hint: None,
            tags: None,
            lineage: None,
            provenance: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    fn make_article_type() -> RecordType {
        RecordType {
            schema: None,
            // Type-level guidance now travels as a named field rather than an
            // `extra` bag entry — this is what `type_brief` reads.
            ai_guidance: Some(serde_json::json!({"note": "Extract a structured article."})),
            tags: None,
            id: "b4e83df0-4d16-5455-981b-2ca0b293e197".to_string(),
            namespace: "test.ns".to_string(),
            name: "article".to_string(),
            version: 1,
            description: "Article type".to_string(),
            // order=2 for title (field-aaa), order=1 for summary (field-bbb)
            // → sorted result is [summary(1), title(2)]
            fields: vec![
                FieldAssignment {
                    field_id: "4e352b45-5e0b-5061-9abe-fa6f6c6fc821".to_string(),
                    order: 2,
                    required: true,
                    display_label: None,
                    description: None,
                },
                FieldAssignment {
                    field_id: "field-bbb".to_string(),
                    order: 1,
                    required: false,
                    display_label: None,
                    description: None,
                },
            ],
            extends_type_id: None,
            extends_type_version: Some(1),
            field_order: None,
            field_assignment_overrides: None,

            identity_field_id: None,
            lifecycle: None,
            lifecycle_ref: None,
            validation_rules: None,
            lineage: None,
            provenance: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    fn make_store_with_blueprint_and_type() -> (MemoryStore, String) {
        let store = make_package_store(
            vec![
                make_field("4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "title", FieldType::string()),
                make_field("field-bbb", "summary", FieldType::text()),
            ],
            vec![make_article_type()],
        );
        let blueprint = Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test.ns".to_string(),
            name: "test-blueprint".to_string(),
            version: 1,
            description: "A test blueprint".to_string(),
            root_types: vec![TypeRef {
                type_id: "b4e83df0-4d16-5455-981b-2ca0b293e197".to_string(),
                type_version: Some(1),
            }],
            structure: vec![],
            required_types: vec![],
            ai_guidance: Some(serde_json::json!({"note": "Extract articles from the document."})),
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let created = create_blueprint(&store, blueprint, None).unwrap();
        let bp_id = created.blueprint.id.clone();
        (store, bp_id)
    }

    #[test]
    fn test_brief_blueprint_not_found() {
        let store = MemoryStore::default();
        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: "does-not-exist".to_string(),
            },
        );
        assert!(matches!(
            result,
            Err(RepositoryError::BlueprintNotFound { .. })
        ));
    }

    #[test]
    fn test_brief_basic_composition_fields_sorted_by_order() {
        let (store, bp_id) = make_store_with_blueprint_and_type();
        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: bp_id,
            },
        )
        .unwrap();

        assert_eq!(result.diagnostics, Vec::<String>::new());
        assert_eq!(result.types.len(), 1);
        let t = &result.types[0];
        assert_eq!(t.fields.len(), 2);
        // order=1 (summary) first, order=2 (title) second
        assert_eq!(t.fields[0].order, 1);
        assert_eq!(t.fields[0].name, "summary");
        assert_eq!(t.fields[1].order, 2);
        assert_eq!(t.fields[1].name, "title");
        assert_eq!(
            t.ai_guidance,
            Some(serde_json::json!({"note": "Extract a structured article."})),
            "RecordType.aiGuidance must surface through blueprint brief post-RFC-040 typed field"
        );
    }

    #[test]
    fn test_brief_unresolvable_type_is_diagnostic() {
        let store = make_package_store(vec![], vec![]);
        let blueprint = Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test.ns".to_string(),
            name: "broken-blueprint".to_string(),
            version: 1,
            description: String::new(),
            root_types: vec![TypeRef {
                type_id: "2ee22eb2-6b76-563f-b0da-d55566f22714".to_string(),
                type_version: Some(1),
            }],
            structure: vec![],
            required_types: vec![],
            ai_guidance: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let created = create_blueprint(&store, blueprint, None).unwrap();

        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: created.blueprint.id,
            },
        )
        .unwrap();

        assert!(!result.diagnostics.is_empty());
        assert!(result.diagnostics[0].contains("no-such-type"));
        crate::diagnostic::assert_parallel(&result.diagnostics, &result.diagnostics_structured);
        // typeVersion is now required on every ExactTypeRef (blueprint.json), so a missing type is
        // reported against its pinned version.
        assert_eq!(
            result.diagnostics_structured[0].code,
            "root-type-version-not-found"
        );
        assert_eq!(result.types.len(), 0);
    }

    #[test]
    fn test_brief_protocol_no_match() {
        let store = MemoryStore::default();
        let proto = find_protocol_by_target_type(&store, "type-999").unwrap();
        assert!(proto.is_none());
    }

    #[test]
    fn test_render_markdown_contains_blueprint_name() {
        let (store, bp_id) = make_store_with_blueprint_and_type();
        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: bp_id,
            },
        )
        .unwrap();
        let md = render_brief_markdown(&result);
        assert!(
            md.contains("test-blueprint"),
            "rendered markdown must contain blueprint name"
        );
        assert!(
            md.contains("title") || md.contains("summary"),
            "must contain at least one field name"
        );
    }

    #[test]
    fn test_deserialize_stage_required_fields() {
        use srs_core::types::protocol::ProtocolStage;
        let v = serde_json::json!({
            "stageId": "s1",
            "name": "Gather context",
            "order": 1,
            "dependsOn": [],
            "question": "What is the main topic?",
            "completionCriteria": "Topic identified.",
            "contributesTo": [{"fieldId": "4e352b45-5e0b-5061-9abe-fa6f6c6fc821"}],
            "aiGuidance": {"purpose": "Focus on primary subjects."}
        });
        let stage: ProtocolStage = serde_json::from_value(v).unwrap();
        let brief = BriefStageResult::from(stage);
        assert_eq!(brief.stage_id, "s1");
        assert_eq!(brief.order, 1);
        assert_eq!(brief.question.as_deref(), Some("What is the main topic?"));
        assert_eq!(
            brief.completion_criteria.as_deref(),
            Some("Topic identified.")
        );
        assert_eq!(
            brief.contributes_to,
            Some(vec![FieldRef {
                field_id: "4e352b45-5e0b-5061-9abe-fa6f6c6fc821".to_string(),
                type_id: None,
            }])
        );
    }

    #[test]
    fn test_deserialize_stage_missing_required_errors() {
        use srs_core::types::protocol::ProtocolStage;
        let v = serde_json::json!({ "name": "no-id-stage", "order": 1 });
        let err = serde_json::from_value::<ProtocolStage>(v).unwrap_err();
        assert!(
            err.to_string().contains("stageId"),
            "error should mention stageId, got: {err}"
        );
    }

    #[test]
    fn test_render_brief_markdown_contributes_to() {
        let result = BlueprintBriefResult {
            blueprint_id: "bp-1".to_string(),
            namespace: "com.example".to_string(),
            name: "My Blueprint".to_string(),
            version: 1,
            ai_guidance: None,
            required_types: vec![],
            types: vec![],
            structure: vec![],
            type_names: Default::default(),
            protocol: Some(BriefProtocolResult {
                protocol_id: "proto-1".to_string(),
                protocol_name: "Example Protocol".to_string(),
                stages: vec![BriefStageResult {
                    stage_id: "s1".to_string(),
                    name: "Gather".to_string(),
                    purpose: None,
                    order: 1,
                    depends_on: vec![],
                    question: None,
                    completion_criteria: None,
                    contributes_to: Some(vec![
                        FieldRef {
                            field_id: "my-field".to_string(),
                            type_id: None,
                        },
                        FieldRef {
                            field_id: "other-field".to_string(),
                            type_id: Some("type-abc".to_string()),
                        },
                    ]),
                    ai_guidance: None,
                    output_type: None,
                }],
            }),
            diagnostics: vec![],
            diagnostics_structured: vec![],
        };
        let md = render_brief_markdown(&result);
        assert!(
            md.contains("**Contributes to:** my-field, type-abc/other-field"),
            "expected correctly formatted contributes_to in markdown, got:\n{md}"
        );
    }

    /// Build fields and RecordType for the meta.protocol system type (matching
    /// the UUIDs in srs/srs/package/).
    fn make_protocol_fields_and_type() -> (Vec<Field>, RecordType) {
        let fields_spec: Vec<(&str, &str, FieldType)> = vec![
            (
                "6c66d06c-3f95-4d17-8ecf-e1046a6f2ec1",
                "protocol-id",
                FieldType::string(),
            ),
            (
                "8d0f55f9-80e3-4dd6-a05c-10c4b6b6cc87",
                "protocol-namespace",
                FieldType::string(),
            ),
            (
                "09c5e389-cf6c-4f72-aad6-8cf26bce0b78",
                "protocol-name",
                FieldType::string(),
            ),
            (
                "f7d28d9d-f90c-4a01-a3eb-2ff4cad54ff6",
                "protocol-version",
                FieldType::number(),
            ),
            (
                "4939a29b-7f70-481f-bf6b-bf693f8bd67f",
                "protocol-target-type",
                FieldType::string(),
            ),
            (
                "0f1232c6-0db5-4383-b91d-64d81195f1c4",
                "protocol-stages",
                FieldType::text(),
            ),
            (
                "b953f716-383a-4218-bebf-96e93c4747a4",
                "protocol-created-at",
                FieldType::date(),
            ),
        ];

        let fields: Vec<Field> = fields_spec
            .iter()
            .map(|(id, name, vt)| Field {
                schema: None,
                id: id.to_string(),
                namespace: "com.semanticops.srs".to_string(),
                name: name.to_string(),
                version: 1,
                description: format!("{name} field"),
                instructions: None,
                ai_guidance: Some(AiGuidance {
                    purpose: "Test guidance".to_string(),
                    ..Default::default()
                }),
                field_type: vt.clone(),
                editor_hint: None,
                tags: None,
                lineage: None,
                provenance: None,
                created_at: "2026-01-01T00:00:00Z".to_string(),
            })
            .collect();

        let assignments: Vec<FieldAssignment> = fields_spec
            .iter()
            .enumerate()
            .map(|(i, (id, _, _))| FieldAssignment {
                field_id: id.to_string(),
                order: i as u32,
                required: true,
                display_label: None,
                description: None,
            })
            .collect();

        let proto_type = RecordType {
            schema: None,
            ai_guidance: None,
            tags: None,
            id: "48a03f5d-4f27-42f4-b791-999f6c22f8d2".to_string(),
            namespace: "com.semanticops.srs".to_string(),
            name: "meta.protocol".to_string(),
            version: 1,
            description: "Protocol definition type".to_string(),
            fields: assignments,
            extends_type_id: None,
            extends_type_version: Some(1),
            field_order: None,
            field_assignment_overrides: None,

            identity_field_id: None,
            lifecycle: None,
            lifecycle_ref: None,
            validation_rules: None,
            lineage: None,
            provenance: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };

        (fields, proto_type)
    }

    #[test]
    fn test_brief_structure_relay() {
        let store = make_package_store(
            vec![make_field("4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "title", FieldType::string())],
            vec![make_article_type()],
        );
        let blueprint = Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test.ns".to_string(),
            name: "relay-blueprint".to_string(),
            version: 1,
            description: String::new(),
            root_types: vec![TypeRef {
                type_id: "b4e83df0-4d16-5455-981b-2ca0b293e197".to_string(),
                type_version: Some(1),
            }],
            structure: vec![RelationSpec {
                relation_type: "contains".to_string(),
                source_type: TypeRef {
                    type_id: "b4e83df0-4d16-5455-981b-2ca0b293e197".to_string(),
                    type_version: Some(1),
                },
                target_type: TypeRef {
                    type_id: "6cf924a1-50f6-50db-bdf4-ecc0fdf45e5b".to_string(),
                    type_version: Some(1),
                },
                cardinality: Some("one-to-many".to_string()),
                required: Some(true),
            }],
            required_types: vec![],
            ai_guidance: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let created = create_blueprint(&store, blueprint, None).unwrap();
        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: created.blueprint.id,
            },
        )
        .unwrap();

        assert_eq!(result.structure.len(), 1);
        assert_eq!(result.structure[0].relation_type, "contains");
        assert_eq!(result.structure[0].source_type_id, "b4e83df0-4d16-5455-981b-2ca0b293e197");
        assert_eq!(result.structure[0].target_type_id, "6cf924a1-50f6-50db-bdf4-ecc0fdf45e5b");
        assert_eq!(
            result.structure[0].cardinality.as_deref(),
            Some("one-to-many")
        );
        assert_eq!(result.structure[0].required, Some(true));
        // srs-rust#1046: type-111 resolves in the package (test.ns/article);
        // type-222 is never defined, so its name stays None rather than a bare UUID
        // masquerading as a name.
        assert_eq!(
            result.structure[0].source_type_name.as_deref(),
            Some("test.ns/article")
        );
        assert_eq!(result.structure[0].target_type_name, None);
    }

    #[test]
    fn test_brief_finds_protocol_for_root_type() {
        let (proto_fields, proto_type) = make_protocol_fields_and_type();
        let store = make_package_store(
            [
                vec![make_field("4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "title", FieldType::string())],
                proto_fields,
            ]
            .concat(),
            vec![make_article_type(), proto_type],
        );
        // Create a blueprint whose root type is "b4e83df0-4d16-5455-981b-2ca0b293e197"
        let blueprint = Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test.ns".to_string(),
            name: "protocol-blueprint".to_string(),
            version: 1,
            description: String::new(),
            root_types: vec![TypeRef {
                type_id: "b4e83df0-4d16-5455-981b-2ca0b293e197".to_string(),
                type_version: Some(1),
            }],
            structure: vec![],
            required_types: vec![],
            ai_guidance: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let created = create_blueprint(&store, blueprint, None).unwrap();

        // Import a protocol that targets "b4e83df0-4d16-5455-981b-2ca0b293e197"
        import_protocol(
            &store,
            ImportProtocolInput {
                raw: serde_json::json!({
                    "id": "468c2a20-b818-5548-bb45-a7ff5e855166",
                    "namespace": "test.ns",
                    "name": "Article Protocol",
                    "version": 1,
                    "targetType": "b4e83df0-4d16-5455-981b-2ca0b293e197",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "stages": [{
                        "stageId": "s1",
                        "name": "Gather",
                        "order": 1,
                        "dependsOn": [],
                        "question": "What is the topic?"
                    }]
                }),
            },
            None,
        )
        .unwrap();

        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: created.blueprint.id,
            },
        )
        .unwrap();

        assert!(result.protocol.is_some(), "protocol should be found");
        let proto = result.protocol.unwrap();
        assert_eq!(proto.protocol_id, "468c2a20-b818-5548-bb45-a7ff5e855166");
        assert_eq!(proto.protocol_name, "Article Protocol");
        assert_eq!(proto.stages.len(), 1);
        assert_eq!(proto.stages[0].stage_id, "s1");
        assert_eq!(
            proto.stages[0].question.as_deref(),
            Some("What is the topic?")
        );
    }

    #[test]
    fn brief_stage_from_protocol_stage_maps_purpose() {
        use srs_core::types::protocol::ProtocolStage;
        let v = serde_json::json!({
            "stageId": "s1",
            "name": "Understand",
            "purpose": "builds shared understanding of the problem space",
            "order": 0,
            "dependsOn": []
        });
        let stage: ProtocolStage = serde_json::from_value(v).unwrap();
        let brief = BriefStageResult::from(stage);
        assert_eq!(
            brief.purpose,
            Some("builds shared understanding of the problem space".to_string())
        );
    }

    #[test]
    fn brief_stage_from_protocol_stage_purpose_absent_when_missing() {
        use srs_core::types::protocol::ProtocolStage;
        let v = serde_json::json!({
            "stageId": "s1",
            "name": "Understand",
            "order": 0,
            "dependsOn": []
        });
        let stage: ProtocolStage = serde_json::from_value(v).unwrap();
        let brief = BriefStageResult::from(stage);
        assert_eq!(brief.purpose, None);
    }

    #[test]
    fn brief_unresolved_field_ref_in_contributes_to_is_diagnostic() {
        let (proto_fields, proto_type) = make_protocol_fields_and_type();
        let store = make_package_store(
            [
                vec![make_field("4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "title", FieldType::string())],
                proto_fields,
            ]
            .concat(),
            vec![make_article_type(), proto_type],
        );
        let blueprint = Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test.ns".to_string(),
            name: "validation-blueprint".to_string(),
            version: 1,
            description: String::new(),
            root_types: vec![TypeRef {
                type_id: "b4e83df0-4d16-5455-981b-2ca0b293e197".to_string(),
                type_version: Some(1),
            }],
            structure: vec![],
            required_types: vec![],
            ai_guidance: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let created = create_blueprint(&store, blueprint, None).unwrap();

        import_protocol(
            &store,
            ImportProtocolInput {
                raw: serde_json::json!({
                    "id": "8f4a116e-9fb8-5b8f-a30c-7dbd44b9b46b",
                    "namespace": "test.ns",
                    "name": "Validation Protocol",
                    "version": 1,
                    "targetType": "b4e83df0-4d16-5455-981b-2ca0b293e197",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "stages": [{
                        "stageId": "s1",
                        "name": "Gather",
                        "order": 1,
                        "dependsOn": [],
                        "contributesTo": [
                            {"fieldId": "4e352b45-5e0b-5061-9abe-fa6f6c6fc821"},
                            {"fieldId": "5c295b31-4330-5b6b-875c-3aa6d0fb0942"}
                        ]
                    }]
                }),
            },
            None,
        )
        .unwrap();

        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: created.blueprint.id,
            },
        )
        .unwrap();

        // The result must be Ok and the stage must still be present
        let proto = result.protocol.expect("protocol should be found");
        assert_eq!(proto.stages.len(), 1);
        assert_eq!(proto.stages[0].stage_id, "s1");

        // The unresolved fieldId must produce a diagnostic
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.contains("5c295b31-4330-5b6b-875c-3aa6d0fb0942")),
            "expected diagnostic for nonexistent-field-id, got: {:?}",
            result.diagnostics
        );

        // The valid fieldId must NOT produce a diagnostic
        assert!(
            !result.diagnostics.iter().any(|d| d.contains("4e352b45-5e0b-5061-9abe-fa6f6c6fc821")),
            "should not produce diagnostic for valid field-aaa, got: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn brief_unresolved_type_id_in_contributes_to_is_diagnostic() {
        let (proto_fields, proto_type) = make_protocol_fields_and_type();
        let store = make_package_store(
            [
                vec![make_field("4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "title", FieldType::string())],
                proto_fields,
            ]
            .concat(),
            vec![make_article_type(), proto_type],
        );
        let blueprint = Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test.ns".to_string(),
            name: "typeid-validation-blueprint".to_string(),
            version: 1,
            description: String::new(),
            root_types: vec![TypeRef {
                type_id: "b4e83df0-4d16-5455-981b-2ca0b293e197".to_string(),
                type_version: Some(1),
            }],
            structure: vec![],
            required_types: vec![],
            ai_guidance: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let created = create_blueprint(&store, blueprint, None).unwrap();

        import_protocol(
            &store,
            ImportProtocolInput {
                raw: serde_json::json!({
                    "id": "6165e5e8-ac8d-5544-8eee-688be36a1edc",
                    "namespace": "test.ns",
                    "name": "TypeId Validation Protocol",
                    "version": 1,
                    "targetType": "b4e83df0-4d16-5455-981b-2ca0b293e197",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "stages": [{
                        "stageId": "s1",
                        "name": "Gather",
                        "order": 1,
                        "dependsOn": [],
                        "contributesTo": [
                            {"fieldId": "4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "typeId": "9f0315d2-5ec8-5ce1-a3ff-128337efdefe"}
                        ]
                    }]
                }),
            },
            None,
        )
        .unwrap();

        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: created.blueprint.id,
            },
        )
        .unwrap();

        // Stage must still be present (non-fatal)
        let proto = result.protocol.expect("protocol should be found");
        assert_eq!(proto.stages.len(), 1);
        assert_eq!(proto.stages[0].stage_id, "s1");

        // The unresolved typeId must produce a diagnostic
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.contains("9f0315d2-5ec8-5ce1-a3ff-128337efdefe")),
            "expected diagnostic for nonexistent-type, got: {:?}",
            result.diagnostics
        );

        // The valid fieldId must NOT produce a diagnostic
        assert!(
            !result.diagnostics.iter().any(|d| d.contains("4e352b45-5e0b-5061-9abe-fa6f6c6fc821")),
            "should not produce diagnostic for valid field-aaa, got: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn brief_valid_type_id_in_contributes_to_no_diagnostic() {
        let (proto_fields, proto_type) = make_protocol_fields_and_type();
        let store = make_package_store(
            [
                vec![
                    make_field("4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "title", FieldType::string()),
                    make_field("field-bbb", "summary", FieldType::text()),
                ],
                proto_fields,
            ]
            .concat(),
            vec![make_article_type(), proto_type],
        );
        let blueprint = Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test.ns".to_string(),
            name: "valid-typeid-blueprint".to_string(),
            version: 1,
            description: String::new(),
            root_types: vec![TypeRef {
                type_id: "b4e83df0-4d16-5455-981b-2ca0b293e197".to_string(),
                type_version: Some(1),
            }],
            structure: vec![],
            required_types: vec![],
            ai_guidance: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let created = create_blueprint(&store, blueprint, None).unwrap();

        import_protocol(
            &store,
            ImportProtocolInput {
                raw: serde_json::json!({
                    "id": "6fb4130c-8e3c-5d85-84bb-8b49bb95630a",
                    "namespace": "test.ns",
                    "name": "Valid TypeId Protocol",
                    "version": 1,
                    "targetType": "b4e83df0-4d16-5455-981b-2ca0b293e197",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "stages": [{
                        "stageId": "s1",
                        "name": "Gather",
                        "order": 1,
                        "dependsOn": [],
                        "contributesTo": [
                            {"fieldId": "4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "typeId": "b4e83df0-4d16-5455-981b-2ca0b293e197"}
                        ]
                    }]
                }),
            },
            None,
        )
        .unwrap();

        let result = blueprint_brief(
            &store,
            BlueprintBriefInput {
                blueprint_id: created.blueprint.id,
            },
        )
        .unwrap();

        // A valid typeId must produce no diagnostics
        assert!(
            result.diagnostics.is_empty(),
            "expected no diagnostics for valid typeId, got: {:?}",
            result.diagnostics
        );
    }

    /// srs-rust#1714: a multi-type Blueprint's brief describes every type it
    /// reaches (required types, structure endpoints), lists a field's
    /// vocabulary terms, and renders names where it had ids.
    #[test]
    fn test_brief_multi_type_names_and_vocabulary() {
        use srs_core::types::term::Term;
        use srs_core::types::vocabulary::{Vocabulary, VocabularyMode};

        let term = |key: &str, desc: &str| Term {
            id: format!("term-{key}"),
            version: 1,
            namespace: "test.ns".to_string(),
            key: key.to_string(),
            label: None,
            description: Some(desc.to_string()),
            aliases: None,
            roles: None,
            status: None,
            meta: None,
            created_at: None,
            updated_at: None,
        };
        let vocab = Vocabulary {
            schema: None,
            id: "vocab-1".to_string(),
            version: 1,
            namespace: "test.ns".to_string(),
            name: "mood".to_string(),
            mode: VocabularyMode::Closed,
            terms: vec![term("happy", "pleased"), term("sad", "unhappy")],
            extends_vocabulary_id: None,
            extends_vocabulary_version: None,
            promotion_window: None,
            description: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        };
        let mut mood_ft = FieldType::string();
        mood_ft.vocabulary_ref = Some("vocab-1".to_string());
        let mut note_type = make_article_type();
        note_type.id = "6cf924a1-50f6-50db-bdf4-ecc0fdf45e5b".to_string();
        note_type.name = "note".to_string();
        note_type.fields = vec![FieldAssignment {
            field_id: "field-ccc".to_string(),
            order: 1,
            required: true,
            display_label: None,
            description: None,
        }];
        let store = make_package_store_with_vocab(
            vec![
                make_field("4e352b45-5e0b-5061-9abe-fa6f6c6fc821", "title", FieldType::string()),
                make_field("field-bbb", "summary", FieldType::text()),
                make_field("field-ccc", "mood", mood_ft),
            ],
            vec![make_article_type(), note_type],
            vec![vocab],
        );
        let tref = |id: &str| TypeRef {
            type_id: id.to_string(),
            type_version: Some(1),
        };
        let blueprint = Blueprint {
            schema: None,
            id: String::new(),
            namespace: "test.ns".to_string(),
            name: "multi".to_string(),
            version: 1,
            description: "multi".to_string(),
            root_types: vec![tref("b4e83df0-4d16-5455-981b-2ca0b293e197")],
            structure: vec![RelationSpec {
                relation_type: "contains".to_string(),
                source_type: tref("b4e83df0-4d16-5455-981b-2ca0b293e197"),
                target_type: tref("6cf924a1-50f6-50db-bdf4-ecc0fdf45e5b"),
                cardinality: None,
                required: None,
            }],
            required_types: vec![tref("6cf924a1-50f6-50db-bdf4-ecc0fdf45e5b")],
            ai_guidance: None,
            tags: None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            lineage: None,
            provenance: None,
        };
        let id = create_blueprint(&store, blueprint, None)
            .unwrap()
            .blueprint
            .id;
        let result = blueprint_brief(&store, BlueprintBriefInput { blueprint_id: id }).unwrap();

        assert_eq!(result.types.len(), 2, "root and required type, once each");
        let note = result.types.iter().find(|t| t.name == "note").unwrap();
        let terms: Vec<&str> = note.fields[0]
            .vocabulary_terms
            .iter()
            .map(|t| t.key.as_str())
            .collect();
        assert_eq!(terms, ["happy", "sad"]);

        let md = render_brief_markdown(&result);
        assert!(md.contains("## Type: test.ns/note"));
        assert!(md.contains("- `happy`: pleased"));
        assert!(!md.contains("`type-222`"), "names, not ids:\n{md}");
        assert!(md.contains("`test.ns/article` → `test.ns/note`"));
    }
}
