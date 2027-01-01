//! # Fork service (srs-rust#1136)
//!
//! "Make local copy": clone records into NEW records linked `derived-from` their originals,
//! and swap the clones into ONE container in place. Container copy
//! ([`crate::container_service::copy_container`]) forks its anchor through the same core.
//!
//! One fork core ([`fork_records`]) = [`record_store::create_record_successor`] with
//! `derived-from` (actor stamping from the session, relation validation, same type and
//! fieldValues, initial lifecycle state). Tier 2 records only. The fork carries the original's
//! `fieldValues`, its envelope extras (`meta`, `sourceRefs`, ...) verbatim and its `tags`
//! (rfc-decision-2e0cd70a: a write never silently drops what it does not understand,
//! srs-rust#1478). It does not copy identity, timestamps, `createdBy` (stamped from the
//! session, RFC-046) or lifecycle state (initial).

use crate::container_service;
use crate::error::RepositoryError;
use crate::record_store::{self, attempt_rollback_delete, CreateRecordSuccessorInput};
use crate::store::RepositoryStore;
use serde::{Deserialize, Serialize};
use srs_core::arrangement;
use srs_core::types::relation::{Relation, RelationEnd};
use std::collections::BTreeMap;

/// The relation type a fork asserts (fork -> original).
pub const FORK_RELATION_TYPE: &str = "derived-from";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkPair {
    pub original_id: String,
    pub fork_id: String,
    /// Ids of the relations carried onto this fork (srs-rust#1354); empty by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_relation_ids: Vec<String>,
}

/// Which of the original's relations a fork re-creates (srs-rust#1354, ADR-054).
/// `derived-from` is never carried.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "mcp-schema", derive(schemars::JsonSchema))]
pub enum CarryRelations {
    /// Today's behaviour: the fork is linked only `derived-from` its original.
    #[default]
    None,
    /// Relations where the original is the source.
    Outgoing,
    /// Relations where the original is the source or the target.
    All,
}

/// Options of [`fork_subtree`].
#[derive(Debug, Clone, Default)]
pub struct ForkOptions {
    /// Fork into this container; when the original is not a member it is appended to the
    /// container's outline first. Wins over the `container_id` argument.
    pub target_container: Option<String>,
    pub carry_relations: CarryRelations,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkResult {
    pub container_id: String,
    pub forks: Vec<ForkPair>,
    pub relations: Vec<Relation>,
    /// The relations carried onto the forks (srs-rust#1354); omitted when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carried_relations: Vec<Relation>,
    /// Warnings about carried links into other repositories (RFC-062 [R6]); omitted when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics_structured: Vec<crate::diagnostic::Diagnostic>,
}

/// The record to fork. An id the repository does not hold is `instance-not-found`, as
/// `record get` reports it (srs-rust#1683); only a held instance that is not a record is
/// the tier complaint.
fn require_forkable_record(
    store: &dyn RepositoryStore,
    id: &str,
) -> Result<srs_core::types::record::Record, RepositoryError> {
    if store.find_instance(id)?.is_none() {
        return Err(RepositoryError::InstanceNotFound { id: id.to_string() });
    }
    record_store::get_record_by_id(store, id)?.ok_or_else(|| RepositoryError::InvalidInput {
        message: format!("{id} is not a Tier 2 record; only records can be forked"),
    })
}

/// THE fork core. Forks `ids` in order; on any failure every fork already created is
/// removed again (best effort, ADR-024) and nothing is left behind.
pub fn fork_records(
    store: &dyn RepositoryStore,
    ids: &[String],
) -> Result<(Vec<ForkPair>, Vec<Relation>), RepositoryError> {
    let mut pairs: Vec<ForkPair> = Vec::new();
    let mut relations = Vec::new();
    for id in ids {
        let step = (|| {
            let original = require_forkable_record(store, id)?;
            // `Record.extra` is flattened, so it can never hold one of `Record`'s own keys:
            // everything in it is an extra the successor core accepts.
            let mut made = record_store::create_record_successor(
                store,
                id,
                CreateRecordSuccessorInput {
                    relation_type: Some(FORK_RELATION_TYPE.to_string()),
                    field_values: original.field_values.clone(),
                    lifecycle_state: None,
                    type_version: None,
                    extra: original.extra.clone(),
                },
            )?;
            // `tags` is a `Record` field the successor input has no slot for (it is a reserved
            // envelope key), so carry it onto the freshly created fork.
            if original.tags.is_some() {
                made.record.tags = original.tags.clone();
                store.save_record(&made.record)?;
            }
            Ok(made)
        })();
        match step {
            Ok(r) => {
                pairs.push(ForkPair {
                    original_id: id.clone(),
                    fork_id: r.record.instance_id,
                    carried_relation_ids: Vec::new(),
                });
                relations.push(r.relation);
            }
            Err(e) => {
                for p in &pairs {
                    attempt_rollback_delete(store, &p.fork_id);
                }
                return Err(e);
            }
        }
    }
    Ok((pairs, relations))
}

/// Re-create the relations of the originals on their forks (srs-rust#1354). A relation is
/// carried when its source is a forked original (or, for `All`, its target); an end that is
/// itself forked in this call is re-pointed to that fork, so a relation between two forked
/// records is created once, between both forks. An end that is not forked here but has a
/// `derived-from` counterpart (counterpart -> end) among the members of `container_id` is
/// re-pointed to it (srs-rust#1377), whichever was forked first; several counterparts refuse
/// with `fork-ambiguous-counterpart`. An edge already present (same type, ends) is not
/// duplicated. `derived-from` is never carried and the
/// originals' relations are untouched. Created through the normal relation path, so type
/// validation and session-actor stamping apply. `created` collects what was made (rollback).
fn carry_relations(
    store: &dyn RepositoryStore,
    forks: &mut [ForkPair],
    mode: CarryRelations,
    container_id: &str,
    created: &mut Vec<Relation>,
    diagnostics: &mut (Vec<String>, Vec<crate::diagnostic::Diagnostic>),
) -> Result<(), RepositoryError> {
    if mode == CarryRelations::None {
        return Ok(());
    }
    let members: std::collections::BTreeSet<String> =
        container_service::list_members(store, container_id)?
            .into_iter()
            .collect();
    let all = crate::relation_service::load_relations(store)?;
    let holder = crate::cross_repository::holder_of(store, &all)?;
    // original -> its forks that are members of the target container (before this call's swap).
    let mut counterparts: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for r in &all {
        if r.relation_type == FORK_RELATION_TYPE
            && r.foreign_end(&holder).is_none()
            && members.contains(&r.source_instance_id)
        {
            counterparts
                .entry(&r.target_instance_id)
                .or_default()
                .push(r.source_instance_id.clone());
        }
    }
    let map: BTreeMap<String, usize> = forks
        .iter()
        .enumerate()
        .map(|(i, p)| (p.original_id.clone(), i))
        .collect();
    let fork_ids: Vec<String> = forks.iter().map(|p| p.fork_id.clone()).collect();
    // An end in another repository stays as it is (RFC-062 [R9]).
    let sub = |end: RelationEnd| -> Result<String, RepositoryError> {
        let Some(id) = end.local() else {
            return Ok(end.instance_id.to_string());
        };
        if let Some(&i) = map.get(id) {
            return Ok(fork_ids[i].clone());
        }
        match counterparts.get(id).map(Vec::as_slice) {
            None | Some([]) => Ok(id.to_string()),
            Some([one]) => Ok(one.clone()),
            Some(many) => Err(RepositoryError::ForkAmbiguousCounterpart {
                end_id: id.to_string(),
                container_id: container_id.to_string(),
                counterparts: many.to_vec(),
            }),
        }
    };
    let forked = |end: RelationEnd| end.local().and_then(|id| map.get(id)).copied();
    let todo: Vec<Relation> = all
        .iter()
        .filter(|r| {
            r.relation_type != FORK_RELATION_TYPE
                && (forked(r.source_end(&holder)).is_some()
                    || (mode == CarryRelations::All && forked(r.target_end(&holder)).is_some()))
        })
        .cloned()
        .collect();
    for r in todo {
        // The fork the relation hangs off (source side first) lists it.
        let owner = forked(r.source_end(&holder)).or_else(|| forked(r.target_end(&holder)));
        let mut c = r.clone();
        c.relation_id = String::new();
        c.created_at = None;
        c.created_by = None;
        c.source_instance_id = sub(r.source_end(&holder))?;
        c.target_instance_id = sub(r.target_end(&holder))?;
        if all
            .iter()
            .chain(created.iter())
            .any(|e| e.same_edge(&c, &holder))
        {
            continue;
        }
        let made = crate::relation_service::create_relation_auto(store, c)?;
        diagnostics.0.extend(made.diagnostics);
        diagnostics.1.extend(made.diagnostics_structured);
        let made = made.relation;
        if let Some(i) = owner {
            forks[i].carried_relation_ids.push(made.relation_id.clone());
        }
        created.push(made);
    }
    Ok(())
}

/// Fork the arrangement subtree rooted at `root_instance_id` and swap the forks into ONE
/// container in place (same order and depth). That container is `opts.target_container`
/// when given (the original is appended to its outline first if it is not yet a member),
/// else `container_id`. Other containers keep the originals. The anchor/identity entries
/// cannot be forked this way, and the repository root container is refused. With
/// `opts.carry_relations` the originals' relations are re-created on the forks
/// ([`carry_relations`]). Everything created is removed again on failure (best effort,
/// ADR-024). v1: a forked entry that anchors a child container leaves that container
/// pointing at the original. Forking only READS the originals, so the session write guard
/// checks the target container alone.
pub fn fork_subtree(
    store: &dyn RepositoryStore,
    container_id: Option<&str>,
    root_instance_id: &str,
    opts: &ForkOptions,
) -> Result<ForkResult, RepositoryError> {
    let container_id = opts
        .target_container
        .as_deref()
        .or(container_id)
        .ok_or_else(|| RepositoryError::InvalidInput {
            message: "a container is required: the container the fork is swapped into".into(),
        })?;
    if container_service::is_root_container(store, container_id) {
        return Err(RepositoryError::ContainerIsRepositoryRoot {
            container_id: container_id.to_string(),
        });
    }
    let mut container = container_service::get_container(store, container_id)?;
    let mut added = false;
    if opts.target_container.is_some()
        && !container
            .member_instance_ids
            .iter()
            .flatten()
            .any(|e| e.instance_id == root_instance_id)
    {
        require_forkable_record(store, root_instance_id)?;
        container_service::add_member(store, container_id, root_instance_id, None, None)?;
        added = true;
        container = container_service::get_container(store, container_id)?;
    }
    let undo_add = |store: &dyn RepositoryStore| {
        if added {
            let _ = container_service::remove_member(store, container_id, root_instance_id);
        }
    };
    let entries = container.member_instance_ids.clone().unwrap_or_default();
    let Some(idx) = entries
        .iter()
        .position(|e| e.instance_id == root_instance_id)
    else {
        return Err(RepositoryError::InvalidInput {
            message: format!("{root_instance_id} is not a member of container {container_id}"),
        });
    };
    let ids: Vec<String> = entries[idx..idx + arrangement::run_len(&entries, idx)]
        .iter()
        .map(|e| e.instance_id.clone())
        .collect();
    // Pre-validate the whole run before creating anything.
    for id in &ids {
        if container.anchor_instance_id.as_deref() == Some(id)
            || container.identity_instance_id.as_deref() == Some(id)
        {
            undo_add(store);
            return Err(RepositoryError::InvalidInput {
                message: format!(
                    "{id} is the anchor/identity of {container_id}; it cannot be forked in place"
                ),
            });
        }
    }
    let (mut forks, relations) = match fork_records(store, &ids) {
        Ok(v) => v,
        Err(e) => {
            undo_add(store);
            return Err(e);
        }
    };
    let mut carried = Vec::new();
    let mut diagnostics = (Vec::new(), Vec::new());
    let swaps: Vec<(String, String)> = forks
        .iter()
        .map(|p| (p.original_id.clone(), p.fork_id.clone()))
        .collect();
    let done = carry_relations(
        store,
        &mut forks,
        opts.carry_relations,
        container_id,
        &mut carried,
        &mut diagnostics,
    )
    .and_then(|()| container_service::replace_members(store, container_id, &swaps).map(|_| ()));
    if let Err(e) = done {
        for r in &carried {
            let _ = crate::relation_service::delete_relation(store, &r.relation_id);
        }
        for p in &forks {
            attempt_rollback_delete(store, &p.fork_id);
        }
        undo_add(store);
        return Err(e);
    }
    Ok(ForkResult {
        container_id: container_id.to_string(),
        forks,
        relations,
        carried_relations: carried,
        diagnostics: diagnostics.0,
        diagnostics_structured: diagnostics.1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container_service::{self, ContainerCopyInput};
    use crate::record_store::tests::{create_lc_record, make_store_with_lifecycle};
    use crate::relation_service::{list_relations, ListRelationsFilter};
    use crate::store::memory::MemoryStore;
    use srs_core::types::container::{Container, ContainerEntry};

    fn container(id: &str, anchor: Option<&str>, entries: &[(&str, u32)]) -> Container {
        let mut c: Container = serde_json::from_value(serde_json::json!({
            "containerId": id, "title": "Doc"
        }))
        .unwrap();
        c.anchor_instance_id = anchor.map(String::from);
        c.member_instance_ids = Some(
            entries
                .iter()
                .map(|(i, d)| ContainerEntry::at(*i, *d))
                .collect(),
        );
        c
    }

    fn rec(store: &MemoryStore) -> String {
        create_lc_record(store).instance_id
    }

    fn derived_edges(store: &MemoryStore) -> Vec<(String, String)> {
        list_relations(store, ListRelationsFilter::default())
            .unwrap()
            .into_iter()
            .filter(|r| r.relation_type == FORK_RELATION_TYPE)
            .map(|r| (r.source_instance_id, r.target_instance_id))
            .collect()
    }

    fn count(store: &MemoryStore) -> usize {
        record_store::list_all_records(store)
            .map(|v| v.len())
            .unwrap_or(0)
    }

    #[test]
    fn fork_swaps_only_in_target_container_and_preserves_depth() {
        let store = make_store_with_lifecycle();
        let (a, b, c) = (rec(&store), rec(&store), rec(&store));
        let c1 = container(
            "c1c1c1c1-0000-4000-8000-000000000001",
            None,
            &[(&a, 0), (&b, 1), (&c, 0)],
        );
        let c2 = container(
            "c2c2c2c2-0000-4000-8000-000000000002",
            None,
            &[(&a, 0), (&b, 1)],
        );
        container_service::create_container(&store, c1.clone()).unwrap();
        container_service::create_container(&store, c2.clone()).unwrap();

        let r = fork_subtree(&store, Some(&c1.container_id), &a, &ForkOptions::default()).unwrap();
        assert_eq!(r.forks.len(), 2); // a + its child b
        let m1 = container_service::get_arrangement(&store, &c1.container_id).unwrap();
        assert_eq!(m1[0].instance_id, r.forks[0].fork_id);
        assert_eq!(m1[1].instance_id, r.forks[1].fork_id);
        assert_eq!(m1[1].depth(), 1);
        assert_eq!(m1[2].instance_id, c);
        // other container still holds the originals
        let m2 = container_service::get_arrangement(&store, &c2.container_id).unwrap();
        assert_eq!(
            (m2[0].instance_id.as_str(), m2[1].instance_id.as_str()),
            (a.as_str(), b.as_str())
        );
        let edges = derived_edges(&store);
        assert!(edges.contains(&(r.forks[0].fork_id.clone(), a.clone())));
        assert!(edges.contains(&(r.forks[1].fork_id.clone(), b.clone())));
        // fork carries the same field values
        let orig = record_store::get_record_by_id(&store, &a).unwrap().unwrap();
        let fork = record_store::get_record_by_id(&store, &r.forks[0].fork_id)
            .unwrap()
            .unwrap();
        assert_eq!(orig.field_values, fork.field_values);
    }

    /// Give `id` a `meta` envelope extra and tags, as an extension carrier would.
    fn decorate(store: &MemoryStore, id: &str) {
        let mut r = record_store::get_record_by_id(store, id).unwrap().unwrap();
        r.extra
            .insert("meta".into(), serde_json::json!({"x.example": {"keep": 1}}));
        r.extra.insert(
            "sourceRefs".into(),
            serde_json::json!([{"sourceType": "external-document", "sourceId": "doc-1"}]),
        );
        r.tags = Some(vec!["alpha".into(), "beta".into()]);
        store.save_record(&r).unwrap();
    }

    fn assert_carries(store: &MemoryStore, original: &str, fork: &str) {
        let o = record_store::get_record_by_id(store, original)
            .unwrap()
            .unwrap();
        let f = record_store::get_record_by_id(store, fork)
            .unwrap()
            .unwrap();
        assert_ne!(f.instance_id, o.instance_id);
        assert_eq!(f.extra, o.extra, "envelope extras carried verbatim");
        assert_eq!(f.extra["meta"]["x.example"]["keep"], 1);
        assert_eq!(f.tags, o.tags);
        assert_eq!(f.field_values, o.field_values);
    }

    // srs-rust#1478 (rfc-decision-2e0cd70a): a fork keeps the original's meta and tags.
    #[test]
    fn fork_carries_meta_extras_and_tags() {
        let store = make_store_with_lifecycle();
        let a = rec(&store);
        decorate(&store, &a);
        let (pairs, _) = fork_records(&store, std::slice::from_ref(&a)).unwrap();
        assert_carries(&store, &a, &pairs[0].fork_id);
        // The original is untouched.
        let o = record_store::get_record_by_id(&store, &a).unwrap().unwrap();
        assert_eq!(o.tags.as_deref().map(<[String]>::len), Some(2));
    }

    // srs-rust#1683: an id that is not in this repository is instance-not-found, as
    // `record get` reports it, not a complaint about the record's tier.
    #[test]
    fn fork_of_an_id_absent_from_the_repository_is_instance_not_found() {
        let store = make_store_with_lifecycle();
        let missing = "00000000-0000-4000-8000-000000000001".to_string();
        let err = fork_records(&store, std::slice::from_ref(&missing)).unwrap_err();
        assert_eq!(err.code(), "instance-not-found");
    }

    #[test]
    fn fork_without_meta_or_tags_stays_bare() {
        let store = make_store_with_lifecycle();
        let a = rec(&store);
        let (pairs, _) = fork_records(&store, std::slice::from_ref(&a)).unwrap();
        let f = record_store::get_record_by_id(&store, &pairs[0].fork_id)
            .unwrap()
            .unwrap();
        assert!(f.tags.is_none() && !f.extra.contains_key("meta"));
    }

    #[test]
    fn copy_container_carries_the_anchors_meta() {
        let store = make_store_with_lifecycle();
        let (t, p1) = (rec(&store), rec(&store));
        decorate(&store, &t);
        let src = container(
            "c1c1c1c1-0000-4000-8000-000000000001",
            Some(&t),
            &[(&t, 0), (&p1, 0)],
        );
        container_service::create_container(&store, src.clone()).unwrap();
        let r = container_service::copy_container(
            &store,
            &src.container_id,
            ContainerCopyInput::default(),
        )
        .unwrap();
        assert_carries(&store, &t, &r.forks[0].fork_id);
    }

    #[test]
    fn fork_refuses_anchor_and_non_member_without_writing() {
        let store = make_store_with_lifecycle();
        let (a, b, x) = (rec(&store), rec(&store), rec(&store));
        let c1 = container(
            "c1c1c1c1-0000-4000-8000-000000000001",
            Some(&a),
            &[(&a, 0), (&b, 0)],
        );
        container_service::create_container(&store, c1.clone()).unwrap();
        let before = count(&store);
        assert!(fork_subtree(&store, Some(&c1.container_id), &a, &ForkOptions::default()).is_err());
        assert!(fork_subtree(&store, Some(&c1.container_id), &x, &ForkOptions::default()).is_err());
        assert_eq!(count(&store), before);
    }

    #[test]
    fn fork_records_rolls_back_on_failure() {
        let store = make_store_with_lifecycle();
        let a = rec(&store);
        let before = count(&store);
        let err = fork_records(&store, &[a, "dddddddd-dddd-4ddd-8ddd-dddddddddddd".into()]);
        assert!(err.is_err());
        assert_eq!(count(&store), before);
        assert!(derived_edges(&store).is_empty());
    }

    #[test]
    fn copy_shares_members_and_forks_only_the_anchor() {
        let store = make_store_with_lifecycle();
        let (t, p1, p2) = (rec(&store), rec(&store), rec(&store));
        let mut src = container(
            "c1c1c1c1-0000-4000-8000-000000000001",
            Some(&t),
            &[(&t, 0), (&p1, 0), (&p2, 1)],
        );
        src.identity_instance_id = Some(t.clone());
        container_service::create_container(&store, src.clone()).unwrap();
        let before = count(&store);

        let r = container_service::copy_container(
            &store,
            &src.container_id,
            ContainerCopyInput::default(),
        )
        .unwrap();
        assert_eq!(count(&store), before + 1); // only the anchor fork
        assert_eq!(r.forks.len(), 1);
        let f = &r.forks[0].fork_id;
        let n = &r.container;
        assert_ne!(n.container_id, src.container_id);
        assert_eq!(n.title, "Doc (copy)");
        assert_eq!(n.anchor_instance_id.as_deref(), Some(f.as_str()));
        assert_eq!(n.identity_instance_id.as_deref(), Some(f.as_str()));
        let ids: Vec<_> = n
            .member_instance_ids
            .as_ref()
            .unwrap()
            .iter()
            .map(|e| (e.instance_id.clone(), e.depth()))
            .collect();
        assert_eq!(ids, vec![(f.clone(), 0), (p1.clone(), 0), (p2.clone(), 1)]);
        // source untouched; both containers hold the shared paragraphs
        let s = container_service::get_container(&store, &src.container_id).unwrap();
        assert_eq!(s.anchor_instance_id.as_deref(), Some(t.as_str()));
        assert!(derived_edges(&store).contains(&(f.clone(), t.clone())));
    }

    #[test]
    fn copy_without_anchor_creates_no_record_and_refuses_existing_id() {
        let store = make_store_with_lifecycle();
        let a = rec(&store);
        let src = container("c1c1c1c1-0000-4000-8000-000000000001", None, &[(&a, 0)]);
        container_service::create_container(&store, src.clone()).unwrap();
        let before = count(&store);
        let r = container_service::copy_container(
            &store,
            &src.container_id,
            ContainerCopyInput {
                title: Some("X".into()),
                container_id: None,
            },
        )
        .unwrap();
        assert_eq!(count(&store), before);
        assert!(r.forks.is_empty());
        let dup = container_service::copy_container(
            &store,
            &src.container_id,
            ContainerCopyInput {
                title: None,
                container_id: Some(src.container_id.clone()),
            },
        );
        assert!(dup.is_err());
    }

    // ── srs-rust#1354: --into and carried relations ──

    fn rels(store: &MemoryStore) -> Vec<(String, String, String)> {
        let mut v: Vec<_> = crate::relation_service::load_relations(store)
            .unwrap()
            .into_iter()
            .map(|r| (r.relation_type, r.source_instance_id, r.target_instance_id))
            .collect();
        v.sort();
        v
    }

    fn link(store: &MemoryStore, ty: &str, s: &str, t: &str) {
        let r: Relation = serde_json::from_value(serde_json::json!({
            "relationType": ty, "sourceInstanceId": s, "targetInstanceId": t,
            "notes": "keep me"
        }))
        .unwrap();
        crate::relation_service::create_relation_auto(store, r).unwrap();
    }

    fn setup() -> (MemoryStore, String, String, String, String) {
        let store = make_store_with_lifecycle();
        let (a, x, y) = (rec(&store), rec(&store), rec(&store));
        let cid = "c1c1c1c1-0000-4000-8000-000000000001".to_string();
        container_service::create_container(&store, container(&cid, None, &[(&x, 0)])).unwrap();
        link(&store, "refines", &a, &x); // outgoing
        link(&store, "supersedes", &y, &a); // incoming
        (store, cid, a, x, y)
    }

    #[test]
    fn into_adds_non_member_then_forks_there() {
        let (store, cid, a, _x, _y) = setup();
        let opts = ForkOptions {
            target_container: Some(cid.clone()),
            ..Default::default()
        };
        // Without --into semantics a non-member is refused.
        assert!(fork_subtree(&store, Some(&cid), &a, &ForkOptions::default()).is_err());
        let r = fork_subtree(&store, None, &a, &opts).unwrap();
        let m = container_service::list_members(&store, &cid).unwrap();
        assert!(m.contains(&r.forks[0].fork_id) && !m.contains(&a));
        assert!(r.carried_relations.is_empty());
    }

    #[test]
    fn into_failure_leaves_container_unchanged() {
        let (store, cid, _a, _x, _y) = setup();
        let before = container_service::list_members(&store, &cid).unwrap();
        let opts = ForkOptions {
            target_container: Some(cid.clone()),
            ..Default::default()
        };
        assert!(fork_subtree(&store, None, "dddddddd-dddd-4ddd-8ddd-dddddddddddd", &opts).is_err());
        assert_eq!(
            container_service::list_members(&store, &cid).unwrap(),
            before
        );
    }

    #[test]
    fn carry_all_recreates_links_and_leaves_original_alone() {
        let (store, cid, a, x, y) = setup();
        let before = rels(&store);
        let r = fork_subtree(
            &store,
            None,
            &a,
            &ForkOptions {
                target_container: Some(cid),
                carry_relations: CarryRelations::All,
            },
        )
        .unwrap();
        let f = r.forks[0].fork_id.clone();
        let after = rels(&store);
        for e in &before {
            assert!(after.contains(e), "original relation lost: {e:?}");
        }
        assert!(after.contains(&("refines".into(), f.clone(), x)));
        assert!(after.contains(&("supersedes".into(), y, f.clone())));
        // derived-from is not duplicated: exactly the fork's own edge.
        let d: Vec<_> = after.iter().filter(|e| e.0 == FORK_RELATION_TYPE).collect();
        assert_eq!(d.len(), 1);
        assert_eq!(r.carried_relations.len(), 2);
        assert_eq!(r.forks[0].carried_relation_ids.len(), 2);
        assert!(r
            .carried_relations
            .iter()
            .all(|c| c.notes.as_deref() == Some("keep me")));
    }

    #[test]
    fn carry_outgoing_skips_incoming() {
        let (store, cid, a, x, _y) = setup();
        let r = fork_subtree(
            &store,
            Some(&cid),
            &a,
            &ForkOptions {
                target_container: Some(cid.clone()),
                carry_relations: CarryRelations::Outgoing,
            },
        )
        .unwrap();
        assert_eq!(r.carried_relations.len(), 1);
        assert_eq!(r.carried_relations[0].target_instance_id, x);
    }

    #[test]
    fn default_carries_nothing() {
        let (store, cid, a, _x, _y) = setup();
        let n = rels(&store).len();
        let r = fork_subtree(
            &store,
            None,
            &a,
            &ForkOptions {
                target_container: Some(cid),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rels(&store).len(), n + 1); // only derived-from
        assert!(r.forks[0].carried_relation_ids.is_empty());
    }

    #[test]
    fn relation_between_two_forked_records_is_repointed_to_both_forks() {
        let store = make_store_with_lifecycle();
        let (p, c) = (rec(&store), rec(&store));
        let cid = "c1c1c1c1-0000-4000-8000-000000000001".to_string();
        container_service::create_container(&store, container(&cid, None, &[(&p, 0), (&c, 1)]))
            .unwrap();
        link(&store, "refines", &p, &c);
        let r = fork_subtree(
            &store,
            Some(&cid),
            &p,
            &ForkOptions {
                carry_relations: CarryRelations::All,
                ..Default::default()
            },
        )
        .unwrap();
        let (fp, fc) = (r.forks[0].fork_id.clone(), r.forks[1].fork_id.clone());
        let after = rels(&store);
        assert!(after.contains(&("refines".into(), fp, fc)));
        assert_eq!(r.carried_relations.len(), 1);
    }

    // ── srs-rust#1377: re-point to derived-from counterparts already in the target ──

    /// Programme shape: suggested cluster co -refines-> problem po -supersedes-> persona so;
    /// affirm them (fork --into, carry all) in the given order. Returns the forks' edges
    /// among affirmed records, as indices into [co, po, so] -> fork ids.
    fn affirm(order: [usize; 3]) -> (Vec<(String, usize, usize)>, MemoryStore, [String; 3]) {
        let store = make_store_with_lifecycle();
        let o = [rec(&store), rec(&store), rec(&store)];
        let cid = "c1c1c1c1-0000-4000-8000-000000000001".to_string();
        container_service::create_container(&store, container(&cid, None, &[(&o[0], 0)])).unwrap();
        link(&store, "refines", &o[0], &o[1]);
        link(&store, "supersedes", &o[1], &o[2]);
        let mut f: [String; 3] = Default::default();
        for i in order {
            let r = fork_subtree(
                &store,
                None,
                &o[i],
                &ForkOptions {
                    target_container: Some(cid.clone()),
                    carry_relations: CarryRelations::All,
                },
            );
            f[i] = r.unwrap().forks[0].fork_id.clone();
        }
        let idx = |id: &str| f.iter().position(|x| x == id);
        let edges = rels(&store)
            .into_iter()
            .filter_map(|(t, s, d)| Some((t, idx(&s)?, idx(&d)?)))
            .collect();
        (edges, store, f)
    }

    #[test]
    fn affirmed_ends_are_linked_to_each_other_in_any_order() {
        let want = vec![
            ("refines".to_string(), 0, 1),
            ("supersedes".to_string(), 1, 2),
        ];
        for order in [
            [2, 0, 1],
            [1, 0, 2],
            [0, 1, 2],
            [2, 1, 0],
            [1, 2, 0],
            [0, 2, 1],
        ] {
            let (mut e, store, _) = affirm(order);
            e.sort();
            assert_eq!(e, want, "order {order:?}");
            // never a duplicate edge
            let all = rels(&store);
            let mut u = all.clone();
            u.dedup();
            assert_eq!(all, u, "order {order:?}");
        }
    }

    #[test]
    fn several_counterparts_refuse_without_writing() {
        let store = make_store_with_lifecycle();
        let (a, b) = (rec(&store), rec(&store));
        let cid = "c1c1c1c1-0000-4000-8000-000000000001".to_string();
        container_service::create_container(&store, container(&cid, None, &[(&a, 0), (&b, 0)]))
            .unwrap();
        link(&store, "refines", &a, &b);
        // two forks of b, both members
        for _ in 0..2 {
            let f = fork_records(&store, std::slice::from_ref(&b)).unwrap().0;
            container_service::add_member(&store, &cid, &f[0].fork_id, None, None).unwrap();
        }
        let before = rels(&store);
        let err = fork_subtree(
            &store,
            Some(&cid),
            &a,
            &ForkOptions {
                carry_relations: CarryRelations::All,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), "fork-ambiguous-counterpart");
        // the two fork_records above added derived-from; the failed fork added none.
        assert_eq!(rels(&store), before);
    }
}
