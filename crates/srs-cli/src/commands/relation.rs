use crate::commands::{with_store, CliContext, RelationCommand};
use crate::output;
use crate::payload::{
    NeighboursPayload, PrecedesChainSplicePayload, ReachPayload, RelationCreatePayload,
    RelationDeletePayload, RelationListPayload, RelationPayload,
};
use anyhow::Result;
use srs_repository::context_query_service::{
    list_neighbours, reach, NeighboursPage, NeighboursQuery, ReachQuery,
};
use srs_repository::error::RepositoryError;
use srs_repository::relation_service::{
    create_relation_auto, delete_relation, get_relation_by_id, insert_into_precedes_chain,
    list_relations, move_in_precedes_chain, parse_relation_input, remove_from_precedes_chain,
    GetRelationResult, InsertIntoPrecedesChainInput, ListRelationsFilter, MoveInPrecedesChainInput,
    RemoveFromPrecedesChainInput,
};

pub fn dispatch(ctx: CliContext, cmd: RelationCommand) -> Result<String> {
    match cmd {
        RelationCommand::List {
            source,
            target,
            relation_type,
            json: _,
        } => cmd_relation_list(ctx, source, target, relation_type),
        RelationCommand::Neighbours {
            id,
            relation_type,
            direction,
            limit,
            offset,
        } => cmd_relation_neighbours(
            ctx,
            NeighboursQuery {
                instance_id: id,
                relation_type,
                direction,
            },
            NeighboursPage { limit, offset },
        ),
        RelationCommand::Reach {
            ids,
            max_hops,
            relation_type,
            category,
            exclude_category,
            direction,
            record_type,
            limit,
        } => cmd_relation_reach(
            ctx,
            ReachQuery {
                start_ids: ids,
                max_hops,
                relation_types: relation_type,
                include_relation_categories: category,
                exclude_relation_categories: exclude_category,
                direction,
                type_filter: record_type,
                limit,
            },
        ),
        RelationCommand::Create { json: _ } => cmd_relation_create(ctx),
        RelationCommand::Get { id, json: _ } => cmd_relation_get(ctx, id),
        RelationCommand::Delete { id, json: _ } => cmd_relation_delete(ctx, id),
        RelationCommand::ChainInsert => cmd_relation_chain_insert(ctx),
        RelationCommand::ChainRemove => cmd_relation_chain_remove(ctx),
        RelationCommand::ChainMove => cmd_relation_chain_move(ctx),
    }
}

fn cmd_relation_list(
    ctx: CliContext,
    source: Option<String>,
    target: Option<String>,
    relation_type: Option<String>,
) -> Result<String> {
    let filter = ListRelationsFilter {
        source,
        target,
        relation_type,
        container_id: ctx.container_id.clone(),
    };
    let relations = with_store(&ctx, |store| Ok(list_relations(store, filter)?))?;
    output::serialize("relation list", RelationListPayload { relations })
}

fn cmd_relation_neighbours(
    ctx: CliContext,
    query: NeighboursQuery,
    page: NeighboursPage,
) -> Result<String> {
    match with_store(&ctx, |store| Ok(list_neighbours(store, query, page)?)) {
        Ok(result) => output::serialize(
            "relation neighbours",
            NeighboursPayload {
                result: result.into(),
            },
        ),
        Err(e) => Ok(output::any_err("relation neighbours", &e)),
    }
}

fn cmd_relation_reach(ctx: CliContext, query: ReachQuery) -> Result<String> {
    match with_store(&ctx, |store| Ok(reach(store, query)?)) {
        Ok(result) => output::serialize(
            "relation reach",
            ReachPayload {
                result: result.into(),
            },
        ),
        Err(e) => Ok(output::any_err("relation reach", &e)),
    }
}

fn cmd_relation_get(ctx: CliContext, id: String) -> Result<String> {
    match with_store(&ctx, |store| Ok(get_relation_by_id(store, &id)?))? {
        GetRelationResult::Found(relation) => output::serialize(
            "relation get",
            RelationPayload {
                relation: *relation,
            },
        ),
        GetRelationResult::NotFound => Ok(output::repo_err(
            "relation get",
            &RepositoryError::RelationNotFound {
                relation_id: id.clone(),
            },
        )),
    }
}

fn cmd_relation_create(ctx: CliContext) -> Result<String> {
    let raw = match crate::input::value_from_stdin("relation") {
        Ok(raw) => raw,
        Err(e) => return Ok(output::any_err("relation create", &e)),
    };
    match with_store(&ctx, |store| {
        if let Some(obj) = raw.as_object() {
            srs_repository::actor_service::reject_supplied_created_by(store, obj)?;
        }
        let relation = parse_relation_input(raw)?;
        Ok(create_relation_auto(store, relation)?)
    }) {
        Ok(result) => output::serialize(
            "relation create",
            RelationCreatePayload {
                relation: result.relation,
                diagnostics: result.diagnostics,
                diagnostics_structured: result
                    .diagnostics_structured
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            },
        ),
        Err(e) => Ok(output::any_err("relation create", &e)),
    }
}

fn cmd_relation_delete(ctx: CliContext, id: String) -> Result<String> {
    match with_store(&ctx, |store| Ok(delete_relation(store, &id)?)) {
        Ok(result) => output::serialize(
            "relation delete",
            RelationDeletePayload {
                relation_id: result.relation_id,
                path: result.path,
            },
        ),
        Err(e) => Ok(output::any_err("relation delete", &e)),
    }
}

fn cmd_relation_chain_insert(ctx: CliContext) -> Result<String> {
    let input: InsertIntoPrecedesChainInput = serde_json::from_reader(std::io::stdin())?;
    match with_store(&ctx, |store| Ok(insert_into_precedes_chain(store, input)?)) {
        Ok(result) => output::serialize(
            "relation chain-insert",
            PrecedesChainSplicePayload {
                created: result.created,
                removed: result.removed,
            },
        ),
        Err(e) => Ok(output::any_err("relation chain-insert", &e)),
    }
}

fn cmd_relation_chain_remove(ctx: CliContext) -> Result<String> {
    let input: RemoveFromPrecedesChainInput = serde_json::from_reader(std::io::stdin())?;
    match with_store(&ctx, |store| Ok(remove_from_precedes_chain(store, input)?)) {
        Ok(result) => output::serialize(
            "relation chain-remove",
            PrecedesChainSplicePayload {
                created: result.created,
                removed: result.removed,
            },
        ),
        Err(e) => Ok(output::any_err("relation chain-remove", &e)),
    }
}

fn cmd_relation_chain_move(ctx: CliContext) -> Result<String> {
    let input: MoveInPrecedesChainInput = serde_json::from_reader(std::io::stdin())?;
    match with_store(&ctx, |store| Ok(move_in_precedes_chain(store, input)?)) {
        Ok(result) => output::serialize(
            "relation chain-move",
            PrecedesChainSplicePayload {
                created: result.created,
                removed: result.removed,
            },
        ),
        Err(e) => Ok(output::any_err("relation chain-move", &e)),
    }
}
