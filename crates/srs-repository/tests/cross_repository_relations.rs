//! RFC-062, relations between records in different repositories (srs-rust#1782). One named
//! test at least for each rule [R1] to [R11].

use serde_json::{json, Value};
use srs_core::types::relation::Relation;
use srs_repository::boundary_service::Boundary;
use srs_repository::context_query_service::{
    list_neighbours, reach, render_record_context_markdown, NeighboursPage, NeighboursQuery,
    ReachQuery, RecordContextQuery,
};
use srs_repository::error::RepositoryError;
use srs_repository::migration_registry_service::apply_migration;
use srs_repository::record_store::delete_record;
use srs_repository::relation_service::{
    create_relation_auto, list_relations, rebuild_precedes_chain, CreateRelationResult,
    ListRelationsFilter, RebuildPrecedesChainInput,
};
use srs_repository::repository_lifecycle::{
    create_repository_with_intent, InitializeRepositoryInput, PrimaryPackageMetadata,
    RepositoryMetadata,
};
use srs_repository::slice_service::{export_container_slice, ExportSliceInput};
use srs_repository::store::{FileStore, RepositoryStore};
use srs_repository::validation::{validate_repository, DiagnosticSeverity};
use std::path::Path;
use std::rc::Rc;
use tempfile::TempDir;

/// The holder and the other repository. `X` exists in BOTH, as after a slice (RFC-026).
const H: &str = "1782aaaa-0000-4000-8000-00000000000a";
const O: &str = "1782bbbb-0000-4000-8000-00000000000b";
const A: &str = "aaaa1782-0000-4000-8000-000000000001";
const B: &str = "aaaa1782-0000-4000-8000-000000000002";
const X: &str = "aaaa1782-0000-4000-8000-0000000000ee";
const LINK: &str = "dddd1782-0000-4000-8000-000000000001";

fn repo(root: &Path, name: &str, id: &str, notes: &[&str]) -> FileStore {
    let store = FileStore::new(root.join(name));
    create_repository_with_intent(
        &store,
        &InitializeRepositoryInput {
            repository: RepositoryMetadata {
                repository_id: id.into(),
                namespace: format!("com.example.{name}"),
                srs_version: "2.0-draft".into(),
                title: Some(name.into()),
                description: None,
            },
            primary_package: PrimaryPackageMetadata {
                id: uuid::Uuid::new_v4().to_string(),
                namespace: format!("com.example.{name}"),
                name: "fixture".into(),
                version: "1.0.0".into(),
            },
        },
    )
    .unwrap();
    for n in notes {
        put(
            root,
            name,
            &format!("records/notes/{n}.json"),
            json!({"instanceId": n, "title": format!("{name} {n}"),
                "createdAt": "2026-12-30T00:00:00Z",
                "sections": [{"name": "body", "content": "x"}]}),
        );
    }
    FileStore::new(root.join(name))
}

fn put(root: &Path, name: &str, rel: &str, v: Value) {
    let p = root.join(name).join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, serde_json::to_string_pretty(&v).unwrap() + "\n").unwrap();
}

/// Write a stored relation file directly; `extra` adds the RFC-062 properties.
fn put_relation(root: &Path, name: &str, id: &str, ty: &str, s: &str, t: &str, extra: Value) {
    let mut v = json!({"$schema": "https://srs.semanticops.com/schema/2.0/relation.json",
        "relationId": id, "relationType": ty, "sourceInstanceId": s, "targetInstanceId": t,
        "createdAt": "2026-12-30T00:00:00Z"});
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    put(root, name, &format!("relations/{id}.json"), v);
}

/// A Tier 2 record of the core `purpose` Type (a note has no Type).
fn put_purpose(root: &Path, name: &str, id: &str) {
    put(
        root,
        name,
        &format!("records/tier-2/{id}.json"),
        json!({"instanceId": id, "typeId": "3c000001-0000-4000-a000-000000000001",
            "typeVersion": 1, "typeNamespace": "com.semanticops.core", "typeName": "purpose",
            "createdAt": "2026-12-30T00:00:00Z", "fieldValues": {"statement": id}}),
    );
}

/// `name` opened with a registry naming both repositories.
fn served(root: &Path, name: &str) -> FileStore {
    let registry = root.join("registry.json");
    let entry = |id: &str, path: &str| {
        json!({"kind": "repository", "id": id, "label": path,
            "locator": {"mode": "local", "path": path}})
    };
    let v = json!({"registryRevision": 1, "entries": [entry(H, "h"), entry(O, "o")]});
    std::fs::write(&registry, v.to_string()).unwrap();
    let (boundary, _) = Boundary::from_registry(&registry, Some(H)).unwrap();
    assert_eq!(boundary.members().len(), 2);
    let store = FileStore::new(root.join(name));
    store.set_boundary(Rc::new(boundary));
    store
}

/// H holds the notes A, B and X; O holds a different X.
fn both(root: &Path) -> FileStore {
    repo(root, "h", H, &[A, B, X]);
    repo(root, "o", O, &[X]);
    served(root, "h")
}

fn link(ty: &str, s: &str, t: &str, extra: Value) -> Relation {
    let mut v = json!({"relationType": ty, "sourceInstanceId": s, "targetInstanceId": t});
    for (k, x) in extra.as_object().unwrap() {
        v[k] = x.clone();
    }
    serde_json::from_value(v).unwrap()
}

fn create(
    store: &FileStore,
    s: &str,
    t: &str,
    extra: Value,
) -> Result<CreateRelationResult, RepositoryError> {
    create_relation_auto(store, link("evidences", s, t, extra))
}

/// `(severity, code, message)` of the RFC-062 findings of a validation run, and its errors.
fn findings(store: &dyn RepositoryStore) -> (Vec<(DiagnosticSeverity, String, String)>, usize) {
    let report = validate_repository(store).unwrap();
    let found = report
        .diagnostics
        .iter()
        .filter_map(|d| {
            let code = d.code.clone()?;
            (code.starts_with("foreign-") || code.starts_with("relation-"))
                .then(|| (d.severity, code, d.message.clone()))
        })
        .collect();
    (found, report.summary.errors)
}

/// H's X is in no relation; every link is to O:X. The trap every traversal must avoid.
fn with_links_to_the_other_x(root: &Path, types: &[&str]) -> FileStore {
    let store = both(root);
    for (i, ty) in types.iter().enumerate() {
        let id = format!("dddd1782-0000-4000-8000-0000000001{i:02}");
        put_relation(root, "h", &id, ty, A, X, json!({"targetRepositoryId": O}));
    }
    store
}

#[test]
fn r1_the_holders_own_id_in_any_case_is_local_and_another_is_foreign() {
    let d = TempDir::new().unwrap();
    both(d.path());
    let own = json!({"sourceRepositoryId": H.to_uppercase(), "targetRepositoryId": H});
    put_relation(d.path(), "h", LINK, "evidences", A, B, own);
    let store = FileStore::new(d.path().join("h"));
    let r = &list_relations(&store, ListRelationsFilter::default()).unwrap()[0];
    assert_eq!(
        (&r.source_repository_id, &r.target_repository_id),
        (&None, &None)
    );
    put_relation(
        d.path(),
        "h",
        LINK,
        "evidences",
        A,
        X,
        json!({"targetRepositoryId": O.to_uppercase()}),
    );
    let store = FileStore::new(d.path().join("h"));
    let r = &list_relations(&store, ListRelationsFilter::default()).unwrap()[0];
    assert_eq!(r.target_repository_id.as_deref(), Some(O));
}

#[test]
fn r2_two_foreign_ends_are_refused_on_write_and_an_error_on_validate() {
    let d = TempDir::new().unwrap();
    let store = both(d.path());
    let two = json!({"sourceRepositoryId": O, "targetRepositoryId": O});
    // [R6]'s order: before anything else that is wrong with it (B is not in O, no such type).
    let e = create_relation_auto(&store, link("no-such-type", B, X, two.clone())).unwrap_err();
    assert_eq!(e.code(), "relation-not-local");
    assert!(store.list_relations().unwrap().is_empty());
    put_relation(d.path(), "h", LINK, "evidences", B, X, two);
    let (found, errors) = findings(&FileStore::new(d.path().join("h")));
    assert_eq!(errors, 1, "{found:?}");
    assert!(found
        .iter()
        .any(|f| f.0 == DiagnosticSeverity::Error && f.1 == "relation-not-local"));
}

#[test]
fn r3_a_created_relation_writes_its_own_id_absent_and_the_other_in_lower_case() {
    let d = TempDir::new().unwrap();
    let store = both(d.path());
    let ids =
        json!({"sourceRepositoryId": H.to_uppercase(), "targetRepositoryId": O.to_uppercase()});
    let r = create(&store, A, X, ids).unwrap().relation;
    let file = d.path().join(format!("h/relations/{}.json", r.relation_id));
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert!(stored.get("sourceRepositoryId").is_none(), "{stored}");
    assert_eq!(stored["targetRepositoryId"], O);
    // One link has one form: the same link is not written twice, and H:X is another link.
    let again = create(&store, A, X, json!({"targetRepositoryId": O}))
        .unwrap()
        .relation;
    assert_eq!(again.relation_id, r.relation_id);
    let local = create(&store, A, X, json!({})).unwrap().relation;
    assert_ne!(local.relation_id, r.relation_id);
}

#[test]
fn r4_an_unresolved_foreign_end_is_never_an_error() {
    let d = TempDir::new().unwrap();
    let missing = "aaaa1782-0000-4000-8000-00000000dead";
    let check = |store: &dyn RepositoryStore| {
        let (found, errors) = findings(store);
        assert_eq!(errors, 0, "{found:?}");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1, "foreign-endpoint-unresolved");
        (
            found[0].0,
            found[0].2.split(':').next().unwrap().to_string(),
        )
    };
    both(d.path());
    let to_o = json!({"targetRepositoryId": O});
    put_relation(d.path(), "h", LINK, "evidences", A, missing, to_o.clone());
    let warning = |o: &str| (DiagnosticSeverity::Warning, o.to_string());
    // No registry: not in the boundary, so at most info. Also not dangling in the catalog.
    let alone = FileStore::new(d.path().join("h"));
    assert_eq!(
        check(&alone),
        (DiagnosticSeverity::Info, "not-in-boundary".into())
    );
    assert!(alone.catalog().is_ok());
    assert_eq!(check(&served(d.path(), "h")), warning("target-not-found"));
    // A resolved end says nothing.
    put_relation(d.path(), "h", LINK, "evidences", A, X, to_o);
    assert_eq!(findings(&served(d.path(), "h")), (vec![], 0));
    // The other outcomes of resolving O, by what its manifest says.
    let path = d.path().join("o/manifest.json");
    let good: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for (key, value, outcome) in [
        ("dataModelRevision", json!(12), "revision-unsupported"),
        ("repositoryId", json!(A), "id-mismatch"),
        ("repositoryId", json!(""), "locator-unusable"),
    ] {
        let mut m = good.clone();
        m[key] = value;
        std::fs::write(&path, m.to_string()).unwrap();
        assert_eq!(check(&served(d.path(), "h")), warning(outcome));
        // [R6]: none of them stops a write, and the caller hears of each.
        let store = served(d.path(), "h");
        let made = create(&store, B, X, json!({"targetRepositoryId": O})).unwrap();
        assert_eq!(made.diagnostics_structured[0].code, outcome);
        store.delete_relation(&made.relation.relation_id).unwrap();
    }
}

#[test]
fn r5_a_foreign_end_of_another_type_is_a_warning_and_only_when_resolved() {
    let d = TempDir::new().unwrap();
    let store = both(d.path());
    let p = "aaaa1782-0000-4000-8000-0000000000aa";
    put_purpose(d.path(), "h", p);
    put_purpose(d.path(), "o", p);
    let same = json!({"key": "com.example.h/same-kind", "namespace": "com.example.h",
        "version": 1, "label": "same", "description": "d", "category": "association",
        "requireSameType": true, "irreflexive": true});
    srs_repository::package_service::create_relation_type_normalized(&store, same, None).unwrap();
    let to_o = json!({"targetRepositoryId": O});
    let make = |s: &str, t: &str| {
        let r = link("com.example.h/same-kind", s, t, to_o.clone());
        create_relation_auto(&served(d.path(), "h"), r).unwrap()
    };
    // Irreflexive is Address equality: H:p to O:p is two copies, not one record.
    assert!(make(p, p).diagnostics.is_empty());
    assert_eq!(findings(&served(d.path(), "h")), (vec![], 0));
    // O:X is a note, which has no Type; A and X are both notes. Written, with the warning.
    for s in [p, A] {
        let code = &make(s, X).diagnostics_structured[0].code;
        assert_eq!(code, "foreign-endpoint-type-mismatch");
    }
    let (found, errors) = findings(&served(d.path(), "h"));
    assert_eq!(errors, 0);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found
        .iter()
        .all(|f| f.0 == DiagnosticSeverity::Warning && f.1 == "foreign-endpoint-type-mismatch"));
    // Unresolved, the constraint is not reported as violated.
    let (found, _) = findings(&FileStore::new(d.path().join("h")));
    assert!(
        found.iter().all(|f| f.1 == "foreign-endpoint-unresolved"),
        "{found:?}"
    );
}

#[test]
fn r6_a_write_resolves_the_foreign_end_and_refuses_only_a_missing_target() {
    let d = TempDir::new().unwrap();
    let store = both(d.path());
    let to_o = json!({"targetRepositoryId": O});
    let files = |name: &str| {
        std::fs::read_dir(d.path().join(name).join("relations")).map_or(0, |r| r.count())
    };
    // B is in H only: O has no such record.
    assert_eq!(
        create(&store, A, B, to_o.clone()).unwrap_err().code(),
        "target-not-found"
    );
    // The holder's own checks come first: here the local source is missing too.
    let ghost = "aaaa1782-0000-4000-8000-00000000dead";
    let e = create(&store, ghost, B, to_o.clone()).unwrap_err();
    assert!(e.to_string().contains("relation-endpoint-unknown"), "{e}");
    assert_eq!((files("h"), files("o")), (0, 0), "nothing written");
    let made = create(&store, A, X, to_o.clone()).unwrap();
    assert!(made.diagnostics.is_empty() && made.diagnostics_structured.is_empty());
    assert_eq!(
        (files("h"), files("o")),
        (1, 0),
        "only the holder is written"
    );
    // Outside the boundary: written, and the caller is told it was not checked.
    let made = create(&FileStore::new(d.path().join("h")), B, X, to_o).unwrap();
    assert_eq!(made.diagnostics_structured[0].code, "not-in-boundary");
    assert_eq!(files("h"), 2);
}

#[test]
fn r7_no_traversal_steps_through_a_foreign_end() {
    let d = TempDir::new().unwrap();
    with_links_to_the_other_x(d.path(), &["contains", "precedes", "depends-on"]);
    // `contains` tree: A has no children, and H's own record P, whose id the other
    // repository's P shares, is still a root.
    let p = "aaaa1782-0000-4000-8000-0000000000aa";
    put_purpose(d.path(), "h", p);
    put_relation(
        d.path(),
        "h",
        LINK,
        "contains",
        A,
        p,
        json!({"targetRepositoryId": O}),
    );
    let store = served(d.path(), "h");
    let tree = |root_ids| {
        let options = srs_repository::tree_service::TreeOptions {
            root_ids,
            ..Default::default()
        };
        srs_repository::tree_service::build_tree(&store, options)
            .unwrap()
            .roots
    };
    assert!(tree(None).iter().any(|n| n.instance_id == p));
    assert!(tree(Some(vec![A.into()]))[0].children.is_empty());
    // The bounded walk, from both sides.
    for start in [A, X] {
        let query = ReachQuery {
            start_ids: vec![start.into()],
            max_hops: Some(3),
            ..Default::default()
        };
        assert_eq!(reach(&store, query).unwrap().total_reached, 0);
    }
    // `precedes`: X, B, A by id were it not for the chain; the foreign edge orders nothing.
    let order = |ids: &[&str]| {
        let input = srs_repository::relation_service::OrderByPrecedesInput {
            instance_ids: ids.iter().map(|s| s.to_string()).collect(),
        };
        srs_repository::relation_service::order_by_precedes(&store, input)
            .unwrap()
            .ordered_ids
    };
    assert_eq!(order(&[X, B, A]), [A, B, X]);
    // Rebuilding the local chain neither uses the foreign edge nor drops it.
    let input = RebuildPrecedesChainInput {
        instance_ids: vec![X.into(), A.into()],
        clear_ids: vec![X.into(), A.into()],
    };
    rebuild_precedes_chain(&store, input).unwrap();
    assert_eq!(order(&[A, X]), [X, A]);
    let foreign = |r: &Relation| r.target_repository_id.is_some();
    assert_eq!(
        store
            .list_relations()
            .unwrap()
            .iter()
            .filter(|r| foreign(r))
            .count(),
        4
    );
    // Nor does taking a record out of its chain.
    let input = srs_repository::relation_service::RemoveFromPrecedesChainInput {
        instance_id: A.into(),
    };
    let spliced =
        srs_repository::relation_service::remove_from_precedes_chain(&store, input).unwrap();
    assert_eq!(spliced.removed.len(), 1);
    assert_eq!(
        store
            .list_relations()
            .unwrap()
            .iter()
            .filter(|r| foreign(r))
            .count(),
        4
    );
    assert_eq!(validate_repository(&store).unwrap().summary.errors, 0);
}

#[test]
fn r8_copies_carry_both_properties_and_validation_reports_a_stored_self_id() {
    let d = TempDir::new().unwrap();
    let store = both(d.path());
    let upper = O.to_uppercase();
    let to_o = json!({"sourceRepositoryId": H, "targetRepositoryId": upper});
    put_relation(d.path(), "h", LINK, "evidences", A, X, to_o.clone());
    let same = |s: &dyn RepositoryStore, how: &str| {
        let r = s.load_relation(LINK).unwrap();
        assert_eq!(r.source_repository_id.as_deref(), Some(H), "{how}");
        assert_eq!(
            r.target_repository_id.as_deref(),
            Some(upper.as_str()),
            "{how}"
        );
    };
    let copy = FileStore::new(d.path().join("copy"));
    srs_repository::repository_portability::copy_repository(&store, &copy).unwrap();
    same(&copy, "copy");
    let bytes = srs_repository::archive_to_vec(&store).unwrap();
    let unpacked = FileStore::new(d.path().join("unpacked"));
    srs_repository::archive_unpack(std::io::Cursor::new(&bytes), &unpacked).unwrap();
    same(&unpacked, "archive");
    let srsj = srs_repository::srsj::to_srsj_string(&store).unwrap();
    same(&srs_repository::srsj::open_srsj(&srsj).unwrap(), "srsj");
    let (found, errors) = findings(&store);
    assert_eq!(errors, 0);
    assert!(found.contains(&(
        DiagnosticSeverity::Info,
        "relation-self-repository-id".into(),
        found
            .iter()
            .find(|f| f.1 == "relation-self-repository-id")
            .unwrap()
            .2
            .clone()
    )));
}

#[test]
fn r8_a_document_below_revision_13_carrying_either_property_is_refused() {
    let d = TempDir::new().unwrap();
    let store = both(d.path());
    put_relation(
        d.path(),
        "h",
        LINK,
        "evidences",
        A,
        X,
        json!({"targetRepositoryId": O}),
    );
    let old = |v: String| v.replace("\"dataModelRevision\": 13", "\"dataModelRevision\": 12");
    let srsj = old(srs_repository::srsj::to_srsj_string(&store).unwrap());
    assert!(srsj.contains("\"dataModelRevision\": 12"));
    let Err(e) = srs_repository::srsj::open_srsj(&srsj) else {
        panic!("opened")
    };
    assert_eq!(e.code(), "revision-too-old", "{e}");
    let manifest = d.path().join("h/manifest.json");
    std::fs::write(&manifest, old(std::fs::read_to_string(&manifest).unwrap())).unwrap();
    let exempt = FileStore::new(d.path().join("h")).with_rfc038_exemption();
    let bytes = srs_repository::archive_to_vec(&exempt).unwrap();
    let target = FileStore::new(d.path().join("target"));
    let e = srs_repository::archive_unpack(std::io::Cursor::new(&bytes), &target).unwrap_err();
    assert_eq!(e.code(), "revision-too-old", "{e}");
    assert!(!d.path().join("target/manifest.json").exists());
}

#[test]
fn r9_deleting_local_x_leaves_the_link_to_the_other_repositorys_x() {
    let d = TempDir::new().unwrap();
    repo(d.path(), "h", H, &[A, X]);
    put_relation(
        d.path(),
        "h",
        LINK,
        "derived-from",
        A,
        X,
        json!({"targetRepositoryId": O}),
    );
    let store = FileStore::new(d.path().join("h"));
    // No inbound relation to the LOCAL X, so no cascade permission is needed either.
    let r = srs_repository::services::delete_note(&store, X, false).unwrap();
    assert!(r.cascaded_relations.is_empty());
    assert!(store.load_relation(LINK).is_ok(), "the link must survive");
}

#[test]
fn r8_the_migration_refuses_a_corpus_that_already_carries_either_property() {
    for property in ["sourceRepositoryId", "targetRepositoryId"] {
        let d = TempDir::new().unwrap();
        repo(d.path(), "h", H, &[A, B]);
        put_relation(
            d.path(),
            "h",
            LINK,
            "derived-from",
            A,
            B,
            json!({property: O}),
        );
        let manifest = d.path().join("h/manifest.json");
        let mut m: Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
        m["dataModelRevision"] = json!(12);
        std::fs::write(&manifest, m.to_string()).unwrap();
        let store = FileStore::new(d.path().join("h")).with_rfc038_exemption();
        let e: RepositoryError =
            apply_migration(&store, "rfc062-cross-repository-relations").unwrap_err();
        assert_eq!(e.code(), "schema-validation", "{e}");
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), m.to_string());
    }
}

#[test]
fn r9_deleting_a_linked_record_removes_its_links_and_no_other() {
    let d = TempDir::new().unwrap();
    let p = "aaaa1782-0000-4000-8000-0000000000aa";
    both(d.path());
    put_purpose(d.path(), "h", p);
    put_purpose(d.path(), "h", LINK);
    let from = |id: &str| json!({"sourceRepositoryId": id});
    // O:X evidences H:p, and O:p evidences H:LINK.
    let (into_p, other) = (
        "dddd1782-0000-4000-8000-000000000011",
        "dddd1782-0000-4000-8000-000000000012",
    );
    put_relation(d.path(), "h", into_p, "evidences", X, p, from(O));
    put_relation(d.path(), "h", other, "evidences", p, LINK, from(O));
    let store = FileStore::new(d.path().join("h"));
    // Something points at p, so the delete asks for the cascade, as for a local relation.
    assert!(delete_record(&store, p, false).is_err());
    let gone = delete_record(&store, p, true).unwrap().cascaded_relations;
    assert_eq!(gone.len(), 1);
    assert_eq!(
        (
            gone[0].relation_id.as_str(),
            gone[0].source_repository_id.as_deref()
        ),
        (into_p, Some(O))
    );
    assert!(store.load_relation(other).is_ok(), "O:p is not H:p");
}

#[test]
fn r9_duplicating_a_record_recreates_its_links_and_swaps_only_its_own_id() {
    let d = TempDir::new().unwrap();
    both(d.path());
    let p = "aaaa1782-0000-4000-8000-0000000000aa";
    put_purpose(d.path(), "h", p);
    put_purpose(d.path(), "o", p);
    // H:p evidences O:p, its own id in the other repository.
    put_relation(
        d.path(),
        "h",
        LINK,
        "evidences",
        p,
        p,
        json!({"targetRepositoryId": O}),
    );
    let store = served(d.path(), "h");
    let input = srs_repository::duplicate_service::DuplicateRecordInput {
        carry_relations: srs_repository::fork_service::CarryRelations::All,
        ..Default::default()
    };
    let r = srs_repository::duplicate_service::duplicate_record(&store, p, &input).unwrap();
    assert_eq!(r.carried_relations.len(), 1);
    let c = &r.carried_relations[0];
    assert_eq!(
        (&c.source_instance_id, c.target_instance_id.as_str()),
        (&r.duplicate_id, p)
    );
    assert_eq!(c.target_repository_id.as_deref(), Some(O));
}

#[test]
fn r9_reads_filtered_by_an_id_never_answer_with_the_other_repositorys_record() {
    let d = TempDir::new().unwrap();
    let store = with_links_to_the_other_x(d.path(), &["evidences"]);
    let of_x = ListRelationsFilter {
        target: Some(X.into()),
        ..Default::default()
    };
    assert!(list_relations(&store, of_x).unwrap().is_empty());
    let query = NeighboursQuery {
        instance_id: X.into(),
        relation_type: None,
        direction: None,
    };
    assert_eq!(
        list_neighbours(&store, query, NeighboursPage::default())
            .unwrap()
            .total,
        0
    );
}

#[test]
fn r10_reads_show_the_link_with_repository_and_instance_and_no_local_label() {
    let d = TempDir::new().unwrap();
    let store = with_links_to_the_other_x(d.path(), &["evidences"]);
    let r = &list_relations(&store, ListRelationsFilter::default()).unwrap()[0];
    assert_eq!(
        (
            r.target_repository_id.as_deref(),
            r.target_instance_id.as_str()
        ),
        (Some(O), X)
    );
    assert!(r.source_label.is_some());
    assert_eq!(
        r.target_label, None,
        "the local X's title is not this record's"
    );
    let query = NeighboursQuery {
        instance_id: A.into(),
        relation_type: None,
        direction: None,
    };
    let n = &list_neighbours(&store, query, NeighboursPage::default())
        .unwrap()
        .neighbours[0]
        .neighbour;
    assert_eq!(
        (n.repository_id.as_deref(), n.instance_id.as_str(), &n.label),
        (Some(O), X, &None)
    );
    assert_eq!(n.uri, format!("srs://{O}/record/{X}"));
    // The record context, as data and as the markdown an agent reads.
    let p = "aaaa1782-0000-4000-8000-0000000000aa";
    put_purpose(d.path(), "h", p);
    put_relation(
        d.path(),
        "h",
        LINK,
        "evidences",
        p,
        X,
        json!({"targetRepositoryId": O}),
    );
    let store = FileStore::new(d.path().join("h"));
    let query: RecordContextQuery = serde_json::from_value(json!({"recordId": p})).unwrap();
    let context =
        srs_repository::context_query_service::get_record_context(&store, query.clone()).unwrap();
    assert!(context.relations[0].neighbour.is_none());
    assert_eq!(
        context.relations[0]
            .relation
            .target_repository_id
            .as_deref(),
        Some(O)
    );
    let text = render_record_context_markdown(&store, query).unwrap();
    assert!(
        text.contains(&format!("(in repository `{O}`) `{X}`")),
        "{text}"
    );
}

#[test]
fn r11_a_slice_decides_a_link_by_its_local_end_and_never_lists_it_as_cut() {
    let d = TempDir::new().unwrap();
    both(d.path());
    let part = "cccc1782-0000-4000-8000-000000000001";
    let id = |n: u8| format!("dddd1782-0000-4000-8000-0000000000{n:02}");
    // The container holds A, not B; the id X is in it too, but as H's X.
    let to_o = |extra: Value| {
        let mut v = json!({"targetRepositoryId": O});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    };
    put_relation(
        d.path(),
        "h",
        &id(1),
        "evidences",
        A,
        B,
        to_o(json!({"sourceRepositoryId": H})),
    );
    put_relation(d.path(), "h", &id(2), "evidences", B, X, to_o(json!({})));
    put_relation(
        d.path(),
        "h",
        &id(3),
        "evidences",
        A,
        X,
        json!({"targetRepositoryId": H}),
    );
    put_relation(d.path(), "h", &id(4), "evidences", A, B, json!({}));
    let store = FileStore::new(d.path().join("h"));
    let container = serde_json::from_value(json!({"containerId": part, "title": "Part",
        "identityInstanceId": A, "anchorInstanceId": A,
        "memberInstanceIds": [{"instanceId": A}, {"instanceId": X}]}))
    .unwrap();
    srs_repository::container_service::create_container(&store, container).unwrap();
    let slice = export_container_slice(
        &store,
        ExportSliceInput {
            container_id: part.into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        (
            slice.summary.relation_count,
            slice.summary.external_relation_ref_count
        ),
        (2, 1)
    );
    let cut = FileStore::new(d.path().join("slice"));
    srs_repository::archive_unpack(std::io::Cursor::new(&slice.bytes), &cut).unwrap();
    // [R8]: the origin's own id is written absent, since the slice is another repository.
    let r = cut.load_relation(&id(1)).unwrap();
    assert_eq!(
        (r.source_repository_id, r.target_repository_id.as_deref()),
        (None, Some(O))
    );
    let r = cut.load_relation(&id(3)).unwrap();
    assert_eq!(
        (r.source_repository_id, r.target_repository_id),
        (None, None)
    );
    assert!(cut.load_relation(&id(2)).is_err());
    let refs = cut.load_manifest().unwrap().extra["slice"]["externalRelationRefs"].clone();
    assert_eq!(refs.as_array().unwrap().len(), 1);
    assert_eq!(refs[0]["relationId"], id(4));
    assert_eq!(validate_repository(&cut).unwrap().summary.errors, 0);
}

#[test]
fn r8_a_repository_started_from_a_seed_does_not_call_its_own_records_foreign() {
    let d = TempDir::new().unwrap();
    both(d.path());
    let ends = json!({"sourceRepositoryId": H, "targetRepositoryId": O});
    put_relation(d.path(), "h", LINK, "evidences", A, X, ends);
    let manifest = d.path().join("h/manifest.json");
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    m["upstreamPackage"] = json!({"packageId": O, "namespace": "com.example.h",
        "name": "fixture", "version": "1.0.0", "installedAt": "2026-12-30T00:00:00Z"});
    std::fs::write(&manifest, m.to_string()).unwrap();
    let store = FileStore::new(d.path().join("h"));
    let input = srs_repository::repository_lifecycle::InitNewRepositoryInput {
        repository_id: None,
        namespace: "com.example.new".into(),
        title: "New".into(),
        description: None,
    };
    srs_repository::repository_lifecycle::init_new_repository(&store, input).unwrap();
    let r = store.load_relation(LINK).unwrap();
    assert_eq!(
        (r.source_repository_id, r.target_repository_id.as_deref()),
        (None, Some(O))
    );
    assert_eq!(validate_repository(&store).unwrap().summary.errors, 0);
}

#[test]
fn r8_a_merge_brings_a_link_whose_foreign_end_is_not_in_the_target() {
    use srs_repository::merge_service::{merge_apply, MergeSelection};
    let d = TempDir::new().unwrap();
    // A copy of H, taken before the link was made. B is in H; the link is to O:ghost.
    let store = both(d.path());
    let target = FileStore::new(d.path().join("target"));
    srs_repository::repository_portability::copy_repository(&store, &target).unwrap();
    let ghost = "aaaa1782-0000-4000-8000-00000000dead";
    let to_o = json!({"targetRepositoryId": O});
    put_relation(d.path(), "h", LINK, "evidences", A, ghost, to_o);
    let source = srs_repository::archive_to_vec(&FileStore::new(d.path().join("h"))).unwrap();
    let selection = MergeSelection {
        relation_ids: vec![LINK.into()],
        ..Default::default()
    };
    let report = merge_apply(&target, std::io::Cursor::new(source), &selection).unwrap();
    assert!(report.applied);
    let brought = &report.bring.relations[0];
    assert_eq!(brought.target_repository_id.as_deref(), Some(O));
    let r = target.load_relation(LINK).unwrap();
    assert_eq!(r.target_repository_id.as_deref(), Some(O));
}
