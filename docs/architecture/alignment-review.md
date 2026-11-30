# Alignment review: what to look for

This is the lens for the periodic architecture review. `capability-layering.md` says where logic
lives. This page says what a change must not introduce. It is drawn from the system-wide inventory of
2026-11-29 (ledger: the-greenman/srs#1060). That inventory found every capability in 8 to 11 forms,
and eight engine behaviours with no rule in the spec. Each had arrived as a reasonable local change.

The spec owns the principles. They are in the decision compass (`srs` repository,
`docs/charter/decision-compass.md`): twelve cells, each with a preference. This page turns them into
things a reviewer can see in a diff.

## How to use it

For each change under review, ask the twelve questions below. A "yes" is a finding. Report a finding
with its number, the cell it belongs to, the file and line, and one of three dispositions:

- **Error:** the change breaks a stated rule. File it as a bug.
- **Register:** the change adds a form or a behaviour that should be listed. Name the register.
- **Ruling:** the change may be a deliberate exception. Say which decision would have to state it.

Do not fix a finding in the review. Do not report style.

## The twelve questions

| # | Look for | Cell | Seen in this codebase |
|---|---|---|---|
| 1 | **Hidden behaviour.** Something switched on by an input that does not name it. A fallback with no diagnostic. A default that changes the shape of an output. | Assertion: statement over side-effect | A heading field turned on a recursion through `contains`. A missing View rendered the baseline silently. |
| 2 | **An undeclared write.** An operation that changes more than it names and does not say so in its result. A cascade. A rewrite on save. | Assertion | Deleting a record removed it from every container and did not report it. Saving reordered values and dropped retired keys. |
| 3 | **A second form.** A new struct, field, flag or enum for a capability that already has one: a filter, a reference, a name, a version, an author, an order, "what is inside", a travelling copy. | Conformance: one way over many | Five record filters. Eight spellings of "which generation". Four of a human-readable name. |
| 4 | **Behaviour with no contract.** Engine behaviour that cites no spec rule. A capability one adapter has and another lacks, with no stated reason. | Conformance; layer rule 6 | `excludeInstanceId`. The container half of navigation. About 190 operations in the CLI, 141 in WASM, 45 in MCP. |
| 5 | **A label doing the work of an identifier.** Logic keyed on a name, a title, a message prefix or a literal key string. A diagnostic with no code. | Identity: identifier over label | Engine logic on the literal words `contains`, `precedes`, `derived-from`. A severity test on a message prefix. About 80 diagnostics with no code. |
| 6 | **Location or order as meaning.** First match. Array position. A directory or a file name deciding what a thing is. | Repository: catalog over circumstance. Containment: declaration over location | Fields resolved by first match. The default presentation is the first one marked default. Nesting found from where an anchor sits. |
| 7 | **A reference with no declared strength,** or with two at once. | Reference: declared strength over convenient reach | A locator that also carries an id and a version. A Type named in a query by id and by name together. |
| 8 | **An overwrite of something that carries meaning.** An edit in place where a version or a successor is the rule. An old name still accepted. | Versioning; Succession; Description | Eight serde aliases for old names. A definition rewritten at the same version. |
| 9 | **A property on the wrong object.** A fact about two things stored on one of them. | Placement | A container id inside a Composition. A child list on the parent. An order number on the item. |
| 10 | **An undeclared reversal.** A nested level that behaves differently from the level that holds it, with no decision that says so. | The reversal rule | A container head refused unknown keys, though instance content is carried. |
| 11 | **Captivity.** A capability that works only in place: one tool, one machine, one build. An export that drops what it could carry. | Portability: preserve over recognize | No import for slices. The OKF export drops lifecycle state, tags and `meta`. MCP cannot migrate or export. |
| 12 | **A tree assumed.** Code that takes one parent, one place or one path for a thing the model lets have several. | A graph, not a tree | A parent lookup held in a map keyed by child. |

## Drift, which a diff does not show

Once per review, outside the changes under review:

- **Pins.** Do the corpora this build is tested against sit on the same engine release?
- **Rules in prose only.** Was a rule added to a document with no check or test beside it?
- **Exceptions.** Does every allowlist entry or compatibility alias that was added say when it ends?
- **Scripts.** Is every new checker registered and run in CI?

## What a good finding looks like

> **3, Conformance, register (forms).** `crates/srs-repository/src/foo_service.rs:120` adds
> `FooListFilter { type_name, tag }`. Records are already filtered by `DiscoveryQuery`. This is a
> sixth record filter.

## Sources

- The decision compass and its decisions, in the `srs` repository.
- The inventories, the reversal check and the work plan: srs-programme, attached to finding a0051778.
- The ledger: the-greenman/srs#1060. Track A adds a forms register and an operations register. When
  they exist, questions 3 and 4 are checked against them.
