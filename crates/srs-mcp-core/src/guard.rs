//! Session write guard (srs-rust#1165): application policy for agent sessions.
//!
//! Protected containers and records are read-only to the session, except that
//! `fillOnlyFields` may be set while unset. Membership is resolved at write time
//! through `container_service::list_members`, never snapshotted. Session-only:
//! the stdio `srs mcp serve` has no guard (deferred per the issue).

use crate::tools::{
    self, ContainerIdToolInput, ContainerMemberAddToolInput, ContainerMemberMoveToolInput,
    ContainerMemberToolInput, NoteCreateToolInput, NoteGraduateToolInput, RecordCreateToolInput,
    RecordSuccessorToolInput, RecordTransitionToolInput, RecordUpdateToolInput,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{Map, Value};
use srs_repository::container_service::{self, ContainerCreateInput};
use srs_repository::{record_store, store::RepositoryStore};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteGuard {
    /// Guarded containers: the container itself and every member at write time,
    /// and its `childContainerIds` closure, except an add-only container in
    /// that closure (with its own closure), which stays open to adds.
    #[serde(default)]
    pub container_ids: Vec<String>,
    /// Add-only containers (srs-rust#1324), with their `childContainerIds`
    /// closure: the session may add members (`container_member_add`, or a
    /// create/graduate filed into them) and nothing else. Remove, move,
    /// repair, fork (which swaps the fork in for the original) and replacing the container are rejected. The members stay
    /// writable. Inside a protected closure an add-only container is exempt from
    /// the protection (srs-rust#1721); a container named directly in both lists
    /// is fully protected.
    #[serde(default)]
    pub add_only_container_ids: Vec<String>,
    /// Individually guarded records.
    #[serde(default)]
    pub instance_ids: Vec<String>,
    /// `Field.name`s writable on guarded records only while unset.
    #[serde(default)]
    pub fill_only_fields: Vec<String>,
}

/// Unset = absent, null or "".
fn current(v: Option<&Value>) -> Option<&Value> {
    v.filter(|v| !v.is_null() && v.as_str() != Some(""))
}

fn parse<T: DeserializeOwned>(args: &Map<String, Value>) -> Option<T> {
    // A malformed call is left for the tool's own parse to report.
    serde_json::from_value(Value::Object(args.clone())).ok()
}

impl WriteGuard {
    fn deny(&self, what: &str) -> String {
        format!("Rejected by the session write guard: {what}")
    }

    /// Guarded containers plus their `childContainerIds` closure, except that
    /// the walk stops at an add-only container (srs-rust#1721): it and its own
    /// closure stay open to adds, so a protected essay can declare its comments
    /// container as a child and still export whole. A container named directly
    /// in `containerIds` is never pruned. A container that cannot be loaded
    /// fails closed: `Err` rejects the write.
    fn guarded_containers(&self, store: &dyn RepositoryStore) -> Result<Vec<String>, String> {
        let mut all: Vec<String> = Vec::new();
        let mut stack: Vec<String> = self.container_ids.clone();
        while let Some(id) = stack.pop() {
            if all.contains(&id) {
                continue;
            }
            if self.add_only_container_ids.contains(&id) && !self.container_ids.contains(&id) {
                continue;
            }
            let c = store
                .load_container(&id)
                .map_err(|e| self.deny(&format!("cannot resolve guarded container '{id}': {e}")))?;
            stack.extend(c.child_container_ids.into_iter().flatten());
            all.push(id);
        }
        Ok(all)
    }

    fn container_guarded(&self, store: &dyn RepositoryStore, id: &str) -> Result<bool, String> {
        Ok(self.guarded_containers(store)?.iter().any(|c| c == id))
    }

    fn container_add_only(&self, store: &dyn RepositoryStore, id: &str) -> Result<bool, String> {
        for c in &self.add_only_container_ids {
            let closure = container_service::container_closure(store, c)
                .map_err(|e| self.deny(&format!("cannot resolve add-only container '{c}': {e}")))?;
            if closure.iter().any(|x| x == id) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn record_guarded(&self, store: &dyn RepositoryStore, id: &str) -> Result<bool, String> {
        if self.instance_ids.iter().any(|i| i == id) {
            return Ok(true);
        }
        // Direct members of the guarded containers only: the members of an
        // add-only child stay writable.
        for c in self.guarded_containers(store)? {
            let container = store
                .load_container(&c)
                .map_err(|e| self.deny(&format!("cannot resolve guarded container '{c}': {e}")))?;
            if container.member_ids().iter().any(|m| m == id) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `Err(message)` when the session's write guard forbids this tool call.
    pub fn check(
        &self,
        store: &dyn RepositoryStore,
        name: &str,
        args: Option<&Map<String, Value>>,
    ) -> Result<(), String> {
        let Some(args) = args else { return Ok(()) };
        // Container structure writes and instance creation filed into a container.
        let container = match name {
            tools::TOOL_CONTAINER_MEMBER_ADD => {
                parse::<ContainerMemberAddToolInput>(args).map(|i| i.container_id)
            }
            tools::TOOL_CONTAINER_MEMBER_REMOVE => {
                parse::<ContainerMemberToolInput>(args).map(|i| i.container_id)
            }
            tools::TOOL_CONTAINER_UPDATE => {
                parse::<tools::ContainerUpdateToolInput>(args).map(|i| i.container_id)
            }
            tools::TOOL_CONTAINER_MEMBER_MOVE => {
                parse::<ContainerMemberMoveToolInput>(args).map(|i| i.container_id)
            }
            tools::TOOL_RECORD_DUPLICATE => {
                parse::<tools::RecordDuplicateToolInput>(args).and_then(|i| i.target_container_id)
            }
            tools::TOOL_RECORD_FORK => parse::<tools::RecordForkToolInput>(args)
                .and_then(|i| i.target_container_id.or(i.container_id)),
            tools::TOOL_CONTAINER_MEMBER_REPAIR => {
                parse::<ContainerIdToolInput>(args).map(|i| i.container_id)
            }
            tools::TOOL_RECORD_CREATE => {
                parse::<RecordCreateToolInput>(args).and_then(|i| i.container_id)
            }
            tools::TOOL_NOTE_CREATE => {
                parse::<NoteCreateToolInput>(args).and_then(|i| i.container_id)
            }
            tools::TOOL_NOTE_GRADUATE => {
                parse::<NoteGraduateToolInput>(args).and_then(|i| i.container_id)
            }
            _ => None,
        };
        if let Some(c) = container {
            if self.container_guarded(store, &c)? {
                return Err(self.deny(&format!(
                    "container '{c}' is protected; {name} is not allowed on it"
                )));
            }
            // Filing into an add-only container is the one write it allows.
            let adds = matches!(
                name,
                tools::TOOL_CONTAINER_MEMBER_ADD
                    | tools::TOOL_RECORD_CREATE
                    | tools::TOOL_NOTE_CREATE
                    | tools::TOOL_NOTE_GRADUATE
            );
            if !adds && self.container_add_only(store, &c)? {
                return Err(self.deny(&format!(
                    "container '{c}' is add-only; {name} is not allowed on it"
                )));
            }
            return Ok(());
        }
        // A guarded session retracts only its own relations (#1246): no policy field.
        if name == tools::TOOL_RELATION_DELETE {
            if let Some(i) = parse::<tools::RelationDeleteToolInput>(args) {
                return self.check_relation_delete(store, &i.relation_id);
            }
            return Ok(());
        }
        // `container_create` over an existing id replaces that container (core
        // callers rely on create-as-upsert), so a guarded id is rejected here.
        if name == tools::TOOL_CONTAINER_CREATE {
            if let Some(c) = parse::<ContainerCreateInput>(args).and_then(|i| i.container_id) {
                if self.container_guarded(store, &c)? {
                    return Err(self.deny(&format!(
                        "container '{c}' is protected; {name} would overwrite it"
                    )));
                }
                if self.container_add_only(store, &c)? {
                    return Err(self.deny(&format!(
                        "container '{c}' is add-only; {name} would overwrite it"
                    )));
                }
            }
            return Ok(());
        }
        // `container_copy` only reads its source; it is rejected only when the NEW id is guarded.
        if name == tools::TOOL_CONTAINER_COPY {
            if let Some(c) =
                parse::<tools::ContainerCopyToolInput>(args).and_then(|i| i.container_id)
            {
                if self.container_guarded(store, &c)? {
                    return Err(self.deny(&format!(
                        "container '{c}' is protected; {name} would overwrite it"
                    )));
                }
                if self.container_add_only(store, &c)? {
                    return Err(self.deny(&format!(
                        "container '{c}' is add-only; {name} would overwrite it"
                    )));
                }
            }
            return Ok(());
        }
        let record = match name {
            tools::TOOL_RECORD_UPDATE => {
                parse::<RecordUpdateToolInput>(args).map(|i| i.instance_id)
            }
            tools::TOOL_RECORD_TRANSITION => {
                parse::<RecordTransitionToolInput>(args).map(|i| i.instance_id)
            }
            tools::TOOL_RECORD_SUCCESSOR => {
                parse::<RecordSuccessorToolInput>(args).map(|i| i.predecessor_id)
            }
            tools::TOOL_ATTACHMENT_LINK | tools::TOOL_ATTACHMENT_UNLINK => {
                parse::<tools::AttachmentLinkToolInput>(args).map(|i| i.instance_id)
            }
            // A forced remove edits every record that references the file.
            tools::TOOL_ATTACHMENT_REMOVE => {
                if let Some(i) = parse::<tools::AttachmentRemoveToolInput>(args).filter(|i| i.force)
                {
                    let holders = srs_repository::attachment_service::referencing_instances(
                        store,
                        &i.document_id,
                    )
                    .map_err(|e| e.to_string())?;
                    for h in holders {
                        if self.record_guarded(store, &h)? {
                            return Err(self.deny(&format!(
                                "record '{h}' is protected; {name} with force would edit it"
                            )));
                        }
                    }
                }
                None
            }
            _ => None,
        };
        let Some(id) = record else { return Ok(()) };
        if !self.record_guarded(store, &id)? {
            return Ok(());
        }
        if name == tools::TOOL_RECORD_UPDATE {
            if let Some(input) = parse::<RecordUpdateToolInput>(args) {
                return self.check_update(store, input);
            }
        }
        Err(self.deny(&format!(
            "record '{id}' is protected; {name} is not allowed on it"
        )))
    }

    /// Allowed only when the relation's `createdBy.id` is the session actor's id.
    /// A missing relation is left to the service to report; a missing actor or
    /// `createdBy` fails closed.
    fn check_relation_delete(
        &self,
        store: &dyn RepositoryStore,
        relation_id: &str,
    ) -> Result<(), String> {
        let Ok(relation) = store.load_relation(relation_id) else {
            return Ok(());
        };
        let actor = store.session_actor();
        let me = actor.as_ref().and_then(|a| a["id"].as_str());
        match (relation.created_by.as_ref(), me) {
            (Some(by), Some(me)) if by.id == me => Ok(()),
            _ => Err(self.deny(&format!(
                "relation '{relation_id}' was not created by this session; \
                 relation_delete is limited to your own relations"
            ))),
        }
    }

    /// `record_update` replaces the whole `fieldValues` (or, in merge mode, the
    /// merged result) and `fieldMeta`, so compare against the stored record: only a fill-only field that is
    /// currently unset may differ.
    fn check_update(
        &self,
        store: &dyn RepositoryStore,
        input: RecordUpdateToolInput,
    ) -> Result<(), String> {
        let id = &input.instance_id;
        if input.tags.is_some() || input.type_version.is_some() || input.meta.is_some() {
            return Err(self.deny(&format!(
                "record '{id}' is protected; tags, typeVersion and meta cannot be changed"
            )));
        }
        let Ok(Some(record)) = record_store::get_record_by_id(store, id) else {
            return Ok(()); // the service reports a missing / unloadable record
        };
        let (new, new_meta) = record_store::resolve_field_update(
            input.field_values_mode,
            &record.field_values,
            record.field_meta.as_ref(),
            srs_core::types::record::FieldValues(input.field_values),
            tools::field_meta_map(input.field_meta),
        );
        let (new, old) = (&new.0, &record.field_values.0);
        let changed = new
            .keys()
            .chain(old.keys())
            .filter(|k| current(new.get(*k)) != current(old.get(*k)));
        for key in changed {
            if !self.fill_only_fields.contains(key) {
                return Err(self.deny(&format!(
                    "record '{id}' is protected; field '{key}' cannot be changed"
                )));
            }
            if current(old.get(key)).is_some() {
                return Err(self.deny(&format!(
                    "record '{id}' is protected; fill-only field '{key}' is already set"
                )));
            }
        }
        // Provenance of every non-fill field must survive the update.
        let stored = serde_json::to_value(&record.field_meta).unwrap_or(Value::Null);
        let resolved = serde_json::to_value(&new_meta).unwrap_or(Value::Null);
        let keep = |v: &Value| {
            let mut m = v.as_object().cloned().unwrap_or_default();
            m.retain(|k, _| !self.fill_only_fields.contains(k));
            m
        };
        if keep(&stored) != keep(&resolved) {
            return Err(self.deny(&format!(
                "record '{id}' is protected; fieldMeta of non-fill fields cannot be changed"
            )));
        }
        Ok(())
    }
}
