use crate::commands::{with_store, CliContext, CompositionCommand};
use crate::output;
use crate::payload::{
    CompositionDeletePayload, CompositionListPayload, CompositionMovePayload, CompositionPayload,
    CompositionsForContainerPayload, CompositionsShownInPayload,
};
use anyhow::Result;
use srs_core::types::view::Composition;
use srs_repository::error::RepositoryError;
use srs_repository::view_service::{
    compositions_for_container_summary, compositions_showing, create_composition_normalized,
    delete_composition, get_composition_by_id, list_compositions_summary, move_composition,
    update_composition, CompositionListFilter, CreateCompositionResult, DeleteCompositionResult,
    GetCompositionResult,
};

pub fn dispatch(ctx: CliContext, cmd: CompositionCommand) -> Result<String> {
    match cmd {
        CompositionCommand::List {
            namespace,
            name,
            container_type,
            root_type,
        } => cmd_composition_list(ctx, namespace, name, container_type, root_type),
        CompositionCommand::Get { id } => cmd_composition_get(ctx, id),
        CompositionCommand::Create { package } => cmd_composition_create(ctx, package),
        CompositionCommand::Update { id } => cmd_composition_update(ctx, id),
        CompositionCommand::Delete { id } => cmd_composition_delete(ctx, id),
        CompositionCommand::Move { id, position } => cmd_composition_move(ctx, id, position),
        CompositionCommand::ListForContainer { container_id } => {
            cmd_composition_list_for_container(ctx, container_id)
        }
        CompositionCommand::ShownIn { target_id } => cmd_composition_shown_in(ctx, target_id),
    }
}

fn cmd_composition_list(
    ctx: CliContext,
    namespace: Option<String>,
    name: Option<String>,
    container_type: Option<String>,
    root_type: Option<String>,
) -> Result<String> {
    let filter = CompositionListFilter {
        namespace,
        name,
        container_type,
        root_type_id: root_type,
    };
    match with_store(&ctx, |store| Ok(list_compositions_summary(store, &filter)?)) {
        Ok(compositions) => {
            output::serialize("composition list", CompositionListPayload { compositions })
        }
        Err(e) => Ok(output::any_err("composition list", &e)),
    }
}

fn cmd_composition_get(ctx: CliContext, id: String) -> Result<String> {
    match with_store(&ctx, |store| Ok(get_composition_by_id(store, &id)?))? {
        GetCompositionResult::Found(dv) => {
            output::serialize("composition get", CompositionPayload { composition: *dv })
        }
        GetCompositionResult::NotFound => Ok(output::repo_err(
            "composition get",
            &RepositoryError::CompositionNotFound {
                view_id: id.clone(),
            },
        )),
    }
}

fn cmd_composition_create(ctx: CliContext, package: Option<String>) -> Result<String> {
    let raw = crate::input::value_from_stdin("Composition")?;
    match with_store(&ctx, |store| {
        Ok(create_composition_normalized(store, raw, package.clone())?)
    }) {
        Ok(CreateCompositionResult { composition }) => {
            output::serialize("composition create", CompositionPayload { composition })
        }
        Err(e) => Ok(output::any_err("composition create", &e)),
    }
}

fn cmd_composition_update(ctx: CliContext, id: String) -> Result<String> {
    let dv: Composition = crate::input::from_stdin("Composition")?;
    match with_store(&ctx, |store| Ok(update_composition(store, &id, dv)?)) {
        Ok(result) => output::serialize(
            "composition update",
            CompositionPayload {
                composition: result.composition,
            },
        ),
        Err(e) => Ok(output::any_err("composition update", &e)),
    }
}

fn cmd_composition_delete(ctx: CliContext, id: String) -> Result<String> {
    match with_store(&ctx, |store| Ok(delete_composition(store, &id)?)) {
        Ok(DeleteCompositionResult { id }) => {
            output::serialize("composition delete", CompositionDeletePayload { id })
        }
        Err(e) => Ok(output::any_err("composition delete", &e)),
    }
}

fn cmd_composition_move(ctx: CliContext, id: String, position: usize) -> Result<String> {
    match with_store(&ctx, |store| Ok(move_composition(store, &id, position)?)) {
        Ok(r) => output::serialize(
            "composition move",
            CompositionMovePayload {
                id: r.id,
                from: r.from,
                to: r.to,
                order: r.order,
            },
        ),
        Err(e) => Ok(output::any_err("composition move", &e)),
    }
}

fn cmd_composition_list_for_container(ctx: CliContext, container_id: String) -> Result<String> {
    match with_store(&ctx, |store| {
        Ok(compositions_for_container_summary(store, &container_id)?)
    }) {
        Ok(compositions) => output::serialize(
            "composition list-for-container",
            CompositionsForContainerPayload {
                container_id,
                compositions,
            },
        ),
        Err(e) => Ok(output::any_err("composition list-for-container", &e)),
    }
}

fn cmd_composition_shown_in(ctx: CliContext, target_id: String) -> Result<String> {
    match with_store(&ctx, |store| Ok(compositions_showing(store, &target_id)?)) {
        Ok(shown) => output::serialize(
            "composition shown-in",
            CompositionsShownInPayload {
                target_id: shown.target_id,
                target_kind: shown.target_kind,
                compositions: shown.compositions,
            },
        ),
        Err(e) => Ok(output::any_err("composition shown-in", &e)),
    }
}
