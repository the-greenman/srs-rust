/// Golden-file tests for CLI payload JSON schemas.
///
/// Each test regenerates the JSON Schema for a payload type and compares it
/// against the committed golden file in `schemas/payload/`.
///
/// On failure, run `cargo run --bin generate-schemas` to regenerate the golden
/// files, inspect the diff, and commit the updated files.
///
/// This ensures that any rename, addition, or removal of payload fields is an
/// explicit, reviewed change visible in the PR diff.
use srs::payload::*;
use std::path::Path;

fn check<T: schemars::JsonSchema>(name: &str) {
    let schema = schemars::schema_for!(T);
    let generated = serde_json::to_string_pretty(&schema).expect("serialize schema") + "\n";

    let golden_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("schemas/payload")
        .join(format!("{name}.json"));

    if !golden_path.exists() {
        panic!(
            "Golden schema file not found: {}\nRun `cargo run --bin generate-schemas` to create it.",
            golden_path.display()
        );
    }

    let golden = std::fs::read_to_string(&golden_path)
        .unwrap_or_else(|e| panic!("Failed to read {}: {e}", golden_path.display()));

    if generated != golden {
        panic!(
            "Payload contract changed for '{name}'.\n\
             Run `cargo run --bin generate-schemas` to regenerate golden files, \
             review the diff, and commit the updated schema.\n\
             --- expected (golden) ---\n{golden}\
             --- actual (generated) ---\n{generated}"
        );
    }
}

// ── Note ──────────────────────────────────────────────────────────────────────

#[test]
fn note_list() {
    check::<NoteListPayload>("note-list");
}

#[test]
fn output_envelope() {
    check::<OutputEnvelopePayload>("output-envelope");
}

#[test]
fn output_envelope_wire_shape() {
    let ok = OutputEnvelopePayload {
        ok: true,
        command: "record get".into(),
        version: "0.1.0".into(),
        payload: Some(serde_json::json!({"a": 1})),
        diagnostics: None,
        errors: None,
    };
    assert_eq!(
        serde_json::to_value(&ok).unwrap(),
        serde_json::json!({"ok": true, "command": "record get", "version": "0.1.0", "payload": {"a": 1}})
    );
    let err = OutputEnvelopePayload {
        ok: false,
        command: "record get".into(),
        version: "0.1.0".into(),
        payload: None,
        diagnostics: Some(vec!["boom".into()]),
        errors: Some(vec![ErrorReportPayload {
            code: "unclassified".into(),
            message: "boom".into(),
            details: None,
        }]),
    };
    assert_eq!(
        serde_json::to_value(&err).unwrap(),
        serde_json::json!({"ok": false, "command": "record get", "version": "0.1.0",
            "diagnostics": ["boom"], "errors": [{"code": "unclassified", "message": "boom"}]})
    );
}

#[test]
fn instance_get() {
    check::<InstanceGetPayload>("instance-get");
}

#[test]
fn note_get() {
    check::<NotePayload>("note-get");
}

#[test]
fn note_delete() {
    check::<NoteDeletePayload>("note-delete");
}

#[test]
fn note_tag_add() {
    check::<NoteTagAddPayload>("note-tag-add");
}

#[test]
fn note_tag_remove() {
    check::<NoteTagRemovePayload>("note-tag-remove");
}

#[test]
fn note_tag_list() {
    check::<NoteTagListPayload>("note-tag-list");
}

#[test]
fn note_tag_map() {
    check::<NoteTagMapPayload>("note-tag-map");
}

#[test]
fn note_foundations() {
    check::<NoteFoundationsPayload>("note-foundations");
}

#[test]
fn repo_navigation() {
    check::<RepoNavigationPayload>("repo-navigation");
}

// ── Record ────────────────────────────────────────────────────────────────────

#[test]
fn record_list() {
    check::<RecordListPayload>("record-list");
}

#[test]
fn record_get() {
    check::<RecordGetPayload>("record-get");
}

#[test]
fn record_delete() {
    check::<RecordDeletePayload>("record-delete");
}

#[test]
fn record_transition() {
    check::<RecordTransitionPayload>("record-transition");
}

#[test]
fn record_successor() {
    check::<RecordSuccessorPayload>("record-successor");
}

#[test]
fn record_tag_add() {
    check::<RecordTagAddPayload>("record-tag-add");
}

#[test]
fn record_tag_remove() {
    check::<RecordTagAddPayload>("record-tag-remove");
}

#[test]
fn record_tag_list() {
    check::<RecordTagListPayload>("record-tag-list");
}

// ── Relation ──────────────────────────────────────────────────────────────────

#[test]
fn relation_list() {
    check::<RelationListPayload>("relation-list");
}

#[test]
fn relation_neighbours() {
    check::<NeighboursPayload>("relation-neighbours");
}

#[test]
fn relation_reach() {
    check::<ReachPayload>("relation-reach");
}

#[test]
fn relation_get() {
    check::<RelationPayload>("relation-get");
}

#[test]
fn relation_delete() {
    check::<RelationDeletePayload>("relation-delete");
}

// ── Relation-type ─────────────────────────────────────────────────────────────

#[test]
fn relation_type_list() {
    check::<RelationTypeListPayload>("relation-type-list");
}

#[test]
fn relation_type_get() {
    check::<RelationTypePayload>("relation-type-get");
}

#[test]
fn relation_type_create() {
    check::<RelationTypePayload>("relation-type-create");
}

#[test]
fn relation_type_update() {
    check::<RelationTypePayload>("relation-type-update");
}

#[test]
fn relation_type_delete() {
    check::<RelationTypeDeletePayload>("relation-type-delete");
}

// ── Container ─────────────────────────────────────────────────────────────────

#[test]
fn container_list() {
    check::<ContainerListPayload>("container-list");
}

#[test]
fn container_get() {
    check::<ContainerPayload>("container-get");
}

#[test]
fn container_delete_plan() {
    check::<ContainerDeletePlanPayload>("container-delete-plan");
}

#[test]
fn container_copy() {
    check::<ContainerCopyPayload>("container-copy");
}

#[test]
fn record_duplicate() {
    check::<RecordDuplicatePayload>("record-duplicate");
}

#[test]
fn record_fork() {
    check::<RecordForkPayload>("record-fork");
}

#[test]
fn container_delete() {
    check::<ContainerDeletePayload>("container-delete");
}

#[test]
fn container_members_list() {
    check::<ContainerMembersPayload>("container-members-list");
}

#[test]
fn container_members_outline() {
    check::<ContainerMembersOutlinePayload>("container-members-outline");
}

#[test]
fn container_members_add() {
    check::<ContainerMembersMutatePayload>("container-members-add");
}

#[test]
fn container_members_move() {
    check::<ContainerMembersMutatePayload>("container-members-move");
}

#[test]
fn container_members_repair() {
    check::<ContainerMembersMutatePayload>("container-members-repair");
}

#[test]
fn container_validate() {
    check::<ContainerValidatePayload>("container-validate");
}

#[test]
fn container_resolve_view() {
    check::<ContainerViewPayload>("container-resolve-view");
}

// ── Tag ───────────────────────────────────────────────────────────────────────

#[test]
fn tag_list() {
    check::<TagListPayload>("tag-list");
}

#[test]
fn tag_get() {
    check::<TagPayload>("tag-get");
}

#[test]
fn tag_delete() {
    check::<DeletedPayload>("tag-delete");
}

// ── Field ─────────────────────────────────────────────────────────────────────

#[test]
fn field_list() {
    check::<FieldListPayload>("field-list");
}

#[test]
fn field_get() {
    check::<FieldPayload>("field-get");
}

// ── Type ──────────────────────────────────────────────────────────────────────

#[test]
fn type_list() {
    check::<TypeListPayload>("type-list");
}

#[test]
fn type_get() {
    check::<TypePayload>("type-get");
}

#[test]
fn type_schema() {
    check::<TypeSchemaPayload>("type-schema");
    check::<TypeSubtypesPayload>("type-subtypes");
}

#[test]
fn type_json_schema() {
    check::<TypeJsonSchemaPayload>("type-json-schema");
}

#[test]
fn schema_generate() {
    check::<SchemaGeneratePayload>("schema-generate");
}

// ── Protocol ──────────────────────────────────────────────────────────────────

#[test]
fn protocol_list() {
    check::<ProtocolListPayload>("protocol-list");
}

#[test]
fn protocol_get() {
    check::<ProtocolPayload>("protocol-get");
}

#[test]
fn protocol_stages() {
    check::<ProtocolStagesPayload>("protocol-stages");
}

#[test]
fn protocol_validate() {
    check::<ProtocolValidatePayload>("protocol-validate");
}

#[test]
fn protocol_create() {
    check::<ProtocolPayload>("protocol-create");
}

#[test]
fn protocol_update() {
    check::<ProtocolPayload>("protocol-update");
}

#[test]
fn protocol_delete() {
    check::<ProtocolDeletePayload>("protocol-delete");
}

// ── Blueprint ─────────────────────────────────────────────────────────────────

#[test]
fn blueprint_list() {
    check::<BlueprintListPayload>("blueprint-list");
}

#[test]
fn blueprint_get() {
    check::<BlueprintPayload>("blueprint-get");
}

#[test]
fn blueprint_create() {
    check::<BlueprintPayload>("blueprint-create");
}

#[test]
fn blueprint_update() {
    check::<BlueprintPayload>("blueprint-update");
}

#[test]
fn blueprint_delete() {
    check::<BlueprintDeletePayload>("blueprint-delete");
}

#[test]
fn blueprint_validate() {
    check::<BlueprintValidatePayload>("blueprint-validate");
}

#[test]
fn blueprint_structure() {
    check::<BlueprintStructurePayload>("blueprint-structure");
}

#[test]
fn blueprint_schema() {
    check::<BlueprintSchemaPayload>("blueprint-schema");
}

#[test]
fn blueprint_brief() {
    check::<BlueprintBriefPayload>("blueprint-brief");
}

// ── View ──────────────────────────────────────────────────────────────────────

#[test]
fn view_list() {
    check::<ViewListPayload>("view-list");
}

#[test]
fn view_get() {
    check::<ViewPayload>("view-get");
}

#[test]
fn view_delete() {
    check::<ViewDeletePayload>("view-delete");
}

// ── Document view ─────────────────────────────────────────────────────────────

#[test]
fn composition_list() {
    check::<CompositionListPayload>("composition-list");
}

#[test]
fn composition_get() {
    check::<CompositionPayload>("composition-get");
}

#[test]
fn composition_delete() {
    check::<CompositionDeletePayload>("composition-delete");
}

#[test]
fn composition_move() {
    check::<CompositionMovePayload>("composition-move");
}

// ── Render ────────────────────────────────────────────────────────────────────

#[test]
fn render_markdown() {
    check::<RenderMarkdownPayload>("render-markdown");
}

#[test]
fn render_composition() {
    check::<RenderCompositionPayload>("render-composition");
}

// ── Repo ──────────────────────────────────────────────────────────────────────

#[test]
fn repo_create() {
    check::<RepoCreatePayload>("repo-create");
}

#[test]
fn repo_map() {
    check::<RepoMapPayload>("repo-map");
}

#[test]
fn migrate_packet() {
    check::<MigratePacketPayload>("migrate-packet");
}

#[test]
fn repo_copy() {
    check::<RepoCopyPayload>("repo-copy");
}

#[test]
fn repo_diff() {
    check::<RepoDiffPayload>("repo-diff");
}

#[test]
fn repo_validate() {
    check::<RepoValidatePayload>("repo-validate");
}

#[test]
fn repo_extensions_list() {
    check::<RepoExtensionsPayload>("repo-extensions-list");
}

#[test]
fn repo_extensions_enable() {
    check::<RepoExtensionsMutatePayload>("repo-extensions-enable");
}

#[test]
fn repo_extensions_disable() {
    check::<RepoExtensionsMutatePayload>("repo-extensions-disable");
}

#[test]
fn repo_extensions_conformance() {
    check::<RepoExtensionsConformancePayload>("repo-extensions-conformance");
}

#[test]
fn repo_init_new() {
    check::<RepoInitNewPayload>("repo-init-new");
}

#[test]
fn repo_set_root_container() {
    check::<RepoSetRootContainerPayload>("repo-set-root-container");
}

#[test]
fn repo_unset_root_container() {
    check::<RepoUnsetRootContainerPayload>("repo-unset-root-container");
}

#[test]
fn repo_presentation_list() {
    check::<RepoPresentationsPayload>("repo-presentation-list");
}

#[test]
fn repo_presentation_add() {
    check::<RepoPresentationMutatePayload>("repo-presentation-add");
}

#[test]
fn repo_presentation_remove() {
    check::<RepoPresentationMutatePayload>("repo-presentation-remove");
}

#[test]
fn repo_guidance_get() {
    check::<RepoGuidancePayload>("repo-guidance-get");
}

#[test]
fn repo_guidance_set() {
    check::<RepoGuidancePayload>("repo-guidance-set");
}

#[test]
fn repo_upgrade() {
    check::<RepoUpgradePayload>("repo-upgrade");
}

#[test]
fn repo_migrate_identity() {
    check::<RepoMigrateIdentityPayload>("repo-migrate-identity");
}

#[test]
fn repo_migrations() {
    check::<RepoMigrationsPayload>("repo-migrations");
}

#[test]
fn repo_apply_migration() {
    check::<RepoApplyMigrationPayload>("repo-apply-migration");
}

#[test]
fn repo_doctor() {
    check::<RepoDoctorPayload>("repo-doctor");
}

// ── Package ───────────────────────────────────────────────────────────────────

#[test]
fn package_list() {
    check::<PackageListPayload>("package-list");
}

#[test]
fn package_create() {
    check::<PackageCreatePayload>("package-create");
}

#[test]
fn package_import() {
    check::<PackageImportPayload>("package-import");
}

#[test]
fn package_update() {
    check::<PackageUpdatePayload>("package-update");
}

#[test]
fn package_dependencies() {
    check::<PackageDependenciesPayload>("package-dependencies");
}

#[test]
fn package_install() {
    check::<PackageInstallPayload>("package-install");
    check::<PackageUpgradePayload>("package-upgrade");
}

#[test]
fn package_export() {
    check::<PackageExportPayload>("package-export");
}

#[test]
fn package_move() {
    check::<PackageMovePayload>("package-move");
}

#[test]
fn package_refs() {
    check::<PackageRefPayload>("package-refs");
}

// ── Vocabulary (RFC-006) ──────────────────────────────────────────────────────

#[test]
fn vocabulary_list() {
    check::<VocabularyListPayload>("vocabulary-list");
}

#[test]
fn vocabulary_get() {
    check::<VocabularyGetPayload>("vocabulary-get");
}

#[test]
fn vocabulary_create() {
    check::<VocabularyCreatePayload>("vocabulary-create");
}

#[test]
fn vocabulary_term_create() {
    check::<TermCreatePayload>("vocabulary-term-create");
}

// ── Lifecycle (RFC-006) ───────────────────────────────────────────────────────

#[test]
fn lifecycle_list() {
    check::<LifecycleListPayload>("lifecycle-list");
}

#[test]
fn lifecycle_get() {
    check::<LifecycleGetPayload>("lifecycle-get");
}

#[test]
fn lifecycle_create() {
    check::<LifecycleCreatePayload>("lifecycle-create");
}

#[test]
fn lifecycle_update() {
    check::<LifecycleUpdatePayload>("lifecycle-update");
}

// ── Term (RFC-006) ────────────────────────────────────────────────────────────

#[test]
fn term_list() {
    check::<TermListPayload>("term-list");
}

#[test]
fn term_get() {
    check::<TermGetPayload>("term-get");
}

#[test]
fn vocabulary_promote() {
    check::<PromoteVocabularyPayload>("vocabulary-promote");
}

#[test]
fn vocabulary_promote_blocked() {
    check::<PromoteVocabularyBlockedPayload>("vocabulary-promote-blocked");
}

// ── Tree ─────────────────────────────────────────────────────────────────────

#[test]
fn tree() {
    check::<TreePayload>("tree");
}

// ── Discovery (ext:discovery) ────────────────────────────────────────────────

#[test]
fn find() {
    check::<FindPayload>("find");
}

// ── Registry (ext:registry) ──────────────────────────────────────────────────

#[test]
fn registry_list() {
    check::<RegistryListPayload>("registry-list");
}

#[test]
fn registry_get() {
    check::<RegistryGetPayload>("registry-get");
}

// ── Attachment ────────────────────────────────────────────────────────────────

#[test]
fn attachment_list() {
    check::<AttachmentListPayload>("attachment-list");
}

#[test]
fn attachment_add() {
    check::<AttachmentAddPayload>("attachment-add");
}

#[test]
fn attachment_link() {
    check::<AttachmentLinkPayload>("attachment-link");
    check::<AttachmentUnlinkPayload>("attachment-unlink");
    check::<AttachmentRemovePayload>("attachment-remove");
    check::<AttachmentUpdatePayload>("attachment-update");
}

#[test]
fn attachment_resolve_view_attachments() {
    check::<ResolveViewAttachmentsPayload>("attachment-resolve-view-attachments");
}

// ── Slice ─────────────────────────────────────────────────────────────────────

#[test]
fn slice_export() {
    check::<SliceExportPayload>("slice-export");
}

#[test]
fn repo_merge() {
    check::<RepoMergePayload>("repo-merge");
}

// ── Error envelope ────────────────────────────────────────────────────────────

#[test]
fn error_report_schema() {
    check::<ErrorReportPayload>("error-report");
}

#[test]
fn error_report_mirror_roundtrip() {
    let report = srs_repository::error::ErrorReport {
        code: "cannot-delete-in-use".into(),
        message: "cannot delete".into(),
        details: Some(serde_json::json!({"usedBy": ["a"]})),
    };
    let v = serde_json::to_value(&report).unwrap();
    let mirror: ErrorReportPayload = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(serde_json::to_value(&mirror).unwrap(), v);
    let back: srs_repository::error::ErrorReport =
        serde_json::from_value(serde_json::to_value(&mirror).unwrap()).unwrap();
    assert_eq!(back, report);
}

#[test]
fn error_report_typed_details_mirror_repository_errors() {
    use srs_repository::error::RepositoryError as E;
    let cases = [
        E::LifecycleNotDefined { id: "r1".into() },
        E::CannotDeleteInUse {
            entity_type: "type".into(),
            id: "x".into(),
            used_by: vec!["a".into(), "b".into()],
        },
        E::SuccessorRelationTypeUndetermined {
            candidates: vec!["supersedes".into()],
        },
    ];
    for e in cases {
        let r = e.report();
        let details = r.details.clone().expect("typed codes carry details");
        let back = match r.code.as_str() {
            "lifecycle-not-defined" => serde_json::to_value(
                serde_json::from_value::<LifecycleNotDefinedDetails>(details.clone()).unwrap(),
            ),
            "cannot-delete-in-use" => serde_json::to_value(
                serde_json::from_value::<CannotDeleteInUseDetails>(details.clone()).unwrap(),
            ),
            "successor-relation-type-undetermined" => serde_json::to_value(
                serde_json::from_value::<SuccessorRelationTypeUndeterminedDetails>(details.clone())
                    .unwrap(),
            ),
            other => panic!("unmirrored code {other}"),
        }
        .unwrap();
        assert_eq!(back, details, "mirror drifted from {}", r.code);
    }
}

#[test]
fn error_report_schema_discriminates_on_code() {
    let schema = serde_json::to_value(schemars::schema_for!(ErrorReportPayload)).unwrap();
    let branches = schema["oneOf"].as_array().unwrap();
    assert_eq!(branches.len(), 4);
    for (b, code) in branches.iter().zip([
        "lifecycle-not-defined",
        "cannot-delete-in-use",
        "successor-relation-type-undetermined",
    ]) {
        assert_eq!(b["properties"]["code"]["const"], code);
        assert!(b["required"]
            .as_array()
            .unwrap()
            .contains(&"details".into()));
    }
}
