# ADR-058: Crash-safe single-file writes

- **Status:** accepted
- **Date:** 2026-12-08
- **Supersedes:** the accepted-risk lines of ADR-007 and ADR-021, for single files only
- **Superseded by:** —

## Context

`DiskVfs::write` was `std::fs::write`, which truncates the target and then writes it. A process that
dies in between leaves a truncated file. For a store file, such as the root container after the
`rfc052-root-container` migration, the engine then refuses the repository and recovery needs a hand
delete (srs-rust#1443, problem SP-06). ADR-007 and ADR-021 accepted that risk as out of scope. The
derived-catalog cache (ADR-056) already writes a temp file and renames it; the store path did not.

The ruling is srs-programme decision 298d26bd, ratified by the owner in session 2026-12-07 16:58 UTC:
an srs-rust ADR makes every single-file store write crash-safe (temp file in the same directory,
fsync, rename over the target), superseding the accepted-risk lines of ADR-007 and ADR-021 for single
files; multi-file atomicity stays with ADR-024 until a journal is asked for. Door 1: the
implementation executes a recorded ruling.

## Decision

`DiskVfs::write` writes the bytes to a temp file in the target's directory, calls `sync_all`, then
renames it over the target. The temp name is `.<name>.tmp-<pid>-<n>`; it does not end in `.json`, so a
leftover from a crash is never read as an instance. The mode of an existing target is kept, and a read-only target is still refused (`PermissionDenied`), as with a plain write. On any
error the temp file is removed and the existing `Io` error is returned. On Unix the directory is
synced on a best-effort basis. It is one place, so every adapter over `DiskVfs` gets it; `MemVfs`
is unchanged.

ADR-007's line "a process crash during the index write itself can still corrupt `manifest.json`" and
ADR-021's "`commit_batch()` ... does not protect against OS-level partial writes" no longer hold for a
single file. Multi-file operations keep ADR-024's best-effort rollback; no journal is introduced.

## Consequences

**Positive:** A crash mid-write leaves the old file or the new one, never a truncated one, so a
migration re-run needs no hand delete.

**Negative / trade-offs:** One extra file create, fsync and rename per write. A write through a
symlinked target replaces the link, not what it points to. A crash can leave a stray hidden temp file.

**Neutral:** No CLI, payload, WASM or schema change. Untouched files in a tree session still
round-trip byte-identically (ADR-038).

## Implementation charter (ADR-048)

- [x] **Spec-first** — srs-programme decision 298d26bd (owner-ratified); no normative spec change.
- [x] **Layer test** — `srs-repository`, the `Vfs` seam (`DiskVfs`).
- [x] **One way per goal** — one write path; the ADR-056 cache keeps its own pid-named temp write.
- [x] **Parity and mirror obligations** — none.
- [x] **Decision mode** — clear (Door 1).
