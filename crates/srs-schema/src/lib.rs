use jsonschema::Validator;
use serde_json::Value;
use std::sync::OnceLock;
use thiserror::Error;

pub mod conformance;

pub const BLUEPRINT_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/blueprint.json";
pub const CONTAINER_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/container.json";
pub const COMPOSITION_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/composition.json";
pub const DOCUMENT_VIEW_OUTPUT_SCHEMA_ID: &str =
    "https://srs.semanticops.com/schema/2.0/document-view-output.json";
pub const FIELD_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/field.json";
pub const MANIFEST_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/manifest.json";
pub const NOTE_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/note.json";
pub const PACKAGE_BUNDLE_SCHEMA_ID: &str =
    "https://srs.semanticops.com/schema/2.0/package-bundle.json";
pub const PACKAGE_MANIFEST_SCHEMA_ID: &str =
    "https://srs.semanticops.com/schema/2.0/package-manifest.json";
pub const PROTOCOL_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/protocol.json";
pub const RECORD_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/record.json";
pub const RELATION_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/relation.json";
pub const RELATION_TYPE_SCHEMA_ID: &str =
    "https://srs.semanticops.com/schema/2.0/relation-type.json";
pub const RELATIONS_COLLECTION_SCHEMA_ID: &str =
    "https://srs.semanticops.com/schema/2.0/relations-collection.json";
// REVISIONS_SCHEMA_ID removed: rfc-decision-2a1e1590 retired the Revision
// sidecar mechanism from the spec; srs-rust#866 clean-cut the mirror.
/// RFC-051 [R1]: one entry file of a stored Container (`containers/<id>/entries/<iid>.json`).
pub const STORED_CONTAINER_ENTRY_SCHEMA_ID: &str =
    "https://srs.semanticops.com/schema/2.0/stored-container-entry.json";
pub const SOURCE_DOCUMENT_META_SCHEMA_ID: &str =
    "https://srs.semanticops.com/schema/2.0/source-document-meta.json";
/// RFC-038/RFC-039's owed `{srsj, manifest, data}` archive envelope shape
/// (srs#534/#546, srs-rust#937).
///
/// **Registry-only** — no runtime code path validates a `.srsj` document
/// against this schema. `srs_repository::srsj`'s codec already enforces the
/// two load-bearing parts more precisely than a generic JSON Schema pass
/// could: the `srsj` version-gate string is checked by hand against exactly
/// `"2"` ([R20], stricter than this schema's bare `{type:"string"}`, which
/// cannot express "reject an unrecognised value"), and `manifest` is
/// validated against [`MANIFEST_SCHEMA_ID`] once materialised into the tree
/// (the normal repository-load path every caller already goes through — see
/// `srs_repository::validation::validate_repository`). The one guarantee this
/// schema would add over that — rejecting a stray top-level envelope key
/// (`additionalProperties: false`) — `SrsjEnvelope` gets far more cheaply via
/// `#[serde(deny_unknown_fields)]` than by compiling and running a JSON
/// Schema validator on every `.srsj` open. Registered here (mirror synced,
/// `ALL_SCHEMA_IDS` entry, compiled validator) so `validate_by_id`/
/// `schema_source` work for any future or external consumer, matching how
/// every other schema in this registry is exposed — just not hard-wired into
/// the hot decode/encode path with no concrete need for it yet.
pub const SRSJ_ENVELOPE_SCHEMA_ID: &str =
    "https://srs.semanticops.com/schema/2.0/srsj-envelope.json";
pub const THEME_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/theme.json";
pub const TERM_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/term.json";
pub const VOCABULARY_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/vocabulary.json";
pub const LIFECYCLE_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/lifecycle.json";
pub const TYPE_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/type.json";
pub const VIEW_SCHEMA_ID: &str = "https://srs.semanticops.com/schema/2.0/view.json";

pub const ALL_SCHEMA_IDS: &[&str] = &[
    BLUEPRINT_SCHEMA_ID,
    CONTAINER_SCHEMA_ID,
    COMPOSITION_SCHEMA_ID,
    DOCUMENT_VIEW_OUTPUT_SCHEMA_ID,
    FIELD_SCHEMA_ID,
    MANIFEST_SCHEMA_ID,
    NOTE_SCHEMA_ID,
    PACKAGE_BUNDLE_SCHEMA_ID,
    PACKAGE_MANIFEST_SCHEMA_ID,
    PROTOCOL_SCHEMA_ID,
    RECORD_SCHEMA_ID,
    RELATION_SCHEMA_ID,
    RELATION_TYPE_SCHEMA_ID,
    RELATIONS_COLLECTION_SCHEMA_ID,
    SOURCE_DOCUMENT_META_SCHEMA_ID,
    SRSJ_ENVELOPE_SCHEMA_ID,
    STORED_CONTAINER_ENTRY_SCHEMA_ID,
    TERM_SCHEMA_ID,
    VOCABULARY_SCHEMA_ID,
    LIFECYCLE_SCHEMA_ID,
    THEME_SCHEMA_ID,
    TYPE_SCHEMA_ID,
    VIEW_SCHEMA_ID,
];

macro_rules! include_schema {
    ($filename:literal) => {
        include_str!(concat!("../schemas/2.0/", $filename))
    };
}

static SCHEMA_SOURCES: &[(&str, &str)] = &[
    (BLUEPRINT_SCHEMA_ID, include_schema!("blueprint.json")),
    (CONTAINER_SCHEMA_ID, include_schema!("container.json")),
    (COMPOSITION_SCHEMA_ID, include_schema!("composition.json")),
    (
        DOCUMENT_VIEW_OUTPUT_SCHEMA_ID,
        include_schema!("document-view-output.json"),
    ),
    (FIELD_SCHEMA_ID, include_schema!("field.json")),
    (MANIFEST_SCHEMA_ID, include_schema!("manifest.json")),
    (NOTE_SCHEMA_ID, include_schema!("note.json")),
    (
        PACKAGE_BUNDLE_SCHEMA_ID,
        include_schema!("package-bundle.json"),
    ),
    (
        PACKAGE_MANIFEST_SCHEMA_ID,
        include_schema!("package-manifest.json"),
    ),
    (PROTOCOL_SCHEMA_ID, include_schema!("protocol.json")),
    (RECORD_SCHEMA_ID, include_schema!("record.json")),
    (RELATION_SCHEMA_ID, include_schema!("relation.json")),
    (
        RELATION_TYPE_SCHEMA_ID,
        include_schema!("relation-type.json"),
    ),
    (
        RELATIONS_COLLECTION_SCHEMA_ID,
        include_schema!("relations-collection.json"),
    ),
    (
        SOURCE_DOCUMENT_META_SCHEMA_ID,
        include_schema!("source-document-meta.json"),
    ),
    (
        SRSJ_ENVELOPE_SCHEMA_ID,
        include_schema!("srsj-envelope.json"),
    ),
    (
        STORED_CONTAINER_ENTRY_SCHEMA_ID,
        include_schema!("stored-container-entry.json"),
    ),
    (TERM_SCHEMA_ID, include_schema!("term.json")),
    (VOCABULARY_SCHEMA_ID, include_schema!("vocabulary.json")),
    (LIFECYCLE_SCHEMA_ID, include_schema!("lifecycle.json")),
    (THEME_SCHEMA_ID, include_schema!("theme.json")),
    (TYPE_SCHEMA_ID, include_schema!("type.json")),
    (VIEW_SCHEMA_ID, include_schema!("view.json")),
];

/// Raw source text of a bundled schema by canonical id, for consumers that
/// need the schema document itself rather than a compiled validator (e.g. the
/// RFC-038 [R8] pairwise-discriminator standing check).
pub fn schema_source(schema_id: &str) -> Option<&'static str> {
    SCHEMA_SOURCES
        .iter()
        .find(|(id, _)| *id == schema_id)
        .map(|(_, src)| *src)
}

/// Names declared under a bundled schema's top-level `properties`.
fn declared_properties(schema_id: &str) -> Option<Vec<String>> {
    let src = schema_source(schema_id)?;
    let v: Value = serde_json::from_str(src).ok()?;
    let props = v.get("properties")?.as_object()?;
    Some(props.keys().cloned().collect())
}

#[derive(Debug, Error)]
pub enum SchemaError {
    #[error("schema id not registered: {0}")]
    UnknownSchemaId(String),

    #[error("instance does not declare $schema")]
    MissingDeclaredSchema,

    #[error("validation failed for schema {schema_id}: {errors}")]
    ValidationFailed { schema_id: String, errors: String },
}

pub type SchemaResult<T> = Result<T, SchemaError>;

/// One bundled schema, compiled on first use. Compiling all schemas up front
/// costs ~113 ms cold (srs-rust#1195); a command typically touches only a few.
struct CompiledEntry {
    schema_id: &'static str,
    src: &'static str,
    validator: OnceLock<Validator>,
}

impl CompiledEntry {
    fn validator(&self) -> &Validator {
        self.validator.get_or_init(|| {
            let schema_value: Value = serde_json::from_str(self.src)
                .unwrap_or_else(|e| panic!("srs-schema: failed to parse {}: {e}", self.schema_id));
            // Under JSON Schema 2020-12 `format` is an annotation unless the
            // validator opts in (srs-rust#1536). Assert `uuid` and `date-time`
            // only; `date` and `uri` stay annotations, as before.
            jsonschema::options()
                .should_validate_formats(true)
                .with_format("date", |_| true)
                .with_format("uri", |_| true)
                .build(&schema_value)
                .unwrap_or_else(|e| panic!("srs-schema: failed to compile {}: {e}", self.schema_id))
        })
    }
}

pub struct SchemaRegistry {
    entries: Vec<CompiledEntry>,
}

impl SchemaRegistry {
    fn build() -> Self {
        let entries = SCHEMA_SOURCES
            .iter()
            .map(|(schema_id, src)| CompiledEntry {
                schema_id,
                src,
                validator: OnceLock::new(),
            })
            .collect();
        SchemaRegistry { entries }
    }

    pub fn global() -> &'static Self {
        static INSTANCE: OnceLock<SchemaRegistry> = OnceLock::new();
        INSTANCE.get_or_init(SchemaRegistry::build)
    }

    pub fn schema_ids(&self) -> &[&'static str] {
        ALL_SCHEMA_IDS
    }

    pub fn validate_by_id(&self, schema_id: &str, value: &Value) -> SchemaResult<()> {
        let entry = self
            .entries
            .iter()
            .find(|e| e.schema_id == schema_id)
            .ok_or_else(|| SchemaError::UnknownSchemaId(schema_id.to_string()))?;

        let errors: Vec<String> = entry
            .validator()
            .iter_errors(value)
            .map(|e| format!("[{}] {}", e.instance_path, e))
            .collect();
        if !errors.is_empty() {
            return Err(SchemaError::ValidationFailed {
                schema_id: schema_id.to_string(),
                errors: errors.join("; "),
            });
        }
        Ok(())
    }

    /// The top-level keys of `value` that `schema_id` does not declare as
    /// `properties`, sorted. Empty when the schema is unknown, declares no
    /// `properties`, or `value` is not an object.
    pub fn unknown_top_level_keys(&self, schema_id: &str, value: &Value) -> Vec<String> {
        let Some(declared) = declared_properties(schema_id) else {
            return Vec::new();
        };
        let Some(obj) = value.as_object() else {
            return Vec::new();
        };
        let mut keys: Vec<String> = obj
            .keys()
            .filter(|k| !declared.iter().any(|d| d == *k))
            .cloned()
            .collect();
        keys.sort();
        keys
    }

    /// RFC-038 Revision 18 [R7] (srs-programme decision ba478783): validate an
    /// instance-layer object, tolerating unrecognised top-level keys. Returns the
    /// unrecognised keys (sorted) when they are the only violation. Any other
    /// violation, including a nested unrecognised key or a wrong value of a known
    /// key, stays the error of a strict validation. The schema itself stays
    /// `additionalProperties: false`; the tolerance lives here, in the reader.
    pub fn validate_tolerating_unknown_keys(
        &self,
        schema_id: &str,
        value: &Value,
    ) -> SchemaResult<Vec<String>> {
        let strict = self.validate_by_id(schema_id, value);
        let Err(strict_err) = strict else {
            return Ok(Vec::new());
        };
        let unknown = self.unknown_top_level_keys(schema_id, value);
        if unknown.is_empty() {
            return Err(strict_err);
        }
        let mut stripped = value.clone();
        if let Some(obj) = stripped.as_object_mut() {
            for k in &unknown {
                obj.remove(k);
            }
        }
        match self.validate_by_id(schema_id, &stripped) {
            Ok(()) => Ok(unknown),
            Err(_) => Err(strict_err),
        }
    }

    pub fn validate_declared_schema(&self, value: &Value) -> SchemaResult<&'static str> {
        let declared = value
            .get("$schema")
            .and_then(|v| v.as_str())
            .ok_or(SchemaError::MissingDeclaredSchema)?;

        let entry = self
            .entries
            .iter()
            .find(|e| e.schema_id == declared)
            .ok_or_else(|| SchemaError::UnknownSchemaId(declared.to_string()))?;

        let errors: Vec<String> = entry
            .validator()
            .iter_errors(value)
            .map(|e| format!("[{}] {}", e.instance_path, e))
            .collect();
        if !errors.is_empty() {
            return Err(SchemaError::ValidationFailed {
                schema_id: entry.schema_id.to_string(),
                errors: errors.join("; "),
            });
        }
        Ok(entry.schema_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_bundled_schema_parses_and_compiles() {
        for entry in &SchemaRegistry::global().entries {
            entry.validator();
        }
    }

    #[test]
    fn registry_builds_and_has_all_schema_ids() {
        let reg = SchemaRegistry::global();
        // 22: typed-record.json removed (Tier-1 retirement, srs#448/srs-rust#888),
        // federation-{events,registry}.json removed (srs-rust#878/#912), and
        // revisions.json removed (rfc-decision-2a1e1590, srs-rust#866);
        // srsj-envelope.json added (srs#534/#546, srs-rust#937);
        // stored-container-entry.json added (RFC-051, srs#949).
        assert_eq!(reg.schema_ids().len(), 23);
        for id in ALL_SCHEMA_IDS {
            assert!(reg.schema_ids().contains(id), "missing: {id}");
        }
    }

    #[test]
    fn unknown_top_level_key_is_tolerated_and_named() {
        let reg = SchemaRegistry::global();
        let note = json!({
            "$schema": NOTE_SCHEMA_ID,
            "instanceId": "00000000-0000-4000-8000-000000000001",
            "sections": [{"name": "body", "content": "Hello"}],
            "x-thirdParty": 1
        });
        assert!(reg.validate_by_id(NOTE_SCHEMA_ID, &note).is_err());
        assert_eq!(
            reg.validate_tolerating_unknown_keys(NOTE_SCHEMA_ID, &note)
                .unwrap(),
            vec!["x-thirdParty".to_string()]
        );
    }

    #[test]
    fn unknown_key_does_not_excuse_another_violation() {
        let reg = SchemaRegistry::global();
        let note = json!({
            "$schema": NOTE_SCHEMA_ID,
            "instanceId": "00000000-0000-4000-8000-000000000001",
            "x-thirdParty": 1
        });
        assert!(reg
            .validate_tolerating_unknown_keys(NOTE_SCHEMA_ID, &note)
            .is_err());
    }

    #[test]
    fn valid_note_passes() {
        let reg = SchemaRegistry::global();
        let note = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/note.json",
            "instanceId": "00000000-0000-4000-8000-000000000001",
            "sections": [{"name": "body", "content": "Hello"}]
        });
        reg.validate_by_id(NOTE_SCHEMA_ID, &note).unwrap();
    }

    #[test]
    fn non_uuid_instance_id_is_an_error() {
        // srs-rust#1536: `format: uuid` is asserted, not an annotation.
        let reg = SchemaRegistry::global();
        let note = json!({
            "$schema": NOTE_SCHEMA_ID,
            "instanceId": "f-1",
            "sections": [{"name": "body", "content": "Hello"}]
        });
        let err = reg.validate_by_id(NOTE_SCHEMA_ID, &note).unwrap_err();
        assert!(err.to_string().contains("uuid"), "got: {err}");
    }

    #[test]
    fn non_date_time_value_is_an_error() {
        let reg = SchemaRegistry::global();
        let note = json!({
            "$schema": NOTE_SCHEMA_ID,
            "instanceId": "00000000-0000-4000-8000-000000000001",
            "sections": [{"name": "body", "content": "Hello"}],
            "createdAt": "yesterday"
        });
        let err = reg.validate_by_id(NOTE_SCHEMA_ID, &note).unwrap_err();
        assert!(err.to_string().contains("date-time"), "got: {err}");
    }

    #[test]
    fn note_missing_sections_fails() {
        let reg = SchemaRegistry::global();
        let note = json!({
            "instanceId": "00000000-0000-4000-8000-000000000001"
        });
        assert!(reg.validate_by_id(NOTE_SCHEMA_ID, &note).is_err());
    }

    #[test]
    fn valid_record_passes() {
        let reg = SchemaRegistry::global();
        let record = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/record.json",
            "instanceId": "00000000-0000-4000-8000-000000000002",
            "typeId": "00000000-0000-4000-8000-000000000003",
            "typeVersion": 1,
            "typeNamespace": "test.ns",
            "typeName": "test-type",
            "fieldValues": {"title": "x"}
        });
        reg.validate_by_id(RECORD_SCHEMA_ID, &record).unwrap();
    }

    #[test]
    fn record_missing_type_namespace_fails() {
        let reg = SchemaRegistry::global();
        let record = json!({
            "instanceId": "00000000-0000-4000-8000-000000000002",
            "typeId": "00000000-0000-4000-8000-000000000003",
            "typeVersion": 1,
            "fieldValues": []
        });
        assert!(reg.validate_by_id(RECORD_SCHEMA_ID, &record).is_err());
    }

    #[test]
    fn validate_declared_schema_uses_dollar_schema_field() {
        let reg = SchemaRegistry::global();
        let note = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/note.json",
            "instanceId": "00000000-0000-4000-8000-000000000001",
            "sections": [{"name": "body", "content": "Hello"}]
        });
        let schema_id = reg.validate_declared_schema(&note).unwrap();
        assert_eq!(schema_id, NOTE_SCHEMA_ID);
    }

    #[test]
    fn missing_dollar_schema_returns_error() {
        let reg = SchemaRegistry::global();
        let val = json!({"instanceId": "00000000-0000-4000-8000-000000000001", "sections": []});
        assert!(matches!(
            reg.validate_declared_schema(&val),
            Err(SchemaError::MissingDeclaredSchema)
        ));
    }

    #[test]
    fn unknown_schema_id_returns_error() {
        let reg = SchemaRegistry::global();
        let val = json!({});
        assert!(matches!(
            reg.validate_by_id("https://example.com/unknown.json", &val),
            Err(SchemaError::UnknownSchemaId(_))
        ));
    }

    #[test]
    fn valid_blueprint_passes() {
        let reg = SchemaRegistry::global();
        let bp = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/blueprint.json",
            "id": "00000000-0000-4000-8000-000000000030",
            "namespace": "test",
            "name": "test-blueprint",
            "version": 1,
            "description": "A test blueprint",
            "rootTypes": [{"typeId": "00000000-0000-4000-8000-000000000031", "typeVersion": 1}],
            "createdAt": "2026-01-01T00:00:00Z"
        });
        reg.validate_by_id(BLUEPRINT_SCHEMA_ID, &bp).unwrap();
    }

    #[test]
    fn valid_field_passes() {
        let reg = SchemaRegistry::global();
        let field = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/field.json",
            "id": "00000000-0000-4000-8000-000000000010",
            "namespace": "test",
            "name": "summary",
            "version": 1,
            "description": "A short summary",
            "aiGuidance": {"purpose": "captures the summary"},
            "fieldType": {"datatype": "string", "format": "markdown"},
            "createdAt": "2026-01-01T00:00:00Z"
        });
        reg.validate_by_id(FIELD_SCHEMA_ID, &field).unwrap();
    }

    #[test]
    fn valid_type_passes() {
        let reg = SchemaRegistry::global();
        let t = json!({
            "$schema": "https://srs.semanticops.com/schema/2.0/type.json",
            "id": "00000000-0000-4000-8000-000000000020",
            "namespace": "test",
            "name": "decision",
            "version": 1,
            "description": "A decision record type",
            "fields": [
                {"fieldId": "00000000-0000-4000-8000-000000000010", "order": 0, "required": true}
            ],
            "createdAt": "2026-01-01T00:00:00Z"
        });
        reg.validate_by_id(TYPE_SCHEMA_ID, &t).unwrap();
    }
}
