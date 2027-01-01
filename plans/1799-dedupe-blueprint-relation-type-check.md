# Plan: De-duplicate blueprint relation-type resolution check

## Summary

PR #1785 (#1784) added "a structure's `relationType` must resolve in the installed
package" checking to two call sites — `blueprint_service::validate_blueprint_by_id`
and the repo-wide blueprint check in `validation.rs` — by pasting the same ~10-line
`load_package` + `resolves` closure + diagnostic-push block into both. This plan
extracts that block into one `pub(crate)` helper in `blueprint_service.rs`, the
module that already documents itself as "the sole entry point for all blueprint
logic," so the rule has one editable definition. Pure internal refactor, no
behaviour change.

## Agent Assignments

| Role | Agent |
|---|---|
| Lead Integrator | self (no parallel workers needed — single-file-pair, mechanical) |
| Verification | self |

## Architecture Decisions

No new architectural decisions — this plan implements the existing documented
contract in `blueprint_service.rs` ("this module is the sole entry point for all
blueprint logic... do not promote internal helpers to `pub`") and ADR-048's
one-way-per-goal rule. Door 1 (mechanical DRY fix), no ADR needed.

---

## Contracts

### CLI output contract (ADR-011)

No new/changed commands, no payload struct changes. `ValidateBlueprintResult`'s
shape and values are unchanged — same diagnostics, same severity, same conditions,
just computed by a shared function instead of two copies.

### Entity schema sync

No schema files touched.

---

## Scope

- Add `pub(crate) fn blueprint_unresolved_relation_type_diagnostics(store, bp) -> Vec<BlueprintDiagnostic>` to `crates/srs-repository/src/blueprint_service.rs`.
- Call it from `validate_blueprint_by_id` (same file) and from the repo-wide blueprint check in `crates/srs-repository/src/validation.rs`.
- Remove the now-unused `blueprint_unresolved_relation_types` import from `validation.rs`.

**Out of scope:** any change to the resolution rule itself, to diagnostic wording, or to any other validation check.

---

## Phases

### Phase 1: Extract shared helper

**Goal:** One function defines the relation-type-resolves check; both call sites use it; behaviour is byte-for-byte identical.

**Agent:** self

#### Tasks

- [x] Add `blueprint_unresolved_relation_type_diagnostics` to `blueprint_service.rs`
- [x] Update `validate_blueprint_by_id` to call it
- [x] Update `validation.rs`'s blueprint check to call it via `crate::blueprint_service::...`
- [x] Drop the unused import in `validation.rs`

#### Acceptance Criteria

- [x] No duplicated `load_package`/`resolves` closure remains in the crate
- [x] Existing tests for this rule (`validation::tests::test_validate_blueprint_unknown_relation_type_reports_diagnostic`, `blueprint_service::tests::validate_blueprint_unknown_relation_type`, `validate_blueprint_known_relation_type_reports_nothing_new`) pass unchanged
- [x] No unused-import warnings

#### Testing

```bash
cargo test -p srs-repository --lib relation_type
cargo test -p srs-repository --lib blueprint_service::tests
```

Specific tests: the two named above already cover the unknown/known relation-type
cases for both entry points; no new test is needed since behaviour doesn't change.

#### Milestone gate

1. All acceptance criteria above checked.
2. Named tests pass.
3. `cargo test -p srs-repository && cargo clippy -p srs-repository --all-targets -- -D warnings`
4. Plan updated, checkboxes ticked.
5. Commit.

---

## Final Acceptance

- [x] `cargo test` passes with no failures
- [x] `cargo clippy -- -D warnings` passes
- [x] CLI output format unchanged (no payload/CLI surface touched)
- [x] `cargo test --test payload_contracts` — N/A, no payload structs changed
- [x] `bash scripts/check-schema-sync.sh` — N/A, no schemas changed
- [x] Purely internal refactor — no doc updates or dogfooding required (Stage 7.5/7.6 skipped, reason stated in PR)

## Coordination Rules

N/A — single-actor, single-phase plan.

## Assumptions

- The behaviour added by #1784 (relation types must resolve in the installed
  package) is correct as-is; this plan only removes its duplication, it does not
  re-evaluate the rule itself.
