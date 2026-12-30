use crate::extensions::registry::is_uuid_text;
use serde::{Deserialize, Serialize};

pub use super::source_reference::{SourceReference, SourceType};

/// A flat relation record as stored in `relations-collection.json`.
///
/// Shape matches the `relations-collection.json` schema exactly.
/// The schema stays `additionalProperties: false`; an unrecognised top-level key is
/// carried in `extra` and reported as a warning by the reader (RFC-038 Revision 18
/// [R7], decision ba478783).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Relation {
    #[serde(default)]
    pub relation_id: String,
    pub relation_type: String,
    pub source_instance_id: String,
    /// RFC-062 [R1]: the repository holding the source instance; absent = the holder.
    /// Never compare `source_instance_id` alone: read the end with [`Relation::source_end`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_repository_id: Option<String>,
    pub target_instance_id: String,
    /// RFC-062 [R1]: the repository holding the target instance; see `source_repository_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_repository_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// RFC-046: creator, stamped from the session actor; see `Record::created_by`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<super::actor::Actor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    // SourceReference omits deny_unknown_fields intentionally (forward-compat);
    // Relation's own deny_unknown_fields does not propagate into nested items.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_refs: Option<Vec<SourceReference>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<serde_json::Value>,
    /// Unrecognised top-level keys, carried through every write.
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

/// One end of a relation read as an Address (RFC-062 [R1], [R9]): the instance id together
/// with the repository holding it. Two ends are the same endpoint only when both agree, so
/// the other repository's X never equals the local X.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelationEnd<'a> {
    /// `None` = local. A foreign repository id is lower-cased, since ids compare without
    /// regard to case.
    pub repository_id: Option<String>,
    pub instance_id: &'a str,
}

impl<'a> RelationEnd<'a> {
    fn read(repository_id: &Option<String>, instance_id: &'a str, holder: &str) -> Self {
        Self {
            repository_id: repository_id
                .as_deref()
                .filter(|r| !r.eq_ignore_ascii_case(holder))
                .map(str::to_ascii_lowercase),
            instance_id,
        }
    }

    pub fn is_foreign(&self) -> bool {
        self.repository_id.is_some()
    }

    /// The instance id when this end is local, else `None`.
    pub fn local(&self) -> Option<&'a str> {
        (!self.is_foreign()).then_some(self.instance_id)
    }

    /// Whether this end is the holder's instance `id`.
    pub fn is_local(&self, id: &str) -> bool {
        self.local() == Some(id)
    }

    /// Whether this end is foreign and one of its two ids is not a UUID ([R1]). A local end
    /// has the holder's instance set to check it against.
    pub fn is_malformed(&self) -> bool {
        self.repository_id
            .as_deref()
            .is_some_and(|r| !is_uuid_text(r) || !is_uuid_text(self.instance_id))
    }
}

/// How a message names an end: the instance id, and the repository when it is not the holder.
impl std::fmt::Display for RelationEnd<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.repository_id {
            Some(repository) => write!(f, "{} in repository {repository}", self.instance_id),
            None => f.write_str(self.instance_id),
        }
    }
}

/// The endpoint tests of RFC-062, in one place ([R9]). `holder` is the `repositoryId` of the
/// repository whose `relations/` tree contains the relation.
impl Relation {
    pub fn source_end(&self, holder: &str) -> RelationEnd<'_> {
        RelationEnd::read(&self.source_repository_id, &self.source_instance_id, holder)
    }

    pub fn target_end(&self, holder: &str) -> RelationEnd<'_> {
        RelationEnd::read(&self.target_repository_id, &self.target_instance_id, holder)
    }

    /// The end in another repository, if any (the first of two, which [R2] forbids).
    pub fn foreign_end(&self, holder: &str) -> Option<RelationEnd<'_>> {
        [self.source_end(holder), self.target_end(holder)]
            .into_iter()
            .find(RelationEnd::is_foreign)
    }

    /// [R9]: whether one end is the holder's instance `id`.
    pub fn is_incident_to(&self, holder: &str, id: &str) -> bool {
        self.source_end(holder).is_local(id) || self.target_end(holder).is_local(id)
    }

    /// Whether both relations state the same edge: type and both Addresses.
    pub fn same_edge(&self, other: &Relation, holder: &str) -> bool {
        self.relation_type == other.relation_type
            && self.source_end(holder) == other.source_end(holder)
            && self.target_end(holder) == other.target_end(holder)
    }

    /// [R3], [R8]: write every repository id equal to `repository_id` as absent.
    pub fn clear_repository_id(&mut self, repository_id: &str) {
        for id in [
            &mut self.source_repository_id,
            &mut self.target_repository_id,
        ] {
            if id
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case(repository_id))
            {
                *id = None;
            }
        }
    }
}

/// The top-level relations collection file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationsCollection {
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub relations: Vec<Relation>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relation_roundtrips_json() {
        let r = Relation {
            source_repository_id: None,
            target_repository_id: None,
            created_by: None,
            relation_id: "d0000001-0000-4000-a000-000000000001".to_string(),
            relation_type: "precedes".to_string(),
            source_instance_id: "aaaa0001-0000-4000-a000-000000000001".to_string(),
            target_instance_id: "aaaa0002-0000-4000-a000-000000000002".to_string(),
            created_at: Some("2026-05-29T00:00:00Z".to_string()),
            notes: None,
            source_refs: None,
            meta: None,
            extra: Default::default(),
        };
        let json = serde_json::to_string(&r).unwrap();
        let parsed: Relation = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, r);
    }

    #[test]
    fn r1_an_end_is_foreign_only_when_another_repository_is_named_whatever_the_case() {
        const H: &str = "1782aaaa-0000-4000-8000-00000000000a";
        const O: &str = "1782bbbb-0000-4000-8000-00000000000b";
        let mut r: Relation = serde_json::from_value(serde_json::json!({
            "relationType": "derived-from", "sourceInstanceId": "x", "targetInstanceId": "x"
        }))
        .unwrap();
        assert!(r.target_end(H).is_local("x") && r.foreign_end(H).is_none());
        // The holder's own id, in any case, is local.
        r.target_repository_id = Some(H.to_ascii_uppercase());
        assert!(r.target_end(H).is_local("x") && r.is_incident_to(H, "x"));
        r.source_repository_id = Some(H.into());
        r.target_repository_id = Some(O.to_ascii_uppercase());
        let end = r.foreign_end(H).unwrap();
        assert_eq!(
            (end.repository_id.as_deref(), end.instance_id),
            (Some(O), "x")
        );
        assert!(!end.is_local("x"), "O:x is not the local x");
        assert!(r.is_incident_to(H, "x"), "through its local source");
        // Seen from O, the same relation has its target local.
        assert!(r.target_end(O).is_local("x") && r.source_end(O).is_foreign());
        r.clear_repository_id(H);
        assert_eq!(r.source_repository_id, None);
        assert!(r.target_repository_id.is_some());
    }

    #[test]
    fn relation_unknown_field_is_carried() {
        let json = r#"{
            "relationId": "d0000001-0000-4000-a000-000000000001",
            "relationType": "precedes",
            "sourceInstanceId": "aaaa0001-0000-4000-a000-000000000001",
            "targetInstanceId": "aaaa0002-0000-4000-a000-000000000002",
            "createdAt": "2026-05-29T00:00:00Z",
            "unknownField": "bad"
        }"#;
        // RFC-038 Revision 18 [R7] (decision ba478783): carried, never fatal.
        let rel: Relation = serde_json::from_str(json).unwrap();
        assert_eq!(
            rel.extra.get("unknownField"),
            Some(&serde_json::json!("bad"))
        );
        let back = serde_json::to_value(&rel).unwrap();
        assert_eq!(back["unknownField"], "bad");
    }

    #[test]
    fn relations_collection_parses_array() {
        let json = r#"{
            "$schema": "https://srs.semanticops.com/schema/2.0/relations-collection.json",
            "relations": [
                {
                    "relationId": "d0000001-0000-4000-a000-000000000001",
                    "relationType": "precedes",
                    "sourceInstanceId": "aaaa0001-0000-4000-a000-000000000001",
                    "targetInstanceId": "aaaa0002-0000-4000-a000-000000000002"
                }
            ]
        }"#;
        let coll: RelationsCollection = serde_json::from_str(json).unwrap();
        assert_eq!(coll.relations.len(), 1);
        assert_eq!(coll.relations[0].relation_type, "precedes");
    }

    #[test]
    fn relation_with_optional_schema_fields_parses() {
        let json = r#"{
            "relationId": "d0000001-0000-4000-a000-000000000001",
            "relationType": "precedes",
            "sourceInstanceId": "aaaa0001-0000-4000-a000-000000000001",
            "targetInstanceId": "aaaa0002-0000-4000-a000-000000000002",
            "sourceRefs": [{
                "sourceType": "repository-document",
                "sourceId": "doc-1"
            }],
            "meta": {"k":"v"}
        }"#;
        let relation: Relation = serde_json::from_str(json).unwrap();
        assert!(relation.source_refs.is_some());
    }

    /// Regression test for srs-rust#1022: `assertedBy`, `confidence`,
    /// `status`, `validFrom`, `validUntil` were removed from the canonical schema by srs#441
    /// (as were `sourceRepositoryId`/`targetRepositoryId`, which RFC-062 brought back)
    /// but survived on the Rust struct — so `srs relation create` accepted
    /// them at parse time and only failed later, at the repository's schema
    /// gate, with a confusing "Additional properties are not allowed" error.
    /// Now the authoring surface itself rejects them, matching what it can
    /// actually persist.
    #[test]
    fn relation_carries_fields_removed_by_srs_441() {
        for field in [
            r#""assertedBy": "human""#,
            r#""confidence": 0.8"#,
            r#""status": "active""#,
            r#""validFrom": "2026-01-01T00:00:00Z""#,
            r#""validUntil": "2026-12-31T00:00:00Z""#,
        ] {
            let json = format!(
                r#"{{
                    "relationId": "d0000001-0000-4000-a000-000000000001",
                    "relationType": "precedes",
                    "sourceInstanceId": "aaaa0001-0000-4000-a000-000000000001",
                    "targetInstanceId": "aaaa0002-0000-4000-a000-000000000002",
                    {field}
                }}"#
            );
            // Removed from the schema by srs#441, so no longer a known key: it is an
            // unrecognised top-level key, carried with a warning by the reader (Rev 18).
            let rel: Relation = serde_json::from_str(&json).unwrap();
            assert_eq!(
                rel.extra.len(),
                1,
                "{field} must be carried as an unrecognised key"
            );
        }
    }

    /// Struct/schema property-parity guard (srs-rust#777 pattern). Exhaustive
    /// destructure: the compiler forces this test to be touched the moment
    /// `Relation` gains or loses a field, so the property lists below cannot
    /// silently drift the way the removed fields above did.
    ///
    /// Compared against `RELATIONS_COLLECTION_SCHEMA_ID`'s embedded `Relation`
    /// def — the schema `schema_validate_relation` (srs-repository) actually
    /// enforces at create time today, per its own code comment. The standalone
    /// `relation.json` mirror (`RELATION_SCHEMA_ID`) additionally requires
    /// `$schema`, which `Relation` has no field for yet — that gap is tracked
    /// separately as srs-rust#1021 and is out of scope here.
    #[test]
    fn relation_struct_matches_relations_collection_relation_def_property_set() {
        let sample = Relation {
            source_repository_id: None,
            target_repository_id: None,
            created_by: None,
            relation_id: "d0000001-0000-4000-a000-000000000001".to_string(),
            relation_type: "precedes".to_string(),
            source_instance_id: "aaaa0001-0000-4000-a000-000000000001".to_string(),
            target_instance_id: "aaaa0002-0000-4000-a000-000000000002".to_string(),
            created_at: None,
            notes: None,
            source_refs: None,
            meta: None,
            extra: Default::default(),
        };
        let Relation {
            created_by: _,
            source_repository_id: _,
            target_repository_id: _,
            relation_id: _,
            relation_type: _,
            source_instance_id: _,
            target_instance_id: _,
            created_at: _,
            notes: _,
            source_refs: _,
            meta: _,
            extra: _,
        } = sample;

        srs_schema::conformance::assert_property_parity(
            srs_schema::RELATIONS_COLLECTION_SCHEMA_ID,
            Some("Relation"),
            &[
                "relationId",
                "relationType",
                "sourceInstanceId",
                "targetInstanceId",
            ],
            &["createdAt", "notes", "sourceRefs", "meta"],
        )
        .unwrap_or_else(|report| {
            panic!("Relation vs relations-collection.json Relation def: {report}")
        });
        // The live carrier: `$schema` is handled by the store, not a struct field (#1021).
        srs_schema::conformance::assert_property_parity(
            srs_schema::RELATION_SCHEMA_ID,
            None,
            &[
                "$schema",
                "relationId",
                "relationType",
                "sourceInstanceId",
                "targetInstanceId",
            ],
            &[
                "createdAt",
                "sourceRepositoryId",
                "targetRepositoryId",
                "createdBy",
                "notes",
                "sourceRefs",
                "meta",
            ],
        )
        .unwrap_or_else(|report| panic!("Relation vs relation.json: {report}"));
    }
}
