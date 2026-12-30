use crate::types::relation::Relation;
use crate::types::relation_type_definition::{RelationTypeDefinition, RelationTypeStatus};
use std::collections::{HashMap, HashSet};

/// Context required to validate a relation against the effective installed definitions.
pub struct RelationValidationContext<'a> {
    /// The holder's `repositoryId`: decides which ends are local (RFC-062 [R1]).
    pub repository_id: &'a str,
    /// All installed relation type definitions in the effective package set.
    pub definitions: &'a [RelationTypeDefinition],
    /// All known instance IDs in the repository. Used for E2 endpoint checks.
    pub known_instance_ids: &'a HashSet<String>,
    /// Maps instanceId → `typeId` for Tier-2 Records (the bound Type, srs-rust#910's
    /// semanticObjectType collapse — srs#372/#383/#524, `rfc-decision-c8704763`). A
    /// Tier-0 Note has no Type binding and is absent from this map; `requireSameType`
    /// is skipped whenever either endpoint is absent.
    pub instance_type_ids: &'a HashMap<String, String>,
}

/// A single relation validation error.
#[derive(Debug, Clone, PartialEq)]
pub struct RelationValidationError {
    pub relation_id: String,
    pub code: RelationValidationCode,
    pub message: String,
}

/// The error code classifying which invariant was violated.
#[derive(Debug, Clone, PartialEq)]
pub enum RelationValidationCode {
    /// E1: relation type could not be resolved.
    E1UnknownRelationType,
    /// E1: relation type is retired — does not resolve even for reads.
    E1RetiredRelationType,
    /// E1: relation type is deprecated/tombstone and a write was attempted.
    E1WriteRejected,
    /// E1: two definitions share the same relationType but differ in id/version/content.
    E1Conflict,
    /// E2: source or target instance ID is not known in the repository.
    E2UnknownEndpoint,
    /// E3: irreflexive constraint — source and target are the same instance.
    E3Irreflexive,
    /// E4: `requireSameType` violated — source and target resolve to different Types.
    E4TypeConstraint,
    /// RFC-062 [R2]: both ends are in other repositories.
    RelationNotLocal,
    /// RFC-062 [R1]: an id at the foreign end is not a UUID, so it can name nothing.
    ForeignIdMalformed,
}

impl RelationValidationCode {
    /// The stable kebab-case identifier clients key on (one spelling per code).
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::E1UnknownRelationType => "relation-type-unknown",
            Self::E1RetiredRelationType => "relation-type-retired",
            Self::E1WriteRejected => "relation-type-write-rejected",
            Self::E1Conflict => "relation-type-conflict",
            Self::E2UnknownEndpoint => "relation-endpoint-unknown",
            Self::E3Irreflexive => "relation-irreflexive",
            Self::E4TypeConstraint => "relation-type-constraint",
            Self::RelationNotLocal => "relation-not-local",
            Self::ForeignIdMalformed => "relation-foreign-id-malformed",
        }
    }
}

/// Validate a single relation against the context.
///
/// Returns `Ok(())` if all checks pass, or `Err(Vec<RelationValidationError>)` listing
/// every violated invariant.
pub fn validate_relation(
    relation: &Relation,
    ctx: &RelationValidationContext,
    is_write: bool,
) -> Result<(), Vec<RelationValidationError>> {
    let mut errors: Vec<RelationValidationError> = Vec::new();

    let source = relation.source_end(ctx.repository_id);
    let target = relation.target_end(ctx.repository_id);

    // RFC-062 [R2] — at most one end may be in another repository. First, so a write reports
    // it before anything else ([R6]).
    if source.is_foreign() && target.is_foreign() {
        errors.push(RelationValidationError {
            relation_id: relation.relation_id.clone(),
            code: RelationValidationCode::RelationNotLocal,
            message: format!(
                "relation-not-local: relation '{}' has both ends in other repositories; one end \
                 must be an instance of the repository that holds it (RFC-062 [R2])",
                relation.relation_id
            ),
        });
    }

    // RFC-062 [R1] — no repository's instance set can catch a bad id at a foreign end ([R4]).
    for (role, end) in [("source", &source), ("target", &target)] {
        if end.is_malformed() {
            errors.push(RelationValidationError {
                relation_id: relation.relation_id.clone(),
                code: RelationValidationCode::ForeignIdMalformed,
                message: format!(
                    "relation-foreign-id-malformed: the {role} of relation '{}' is '{}' in \
                     repository '{}'; both must be UUIDs (RFC-062 [R1])",
                    relation.relation_id,
                    end.instance_id,
                    end.repository_id.as_deref().unwrap_or_default()
                ),
            });
        }
    }

    // E1 — resolve relationType
    let definition = resolve_definition(relation, ctx, is_write, &mut errors);

    // E2 — a local end must exist in known_instance_ids; a foreign end is never checked
    // against the holder's instance set (RFC-062 [R4])
    for (role, end) in [("source", &source), ("target", &target)] {
        if let Some(id) = end.local() {
            if !ctx.known_instance_ids.contains(id) {
                errors.push(RelationValidationError {
                    relation_id: relation.relation_id.clone(),
                    code: RelationValidationCode::E2UnknownEndpoint,
                    message: format!("E2: {role} instance '{id}' not found in repository"),
                });
            }
        }
    }

    // E3 + E4 only apply when we have a resolved definition
    if let Some(def) = definition {
        // E3 — irreflexive, by Address equality (RFC-062 [R5])
        if def.is_irreflexive() && source == target {
            errors.push(RelationValidationError {
                relation_id: relation.relation_id.clone(),
                code: RelationValidationCode::E3Irreflexive,
                message: format!(
                    "E3: relation type '{}' is irreflexive but source == target ('{}') ",
                    relation.relation_type, relation.source_instance_id
                ),
            });
        }

        // E4 — semantic object type constraints
        // (RFC-062 [R5]: with a foreign end it is a warning, and needs the end resolved)
        if !source.is_foreign() && !target.is_foreign() {
            validate_e4(relation, def, ctx, &mut errors);
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// RFC-006 V5 step 1: a retired definition does not hold its key, so when a live
/// definition shares the key the retired ones are set aside before resolution. A key
/// with only retired definitions keeps them, so E1 still reports it as retired.
fn drop_retired_when_live_exists(matching: &mut Vec<&RelationTypeDefinition>) {
    let retired =
        |d: &&RelationTypeDefinition| matches!(d.status, Some(RelationTypeStatus::Retired));
    if matching.iter().any(|d| !retired(d)) {
        matching.retain(|d| !retired(d));
    }
}

/// Resolves the relationType against the definition list, emitting E1 errors as needed.
/// Returns the resolved definition if it was found and usable.
fn resolve_definition<'a>(
    relation: &Relation,
    ctx: &RelationValidationContext<'a>,
    is_write: bool,
    errors: &mut Vec<RelationValidationError>,
) -> Option<&'a RelationTypeDefinition> {
    let mut matching: Vec<&RelationTypeDefinition> = ctx
        .definitions
        .iter()
        .filter(|d| d.key == relation.relation_type)
        .collect();
    drop_retired_when_live_exists(&mut matching);

    match matching.len() {
        0 => {
            errors.push(RelationValidationError {
                relation_id: relation.relation_id.clone(),
                code: RelationValidationCode::E1UnknownRelationType,
                message: format!(
                    "E1: relation type '{}' is not installed in the package",
                    relation.relation_type
                ),
            });
            None
        }
        1 => {
            let def = matching[0];
            // Retired never resolves
            if matches!(def.status, Some(RelationTypeStatus::Retired)) {
                errors.push(RelationValidationError {
                    relation_id: relation.relation_id.clone(),
                    code: RelationValidationCode::E1RetiredRelationType,
                    message: format!(
                        "E1: relation type '{}' is retired and does not resolve",
                        relation.relation_type
                    ),
                });
                return None;
            }
            // Deprecated/tombstone reject writes
            if is_write {
                let rejects_write = matches!(
                    def.status,
                    Some(RelationTypeStatus::Deprecated) | Some(RelationTypeStatus::Tombstone)
                );
                if rejects_write {
                    let status_str = match &def.status {
                        Some(RelationTypeStatus::Deprecated) => "deprecated",
                        Some(RelationTypeStatus::Tombstone) => "tombstone",
                        _ => "unknown",
                    };
                    errors.push(RelationValidationError {
                        relation_id: relation.relation_id.clone(),
                        code: RelationValidationCode::E1WriteRejected,
                        message: format!(
                            "E1: relation type '{}' is {} — new writes are rejected",
                            relation.relation_type, status_str
                        ),
                    });
                    return None;
                }
            }
            Some(def)
        }
        _ => {
            // Multiple definitions with same relationType — check if they are identical (coalesce)
            // or truly conflicting.
            let first = matching[0];
            let all_identical = matching.iter().all(|d| {
                d.id == first.id && d.version == first.version && d.namespace == first.namespace
            });
            if all_identical {
                // Coalesce: treat as a single canonical definition
                Some(first)
            } else {
                errors.push(RelationValidationError {
                    relation_id: relation.relation_id.clone(),
                    code: RelationValidationCode::E1Conflict,
                    message: format!(
                        "E1: relation type '{}' has conflicting definitions (different id/version/content)",
                        relation.relation_type
                    ),
                });
                None
            }
        }
    }
}

/// Validates that `relation_type` can be used for a new write given the installed `definitions`.
///
/// This is the E1-only fast-path for services that need to reject a bad relation type *before*
/// writing any record. Returns `Ok(())` when the type is installed and accepts new writes.
/// The `relation_id` in the returned error is always empty — no relation has been created yet.
pub fn validate_relation_type_for_write(
    definitions: &[RelationTypeDefinition],
    relation_type: &str,
) -> Result<(), RelationValidationError> {
    let mut matching: Vec<&RelationTypeDefinition> = definitions
        .iter()
        .filter(|d| d.key == relation_type)
        .collect();
    drop_retired_when_live_exists(&mut matching);

    let mk_err = |code: RelationValidationCode, message: String| RelationValidationError {
        relation_id: String::new(),
        code,
        message,
    };

    match matching.len() {
        0 => Err(mk_err(
            RelationValidationCode::E1UnknownRelationType,
            format!(
                "E1: relation type '{}' is not installed in the package",
                relation_type
            ),
        )),
        1 => {
            let def = matching[0];
            if matches!(def.status, Some(RelationTypeStatus::Retired)) {
                return Err(mk_err(
                    RelationValidationCode::E1RetiredRelationType,
                    format!(
                        "E1: relation type '{}' is retired and does not resolve",
                        relation_type
                    ),
                ));
            }
            if matches!(
                def.status,
                Some(RelationTypeStatus::Deprecated) | Some(RelationTypeStatus::Tombstone)
            ) {
                let status_str = match &def.status {
                    Some(RelationTypeStatus::Deprecated) => "deprecated",
                    Some(RelationTypeStatus::Tombstone) => "tombstone",
                    _ => "unknown",
                };
                return Err(mk_err(
                    RelationValidationCode::E1WriteRejected,
                    format!(
                        "E1: relation type '{}' is {} — new writes are rejected",
                        relation_type, status_str
                    ),
                ));
            }
            Ok(())
        }
        _ => {
            let first = matching[0];
            let all_identical = matching.iter().all(|d| {
                d.id == first.id && d.version == first.version && d.namespace == first.namespace
            });
            if all_identical {
                Ok(())
            } else {
                Err(mk_err(
                    RelationValidationCode::E1Conflict,
                    format!(
                        "E1: relation type '{}' has conflicting definitions (different id/version/content)",
                        relation_type
                    ),
                ))
            }
        }
    }
}

fn validate_e4(
    relation: &Relation,
    def: &RelationTypeDefinition,
    ctx: &RelationValidationContext,
    errors: &mut Vec<RelationValidationError>,
) {
    // requireSameType (srs-rust#910: semanticObjectType collapse, srs#372/#383/#524).
    // allowedSourceTypes/allowedTargetTypes retired with it — both were keyed on the
    // same retired semanticObjectType string and, per #372, could never fire against
    // a schema-conforming Record/Note in the first place.
    if def.require_same_type.unwrap_or(false) {
        if let (Some(src_type), Some(tgt_type)) = (
            ctx.instance_type_ids.get(&relation.source_instance_id),
            ctx.instance_type_ids.get(&relation.target_instance_id),
        ) {
            if src_type != tgt_type {
                errors.push(RelationValidationError {
                    relation_id: relation.relation_id.clone(),
                    code: RelationValidationCode::E4TypeConstraint,
                    message: format!(
                        "E4: relation type '{}' requires same type but source is '{}' and target is '{}'",
                        relation.relation_type, src_type, tgt_type
                    ),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::relation_type_definition::RelationTypeCategory;

    fn make_def(relation_type: &str) -> RelationTypeDefinition {
        RelationTypeDefinition {
            schema: None,
            id: "f7a8b9c0-d1e2-4f3a-8b4c-5d6e7f8a9b0c".to_string(),
            version: 1,
            key: relation_type.to_string(),
            namespace: "com.semanticops.srs".to_string(),
            label: "Test".to_string(),
            description: "desc".to_string(),
            category: RelationTypeCategory::Sequence,
            created_at: "2026-05-29T00:00:00Z".to_string(),
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            status: None,
            updated_at: None,
            meta: None,
        }
    }

    /// srs-rust#1476, RFC-006 V5 step 1: a retired definition does not hold its key.
    #[test]
    fn retired_definition_does_not_shadow_live_one_for_write() {
        let mut retired = make_def("reused");
        retired.status = Some(RelationTypeStatus::Retired);
        let mut live = make_def("reused");
        live.id = "11111111-d1e2-4f3a-8b4c-5d6e7f8a9b0c".to_string();
        assert!(validate_relation_type_for_write(&[retired.clone(), live], "reused").is_ok());
        let err = validate_relation_type_for_write(&[retired], "reused").unwrap_err();
        assert_eq!(err.code, RelationValidationCode::E1RetiredRelationType);
    }

    fn make_relation(rel_type: &str, src: &str, tgt: &str) -> Relation {
        Relation {
            source_repository_id: None,
            target_repository_id: None,
            created_by: None,
            relation_id: "r0000001-0000-4000-a000-000000000001".to_string(),
            relation_type: rel_type.to_string(),
            source_instance_id: src.to_string(),
            target_instance_id: tgt.to_string(),
            created_at: Some("2026-05-29T00:00:00Z".to_string()),
            notes: None,
            source_refs: None,
            meta: None,
            extra: Default::default(),
        }
    }

    fn ctx_with_defs<'a>(
        defs: &'a [RelationTypeDefinition],
        ids: &'a HashSet<String>,
        types: &'a HashMap<String, String>,
    ) -> RelationValidationContext<'a> {
        RelationValidationContext {
            repository_id: "1782aaaa-0000-4000-8000-00000000000a",
            definitions: defs,
            known_instance_ids: ids,
            instance_type_ids: types,
        }
    }

    #[test]
    fn e1_missing_definition_is_error() {
        let defs = vec![];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("unknown-type", "src", "tgt");
        let err = validate_relation(&r, &ctx, false).unwrap_err();
        assert!(err
            .iter()
            .any(|e| e.code == RelationValidationCode::E1UnknownRelationType));
    }

    #[test]
    fn e1_retired_definition_is_error() {
        let defs = vec![RelationTypeDefinition {
            status: Some(RelationTypeStatus::Retired),
            ..make_def("precedes")
        }];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        let err = validate_relation(&r, &ctx, false).unwrap_err();
        assert!(err
            .iter()
            .any(|e| e.code == RelationValidationCode::E1RetiredRelationType));
    }

    #[test]
    fn e1_deprecated_write_is_error() {
        let defs = vec![RelationTypeDefinition {
            status: Some(RelationTypeStatus::Deprecated),
            ..make_def("precedes")
        }];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        let err = validate_relation(&r, &ctx, true).unwrap_err();
        assert!(err
            .iter()
            .any(|e| e.code == RelationValidationCode::E1WriteRejected));
    }

    #[test]
    fn e1_deprecated_read_is_ok() {
        let defs = vec![RelationTypeDefinition {
            status: Some(RelationTypeStatus::Deprecated),
            ..make_def("precedes")
        }];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        assert!(validate_relation(&r, &ctx, false).is_ok());
    }

    #[test]
    fn e1_tombstone_write_is_error() {
        let defs = vec![RelationTypeDefinition {
            status: Some(RelationTypeStatus::Tombstone),
            ..make_def("precedes")
        }];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        let err = validate_relation(&r, &ctx, true).unwrap_err();
        assert!(err
            .iter()
            .any(|e| e.code == RelationValidationCode::E1WriteRejected));
    }

    #[test]
    fn e1_tombstone_read_is_ok() {
        let defs = vec![RelationTypeDefinition {
            status: Some(RelationTypeStatus::Tombstone),
            ..make_def("precedes")
        }];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        assert!(validate_relation(&r, &ctx, false).is_ok());
    }

    #[test]
    fn e1_conflict_same_relation_type_different_id() {
        let def_a = make_def("precedes");
        let def_b = RelationTypeDefinition {
            id: "aaaaaaaa-0000-4000-a000-000000000000".to_string(),
            ..make_def("precedes")
        };
        let defs = vec![def_a, def_b];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        let err = validate_relation(&r, &ctx, false).unwrap_err();
        assert!(err
            .iter()
            .any(|e| e.code == RelationValidationCode::E1Conflict));
    }

    #[test]
    fn e1_coalesce_identical_definitions() {
        let def = make_def("precedes");
        let defs = vec![def.clone(), def];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        assert!(validate_relation(&r, &ctx, false).is_ok());
    }

    #[test]
    fn e2_unknown_source_endpoint_is_error() {
        let defs = vec![make_def("precedes")];
        let ids: HashSet<String> = ["tgt".to_string()].into(); // src missing
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        let err = validate_relation(&r, &ctx, false).unwrap_err();
        assert!(err
            .iter()
            .any(|e| e.code == RelationValidationCode::E2UnknownEndpoint));
    }

    #[test]
    fn e3_irreflexive_self_relation_is_error() {
        let defs = vec![RelationTypeDefinition {
            irreflexive: Some(true),
            ..make_def("precedes")
        }];
        let ids: HashSet<String> = ["self-id".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "self-id", "self-id");
        let err = validate_relation(&r, &ctx, false).unwrap_err();
        assert!(err
            .iter()
            .any(|e| e.code == RelationValidationCode::E3Irreflexive));
    }

    #[test]
    fn e3_irreflexive_false_self_relation_is_ok() {
        let defs = vec![RelationTypeDefinition {
            irreflexive: Some(false),
            ..make_def("precedes")
        }];
        let ids: HashSet<String> = ["self-id".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "self-id", "self-id");
        assert!(validate_relation(&r, &ctx, false).is_ok());
    }

    #[test]
    fn e4_require_same_type_mismatch() {
        let defs = vec![RelationTypeDefinition {
            require_same_type: Some(true),
            ..make_def("precedes")
        }];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types: HashMap<String, String> = [
            ("src".to_string(), "section".to_string()),
            ("tgt".to_string(), "note".to_string()),
        ]
        .into();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        let err = validate_relation(&r, &ctx, false).unwrap_err();
        assert!(err
            .iter()
            .any(|e| e.code == RelationValidationCode::E4TypeConstraint));
    }

    const HOLDER: &str = "1782aaaa-0000-4000-8000-00000000000a";
    const OTHER: &str = "1782bbbb-0000-4000-8000-00000000000b";
    const A: &str = "aaaa1782-0000-4000-8000-000000000001";
    const X: &str = "aaaa1782-0000-4000-8000-0000000000ee";

    #[test]
    fn r2_two_foreign_ends_is_relation_not_local() {
        let defs = vec![make_def("precedes")];
        let (ids, types) = (HashSet::new(), HashMap::new());
        let ctx = ctx_with_defs(&defs, &ids, &types);
        assert_eq!(ctx.repository_id, HOLDER);
        let mut r = make_relation("precedes", A, X);
        r.source_repository_id = Some(OTHER.into());
        r.target_repository_id = Some("1782cccc-0000-4000-8000-00000000000c".into());
        let err = validate_relation(&r, &ctx, false).unwrap_err();
        assert_eq!(err.len(), 1, "{err:?}");
        assert_eq!(err[0].code.as_code(), "relation-not-local");
        // The holder's own id, in any case, is not foreign: only A is missing here.
        r.source_repository_id = Some(HOLDER.to_ascii_uppercase());
        let err = validate_relation(&r, &ctx, false).unwrap_err();
        assert_eq!(err.len(), 1, "{err:?}");
        assert_eq!(err[0].code, RelationValidationCode::E2UnknownEndpoint);
    }

    #[test]
    fn r5_irreflexive_is_address_equality_and_same_type_is_no_error_across_repositories() {
        let mut def = make_def("derived-from");
        def.irreflexive = Some(true);
        def.require_same_type = Some(true);
        let defs = vec![def];
        let ids: HashSet<String> = [X.to_string()].into();
        let types: HashMap<String, String> = [(X.to_string(), "t1".to_string())].into();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let mut r = make_relation("derived-from", X, X);
        assert_eq!(
            validate_relation(&r, &ctx, true).unwrap_err()[0].code,
            RelationValidationCode::E3Irreflexive
        );
        // A copy's X and its origin's X are two addresses.
        r.target_repository_id = Some(OTHER.into());
        assert!(validate_relation(&r, &ctx, true).is_ok());
        // Two spellings of the holder are one address.
        r.target_repository_id = Some(HOLDER.to_ascii_uppercase());
        assert!(validate_relation(&r, &ctx, true).is_err());
    }

    #[test]
    fn valid_relation_passes_all_checks() {
        let defs = vec![make_def("precedes")];
        let ids: HashSet<String> = ["src".to_string(), "tgt".to_string()].into();
        let types = HashMap::new();
        let ctx = ctx_with_defs(&defs, &ids, &types);
        let r = make_relation("precedes", "src", "tgt");
        assert!(validate_relation(&r, &ctx, false).is_ok());
    }
}
