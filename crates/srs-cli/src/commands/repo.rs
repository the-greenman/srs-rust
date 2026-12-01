use crate::commands::{
    with_migration_store, with_store, CliContext, OutputFormat, RepoCommand, RepoExtensionsCommand,
    RepoGuidanceCommand, RepoPresentationCommand, StoreBackend,
};
use crate::output;
use crate::payload::{
    InstancePathRename, MigrationSummaryPayload, RepoAgentIndexPayload, RepoApplyMigrationPayload,
    RepoCopyPayload, RepoCreatePayload, RepoDiffInstanceAdded, RepoDiffInstanceModified,
    RepoDiffInstanceRemoved, RepoDiffInstances, RepoDiffManifest, RepoDiffPackage,
    RepoDiffPackageCategory, RepoDiffPackageItemAdded, RepoDiffPackageItemModified,
    RepoDiffPackageItemRemoved, RepoDiffPayload, RepoDiffRelationAdded, RepoDiffRelationModified,
    RepoDiffRelationRemoved, RepoDiffRelations, RepoDiffSummary, RepoDoctorPayload,
    RepoExtensionsConformancePayload, RepoExtensionsMutatePayload, RepoExtensionsPayload,
    RepoInitNewPayload, RepoMapPayload, RepoMigrateIdentityPayload, RepoMigrationsPayload,
    RepoNavigationPayload, RepoPresentationEntry, RepoPresentationMutatePayload,
    RepoPresentationsPayload, RepoSetRootContainerPayload, RepoUnsetRootContainerPayload,
    RepoUpgradePayload, RepoValidatePayload,
};
use crate::payload::{RepoGuidancePayload, RepoMergePayload};
use anyhow::{Context, Result};
use srs_repository::agent_index_service::{
    build_agent_index_with, get_ai_guidance, set_ai_guidance, AgentIndexOptions, AiGuidance,
};
use srs_repository::analysis::build_repo_map;
use srs_repository::diff::diff_repositories;
use srs_repository::doctor_service::{self, DoctorInput};
use srs_repository::manifest_service::{
    add_declared_extension, add_rendered_presentation, declared_extensions_conformance,
    list_declared_extensions, list_rendered_presentations, remove_declared_extension,
    remove_rendered_presentation, set_manifest_root_container, unset_manifest_root_container,
    AddRenderedPresentationInput, RenderedPresentation, SetManifestRootContainerInput,
};
use srs_repository::merge_service::{merge_apply, merge_preview, MergeSelection};
use srs_repository::migrate_identity_service;
use srs_repository::migration_registry_service;
use srs_repository::navigation_outline_service::repository_navigation_view;
use srs_repository::repository_lifecycle::{
    create_blank_repository, init_new_repository, CreateBlankRepositoryInput,
    InitNewRepositoryInput,
};
use srs_repository::repository_portability::copy_repository;
use srs_repository::srsj::SrsjSession;
use srs_repository::upgrade_repository_paths;
use srs_repository::validation::validate_repository;
use srs_repository::FileStore;

pub fn dispatch(ctx: CliContext, cmd: RepoCommand) -> Result<String> {
    match cmd {
        RepoCommand::Create {
            repository_id,
            namespace,
            title,
            description,
            srs_version,
            package_id,
            package_name,
            package_version,
            package_namespace,
        } => cmd_repo_create(
            ctx,
            CreateBlankRepositoryInput {
                namespace: Some(namespace),
                title,
                description,
                repository_id,
                srs_version,
                package_id,
                package_name,
                package_version,
                package_namespace,
            },
        ),
        RepoCommand::Map { json: _ } => cmd_repo_map(ctx),
        RepoCommand::Navigation { depth, coverage } => cmd_repo_navigation(ctx, depth, coverage),
        RepoCommand::AgentIndex {
            exclude_core_types,
            no_counts,
        } => cmd_repo_agent_index(
            ctx,
            AgentIndexOptions {
                exclude_core_types,
                no_counts,
            },
        ),
        RepoCommand::SetRootContainer { container_id } => {
            cmd_repo_set_root_container(ctx, container_id)
        }
        RepoCommand::UnsetRootContainer => cmd_repo_unset_root_container(ctx),
        RepoCommand::Copy {
            from,
            to,
            from_store,
            to_store,
        } => cmd_repo_copy(ctx, from, to, from_store, to_store),
        RepoCommand::Diff {
            from,
            to,
            from_store,
            to_store,
        } => cmd_repo_diff(ctx, from, to, from_store, to_store),
        RepoCommand::MergePreview { from, selection } => {
            cmd_repo_merge_preview(ctx, from, selection)
        }
        RepoCommand::MergeApply { from } => cmd_repo_merge_apply(ctx, from),
        RepoCommand::Validate { json: _ } => cmd_repo_validate(ctx),
        RepoCommand::Extensions(ext_cmd) => cmd_repo_extensions_dispatch(ctx, ext_cmd),
        RepoCommand::Presentation(pres_cmd) => cmd_repo_presentation_dispatch(ctx, pres_cmd),
        RepoCommand::Guidance(RepoGuidanceCommand::Get) => {
            let guidance = with_store(&ctx, |store| Ok(get_ai_guidance(store)?))?;
            output::serialize("repo guidance get", RepoGuidancePayload::from(guidance))
        }
        RepoCommand::Guidance(RepoGuidanceCommand::Set) => {
            let input: AiGuidance = crate::input::from_stdin("aiGuidance")?;
            let guidance = with_store(&ctx, |store| Ok(set_ai_guidance(store, input)?))?;
            output::serialize(
                "repo guidance set",
                RepoGuidancePayload::from(Some(guidance)),
            )
        }
        RepoCommand::InitNew {
            repository_id,
            namespace,
            title,
            description,
        } => cmd_repo_init_new(ctx, repository_id, namespace, title, description),
        RepoCommand::Upgrade => cmd_repo_upgrade(ctx),
        RepoCommand::MigrateIdentity => cmd_repo_migrate_identity(ctx),
        RepoCommand::Migrations => cmd_repo_migrations(ctx),
        RepoCommand::ApplyMigration { id } => cmd_repo_apply_migration(ctx, id),
        RepoCommand::Doctor { fix } => cmd_repo_doctor(ctx, fix),
    }
}

fn cmd_repo_upgrade(ctx: CliContext) -> Result<String> {
    let store = match ctx.store {
        StoreBackend::File => FileStore::new(&ctx.repo),
        _ => {
            return Err(crate::commands::invalid_input(
                "repo upgrade only supports file-backed repositories (--store file)",
            ))
        }
    };
    let result = upgrade_repository_paths(&store)?;
    output::serialize(
        "repo upgrade",
        RepoUpgradePayload {
            total_instances: result.total_instances,
            already_canonical_count: result.already_canonical_count,
            renames: result
                .renames
                .into_iter()
                .map(|r| InstancePathRename {
                    instance_id: r.instance_id,
                    from_path: r.from_path,
                    to_path: r.to_path,
                })
                .collect(),
        },
    )
}

fn cmd_repo_migrate_identity(ctx: CliContext) -> Result<String> {
    let result = with_store(&ctx, |store| {
        migrate_identity_service::migrate_identity(store).map_err(anyhow::Error::from)
    })?;
    output::serialize(
        "repo migrate-identity",
        RepoMigrateIdentityPayload::from(result),
    )
}

fn cmd_repo_migrations(ctx: CliContext) -> Result<String> {
    let migrations = with_migration_store(&ctx, |store| {
        migration_registry_service::list_migrations(store).map_err(anyhow::Error::from)
    })?;
    output::serialize(
        "repo migrations",
        RepoMigrationsPayload {
            migrations: migrations
                .into_iter()
                .map(MigrationSummaryPayload::from)
                .collect(),
        },
    )
}

fn cmd_repo_apply_migration(ctx: CliContext, id: String) -> Result<String> {
    let result = with_migration_store(&ctx, |store| {
        migration_registry_service::apply_migration(store, &id).map_err(anyhow::Error::from)
    })?;
    output::serialize(
        "repo apply-migration",
        RepoApplyMigrationPayload {
            id: result.id,
            payload: result.payload,
        },
    )
}

fn cmd_repo_doctor(ctx: CliContext, fix: bool) -> Result<String> {
    let report = with_store(&ctx, |store| {
        doctor_service::doctor(store, DoctorInput { fix }).map_err(anyhow::Error::from)
    })?;
    output::serialize("repo doctor", RepoDoctorPayload::from(report))
}

/// Adapter only: every default lives in `create_blank_repository` (#1151).
fn cmd_repo_create(ctx: CliContext, input: CreateBlankRepositoryInput) -> Result<String> {
    let result = match ctx.store {
        StoreBackend::File => {
            let store = FileStore::new(&ctx.repo);
            create_blank_repository(&store, input)?
        }
        StoreBackend::Json => {
            let mut session = SrsjSession::create(&ctx.repo).with_context(|| {
                format!("Failed to create .srsj session at {}", ctx.repo.display())
            })?;
            let result = create_blank_repository(session.store(), input)?;
            session.flush()?;
            result
        }
    };

    output::serialize(
        "repo create",
        RepoCreatePayload {
            repo_root: result.repo_root,
            repository_id: result.repository_id,
            package_id: result.package_id,
            identity_instance_id: result.identity_instance_id,
        },
    )
}

fn cmd_repo_extensions_dispatch(ctx: CliContext, cmd: RepoExtensionsCommand) -> Result<String> {
    match cmd {
        RepoExtensionsCommand::List { json: _ } => cmd_repo_extensions_list(ctx),
        RepoExtensionsCommand::Enable {
            extension_id,
            json: _,
        } => cmd_repo_extensions_enable(ctx, extension_id),
        RepoExtensionsCommand::Disable {
            extension_id,
            json: _,
        } => cmd_repo_extensions_disable(ctx, extension_id),
        RepoExtensionsCommand::Conformance => cmd_repo_extensions_conformance(ctx),
    }
}

fn cmd_repo_extensions_conformance(ctx: CliContext) -> Result<String> {
    let report = with_store(&ctx, |store| Ok(declared_extensions_conformance(store)?))?;
    output::serialize(
        "repo extensions conformance",
        RepoExtensionsConformancePayload::from(report),
    )
}

fn cmd_repo_extensions_list(ctx: CliContext) -> Result<String> {
    let extensions = with_store(&ctx, |store| Ok(list_declared_extensions(store)?))?;
    output::serialize("repo extensions list", RepoExtensionsPayload { extensions })
}

fn cmd_repo_extensions_enable(ctx: CliContext, extension_id: String) -> Result<String> {
    let extensions = with_store(&ctx, |store| {
        Ok(add_declared_extension(store, &extension_id)?)
    })?;
    output::serialize(
        "repo extensions enable",
        RepoExtensionsMutatePayload {
            extension_id,
            extensions,
        },
    )
}

fn cmd_repo_extensions_disable(ctx: CliContext, extension_id: String) -> Result<String> {
    let extensions = with_store(&ctx, |store| {
        Ok(remove_declared_extension(store, &extension_id)?)
    })?;
    output::serialize(
        "repo extensions disable",
        RepoExtensionsMutatePayload {
            extension_id,
            extensions,
        },
    )
}

fn presentation_entries(presentations: Vec<RenderedPresentation>) -> Vec<RepoPresentationEntry> {
    presentations
        .into_iter()
        .map(|p| RepoPresentationEntry {
            composition_id: p.composition_id,
            format: p.format,
            output_path: p.output_path,
            is_default: p.is_default,
        })
        .collect()
}

fn cmd_repo_presentation_dispatch(ctx: CliContext, cmd: RepoPresentationCommand) -> Result<String> {
    match cmd {
        RepoPresentationCommand::List => cmd_repo_presentation_list(ctx),
        RepoPresentationCommand::Add {
            composition_id,
            output_path,
            render_format,
            default,
        } => cmd_repo_presentation_add(ctx, composition_id, output_path, render_format, default),
        RepoPresentationCommand::Remove { composition_id } => {
            cmd_repo_presentation_remove(ctx, composition_id)
        }
    }
}

fn cmd_repo_presentation_list(ctx: CliContext) -> Result<String> {
    let presentations = with_store(&ctx, |store| Ok(list_rendered_presentations(store)?))?;
    output::serialize(
        "repo presentation list",
        RepoPresentationsPayload {
            presentations: presentation_entries(presentations),
        },
    )
}

fn cmd_repo_presentation_add(
    ctx: CliContext,
    composition_id: String,
    output_path: String,
    format: Option<String>,
    default: bool,
) -> Result<String> {
    let input = AddRenderedPresentationInput {
        composition_id: composition_id.clone(),
        output_path,
        format,
        is_default: default.then_some(true),
    };
    let presentations = with_store(&ctx, |store| Ok(add_rendered_presentation(store, input)?))?;
    output::serialize(
        "repo presentation add",
        RepoPresentationMutatePayload {
            composition_id,
            presentations: presentation_entries(presentations),
        },
    )
}

fn cmd_repo_presentation_remove(ctx: CliContext, composition_id: String) -> Result<String> {
    let presentations = with_store(&ctx, |store| {
        Ok(remove_rendered_presentation(store, &composition_id)?)
    })?;
    output::serialize(
        "repo presentation remove",
        RepoPresentationMutatePayload {
            composition_id,
            presentations: presentation_entries(presentations),
        },
    )
}

fn cmd_repo_map(ctx: CliContext) -> Result<String> {
    let repo_map = with_store(&ctx, |store| Ok(build_repo_map(store)?))?;
    output::serialize("repo map", RepoMapPayload { repo_map })
}

fn cmd_repo_navigation(ctx: CliContext, depth: Option<u32>, coverage: bool) -> Result<String> {
    let (navigation, outline, coverage) = with_store(&ctx, |store| {
        Ok(repository_navigation_view(
            store,
            depth,
            ctx.format == OutputFormat::Text,
            coverage,
        )?)
    })?;
    output::serialize(
        "repo navigation",
        RepoNavigationPayload {
            navigation,
            outline,
            coverage_text: coverage.as_ref().map(|c| c.to_text()),
            coverage,
        },
    )
}

fn cmd_repo_agent_index(ctx: CliContext, opts: AgentIndexOptions) -> Result<String> {
    let agent_index = with_store(&ctx, |store| Ok(build_agent_index_with(store, &opts)?))?;
    let rendered = render_agent_index(&agent_index);
    output::serialize(
        "repo agent-index",
        RepoAgentIndexPayload {
            agent_index,
            rendered,
        },
    )
}

fn render_agent_index(idx: &srs_repository::agent_index_service::AgentIndex) -> String {
    let mut out = String::new();
    out.push_str("# Agent Index\n\n");
    if let Some(title) = &idx.title {
        out.push_str(&format!("**{}**", title));
        if let Some(desc) = &idx.description {
            out.push_str(&format!(" — {}", desc));
        }
        out.push('\n');
    } else if let Some(desc) = &idx.description {
        out.push_str(desc);
        out.push('\n');
    }
    if let Some(id) = &idx.repository_id {
        out.push_str(&format!("\nRepository ID: `{}`\n", id));
    }
    if let (Some(total), Some(records), Some(notes)) = (idx.total_instances, idx.records, idx.notes)
    {
        out.push_str(&format!(
            "\nContents: {total} instances ({records} records, {notes} notes)\n"
        ));
    }
    if !idx.types.is_empty() {
        out.push_str("\n## Types\n\n");
        for t in &idx.types {
            out.push_str(&format!(
                "- `{}/{}` v{} ({} fields)",
                t.namespace, t.name, t.version, t.field_count
            ));
            if let Some(desc) = &t.description {
                out.push_str(&format!(" — {}", desc));
            }
            out.push('\n');
        }
    }
    if !idx.sections.is_empty() {
        out.push_str("\n## Sections\n\n");
        for s in &idx.sections {
            out.push_str(&format!(
                "- **{}** (`{}`, type `{}`)\n",
                s.label, s.instance_id, s.type_name
            ));
        }
    }
    if !idx.entry_points.is_empty() {
        out.push_str("\n## Suggested Entry Points\n\n");
        for ep in &idx.entry_points {
            match &ep.uri {
                Some(uri) => out.push_str(&format!("- `{}` ({})\n", ep.path, uri)),
                None => out.push_str(&format!("- `{}`\n", ep.path)),
            }
        }
    }
    out
}

fn cmd_repo_set_root_container(ctx: CliContext, container_id: String) -> Result<String> {
    let input = SetManifestRootContainerInput { container_id };
    let result = with_store(&ctx, |store| Ok(set_manifest_root_container(store, input)?))?;
    output::serialize(
        "repo set-root-container",
        RepoSetRootContainerPayload {
            container_id: result.container_id,
            identity_instance_id: result.identity_instance_id,
            title: result.title,
            member_instance_ids: result.member_instance_ids,
        },
    )
}

fn cmd_repo_unset_root_container(ctx: CliContext) -> Result<String> {
    let result = with_store(&ctx, |store| Ok(unset_manifest_root_container(store)?))?;
    output::serialize(
        "repo unset-root-container",
        RepoUnsetRootContainerPayload {
            container_id: result.container_id,
            identity_instance_id: result.identity_instance_id,
        },
    )
}

fn cmd_repo_copy(
    _ctx: CliContext,
    from: std::path::PathBuf,
    to: std::path::PathBuf,
    from_store: Option<StoreBackend>,
    to_store: Option<StoreBackend>,
) -> Result<String> {
    let from_store = from_store.unwrap_or_else(|| infer_copy_store(&from));
    let to_store = to_store.unwrap_or_else(|| infer_copy_store(&to));

    match (from_store, to_store) {
        (StoreBackend::File, StoreBackend::File) => {
            let source = FileStore::new(&from);
            let target = FileStore::new(&to);
            copy_repository(&source, &target)?;
        }
        (StoreBackend::File, StoreBackend::Json) => {
            let source = FileStore::new(&from);
            let mut target = SrsjSession::create(&to)
                .with_context(|| format!("Failed to create .srsj session at {}", to.display()))?;
            copy_repository(&source, target.store())?;
            target.flush()?;
        }
        (StoreBackend::Json, StoreBackend::File) => {
            let source = SrsjSession::open(&from)
                .with_context(|| format!("Failed to open .srsj session at {}", from.display()))?;
            let target = FileStore::new(&to);
            copy_repository(source.store(), &target)?;
        }
        (StoreBackend::Json, StoreBackend::Json) => {
            let source = SrsjSession::open(&from)
                .with_context(|| format!("Failed to open .srsj session at {}", from.display()))?;
            let mut target = SrsjSession::create(&to)
                .with_context(|| format!("Failed to create .srsj session at {}", to.display()))?;
            copy_repository(source.store(), target.store())?;
            target.flush()?;
        }
    }
    output::serialize("repo copy", RepoCopyPayload { from, to })
}

fn open_merge_source(from: &std::path::Path) -> Result<std::fs::File> {
    std::fs::File::open(from)
        .map_err(|e| crate::commands::io_failure("cannot open archive", from, e))
}

fn cmd_repo_merge_preview(
    ctx: CliContext,
    from: std::path::PathBuf,
    selection: bool,
) -> Result<String> {
    let file = open_merge_source(&from)?;
    let selection: Option<MergeSelection> = selection
        .then(|| crate::input::from_stdin("merge selection"))
        .transpose()?;
    let report = with_store(&ctx, |store| {
        Ok(merge_preview(store, file, selection.as_ref())?)
    })?;
    output::serialize("repo merge-preview", RepoMergePayload::from(report))
}

fn cmd_repo_merge_apply(ctx: CliContext, from: std::path::PathBuf) -> Result<String> {
    let file = open_merge_source(&from)?;
    let selection: MergeSelection = crate::input::from_stdin("merge selection")?;
    let report = with_store(&ctx, |store| Ok(merge_apply(store, file, &selection)?))?;
    output::serialize("repo merge-apply", RepoMergePayload::from(report))
}

fn cmd_repo_diff(
    _ctx: CliContext,
    from: std::path::PathBuf,
    to: std::path::PathBuf,
    from_store: Option<StoreBackend>,
    to_store: Option<StoreBackend>,
) -> Result<String> {
    let from_store = from_store.unwrap_or_else(|| infer_copy_store(&from));
    let to_store = to_store.unwrap_or_else(|| infer_copy_store(&to));

    let diff = match (from_store, to_store) {
        (StoreBackend::File, StoreBackend::File) => {
            let source = FileStore::new(&from);
            let target = FileStore::new(&to);
            diff_repositories(&source, &target)?
        }
        (StoreBackend::File, StoreBackend::Json) => {
            let source = FileStore::new(&from);
            let target = SrsjSession::open(&to)
                .with_context(|| format!("Failed to open .srsj session at {}", to.display()))?;
            diff_repositories(&source, target.store())?
        }
        (StoreBackend::Json, StoreBackend::File) => {
            let source = SrsjSession::open(&from)
                .with_context(|| format!("Failed to open .srsj session at {}", from.display()))?;
            let target = FileStore::new(&to);
            diff_repositories(source.store(), &target)?
        }
        (StoreBackend::Json, StoreBackend::Json) => {
            let source = SrsjSession::open(&from)
                .with_context(|| format!("Failed to open .srsj session at {}", from.display()))?;
            let target = SrsjSession::open(&to)
                .with_context(|| format!("Failed to open .srsj session at {}", to.display()))?;
            diff_repositories(source.store(), target.store())?
        }
    };

    output::serialize(
        "repo diff",
        RepoDiffPayload {
            from,
            to,
            summary: RepoDiffSummary {
                instances_added: diff.summary.instances_added,
                instances_removed: diff.summary.instances_removed,
                instances_modified: diff.summary.instances_modified,
                relations_added: diff.summary.relations_added,
                relations_removed: diff.summary.relations_removed,
                relations_modified: diff.summary.relations_modified,
                fields_added: diff.summary.fields_added,
                fields_removed: diff.summary.fields_removed,
                fields_modified: diff.summary.fields_modified,
                record_types_added: diff.summary.record_types_added,
                record_types_removed: diff.summary.record_types_removed,
                record_types_modified: diff.summary.record_types_modified,
                blueprints_added: diff.summary.blueprints_added,
                blueprints_removed: diff.summary.blueprints_removed,
                blueprints_modified: diff.summary.blueprints_modified,
                compositions_added: diff.summary.compositions_added,
                compositions_removed: diff.summary.compositions_removed,
                compositions_modified: diff.summary.compositions_modified,
            },
            manifest: RepoDiffManifest {
                namespace_changed: diff.manifest.namespace_changed,
                srs_version_changed: diff.manifest.srs_version_changed,
                extensions_added: diff.manifest.extensions_added,
                extensions_removed: diff.manifest.extensions_removed,
            },
            instances: RepoDiffInstances {
                added: diff
                    .instances
                    .added
                    .into_iter()
                    .map(|i| RepoDiffInstanceAdded {
                        instance_id: i.instance_id,
                        tier: i.tier,
                        value: i.value,
                    })
                    .collect(),
                removed: diff
                    .instances
                    .removed
                    .into_iter()
                    .map(|i| RepoDiffInstanceRemoved {
                        instance_id: i.instance_id,
                        tier: i.tier,
                        value: i.value,
                    })
                    .collect(),
                modified: diff
                    .instances
                    .modified
                    .into_iter()
                    .map(|i| RepoDiffInstanceModified {
                        instance_id: i.instance_id,
                        tier: i.tier,
                        from_value: i.from_value,
                        to_value: i.to_value,
                    })
                    .collect(),
            },
            relations: RepoDiffRelations {
                added: diff
                    .relations
                    .added
                    .into_iter()
                    .map(|r| RepoDiffRelationAdded {
                        relation_id: r.relation_id,
                        value: r.value,
                    })
                    .collect(),
                removed: diff
                    .relations
                    .removed
                    .into_iter()
                    .map(|r| RepoDiffRelationRemoved {
                        relation_id: r.relation_id,
                        value: r.value,
                    })
                    .collect(),
                modified: diff
                    .relations
                    .modified
                    .into_iter()
                    .map(|r| RepoDiffRelationModified {
                        relation_id: r.relation_id,
                        from_value: r.from_value,
                        to_value: r.to_value,
                    })
                    .collect(),
            },
            package: RepoDiffPackage {
                fields: map_pkg_category(diff.package.fields),
                record_types: map_pkg_category(diff.package.record_types),
                blueprints: map_pkg_category(diff.package.blueprints),
                compositions: map_pkg_category(diff.package.compositions),
            },
        },
    )
}

fn map_pkg_category(cat: srs_repository::diff::DiffPackageCategory) -> RepoDiffPackageCategory {
    RepoDiffPackageCategory {
        added: cat
            .added
            .into_iter()
            .map(|i| RepoDiffPackageItemAdded {
                id: i.id,
                namespace: i.namespace,
                name: i.name,
                version: i.version,
                value: i.value,
            })
            .collect(),
        removed: cat
            .removed
            .into_iter()
            .map(|i| RepoDiffPackageItemRemoved {
                id: i.id,
                namespace: i.namespace,
                name: i.name,
                version: i.version,
                value: i.value,
            })
            .collect(),
        modified: cat
            .modified
            .into_iter()
            .map(|i| RepoDiffPackageItemModified {
                id: i.id,
                namespace: i.namespace,
                name: i.name,
                from_value: i.from_value,
                to_value: i.to_value,
            })
            .collect(),
    }
}

fn infer_copy_store(path: &std::path::Path) -> StoreBackend {
    if path.extension().and_then(|ext| ext.to_str()) == Some("srsj") || path.is_file() {
        StoreBackend::Json
    } else {
        StoreBackend::File
    }
}

fn cmd_repo_validate(ctx: CliContext) -> Result<String> {
    let report = with_store(&ctx, |store| Ok(validate_repository(store)?))?;

    if report.is_ok() {
        output::serialize("repo validate", RepoValidatePayload::from(report))
    } else {
        let diagnostics: Vec<String> = report
            .diagnostics
            .iter()
            .filter(|d| d.severity == srs_repository::validation::DiagnosticSeverity::Error)
            .map(|d| format!("[{}] {}", d.relative_path, d.message))
            .collect();
        // unclassified until validation diagnostics carry codes (#1264)
        Ok(output::err_with_payload(
            output::OutputDTO::err("repo validate", diagnostics),
            RepoValidatePayload::from(report),
        ))
    }
}

fn cmd_repo_init_new(
    ctx: CliContext,
    repository_id: Option<String>,
    namespace: String,
    title: String,
    description: Option<String>,
) -> Result<String> {
    let input = InitNewRepositoryInput {
        repository_id,
        namespace,
        title,
        description,
    };
    let result = with_store(&ctx, |store| Ok(init_new_repository(store, input)?))?;
    output::serialize(
        "repo init-new",
        RepoInitNewPayload {
            repository_id: result.repository_id,
            namespace: result.namespace,
            package_id: result.package_id,
            package_version: result.package_version,
        },
    )
}
