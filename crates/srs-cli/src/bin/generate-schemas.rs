/// generate-schemas — writes JSON Schema golden files for every CLI payload type.
///
/// Run this whenever payload structs change:
///   cargo run --bin generate-schemas
///
/// The generated files are committed to `crates/srs-cli/schemas/payload/`.
/// CI runs `cargo test -p srs payload_contracts` which compares live schema output
/// against these committed files; a diff means the contract changed and the developer
/// must regenerate + commit the updated golden files.
fn main() {
    use schemars::schema_for;
    use srs::payload::*;
    use std::path::Path;

    let schema_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/payload");
    std::fs::create_dir_all(&schema_dir).expect("create schema dir");

    macro_rules! write_schema {
        ($name:literal, $T:ty) => {{
            let schema = schema_for!($T);
            let json = serde_json::to_string_pretty(&schema).expect("serialize schema");
            let path = schema_dir.join(concat!($name, ".json"));
            std::fs::write(&path, json + "\n").expect(concat!("write ", $name, ".json"));
            println!("wrote {}", path.display());
        }};
    }

    // Output envelope
    write_schema!("output-envelope", OutputEnvelopePayload);

    // Instance payloads
    write_schema!("instance-get", InstanceGetPayload);

    // Note payloads
    write_schema!("note-list", NoteListPayload);
    write_schema!("note-get", NotePayload);
    write_schema!("note-create", NotePayload);
    write_schema!("note-update", NotePayload);
    write_schema!("note-delete", NoteDeletePayload);
    write_schema!("note-tag-add", NoteTagAddPayload);
    write_schema!("note-tag-remove", NoteTagRemovePayload);
    write_schema!("note-tag-list", NoteTagListPayload);
    write_schema!("note-tag-map", NoteTagMapPayload);
    write_schema!("note-foundations", NoteFoundationsPayload);
    write_schema!("note-graduate", NoteGraduatePayload);

    // Record payloads
    write_schema!("record-list", RecordListPayload);
    write_schema!("record-get", RecordGetPayload);
    write_schema!("record-create", RecordPayload);
    write_schema!("record-update", RecordPayload);
    write_schema!("record-validate", RecordValidatePayload);
    write_schema!("record-delete", RecordDeletePayload);
    write_schema!("record-transition", RecordTransitionPayload);
    write_schema!("record-successor", RecordSuccessorPayload);
    write_schema!("record-tag-add", RecordTagAddPayload);
    write_schema!("record-tag-remove", RecordTagAddPayload);
    write_schema!("record-tag-list", RecordTagListPayload);
    write_schema!(
        "record-allowed-transitions",
        RecordAllowedTransitionsPayload
    );
    write_schema!("record-get-attachments", RecordGetAttachmentsPayload);

    // Relation payloads
    write_schema!("relation-list", RelationListPayload);
    write_schema!("relation-neighbours", NeighboursPayload);
    write_schema!("relation-reach", ReachPayload);
    write_schema!("relation-get", RelationPayload);
    write_schema!("relation-create", RelationCreatePayload);
    write_schema!("relation-delete", RelationDeletePayload);
    write_schema!("relation-chain-insert", PrecedesChainSplicePayload);
    write_schema!("relation-chain-remove", PrecedesChainSplicePayload);
    write_schema!("relation-chain-move", PrecedesChainSplicePayload);

    // Relation-type payloads
    write_schema!("relation-type-list", RelationTypeListPayload);
    write_schema!("relation-type-get", RelationTypePayload);
    write_schema!("relation-type-create", RelationTypePayload);
    write_schema!("relation-type-update", RelationTypePayload);
    write_schema!("relation-type-delete", RelationTypeDeletePayload);

    // Container payloads
    write_schema!("container-list", ContainerListPayload);
    write_schema!("container-get", ContainerPayload);
    write_schema!("container-copy", ContainerCopyPayload);
    write_schema!("record-fork", RecordForkPayload);
    write_schema!("record-duplicate", RecordDuplicatePayload);
    write_schema!("container-create", ContainerPayload);
    write_schema!("container-update", ContainerPayload);
    write_schema!("container-delete", ContainerDeletePayload);
    write_schema!("container-delete-plan", ContainerDeletePlanPayload);
    write_schema!("container-members-list", ContainerMembersPayload);
    write_schema!("container-members-outline", ContainerMembersOutlinePayload);
    write_schema!("container-members-add", ContainerMembersMutatePayload);
    write_schema!("container-members-remove", ContainerMembersMutatePayload);
    write_schema!("container-members-move", ContainerMembersMutatePayload);
    write_schema!("container-members-repair", ContainerMembersMutatePayload);
    write_schema!("container-validate", ContainerValidatePayload);
    write_schema!("container-resolve-view", ContainerViewPayload);

    // Tag payloads
    write_schema!("tag-list", TagListPayload);
    write_schema!("tag-get", TagPayload);
    write_schema!("tag-create", TagPayload);
    write_schema!("tag-update", TagPayload);
    write_schema!("tag-delete", DeletedPayload);

    // Field payloads
    write_schema!("field-list", FieldListPayload);
    write_schema!("field-get", FieldPayload);
    write_schema!("field-create", FieldPayload);
    write_schema!("field-update", FieldPayload);
    write_schema!("field-delete", FieldDeletePayload);

    // Type payloads
    write_schema!("type-list", TypeListPayload);
    write_schema!("type-get", TypePayload);
    write_schema!("type-create", TypePayload);
    write_schema!("type-update", TypePayload);
    write_schema!("type-delete", TypeDeletePayload);
    write_schema!("type-subtypes", TypeSubtypesPayload);
    write_schema!("type-schema", TypeSchemaPayload);
    write_schema!("type-json-schema", TypeJsonSchemaPayload);
    write_schema!("schema-generate", SchemaGeneratePayload);
    write_schema!("schema-sql", SchemaSqlPayload);

    // Protocol payloads
    write_schema!("protocol-list", ProtocolListPayload);
    write_schema!("protocol-get", ProtocolPayload);
    write_schema!("protocol-create", ProtocolPayload);
    write_schema!("protocol-stages", ProtocolStagesPayload);
    write_schema!("protocol-validate", ProtocolValidatePayload);
    write_schema!("protocol-update", ProtocolPayload);
    write_schema!("protocol-delete", ProtocolDeletePayload);
    write_schema!(
        "protocol-find-by-target-type",
        ProtocolFindByTargetTypePayload
    );

    // Protocol run payloads (ext:protocol execution)
    write_schema!("protocol-run-create", ProtocolRunPayload);
    write_schema!("protocol-run-advance", ProtocolRunPayload);
    write_schema!("protocol-run-get", ProtocolRunPayload);
    write_schema!("protocol-run-list", ProtocolRunListPayload);
    write_schema!("protocol-run-complete", ProtocolRunPayload);
    write_schema!("protocol-run-abandon", ProtocolRunPayload);

    // Blueprint payloads
    write_schema!("blueprint-list", BlueprintListPayload);
    write_schema!("blueprint-get", BlueprintPayload);
    write_schema!("blueprint-create", BlueprintPayload);
    write_schema!("blueprint-update", BlueprintPayload);
    write_schema!("blueprint-delete", BlueprintDeletePayload);
    write_schema!("blueprint-validate", BlueprintValidatePayload);
    write_schema!("blueprint-structure", BlueprintStructurePayload);
    write_schema!("blueprint-schema", BlueprintSchemaPayload);
    write_schema!("blueprint-brief", BlueprintBriefPayload);

    // View payloads
    write_schema!("view-list", ViewListPayload);
    write_schema!("view-get", ViewPayload);
    write_schema!("view-create", ViewPayload);
    write_schema!("view-update", ViewPayload);
    write_schema!("view-delete", ViewDeletePayload);

    // Document-view payloads
    write_schema!("composition-list", CompositionListPayload);
    write_schema!("composition-get", CompositionPayload);
    write_schema!("composition-create", CompositionPayload);
    write_schema!("composition-update", CompositionPayload);
    write_schema!("composition-delete", CompositionDeletePayload);
    write_schema!(
        "composition-list-for-container",
        CompositionsForContainerPayload
    );
    write_schema!("composition-shown-in", CompositionsShownInPayload);

    // Theme payloads
    write_schema!("theme-list", ThemeListPayload);
    write_schema!("theme-get", ThemePayload);
    write_schema!("theme-create", ThemePayload);
    write_schema!("theme-update", ThemePayload);
    write_schema!("theme-delete", ThemeDeletePayload);

    // Render payloads
    write_schema!("render-composition", RenderCompositionPayload);
    write_schema!("render-export-bundle", ExportBundlePayload);
    write_schema!("render-okf-bundle", OkfBundlePayload);
    write_schema!("render-markdown", RenderMarkdownPayload);

    // Repo payloads
    write_schema!("repo-create", RepoCreatePayload);
    write_schema!("repo-map", RepoMapPayload);
    write_schema!("migrate-packet", MigratePacketPayload);
    write_schema!("repo-navigation", RepoNavigationPayload);
    write_schema!("repo-copy", RepoCopyPayload);
    write_schema!("repo-diff", RepoDiffPayload);
    write_schema!("repo-merge", RepoMergePayload);
    write_schema!("repo-validate", RepoValidatePayload);
    write_schema!("repo-extensions-list", RepoExtensionsPayload);
    write_schema!("repo-extensions-enable", RepoExtensionsMutatePayload);
    write_schema!("repo-extensions-disable", RepoExtensionsMutatePayload);
    write_schema!(
        "repo-extensions-conformance",
        RepoExtensionsConformancePayload
    );
    write_schema!("repo-init-new", RepoInitNewPayload);
    write_schema!("repo-set-root-container", RepoSetRootContainerPayload);
    write_schema!("repo-unset-root-container", RepoUnsetRootContainerPayload);
    write_schema!("repo-presentation-list", RepoPresentationsPayload);
    write_schema!("repo-presentation-add", RepoPresentationMutatePayload);
    write_schema!("repo-presentation-remove", RepoPresentationMutatePayload);
    write_schema!("repo-guidance-get", RepoGuidancePayload);
    write_schema!("repo-guidance-set", RepoGuidancePayload);
    write_schema!("repo-upgrade", RepoUpgradePayload);
    write_schema!("repo-migrate-identity", RepoMigrateIdentityPayload);
    write_schema!("repo-migrations", RepoMigrationsPayload);
    write_schema!("repo-apply-migration", RepoApplyMigrationPayload);
    write_schema!("repo-doctor", RepoDoctorPayload);
    write_schema!("repo-agent-index", RepoAgentIndexPayload);

    // Attachment payloads
    write_schema!("attachment-list", AttachmentListPayload);
    write_schema!("attachment-add", AttachmentAddPayload);
    write_schema!("attachment-link", AttachmentLinkPayload);
    write_schema!("attachment-unlink", AttachmentUnlinkPayload);
    write_schema!("attachment-remove", AttachmentRemovePayload);
    write_schema!("attachment-update", AttachmentUpdatePayload);
    write_schema!(
        "attachment-resolve-view-attachments",
        ResolveViewAttachmentsPayload
    );
    write_schema!("attachment-policy-get", AttachmentPolicyPayload);

    // Package payloads
    write_schema!("package-list", PackageListPayload);
    write_schema!("package-create", PackageCreatePayload);
    write_schema!("package-import", PackageImportPayload);
    write_schema!("package-install", PackageInstallPayload);
    write_schema!("package-upgrade", PackageUpgradePayload);
    write_schema!("package-export", PackageExportPayload);
    write_schema!("package-update", PackageUpdatePayload);
    write_schema!("package-dependencies", PackageDependenciesPayload);
    write_schema!("package-refs", PackageRefPayload);
    write_schema!("package-imports", PackageImportsPayload);
    write_schema!("package-move", PackageMovePayload);

    // Vocabulary payloads (RFC-006)
    write_schema!("vocabulary-list", VocabularyListPayload);
    write_schema!("vocabulary-get", VocabularyGetPayload);
    write_schema!("vocabulary-create", VocabularyCreatePayload);
    write_schema!("vocabulary-term-create", TermCreatePayload);

    // Lifecycle payloads (RFC-006)
    write_schema!("lifecycle-list", LifecycleListPayload);
    write_schema!("lifecycle-get", LifecycleGetPayload);
    write_schema!("lifecycle-create", LifecycleCreatePayload);
    write_schema!("lifecycle-update", LifecycleUpdatePayload);

    // Term payloads (RFC-006)
    write_schema!("term-list", TermListPayload);
    write_schema!("term-get", TermGetPayload);

    // Vocabulary promote payload (RFC-006)
    write_schema!("vocabulary-promote", PromoteVocabularyPayload);
    write_schema!(
        "vocabulary-promote-blocked",
        PromoteVocabularyBlockedPayload
    );
    write_schema!("vocabulary-derive-tag-set", VocabularyDeriveTagSetPayload);

    // Tree payloads
    write_schema!("tree", TreePayload);

    // Discovery payloads (ext:discovery)
    write_schema!("find", FindPayload);

    // Registry payloads (ext:registry)
    write_schema!("registry-list", RegistryListPayload);
    write_schema!("registry-get", RegistryGetPayload);

    // Context query payloads (ext:addressability)
    write_schema!("context-field", ContextFieldPayload);
    write_schema!("context-record", ContextRecordPayload);
    write_schema!("context-comment-state", ContextCommentStatePayload);
    write_schema!("context-comments", ContextCommentsOnPayload);
    write_schema!("context-record-markdown", ContextRecordMarkdownPayload);

    // Archive payloads (ADR-033, ADR-036)
    write_schema!("archive-pack", ArchivePackPayload);
    write_schema!("archive-unpack", ArchiveUnpackPayload);
    write_schema!("slice-export", SliceExportPayload);

    // Error envelope (ADR-053)
    write_schema!("error-report", ErrorReportPayload);

    println!("done.");
}
