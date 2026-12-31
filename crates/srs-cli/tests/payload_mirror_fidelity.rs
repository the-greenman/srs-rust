//! Parity gate for the `find` / `relation neighbours` payload mirrors (ADR-048 rule 3):
//! serializing a service value through its mirror must equal serializing it directly,
//! so serde-attribute drift on the service types (skip_serializing_if, flatten, rename)
//! fails here. Field add/remove is a compile error in the mirrors' `From` impls.
use serde_json::to_value;
use srs::payload::{DiscoveryResultPayload, NeighboursResultPayload};
use srs_repository::context_query_service::{
    EdgeDirection, NeighbourEdge, NeighbourSummary, NeighboursResult,
};
use srs_repository::discovery_service::{
    DiscoveryFacets, DiscoveryHit, DiscoveryResult, FacetCount, FacetCounts, FieldFacet,
};

fn counts(n: usize, other: usize) -> FacetCounts {
    FacetCounts {
        values: (0..n)
            .map(|i| FacetCount {
                value: format!("v{i}"),
                type_id: (i % 2 == 0).then(|| format!("t{i}")),
                count: i + 1,
            })
            .collect(),
        other,
    }
}

fn hit(full: bool) -> DiscoveryHit {
    let s = |x: &str| full.then(|| x.to_string());
    DiscoveryHit {
        instance_id: "i".into(),
        uri: "srs://r/record/i".into(),
        label: "L".into(),
        type_id: s("t"),
        container_ids: full.then(|| vec!["c".into()]),
        type_namespace: s("ns"),
        type_name: s("n"),
        lifecycle_state: s("draft"),
        score: full.then_some(1.5),
        snippet: s("…snip…"),
        matched_fields: full.then(|| vec!["f".into()]),
        field_values: full
            .then(|| serde_json::Map::from_iter([("k".to_string(), serde_json::json!("v"))])),
    }
}

fn find_roundtrip(r: DiscoveryResult) {
    let direct = to_value(&r).unwrap();
    let mirrored = to_value(DiscoveryResultPayload::from(r)).unwrap();
    assert_eq!(direct, mirrored);
}

#[test]
fn find_full_and_empty_facets_match() {
    find_roundtrip(DiscoveryResult {
        hits: vec![hit(true), hit(false)],
        total: 2,
        facets: Some(DiscoveryFacets {
            by_type: counts(2, 3),
            notes: 4,
            tags: counts(1, 0),
            fields: vec![FieldFacet {
                field_id: "00000000-0000-4000-8000-0000000000f1".into(),
                field: "status".into(),
                counts: counts(2, 1),
            }],
        }),
        diagnostics: vec!["d".into()],
        diagnostics_structured: vec![srs_repository::diagnostic::Diagnostic {
            severity: srs_repository::validation::DiagnosticSeverity::Warning,
            code: "find-field-unknown".into(),
            message: "d".into(),
            instance_id: Some("i".into()),
        }],
    });
    find_roundtrip(DiscoveryResult {
        hits: vec![],
        total: 0,
        facets: Some(DiscoveryFacets::default()),
        diagnostics: vec![],
        diagnostics_structured: vec![],
    });
    // Facets not asked for (srs-rust#1286): the key is absent on both sides.
    find_roundtrip(DiscoveryResult {
        hits: vec![hit(false)],
        total: 1,
        facets: None,
        diagnostics: vec![],
        diagnostics_structured: vec![],
    });
}

#[test]
fn neighbours_both_directions_match() {
    let n = |full: bool| NeighbourSummary {
        instance_id: "n".into(),
        repository_id: full.then(|| "o".into()),
        uri: "srs://r/record/n".into(),
        label: full.then(|| "L".into()),
        type_namespace: full.then(|| "ns".into()),
        type_name: full.then(|| "t".into()),
        // Set only by a context card projection (#1285), never by `relation neighbours`.
        lifecycle_state: None,
        summary: None,
    };
    let r = NeighboursResult {
        instance_id: "i".into(),
        total: 2,
        neighbours: vec![
            NeighbourEdge {
                direction: EdgeDirection::Out,
                relation_id: "r1".into(),
                relation_type: "depends-on".into(),
                neighbour: n(true),
            },
            NeighbourEdge {
                direction: EdgeDirection::In,
                relation_id: "r2".into(),
                relation_type: "refines".into(),
                neighbour: n(false),
            },
        ],
        diagnostics: vec!["warning: neighbours-relation-type-unknown: x".into()],
        diagnostics_structured: vec![srs_repository::diagnostic::Diagnostic {
            severity: srs_repository::validation::DiagnosticSeverity::Warning,
            code: "neighbours-relation-type-unknown".into(),
            message: "warning: neighbours-relation-type-unknown: x".into(),
            instance_id: None,
        }],
    };
    let direct = to_value(&r).unwrap();
    assert_eq!(direct, to_value(NeighboursResultPayload::from(r)).unwrap());
}

#[test]
fn reach_result_matches() {
    use srs::payload::ReachResultPayload;
    use srs_repository::context_query_service::{
        ReachGroup, ReachResult, ReachVia, ReachedInstance,
    };
    let hit = |id: &str, full: bool| ReachedInstance {
        neighbour: NeighbourSummary {
            instance_id: id.into(),
            repository_id: None,
            uri: format!("srs://r/record/{id}"),
            label: full.then(|| "L".into()),
            type_namespace: full.then(|| "ns".into()),
            type_name: full.then(|| "t".into()),
            lifecycle_state: None,
            summary: None,
        },
        hops: 2,
        via: ReachVia {
            from: "a".into(),
            relation_type: "depends-on".into(),
            relation_id: "r1".into(),
            dir: EdgeDirection::In,
        },
    };
    let r = ReachResult {
        start_ids: vec!["a".into()],
        max_hops: 2,
        total_reached: 3,
        truncated: true,
        reached: vec![hit("b", true), hit("c", false)],
        by_type: vec![ReachGroup {
            relation_type: "depends-on".into(),
            count: 2,
            instance_ids: vec!["b".into(), "c".into()],
        }],
        diagnostics: vec!["warning: reach-max-hops-clamped: x".into()],
        diagnostics_structured: vec![srs_repository::diagnostic::Diagnostic {
            severity: srs_repository::validation::DiagnosticSeverity::Warning,
            code: "reach-max-hops-clamped".into(),
            message: "warning: reach-max-hops-clamped: x".into(),
            instance_id: None,
        }],
    };
    let direct = to_value(&r).unwrap();
    assert_eq!(direct, to_value(ReachResultPayload::from(r)).unwrap());
}

// ── render projection mirrors (#1261) ────────────────────────────────────────

use srs::payload::{
    CompositionProjection, ExportBundlePayload, OkfBundlePayload, RenderCompositionPayload,
};
use srs_repository::render_service as svc;

fn svc_record(full: bool, children: Vec<svc::ProjectedRecord>) -> svc::ProjectedRecord {
    svc::ProjectedRecord {
        instance_id: "i".into(),
        type_id: "t".into(),
        type_version: 1,
        type_namespace: "ns".into(),
        type_name: "n".into(),
        record_heading: full.then(|| "H".into()),
        preamble: full.then(|| "P".into()),
        fields: serde_json::json!({"a": 1}),
        ordered_field_keys: vec!["a".into()],
        relations: full.then(|| {
            vec![svc::ProjectedRelationRow {
                relation_type: "depends-on".into(),
                direction: svc::ProjectedRelationDirection::Inverse,
                label: "L".into(),
                targets: vec![svc::ProjectedRelationTarget {
                    instance_id: "x".into(),
                    display_label: "X".into(),
                }],
            }]
        }),
        properties: full.then(|| {
            vec![svc::ProjectedPropertyRow {
                property: srs_core::types::view::RecordProperty::Tags,
                label: "Tags".into(),
                value: svc::ProjectedPropertyValue::List(vec!["a".into()]),
            }]
        }),
        children,
        depth: full.then_some(2),
        view_id: None,
    }
}

fn svc_projection(full: bool) -> svc::CompositionProjection {
    let section = |sections| svc::ProjectedSection {
        section_id: "s".into(),
        title: full.then(|| "T".into()),
        order: 1,
        records: vec![svc_record(
            full,
            if full {
                vec![svc_record(false, vec![])]
            } else {
                vec![]
            },
        )],
        sections,
    };
    svc::CompositionProjection {
        schema: "s".into(),
        composition_id: "c".into(),
        container_id: None,
        generated_at: "now".into(),
        container_title: "CT".into(),
        preamble: full.then(|| "pre".into()),
        sections: vec![section(if full { vec![section(vec![])] } else { vec![] })],
    }
}

fn golden(name: &str) -> jsonschema::Validator {
    let p = format!("{}/schemas/payload/{name}.json", env!("CARGO_MANIFEST_DIR"));
    jsonschema::validator_for(&serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap())
        .unwrap()
}

#[test]
fn render_projection_mirror_matches_service_serialization() {
    for full in [true, false] {
        let p = svc_projection(full);
        let direct = to_value(&p).unwrap();
        assert_eq!(direct, to_value(CompositionProjection::from(p)).unwrap());
    }
}

/// Keys serde skips (empty diagnostics/children/sections, absent optionals) must not be
/// `required` in the goldens: real output with them absent must validate.
#[test]
fn render_goldens_accept_output_with_skipped_keys_absent() {
    for full in [true, false] {
        let v = to_value(RenderCompositionPayload {
            rendered: "r".into(),
            diagnostics: vec![],
            diagnostics_structured: vec![],
            projection: Some(svc_projection(full).into()),
            record_views: Default::default(),
            view_fields: Default::default(),
        })
        .unwrap();
        if !full {
            let s = v.to_string();
            assert!(!s.contains("\"children\"") && !s.contains("\"sections\":[]"));
        }
        let g = golden("render-composition");
        assert!(g.is_valid(&v), "{:?}", g.iter_errors(&v).next());
    }
    let v = to_value(RenderCompositionPayload {
        rendered: "r".into(),
        diagnostics: vec![],
        diagnostics_structured: vec![],
        projection: None,
        record_views: Default::default(),
        view_fields: Default::default(),
    })
    .unwrap();
    assert!(golden("render-composition").is_valid(&v));
    let v = to_value(ExportBundlePayload {
        rendered_filename: "f".into(),
        attachment_count: 0,
        output_path: "o".into(),
        diagnostics: vec![],
        diagnostics_structured: vec![],
    })
    .unwrap();
    assert!(v.get("diagnostics").is_none());
    assert!(golden("render-export-bundle").is_valid(&v));
    let v = to_value(OkfBundlePayload {
        file_count: 1,
        output_dir: "d".into(),
        diagnostics: vec![],
        diagnostics_structured: vec![],
    })
    .unwrap();
    assert!(v.get("diagnostics").is_none());
    assert!(golden("render-okf-bundle").is_valid(&v));
}

#[test]
fn repo_merge_payload_serializes_like_the_service_report() {
    use srs::payload::RepoMergePayload;
    use srs_repository::merge_service::{
        MergeAttachment, MergeContainer, MergeEntry, MergeEntryId, MergeHeldBack, MergeInstance,
        MergeItemRef, MergeItems, MergeRelation, MergeReport,
    };
    let item = |container_id: Option<&str>| MergeItemRef {
        kind: "container-entry".into(),
        id: "i".into(),
        container_id: container_id.map(str::to_string),
    };
    for full in [true, false] {
        let s = |x: &str| full.then(|| x.to_string());
        let report = MergeReport {
            repository_id: "r".into(),
            applied: full,
            source_migrations: vec!["m".into()],
            bring: MergeItems {
                instances: vec![MergeInstance {
                    instance_id: "i".into(),
                    tier: 2,
                    title: s("t"),
                    created_by: full.then(|| serde_json::json!({"kind": "ai", "id": "a"})),
                }],
                relations: vec![MergeRelation {
                    relation_id: "x".into(),
                    relation_type: "evidences".into(),
                    source_instance_id: "a".into(),
                    target_instance_id: "b".into(),
                    source_repository_id: None,
                    target_repository_id: Some("o".into()),
                }],
                containers: vec![MergeContainer {
                    container_id: "c".into(),
                    title: "T".into(),
                }],
                container_entries: vec![MergeEntry {
                    container_id: "c".into(),
                    instance_id: "i".into(),
                    depth: 1,
                }],
                attachments: vec![MergeAttachment {
                    document_id: "d".into(),
                    title: s("t"),
                }],
            },
            differ: vec![item(s("c").as_deref())],
            held_back: vec![MergeHeldBack {
                item: item(s("c").as_deref()),
                reason: "type-not-resolved".into(),
            }],
            not_chosen: vec![item(s("c").as_deref())],
            unavailable: vec![item(None)],
            orphaned_entries: vec![MergeEntryId {
                container_id: "c".into(),
                instance_id: "i".into(),
            }],
        };
        let direct = to_value(&report).unwrap();
        assert_eq!(to_value(RepoMergePayload::from(report)).unwrap(), direct);
    }
}
