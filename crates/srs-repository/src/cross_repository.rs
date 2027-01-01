//! RFC-062: what the holder needs to know about a relation's end in another repository.
//!
//! Which end is foreign is decided in `srs_core::types::relation` ([R1], [R9]); this module
//! supplies the holder's id and resolves a foreign end within the boundary ([R4], [R6]),
//! through the RFC-049 [`Boundary`](crate::boundary_service::Boundary) the host put on the
//! store. No boundary (a CLI run, a browser session) means every end is `not-in-boundary`.

use crate::boundary_service::Access;
use crate::error::RepositoryError;
use crate::record_store::{get_instance_by_id, LoadedInstance};
use crate::store::{FileStore, RepositoryStore};
use srs_core::types::relation::Relation;
use srs_core::types::relation_type_definition::{RelationTypeDefinition, RelationTypeStatus};
use std::collections::HashMap;

/// The id that decides which ends of `relations` are local. Reads the manifest only when one
/// of them names a repository: with none, every end is local whatever the holder is called.
pub(crate) fn holder_of(
    store: &dyn RepositoryStore,
    relations: &[Relation],
) -> Result<String, RepositoryError> {
    if relations
        .iter()
        .all(|r| r.source_repository_id.is_none() && r.target_repository_id.is_none())
    {
        return Ok(String::new());
    }
    let manifest = store.load_manifest()?;
    Ok(crate::resource_uri::repository_id(&manifest)
        .unwrap_or_default()
        .to_string())
}

/// What resolving a foreign end found, when there is something to say.
pub(crate) struct ForeignEndFinding {
    /// The RFC-049 outcome, or [`TYPE_MISMATCH`].
    pub outcome: &'static str,
    pub message: String,
}

pub(crate) const TYPE_MISMATCH: &str = "foreign-endpoint-type-mismatch";
pub(crate) const TARGET_NOT_FOUND: &str = "target-not-found";
pub(crate) const NOT_IN_BOUNDARY: &str = "not-in-boundary";

/// The other repositories opened during one run, each resolved and opened once.
#[derive(Default)]
pub(crate) struct Neighbours(HashMap<String, Result<FileStore, (&'static str, String)>>);

impl Neighbours {
    fn open(
        &mut self,
        store: &dyn RepositoryStore,
        id: &str,
    ) -> &Result<FileStore, (&'static str, String)> {
        self.0.entry(id.to_string()).or_insert_with(|| {
            let Some(boundary) = store.boundary() else {
                return Err((
                    NOT_IN_BOUNDARY,
                    format!("repository '{id}' is not served here, so the link was not checked"),
                ));
            };
            match boundary.resolve(Some(id), Access::Read) {
                Ok(found) => Ok(FileStore::new(found.path)),
                Err(e) => Err((e.code(), e.to_string())),
            }
        })
    }

    /// Resolve `relation`'s foreign end and test `requireSameType` on it ([R5]). `None` when
    /// both ends are local or the end resolves and fits. `local_type` is the local end's bound
    /// Type; a Note has none and so never satisfies the constraint.
    pub(crate) fn check(
        &mut self,
        store: &dyn RepositoryStore,
        relation: &Relation,
        holder: &str,
        definitions: &[RelationTypeDefinition],
        instance_type_ids: &HashMap<String, String>,
    ) -> Option<ForeignEndFinding> {
        // A malformed id is `validate_relation`'s error; there is nothing to look for.
        let foreign = relation
            .foreign_end(holder)
            .filter(|end| !end.is_malformed())?;
        let repository_id = foreign.repository_id.as_deref()?;
        let finding = |outcome: &'static str, why: String| {
            Some(ForeignEndFinding {
                outcome,
                message: format!(
                    "{outcome}: relation '{}' links to '{}' in repository '{repository_id}': {why}",
                    relation.relation_id, foreign.instance_id
                ),
            })
        };
        let other = match self.open(store, repository_id) {
            Ok(other) => other,
            Err((outcome, why)) => return finding(outcome, why.clone()),
        };
        let foreign_type = match get_instance_by_id(other, foreign.instance_id) {
            Ok(Some(LoadedInstance::Record(r))) => Some(r.type_id),
            Ok(Some(LoadedInstance::Note(_))) => None,
            Ok(None) => {
                return finding(TARGET_NOT_FOUND, "it holds no such record or note".into());
            }
            // The place is a repository, but its content cannot be read: whether the record is
            // there is unknown, so this must not say `target-not-found`.
            Err(e) => return finding("locator-unusable", e.to_string()),
        };
        let same_type_required = definitions.iter().any(|d| {
            d.key == relation.relation_type
                && !matches!(d.status, Some(RelationTypeStatus::Retired))
                && d.require_same_type == Some(true)
        });
        let local_type = [relation.source_end(holder), relation.target_end(holder)]
            .into_iter()
            .find_map(|e| e.local())
            .and_then(|id| instance_type_ids.get(id));
        if same_type_required && (local_type.is_none() || local_type != foreign_type.as_ref()) {
            return finding(
                TYPE_MISMATCH,
                format!(
                    "relation type '{}' requires both ends to have the same Type",
                    relation.relation_type
                ),
            );
        }
        None
    }
}
