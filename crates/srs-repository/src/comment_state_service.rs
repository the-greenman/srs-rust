//! A comment's current state (srs-rust#1527), the one reading every client shares.
//!
//! A response is a comment on a comment (`com.semanticops.comments/comments-on`) whose `kind`
//! says what it does: `done`, `rejected`, `agree`, `disagree` or `withdrawn` (ruling ff946eb1).
//! The rules, in one place so a CLI, a browser, an MCP agent and an editor cannot drift:
//!
//! - A task's state is the latest settling response (`done`, `rejected`, `withdrawn`) by anyone;
//!   `withdrawn`, or none, leaves it open.
//! - Each author's verdict is that author's latest `agree`, `disagree` or `withdrawn`;
//!   `withdrawn` clears it. A response with no `createdBy` is counted under the author id `""`.
//! - Latest is by `createdAt` compared as instants (a `Z` stamp and an offset stamp order by
//!   the moment they name); a stamp that does not parse sorts last; a tie goes to the response
//!   the repository lists later.
//! - A task's `reason` is the settling response's text when it says more than its kind.
//!
//! Read-only: nothing here writes, and nothing here decides whether a task *should* be done.

use crate::error::RepositoryError;
use crate::record_store;
use crate::relation_service::local_relations;
use crate::store::RepositoryStore;
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use srs_core::types::actor::Actor;
use srs_core::types::record::Record;
use std::collections::BTreeMap;

/// The relation type a comment (or a response) uses to point at what it comments on.
pub const COMMENTS_ON: &str = "com.semanticops.comments/comments-on";

/// The kind a content comment carries when it asks for a task to be done.
const TASK: &str = "task";
const SETTLES: [&str; 3] = ["done", "rejected", "withdrawn"];
const VERDICTS: [&str; 3] = ["agree", "disagree", "withdrawn"];

/// A task's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStateKind {
    Open,
    Done,
    Rejected,
}

/// A task comment's state. `reason`, `by` and `at` describe the settling response, so they
/// are absent while the task is open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskState {
    pub state: TaskStateKind,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub by: Option<Actor>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub at: Option<String>,
}

/// An author's current verdict on a comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Agree,
    Disagree,
}

/// The current state of one comment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentState {
    pub comment_id: String,
    /// The comment's own kind (`question`, `task`, ...), absent on a plain comment.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub kind: Option<String>,
    /// Only on a `task`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub task: Option<TaskState>,
    /// Current verdict per author id; `""` holds responses with no `createdBy`.
    pub verdicts: BTreeMap<String, Verdict>,
}

/// One comment on a target, with its state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentOn {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub created_by: Option<Actor>,
    #[serde(flatten)]
    pub state: CommentState,
}

/// A target's comments, oldest first, each with its current state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentsOnResult {
    pub target_id: String,
    pub comments: Vec<CommentOn>,
}

/// What the reducers need of one response.
struct Response {
    kind: String,
    text: String,
    created_at: Option<String>,
    author: Option<Actor>,
}

/// The instant a stamp names; `None` (unparsable or missing) sorts after every instant.
fn instant(stamp: &Option<String>) -> Option<DateTime<FixedOffset>> {
    stamp
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
}

/// Chronological order of two stamps, unparsable last.
fn by_time(a: &Option<String>, b: &Option<String>) -> std::cmp::Ordering {
    match (instant(a), instant(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// The latest of `responses` whose kind is in `kinds`; on a tie the later in the slice wins.
fn latest<'a>(
    responses: &'a [Response],
    kinds: &[&str],
    mut keep: impl FnMut(&Response) -> bool,
) -> Option<&'a Response> {
    let mut best: Option<&Response> = None;
    for r in responses {
        if !kinds.contains(&r.kind.as_str()) || !keep(r) {
            continue;
        }
        if best.is_none_or(|b| by_time(&b.created_at, &r.created_at).is_le()) {
            best = Some(r);
        }
    }
    best
}

fn task_state(responses: &[Response]) -> TaskState {
    let open = TaskState {
        state: TaskStateKind::Open,
        reason: None,
        by: None,
        at: None,
    };
    match latest(responses, &SETTLES, |_| true) {
        Some(r) if r.kind == "done" || r.kind == "rejected" => TaskState {
            state: if r.kind == "done" {
                TaskStateKind::Done
            } else {
                TaskStateKind::Rejected
            },
            reason: (!r.text.is_empty() && r.text != r.kind).then(|| r.text.clone()),
            by: r.author.clone(),
            at: r.created_at.clone(),
        },
        _ => open,
    }
}

fn verdicts(responses: &[Response]) -> BTreeMap<String, Verdict> {
    let mut authors: Vec<String> = responses
        .iter()
        .filter(|r| VERDICTS.contains(&r.kind.as_str()))
        .map(|r| r.author.as_ref().map(|a| a.id.clone()).unwrap_or_default())
        .collect();
    authors.sort();
    authors.dedup();
    let mut out = BTreeMap::new();
    for who in authors {
        let mine = latest(responses, &VERDICTS, |r| {
            r.author.as_ref().map(|a| a.id.as_str()).unwrap_or("") == who
        });
        match mine.map(|r| r.kind.as_str()) {
            Some("agree") => out.insert(who, Verdict::Agree),
            Some("disagree") => out.insert(who, Verdict::Disagree),
            _ => None,
        };
    }
    out
}

fn kind_of(record: &Record) -> Option<String> {
    record
        .field_values
        .get("kind")
        .and_then(|v| v.as_str())
        .filter(|k| !k.is_empty())
        .map(str::to_string)
}

fn text_of(record: &Record) -> String {
    record
        .field_values
        .get("comment_text")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// The comments-on edges once: target id -> its commenting records' ids, in repository order.
fn comments_by_target(
    store: &dyn RepositoryStore,
) -> Result<BTreeMap<String, Vec<String>>, RepositoryError> {
    let mut by_target: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in local_relations(store)?.iter() {
        if r.relation_type == COMMENTS_ON {
            by_target
                .entry(r.target_instance_id.clone())
                .or_default()
                .push(r.source_instance_id.clone());
        }
    }
    Ok(by_target)
}

fn state_in(
    store: &dyn RepositoryStore,
    by_target: &BTreeMap<String, Vec<String>>,
    comment: &Record,
) -> Result<CommentState, RepositoryError> {
    let mut responses = Vec::new();
    for id in by_target
        .get(&comment.instance_id)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if let Some(r) = record_store::get_record_by_id(store, id)? {
            responses.push(Response {
                kind: kind_of(&r).unwrap_or_default(),
                text: text_of(&r),
                created_at: r.created_at.clone(),
                author: r.created_by.clone(),
            });
        }
    }
    // Oldest first, stable: a tie keeps the repository's order, so `latest` lets the later win.
    responses.sort_by(|a, b| by_time(&a.created_at, &b.created_at));
    let kind = kind_of(comment);
    Ok(CommentState {
        comment_id: comment.instance_id.clone(),
        task: (kind.as_deref() == Some(TASK)).then(|| task_state(&responses)),
        verdicts: verdicts(&responses),
        kind,
    })
}

/// The current state of one comment: its task state (when it is a task) and each author's
/// verdict. A comment with no responses is open with no verdicts. Errors with `NotFound` when
/// `comment_id` is not a record.
pub fn comment_state(
    store: &dyn RepositoryStore,
    comment_id: &str,
) -> Result<CommentState, RepositoryError> {
    let comment = record_store::get_record_by_id(store, comment_id)?.ok_or_else(|| {
        RepositoryError::NotFound {
            path: std::path::PathBuf::from(comment_id),
        }
    })?;
    state_in(store, &comments_by_target(store)?, &comment)
}

/// The comments on `target_id`, oldest first, each with its current state. The batch form of
/// [`comment_state`]: the relation set is read once.
pub fn comments_on(
    store: &dyn RepositoryStore,
    target_id: &str,
) -> Result<CommentsOnResult, RepositoryError> {
    let by_target = comments_by_target(store)?;
    let mut comments = Vec::new();
    for id in by_target
        .get(target_id)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if let Some(c) = record_store::get_record_by_id(store, id)? {
            comments.push(CommentOn {
                text: text_of(&c),
                created_at: c.created_at.clone(),
                created_by: c.created_by.clone(),
                state: state_in(store, &by_target, &c)?,
            });
        }
    }
    comments.sort_by(|a, b| by_time(&a.created_at, &b.created_at));
    Ok(CommentsOnResult {
        target_id: target_id.to_string(),
        comments,
    })
}

/// The states of the comments in `ids`, one relation read for all of them; the context read
/// uses it so a comment's neighbours carry their state. Ids that are not records are skipped.
pub fn comment_states(
    store: &dyn RepositoryStore,
    ids: &[String],
) -> Result<BTreeMap<String, CommentState>, RepositoryError> {
    let by_target = comments_by_target(store)?;
    let mut out = BTreeMap::new();
    for id in ids {
        if let Some(c) = record_store::get_record_by_id(store, id)? {
            out.insert(id.clone(), state_in(store, &by_target, &c)?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(kind: &str, at: &str, who: Option<&str>, text: &str) -> Response {
        Response {
            kind: kind.to_string(),
            text: text.to_string(),
            created_at: Some(at.to_string()),
            author: who.map(|id| Actor {
                kind: srs_core::types::actor::ActorKind::Human,
                id: id.to_string(),
                name: None,
            }),
        }
    }

    fn sorted(mut v: Vec<Response>) -> Vec<Response> {
        v.sort_by(|a, b| by_time(&a.created_at, &b.created_at));
        v
    }

    #[test]
    fn no_responses_is_open_and_unjudged() {
        assert_eq!(task_state(&[]).state, TaskStateKind::Open);
        assert!(verdicts(&[]).is_empty());
    }

    #[test]
    fn done_then_withdrawn_is_open() {
        let r = sorted(vec![
            resp("done", "2026-01-01T10:00:00Z", Some("a"), "done"),
            resp("withdrawn", "2026-01-01T11:00:00Z", Some("a"), ""),
        ]);
        let t = task_state(&r);
        assert_eq!(t.state, TaskStateKind::Open);
        assert!(t.by.is_none() && t.at.is_none() && t.reason.is_none());
    }

    #[test]
    fn rejected_carries_its_reason_but_a_bare_kind_is_no_reason() {
        let r = sorted(vec![resp(
            "rejected",
            "2026-01-01T10:00:00Z",
            Some("a"),
            "out of scope",
        )]);
        let t = task_state(&r);
        assert_eq!(t.state, TaskStateKind::Rejected);
        assert_eq!(t.reason.as_deref(), Some("out of scope"));
        assert_eq!(t.at.as_deref(), Some("2026-01-01T10:00:00Z"));
        assert_eq!(t.by.map(|a| a.id), Some("a".to_string()));

        let bare = sorted(vec![resp("done", "2026-01-01T10:00:00Z", None, "done")]);
        assert_eq!(task_state(&bare).reason, None);
    }

    #[test]
    fn a_z_stamp_and_an_offset_stamp_order_by_instant_not_by_string() {
        // 10:00:30+02:00 is 08:00:30Z, earlier than 08:00:45Z although it sorts later as text.
        let r = sorted(vec![
            resp("done", "2026-01-01T10:00:30+02:00", Some("a"), ""),
            resp("rejected", "2026-01-01T08:00:45Z", Some("a"), ""),
        ]);
        assert_eq!(task_state(&r).state, TaskStateKind::Rejected);
        // Same second, different notation: the later in the listing wins the tie.
        let tie = sorted(vec![
            resp("done", "2026-01-01T08:00:00Z", Some("a"), ""),
            resp("rejected", "2026-01-01T10:00:00+02:00", Some("a"), ""),
        ]);
        assert_eq!(task_state(&tie).state, TaskStateKind::Rejected);
    }

    #[test]
    fn each_authors_latest_verdict_wins_and_withdrawn_clears() {
        let r = sorted(vec![
            resp("agree", "2026-01-01T10:00:00Z", Some("ann"), ""),
            resp("disagree", "2026-01-01T11:00:00Z", Some("ann"), ""),
            resp("disagree", "2026-01-01T10:30:00Z", Some("bob"), ""),
            resp("withdrawn", "2026-01-01T12:00:00Z", Some("bob"), ""),
            resp("agree", "2026-01-01T09:00:00Z", None, ""),
            resp("done", "2026-01-01T13:00:00Z", Some("ann"), ""),
        ]);
        let v = verdicts(&r);
        assert_eq!(v.get("ann"), Some(&Verdict::Disagree));
        assert_eq!(v.get("bob"), None);
        assert_eq!(v.get(""), Some(&Verdict::Agree));
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn an_unparsable_stamp_sorts_last() {
        let r = sorted(vec![
            resp("rejected", "not a time", Some("a"), ""),
            resp("done", "2026-01-01T10:00:00Z", Some("a"), ""),
        ]);
        assert_eq!(task_state(&r).state, TaskStateKind::Rejected);
    }

    // ── Against a store: the relation read, the batch form and the context read ──

    use crate::context_query_service::tests::{make_field_values, make_store_with};
    use crate::context_query_service::{get_record_context, ContextProjection, RecordContextQuery};
    use crate::relation_service::create_relation;
    use crate::store::memory::MemoryStore;
    use serde_json::json;
    use srs_core::types::relation::Relation;
    use srs_core::types::relation_type_definition::{RelationTypeCategory, RelationTypeDefinition};

    fn comments_on_def() -> RelationTypeDefinition {
        RelationTypeDefinition {
            schema: None,
            id: "rtd-comments-on".to_string(),
            version: 1,
            key: COMMENTS_ON.to_string(),
            namespace: "com.semanticops.comments".to_string(),
            label: "comments on".to_string(),
            description: "A comment points at what it comments on".to_string(),
            category: RelationTypeCategory::Association,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            canonical_direction: None,
            inverse_type: None,
            irreflexive: None,
            require_same_type: None,
            status: None,
            updated_at: None,
            meta: None,
        }
    }

    /// A record carrying comment fields, stamped as the test says (the services stamp "now").
    fn comment(
        store: &MemoryStore,
        kind: Option<&str>,
        text: &str,
        at: &str,
        who: Option<&str>,
    ) -> String {
        let mut r = record_store::create_record(
            store,
            "type-test-001",
            1,
            make_field_values("test-name", json!(text)),
            None,
            None,
        )
        .unwrap();
        r.field_values.insert("comment_text", json!(text));
        if let Some(k) = kind {
            r.field_values.insert("kind", json!(k));
        }
        r.created_at = Some(at.to_string());
        r.created_by = who.map(|id| Actor {
            kind: srs_core::types::actor::ActorKind::Ai,
            id: id.to_string(),
            name: None,
        });
        store.save_record(&r).unwrap();
        r.instance_id
    }

    fn on(store: &MemoryStore, source: &str, target: &str) {
        create_relation(
            store,
            Relation {
                source_repository_id: None,
                target_repository_id: None,
                created_by: None,
                relation_id: String::new(),
                relation_type: COMMENTS_ON.to_string(),
                source_instance_id: source.to_string(),
                target_instance_id: target.to_string(),
                created_at: None,
                notes: None,
                source_refs: None,
                meta: None,
                extra: Default::default(),
            },
            &[comments_on_def()],
        )
        .unwrap();
    }

    #[test]
    fn the_core_reads_a_task_and_a_comments_verdicts_from_the_store() {
        let store = make_store_with(vec![comments_on_def()]);
        let target = comment(&store, None, "the paragraph", "2026-01-01T00:00:00Z", None);
        let task = comment(
            &store,
            Some("task"),
            "cite the source",
            "2026-01-01T01:00:00Z",
            Some("agent:a"),
        );
        on(&store, &task, &target);
        let question = comment(
            &store,
            Some("question"),
            "why?",
            "2026-01-01T02:00:00Z",
            Some("agent:a"),
        );
        on(&store, &question, &target);

        // done, then withdrawn: open again; a rejection a moment later (an offset stamp that
        // is earlier as an instant than its text suggests) is the latest settling response.
        for (kind, text, at, who) in [
            ("done", "done", "2026-01-02T10:00:00Z", "human:w"),
            ("withdrawn", "", "2026-01-02T11:00:00Z", "human:w"),
            ("agree", "", "2026-01-02T10:00:00Z", "human:w"),
            ("disagree", "", "2026-01-02T10:30:00Z", "human:v"),
        ] {
            let r = comment(&store, Some(kind), text, at, Some(who));
            on(&store, &r, &task);
        }
        let s = comment_state(&store, &task).unwrap();
        assert_eq!(s.task.as_ref().unwrap().state, TaskStateKind::Open);
        // human:w's later `withdrawn` cleared their agreement; human:v's stands.
        assert_eq!(s.verdicts.get("human:w"), None);
        assert_eq!(s.verdicts.get("human:v"), Some(&Verdict::Disagree));

        let r = comment(
            &store,
            Some("rejected"),
            "not needed",
            "2026-01-02T12:30:00+02:00", // 10:30Z: before the withdrawal as an instant
            Some("human:w"),
        );
        on(&store, &r, &task);
        assert_eq!(
            comment_state(&store, &task).unwrap().task.unwrap().state,
            TaskStateKind::Open,
            "the rejection is earlier than the withdrawal as an instant"
        );
        let late = comment(
            &store,
            Some("rejected"),
            "not needed",
            "2026-01-02T14:00:00+02:00", // 12:00Z
            Some("human:w"),
        );
        on(&store, &late, &task);
        let t = comment_state(&store, &task).unwrap().task.unwrap();
        assert_eq!(t.state, TaskStateKind::Rejected);
        assert_eq!(t.reason.as_deref(), Some("not needed"));

        // Only a task carries a task state.
        assert!(comment_state(&store, &question).unwrap().task.is_none());
        assert!(matches!(
            comment_state(&store, "nope"),
            Err(RepositoryError::NotFound { .. })
        ));

        // The batch form: the target's comments, oldest first, each with its state.
        let batch = comments_on(&store, &target).unwrap();
        let ids: Vec<_> = batch
            .comments
            .iter()
            .map(|c| c.state.comment_id.clone())
            .collect();
        assert_eq!(ids, vec![task.clone(), question.clone()]);
        assert_eq!(
            batch.comments[0].state,
            comment_state(&store, &task).unwrap()
        );
        assert_eq!(batch.comments[1].text, "why?");

        // The context read carries the same state on each inbound comments-on edge.
        let ctx = get_record_context(
            &store,
            RecordContextQuery {
                record_id: target.clone(),
                container_id: None,
                exclude_relation_categories: vec![],
                projection: ContextProjection::Card,
            },
        )
        .unwrap();
        let states: Vec<_> = ctx
            .relations
            .iter()
            .filter_map(|r| r.comment_state.clone())
            .collect();
        assert_eq!(states.len(), 2);
        assert!(states.contains(&comment_state(&store, &task).unwrap()));
    }
}
