//! The spec's normative conformance fixtures that the repository crates do not load
//! (srs-rust#1755, clean-up item C-012): `conformance/field-identity` (RFC-053 [R1]-[R6]),
//! `conformance/relations` (I-20, I-88, I-98, I-100, mechanism `eec1e40c`) and
//! `conformance/arrangement/storage-scenarios.json` (RFC-051 [R1]-[R14]) and
//! `conformance/lineage-resolution` (RFC-055 [R1]-[R3], run in both fixture repositories).
//! Together with `discovery_conformance.rs` and `arrangement_conformance.rs` (srs-repository) the
//! engine's own tests run all five fixture sets (field-identity, relations, arrangement,
//! discovery, lineage-resolution).
//!
//! These scenarios are CLI steps with expected envelopes, so each is driven through the built
//! `srs` binary (`CARGO_BIN_EXE_srs`), the same program the spec repo's runners
//! (`tests/field-identity`, `tests/relation-conformance`, `tests/arrangement-storage`,
//! `tests/lineage-resolution`) use against
//! the pinned build. This is a port of those runners; it never edits a fixture. A failing
//! scenario is a finding about the engine or the fixture, never "fixed" by editing spec-owned
//! data: list it in [`EXPECTED_FAILURES`] with the issue that tracks it.
//!
//! Spec resolution follows `discovery_conformance.rs` (srs-rust#874, #922): `SRS_SPEC_DIR`, else a
//! sibling `srs` checkout that must sit on `master`.

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Scenarios known to fail against this engine, each with the issue that tracks the finding.
/// A listed scenario that starts passing fails the test so the entry is removed.
/// Empty: `migration_is_deterministic` failed until srs-rust#1754 (fixed in af4806f); every
/// scenario passes today.
const EXPECTED_FAILURES: &[(&str, &str)] = &[];

fn spec_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("SRS_SPEC_DIR") {
        let p = PathBuf::from(dir);
        return p.join("conformance").is_dir().then_some(p);
    }
    let mut dir = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
    loop {
        let sibling = dir.join("srs");
        if sibling.join("conformance").is_dir() {
            if let Ok(out) = Command::new("git")
                .args([
                    "-C",
                    sibling.to_str().unwrap_or("."),
                    "rev-parse",
                    "--abbrev-ref",
                    "HEAD",
                ])
                .output()
            {
                if out.status.success() {
                    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if branch != "master" {
                        panic!(
                            "srs sibling checkout at {} is on branch '{branch}', not master; its \
                             conformance fixtures may be stale (srs-rust#874). Set SRS_SPEC_DIR to \
                             a fresh `origin/master` checkout.",
                            sibling.display()
                        );
                    }
                }
            }
            return Some(sibling);
        }
        match dir.parent() {
            Some(p) if p != dir => dir = p.to_path_buf(),
            _ => return None,
        }
    }
}

/// The fixture directory under `conformance/`, or `None` (skip) when the spec is unavailable or
/// its fixture is older than this build's data-model revision.
fn fixture(name: &str) -> Option<PathBuf> {
    let Some(spec) = spec_dir() else {
        println!("Skipping: srs spec checkout not found (isolated checkout)");
        return None;
    };
    let dir = spec.join("conformance").join(name);
    let manifest = dir.join("fixture-repo/manifest.json");
    let Ok(raw) = fs::read_to_string(&manifest) else {
        println!("Skipping: {} not found", manifest.display());
        return None;
    };
    let rev = serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|m| m["dataModelRevision"].as_u64())
        .unwrap_or(0);
    let current = srs_repository::field_type_migration_service::CURRENT_DATA_MODEL_REVISION;
    if rev < current {
        println!("Skipping: {name} fixture-repo is at dataModelRevision {rev} (< {current})");
        return None;
    }
    Some(dir)
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())))
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Run `srs <args> --repo <repo>`; `Err` carries why no JSON envelope came back.
fn srs(repo: &Path, args: &[&str], stdin: Option<&Value>) -> Result<Value, String> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_srs"));
    cmd.args(args)
        .arg("--repo")
        .arg(repo)
        .env_remove("SRS_ACTOR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let body = stdin.map(|v| v.to_string()).unwrap_or_default();
    child.stdin.take().unwrap().write_all(body.as_bytes()).ok();
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    serde_json::from_slice(&out.stdout).map_err(|_| {
        format!(
            "srs {}: no JSON ({}) {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// Replace `$NAME` with the scenario file's `ids` table, in every string and key.
fn sub(ids: &Value, v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(sub_str(ids, s)),
        Value::Array(a) => Value::Array(a.iter().map(|x| sub(ids, x)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (sub_str(ids, k), sub(ids, x)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn sub_str(ids: &Value, s: &str) -> String {
    let mut out = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' {
            let mut j = i + 1;
            while j < b.len()
                && (b[j].is_ascii_uppercase() || b[j].is_ascii_digit() || b[j] == b'_')
            {
                j += 1;
            }
            if let Some(val) = ids.get(&s[i + 1..j]).and_then(Value::as_str) {
                if j > i + 1 {
                    out.push_str(val);
                    i = j;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strs(v: &Value) -> Vec<&str> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn report(
    what: &str,
    total: usize,
    failures: Vec<String>,
    expected: &[(&str, &str)],
    failed_names: &[String],
) {
    let unexpected_passes: Vec<String> = expected
        .iter()
        .filter(|(n, _)| !failed_names.iter().any(|f| f == n))
        .map(|(n, i)| format!("{n} ({i})"))
        .collect();
    assert!(
        failures.is_empty() && unexpected_passes.is_empty(),
        "{} of {total} {what} scenarios failed:\n{}\nlisted in EXPECTED_FAILURES but now passing: {unexpected_passes:?}",
        failures.len(),
        failures.join("\n"),
    );
}

// ---------------------------------------------------------------- field identity (RFC-053)

fn field_identity_problems(repo: &Path, doc: &Value) -> Vec<(String, Vec<String>)> {
    let mut results = Vec::new();
    for s in doc["facets"].as_array().expect("facets") {
        let id = s["id"].as_str().unwrap().to_string();
        let mut problems = Vec::new();
        let mut args = vec!["find"];
        args.extend(strs(&s["find"]));
        match srs(repo, &args, None) {
            Err(e) => problems.push(e),
            Ok(env) if env["ok"] != json!(true) => {
                problems.push(format!("find failed: {}", env["diagnostics"]))
            }
            Ok(env) => {
                let facets = env["payload"]["result"]["facets"]["fields"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let ids: Vec<&str> = facets
                    .iter()
                    .filter_map(|f| f["fieldId"].as_str())
                    .collect();
                for (fid, want) in s["expectFacets"].as_object().into_iter().flatten() {
                    let Some(got) = facets.iter().find(|f| f["fieldId"] == json!(fid)) else {
                        problems.push(format!("no facet for fieldId {fid}"));
                        continue;
                    };
                    if got["field"] != want["field"] {
                        problems.push(format!(
                            "{fid}: field {}, want {}",
                            got["field"], want["field"]
                        ));
                    }
                    let counts: BTreeMap<String, u64> = got["values"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|v| {
                            (
                                v["value"].as_str().unwrap_or("").to_string(),
                                v["count"].as_u64().unwrap_or(0),
                            )
                        })
                        .collect();
                    let wanted: BTreeMap<String, u64> = want["values"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(k, v)| (k.clone(), v.as_u64().unwrap_or(0)))
                        .collect();
                    if counts != wanted {
                        problems.push(format!("{fid}: values {counts:?}, want {wanted:?}"));
                    }
                }
                for fid in strs(&s["expectNoFacetFor"]) {
                    if ids.contains(&fid) {
                        problems.push(format!("unexpected facet for {fid}"));
                    }
                }
                if let Some(order) = s.get("expectOrderAmong") {
                    let at: Vec<Option<usize>> = strs(order)
                        .iter()
                        .map(|i| ids.iter().position(|x| x == i))
                        .collect();
                    let ok = at.iter().all(Option::is_some) && at.windows(2).all(|w| w[0] < w[1]);
                    if !ok {
                        problems.push(format!("order among {:?} was {ids:?}", strs(order)));
                    }
                }
                if s.get("expectUniqueFieldIds").is_some() {
                    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
                        problems.push(format!("duplicate fieldId in {ids:?}"));
                    }
                    for f in &facets {
                        if f["fieldId"].is_null() || f["field"].is_null() {
                            problems.push(format!("facet missing fieldId or field: {f}"));
                        }
                    }
                }
            }
        }
        results.push((id, problems));
    }
    for s in doc["projections"].as_array().expect("projections") {
        let id = s["id"].as_str().unwrap().to_string();
        let mut problems = Vec::new();
        match srs(
            repo,
            &["type", "schema", s["typeId"].as_str().unwrap()],
            None,
        ) {
            Err(e) => problems.push(e),
            Ok(env) if env["ok"] != json!(true) => {
                problems.push(format!("type schema failed: {}", env["diagnostics"]))
            }
            Ok(env) => {
                let props = &env["payload"]["schema"]["properties"];
                for (key, want) in s["expectIds"].as_object().into_iter().flatten() {
                    if props[key]["x-srs-field-id"] != *want {
                        problems.push(format!(
                            "{key}: x-srs-field-id {}, want {want}",
                            props[key]["x-srs-field-id"]
                        ));
                    }
                }
                for (key, nested) in s["expectNested"].as_object().into_iter().flatten() {
                    for (k, want) in nested.as_object().into_iter().flatten() {
                        let got = &props[key]["properties"][k]["x-srs-field-id"];
                        if got != want {
                            problems.push(format!("{key}.{k}: x-srs-field-id {got}, want {want}"));
                        }
                    }
                }
                if let Some(keys) = s.get("expectPropertyKeys") {
                    let got: Vec<&str> = props
                        .as_object()
                        .map(|o| o.keys().map(String::as_str).collect())
                        .unwrap_or_default();
                    // Declared order matters in the fixture; compare as sets when the map is unordered.
                    let mut a = got.clone();
                    let mut b = strs(keys);
                    a.sort_unstable();
                    b.sort_unstable();
                    if a != b {
                        problems.push(format!("properties {got:?}, want {:?}", strs(keys)));
                    }
                }
                if let Some(n) = s["expectDiagnostics"].as_u64() {
                    let got = env["payload"]["diagnosticsStructured"]
                        .as_array()
                        .map_or(0, Vec::len) as u64;
                    if got != n {
                        problems.push(format!(
                            "diagnostics {}",
                            env["payload"]["diagnosticsStructured"]
                        ));
                    }
                }
            }
        }
        results.push((id, problems));
    }
    results
}

#[test]
fn field_identity_fixture_scenarios() {
    let Some(dir) = fixture("field-identity") else {
        return;
    };
    let doc = read_json(&dir.join("scenarios.json"));
    let results = field_identity_problems(&dir.join("fixture-repo"), &doc);
    assert!(!results.is_empty(), "field-identity has zero scenarios");
    let failed: Vec<String> = results
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .map(|(i, _)| i.clone())
        .collect();
    let failures = results
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .map(|(i, p)| format!("'{i}': {}", p.join("; ")))
        .collect();
    report("field-identity", results.len(), failures, &[], &failed);
}

// ---------------------------------------------------------------- relations

fn validate(repo: &Path) -> (Option<u64>, Vec<String>) {
    let env = srs(repo, &["repo", "validate"], None).unwrap_or(Value::Null);
    let warnings = env["payload"]["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["severity"] == json!("warning"))
        .filter_map(|d| d["message"].as_str().map(String::from))
        .collect();
    (env["payload"]["summary"]["errors"].as_u64(), warnings)
}

fn check_validate(repo: &Path, want: &Value, problems: &mut Vec<String>, label: &str) {
    let (errors, warnings) = validate(repo);
    if errors != want["errors"].as_u64() {
        problems.push(format!(
            "{label}: validate reported {errors:?} errors, expected {}",
            want["errors"]
        ));
    }
    let mut known: Vec<&str> = strs(&want["warnings"]);
    for w in &known {
        if !warnings.iter().any(|m| m.contains(w)) {
            problems.push(format!(
                "{label}: validate reported no warning containing {w:?}"
            ));
        }
    }
    known.push("RFC-013 I-82");
    for m in &warnings {
        if !known.iter().any(|w| m.contains(w)) {
            problems.push(format!(
                "{label}: unexpected warning {:?}",
                m.chars().take(160).collect::<String>()
            ));
        }
    }
}

/// Run every relation scenario on a fresh copy of the fixture; returns `(name, problems)`.
fn relation_results(dir: &Path, doc: &Value, tmp: &Path) -> Vec<(String, Vec<String>)> {
    let ids = &doc["ids"];
    let mut out = Vec::new();
    let base = tmp.join("base");
    copy_dir(&dir.join("fixture-repo"), &base);
    let mut problems = Vec::new();
    check_validate(
        &base,
        &sub(ids, &doc["baseline"]),
        &mut problems,
        "fixture baseline",
    );
    out.push(("fixture baseline".to_string(), problems));
    for sc in doc["scenarios"].as_array().expect("scenarios") {
        let name = sc["id"].as_str().unwrap().to_string();
        if let Some(p) = sc.get("pending") {
            let issue = p["issue"].as_str().unwrap_or("");
            let ok = issue
                .strip_prefix("the-greenman/srs-rust#")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            out.push((
                name,
                if ok {
                    vec![]
                } else {
                    vec![format!("pending names no srs-rust issue ({issue})")]
                },
            ));
            continue;
        }
        let repo = tmp.join(&name);
        copy_dir(&dir.join("fixture-repo"), &repo);
        let mut bad = Vec::new();
        for (i, step) in sc["steps"].as_array().unwrap().iter().enumerate() {
            let step = sub(ids, step);
            let cli = strs(&step["cli"]);
            let env = match srs(&repo, &cli, step.get("stdin")) {
                Ok(e) => e,
                Err(e) => {
                    bad.push(format!("step {}: {e}", i + 1));
                    continue;
                }
            };
            let want = &step["expect"];
            if let Some(ok) = want["ok"].as_bool() {
                if env["ok"] != json!(ok) {
                    bad.push(format!("step {}: ok={}, expected {ok}", i + 1, env["ok"]));
                }
            }
            if let Some(code) = want["errorCode"].as_str() {
                if env["errors"][0]["code"] != json!(code) {
                    bad.push(format!(
                        "step {}: error code {}, expected {code}",
                        i + 1,
                        env["errors"][0]["code"]
                    ));
                }
            }
            if let Some(text) = want["diagnosticIncludes"].as_str() {
                let found = env["diagnostics"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|d| d.as_str().is_some_and(|s| s.contains(text)));
                if !found {
                    bad.push(format!("step {}: no diagnostic contains {text:?}", i + 1));
                }
            }
        }
        if let Some(av) = sc.get("afterValidate") {
            check_validate(&repo, &sub(ids, av), &mut bad, "after");
        }
        out.push((name, bad));
    }
    out
}

#[test]
fn relation_fixture_scenarios() {
    let Some(dir) = fixture("relations") else {
        return;
    };
    let doc = read_json(&dir.join("scenarios.json"));
    let tmp = tempfile::tempdir().unwrap();
    let results = relation_results(&dir, &doc, tmp.path());
    assert!(results.len() > 1, "relations has zero scenarios");
    let failed: Vec<String> = results
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .map(|(i, _)| i.clone())
        .collect();
    let failures = results
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .map(|(i, p)| format!("'{i}': {}", p.join("; ")))
        .collect();
    report("relations", results.len(), failures, &[], &failed);

    // Bite pass (as the spec runner does): altered expectations must fail, so this cannot pass vacuously.
    let mut altered = doc.clone();
    altered["scenarios"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s["id"] == json!("dangling-target-refused"))
        .expect("dangling-target-refused scenario")["steps"][0]["expect"]["errorCode"] =
        json!("altered-code");
    altered["baseline"]["warnings"] = json!(["lifecycle-advisory-relation-unsatisfied: altered"]);
    let tmp2 = tempfile::tempdir().unwrap();
    let bitten = relation_results(&dir, &altered, tmp2.path())
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .count();
    assert!(
        bitten >= 2,
        "bite: only {bitten} of 2 altered expectations failed the run"
    );
}

// ---------------------------------------------------------------- RFC-051 storage scenarios

/// RFC-051 [R3]: one line, keys in byte order, no insignificant whitespace, trailing LF.
fn sort_keys(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(sort_keys).collect()),
        Value::Object(o) => {
            let sorted: BTreeMap<&String, Value> =
                o.iter().map(|(k, x)| (k, sort_keys(x))).collect();
            Value::Object(sorted.into_iter().map(|(k, x)| (k.clone(), x)).collect())
        }
        other => other.clone(),
    }
}

fn line(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => format!("{}\n", sort_keys(other)),
    }
}

fn snapshot(repo: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                out.insert(
                    p.strip_prefix(root).unwrap().to_string_lossy().into_owned(),
                    fs::read_to_string(&p).unwrap_or_default(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(repo, &repo.join("containers"), &mut out);
    out
}

fn git(repo: &Path, args: &[&str], must_pass: bool) -> bool {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git");
    if must_pass && !out.status.success() {
        panic!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    out.status.success()
}

fn get_path<'a>(v: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(v, |o, k| &o[k])
}

fn code_of(d: &Value) -> String {
    let s = d
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| d["message"].as_str().unwrap_or("").to_string());
    let s = match (s.starts_with('['), s.find(']')) {
        (true, Some(i)) => s[i + 1..].trim_start().to_string(),
        _ => s,
    };
    s.split(':').next().unwrap_or("").trim().to_string()
}

fn flatten(repo: &Path) {
    // Read every container before writing any: one flat file makes the catalog unloadable.
    let list = srs(repo, &["container", "list"], None).expect("container list");
    let all: Vec<Value> = list["payload"]["containers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            srs(
                repo,
                &["container", "get", c["containerId"].as_str().unwrap()],
                None,
            )
            .expect("container get")["payload"]["container"]
                .clone()
        })
        .collect();
    for c in all {
        let cid = c["containerId"].as_str().unwrap();
        let _ = fs::remove_dir_all(repo.join("containers").join(cid));
        fs::write(
            repo.join("containers").join(format!("{cid}.json")),
            format!("{}\n", serde_json::to_string_pretty(&c).unwrap()),
        )
        .unwrap();
    }
    let mp = repo.join("manifest.json");
    let mut m = read_json(&mp);
    m["dataModelRevision"] = json!(10);
    fs::write(
        mp,
        format!("{}\n", serde_json::to_string_pretty(&m).unwrap()),
    )
    .unwrap();
}

fn run_steps(repo: &Path, steps: &Value, problems: &mut Vec<String>) {
    for step in steps.as_array().into_iter().flatten() {
        let cli = strs(&step["cli"]);
        let env = match srs(repo, &cli, None) {
            Ok(e) => e,
            Err(e) => {
                problems.push(e);
                continue;
            }
        };
        if env["ok"] != json!(true) {
            problems.push(format!("step {} failed: {}", cli.join(" "), env["errors"]));
        }
        for (path, want) in step["expect"].as_object().into_iter().flatten() {
            let got = get_path(&env, path);
            if got != want {
                problems.push(format!(
                    "step {}: {path} is {got}, expected {want}",
                    cli.join(" ")
                ));
            }
        }
    }
}

fn outline(repo: &Path, cid: &str) -> Value {
    srs(repo, &["container", "get", cid], None)
        .map(|e| e["payload"]["container"]["memberInstanceIds"].clone())
        .unwrap_or(Value::Null)
}

fn storage_scenario(
    fixture_repo: &Path,
    fixture_files: &BTreeMap<String, String>,
    sc: &Value,
    tmp: &Path,
) -> Vec<String> {
    let mut problems = Vec::new();
    let repo = tmp.join("repo");
    copy_dir(fixture_repo, &repo);
    let given = &sc["given"];
    if given["flatten"] == json!(true) {
        flatten(&repo);
    }
    for (path, content) in given["files"].as_object().into_iter().flatten() {
        let p = repo.join(path);
        if content.is_null() {
            let _ = fs::remove_dir_all(&p);
            let _ = fs::remove_file(&p);
        } else {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, line(content)).unwrap();
        }
    }
    let e = &sc["expect"];
    if let Some(g) = sc.get("git") {
        git(&repo, &["init", "-q", "-b", "main"], true);
        git(&repo, &["add", "-A"], true);
        git(
            &repo,
            &["commit", "-q", "--no-gpg-sign", "-m", "base"],
            true,
        );
        for (branch, steps) in g["branches"].as_object().unwrap() {
            git(&repo, &["checkout", "-q", "-b", branch, "main"], true);
            run_steps(&repo, steps, &mut problems);
            git(&repo, &["add", "-A"], true);
            git(
                &repo,
                &[
                    "commit",
                    "-q",
                    "--no-gpg-sign",
                    "--allow-empty",
                    "-m",
                    branch,
                ],
                true,
            );
        }
        let (into, from) = (
            g["merge"][0].as_str().unwrap(),
            g["merge"][1].as_str().unwrap(),
        );
        let outlines = |r: &Path| -> BTreeMap<String, Value> {
            e["outline"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(cid, _)| (cid.clone(), outline(r, cid)))
                .collect()
        };
        // Stock git MAY conflict more than the per-path rule, but a clean result MUST equal it.
        git(&repo, &["checkout", "-q", "-b", "stock", into], true);
        let stock_clean = git(
            &repo,
            &["merge", "-q", "--no-edit", "--no-gpg-sign", from],
            false,
        );
        let stock_outlines = stock_clean.then(|| outlines(&repo));
        if !stock_clean {
            git(&repo, &["merge", "--abort"], false);
        }
        // The per-path merge [R10] defines: git with rename detection off.
        git(&repo, &["checkout", "-q", into], true);
        let clean = git(
            &repo,
            &[
                "-c",
                "merge.renames=false",
                "-c",
                "diff.renames=false",
                "merge",
                "-s",
                "recursive",
                "-X",
                "no-renames",
                "-q",
                "--no-edit",
                "--no-gpg-sign",
                from,
            ],
            false,
        );
        match e["merge"].as_str() {
            Some("clean") if !clean => {
                problems.push("the per-path merge conflicted, expected a clean merge".into())
            }
            Some("conflict") if clean => {
                problems.push("the per-path merge was clean, expected a conflict".into())
            }
            _ => {}
        }
        if e["stockMerge"] == json!("conflict") && stock_clean {
            problems.push("stock git merged cleanly, expected a visible conflict".into());
        }
        if let (true, true, Some(so)) = (stock_clean, clean, &stock_outlines) {
            if *so != outlines(&repo) {
                problems.push(format!("stock git merged cleanly to {so:?}, which differs from the per-path result {:?}", outlines(&repo)));
            }
        }
        if !clean {
            return problems;
        }
    }
    let before = snapshot(&repo);
    run_steps(&repo, &sc["steps"], &mut problems);
    let after = snapshot(&repo);

    for (cid, want) in e["outline"].as_object().into_iter().flatten() {
        let got = outline(&repo, cid);
        if got != *want {
            problems.push(format!("outline of {cid} is {got}, expected {want}"));
        }
    }
    if let Some(writes) = e["writes"].as_object() {
        let paths: BTreeSet<&String> = before
            .keys()
            .chain(after.keys())
            .filter(|p| before.get(*p) != after.get(*p))
            .collect();
        let want: BTreeSet<&String> = writes.keys().collect();
        if paths != want {
            problems.push(format!("wrote {paths:?}, expected exactly {want:?}"));
        }
        for (p, content) in writes {
            let got = after.get(p);
            let exp = (!content.is_null()).then(|| line(content));
            if got != exp.as_ref() {
                problems.push(format!("{p} is {got:?}, expected {exp:?}"));
            }
        }
    }
    if e.get("diagnostics").is_some()
        || e.get("fatal").is_some()
        || e.get("noArrangementWarnings").is_some()
    {
        let v = srs(&repo, &["repo", "validate"], None).unwrap_or(Value::Null);
        let diags: Vec<Value> = v["payload"]["diagnostics"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(v["diagnostics"].as_array().into_iter().flatten())
            .cloned()
            .collect();
        let msg = |d: &Value| {
            d.as_str()
                .map(String::from)
                .unwrap_or_else(|| d["message"].as_str().unwrap_or("").to_string())
        };
        let codes: Vec<String> = diags.iter().map(code_of).collect();
        for want in e["diagnostics"].as_array().into_iter().flatten() {
            let found = diags.iter().any(|d| {
                code_of(d) == want["code"].as_str().unwrap_or("")
                    && d["severity"].as_str().unwrap_or("error")
                        == want["severity"].as_str().unwrap_or("")
            });
            if !found {
                problems.push(format!(
                    "repo validate reports no {} {}: {codes:?}",
                    want["severity"], want["code"]
                ));
            }
        }
        if let Some(fatal) = e["fatal"].as_str() {
            let needle = format!("catalog load failed: 1 fatal diagnostic(s); first: {fatal}");
            if v["ok"] == json!(true) || !diags.iter().any(|d| msg(d).contains(&needle)) {
                problems.push(format!(
                    "expected {fatal} to make the catalog unloadable; ok={}, {codes:?}",
                    v["ok"]
                ));
            }
        } else if e.get("diagnostics").is_some()
            && diags
                .iter()
                .any(|d| d.is_object() && msg(d).contains("catalog load failed"))
        {
            problems
                .push("the catalog failed to load, expected only the listed diagnostics".into());
        }
        if e["noArrangementWarnings"] == json!(true)
            && codes.iter().any(|c| c.starts_with("arrangement-"))
        {
            problems.push(format!("arrangement-* diagnostics remain: {codes:?}"));
        }
    }
    if e["fixtureBytes"] == json!(true) {
        for p in fixture_files
            .keys()
            .chain(after.keys())
            .collect::<BTreeSet<_>>()
        {
            if fixture_files.get(p) != after.get(p) {
                problems.push(format!("{p} differs from the committed fixture"));
            }
        }
    }
    problems
}

#[test]
fn rfc_051_storage_fixture_scenarios() {
    let Some(dir) = fixture("arrangement") else {
        return;
    };
    let doc = read_json(&dir.join("storage-scenarios.json"));
    let fixture_repo = dir.join("fixture-repo");
    let fixture_files = snapshot(&fixture_repo);
    let scenarios = doc["scenarios"].as_array().expect("scenarios");
    assert!(
        !scenarios.is_empty(),
        "storage-scenarios.json has zero scenarios"
    );
    let (mut failures, mut failed_names) = (Vec::new(), Vec::new());
    for raw in scenarios {
        let sc = sub(&doc["ids"], raw);
        let name = sc["name"].as_str().unwrap().to_string();
        let tmp = tempfile::tempdir().unwrap();
        let problems = storage_scenario(&fixture_repo, &fixture_files, &sc, tmp.path());
        let expected = EXPECTED_FAILURES.iter().any(|(n, _)| *n == name);
        if !problems.is_empty() {
            failed_names.push(name.clone());
            if !expected {
                failures.push(format!("'{name}': {}", problems.join("; ")));
            }
        }
    }
    report(
        "RFC-051 storage",
        scenarios.len(),
        failures,
        EXPECTED_FAILURES,
        &failed_names,
    );
}

// ---------------------------------------------------------------- RFC-055 lineage resolution

/// Run every lineage-resolution case in each fixture repository (as `tests/lineage-resolution/run.mjs`
/// does); returns `(name, problems)`. Case 6 (identity conflict) is owed by the spec and skipped.
fn lineage_results(dir: &Path, doc: &Value) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let composition = doc["composition"].as_str().expect("composition id");
    for fixture_name in strs(&doc["repos"]) {
        let repo = dir.join(fixture_name);
        let validated = srs(&repo, &["repo", "validate"], None).unwrap_or(Value::Null);
        let errors: Vec<&Value> = validated["payload"]["diagnostics"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["severity"] == json!("error"))
            .collect();
        let at = |path: &str| -> Vec<&&Value> {
            errors
                .iter()
                .filter(|d| d["path"].as_str() == Some(path))
                .collect()
        };
        let rendered = srs(
            &repo,
            &[
                "render",
                "composition",
                "--view",
                composition,
                "--view-format",
                "markdown",
            ],
            None,
        )
        .unwrap_or(Value::Null);
        for c in doc["cases"].as_array().expect("cases") {
            let mut problems = Vec::new();
            match c["kind"].as_str().unwrap_or("") {
                "render" => match rendered["payload"]["rendered"].as_str() {
                    Some(text) if rendered["ok"] == json!(true) => {
                        for s in strs(&c["expectRenderedContains"]) {
                            if !text.contains(s) {
                                problems.push(format!("rendered output lacks {s:?}"));
                            }
                        }
                        for s in strs(&c["expectRenderedNotContains"]) {
                            if text.contains(s) {
                                problems.push(format!("rendered output has {s:?}"));
                            }
                        }
                    }
                    _ => problems.push(format!("render failed: {}", rendered["diagnostics"])),
                },
                "record-validates" => {
                    let got = at(c["recordPath"].as_str().unwrap_or(""));
                    let want_error = c["expectError"] == json!(true);
                    if want_error && got.is_empty() {
                        problems.push(format!("{}: no error, want one", c["recordPath"]));
                    }
                    if !want_error && !got.is_empty() {
                        problems.push(format!(
                            "{}: {}",
                            c["recordPath"],
                            got.iter()
                                .filter_map(|d| d["message"].as_str())
                                .collect::<Vec<_>>()
                                .join("; ")
                        ));
                    }
                }
                "package-validates" => {
                    let needle = c["expectMessageContains"].as_str().unwrap_or("");
                    let any = at(c["diagnosticPath"].as_str().unwrap_or(""))
                        .iter()
                        .any(|d| d["message"].as_str().is_some_and(|m| m.contains(needle)));
                    if !any {
                        problems.push(format!(
                            "{}: no error containing {needle:?}",
                            c["diagnosticPath"]
                        ));
                    }
                }
                other => problems.push(format!("unknown case kind {other:?}")),
            }
            out.push((
                format!("{fixture_name} {}", c["id"].as_str().unwrap_or("?")),
                problems,
            ));
        }
        let want: BTreeSet<&str> = strs(&doc["exactErrors"]["paths"]).into_iter().collect();
        let got: BTreeSet<&str> = errors.iter().filter_map(|d| d["path"].as_str()).collect();
        out.push((
            format!("{fixture_name} exactErrors"),
            if got == want {
                vec![]
            } else {
                vec![format!("errors at {got:?}; want {want:?}")]
            },
        ));
    }
    out
}

#[test]
fn lineage_resolution_fixture_scenarios() {
    let Some(dir) = fixture("lineage-resolution") else {
        return;
    };
    let doc = read_json(&dir.join("scenarios.json"));
    let results = lineage_results(&dir, &doc);
    assert!(
        results.len() >= 2 * doc["cases"].as_array().map_or(0, Vec::len),
        "lineage-resolution ran fewer cases than the fixture lists"
    );
    let failed: Vec<String> = results
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .map(|(i, _)| i.clone())
        .collect();
    let failures = results
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .map(|(i, p)| format!("'{i}': {}", p.join("; ")))
        .collect();
    report("lineage-resolution", results.len(), failures, &[], &failed);

    // Bite pass (as the spec runner does): altered expectations must fail, so this cannot pass vacuously.
    let mut altered = doc.clone();
    altered["cases"][0]["expectRenderedContains"] = json!(["**v1**: row for renderViewId"]);
    altered["exactErrors"]["paths"] = json!([]);
    let bitten = lineage_results(&dir, &altered)
        .iter()
        .filter(|(_, p)| !p.is_empty())
        .count();
    assert!(
        bitten >= 2,
        "bite: only {bitten} altered expectations failed the run"
    );
}
