# LM-003 — Progress

**Status** Complete

## Plan

1. Inspect LM-002 results and workspace state (done 2026-12-28: HEAD `882105c`, clean tree, baseline 55/55 tests pass; LM-002 complete with CI green). **Done.**
2. Add hashing dependency: `sha2` (MIT OR Apache-2.0) to `[workspace.dependencies]` + core, for SHA-256 artifact hashes (DESIGN.md 11.1/11.2 require recorded file hashes). Recorded in ADR 0004. Storage lives in `crates/core/src/storage.rs` — DESIGN.md 3.4 permits deferring the `project-store` crate split ("avoid splitting crates solely to match this example"); storage depends on LM-002 contract types in core. **Done.**
3. Extend LM-002 records additively (compatible within v1 per `docs/contract-compatibility.md` §4):
   - `ArtifactRecord`: optional `sha256` field (validated when present, LM-002 hex format). **Done.**
   - `Revision`: optional `backend_version` and `artifacts: Vec<ArtifactRecord>` (DESIGN.md 11.2); `validate()` checks artifact ownership/uniqueness. **Done.**
   - New fixture `fixtures/contracts/v1/revision_with_artifacts.json` + round-trip test. **Done.**
4. Implement `crates/core/src/storage.rs`:
   - `ProjectStore::init` — create DESIGN.md 11.1 layout (`project.json`, `references/`, `revisions/`, `runs/`, `exports/`, `evidence/`), refuse to clobber an existing manifest; `open` — reopen through migration dispatch; `validate` — full project check incl. artifact hashes. **Done.**
   - Atomic manifest/revision writes: same-directory temp file + flush + fsync + rename; leftovers from failed writes are cleaned up; directory fsync on Unix. **Done.**
   - Locking strategy (documented in `docs/project-storage.md` §4): exclusive `project.lock` via create-new (`O_CREAT|O_EXCL`), holder writes pid/timestamp for diagnostics, release by unlink on guard drop; conflicting writers get a structured `LockHeld` error; stale locks after crashes are NOT auto-broken (LM-015 scope). **Done.**
   - Migration dispatch: version found > `CONTRACT_VERSION` → clear structured `FutureVersion` rejection; found < `CONTRACT_VERSION` → migration dispatch point (empty until v2 exists) → `MigrationUnavailable`; missing/out-of-range version → `CorruptManifest`. **Done.**
   - Path security (DESIGN.md 13.1): project-relative paths only (traversal/absolute/drive-letter/backslash rejected); symlink/junction escape checks via per-component canonicalization + containment; file-name safety for revision ids; artifact hashes computed from file contents (SHA-256, lowercase hex, consistent with LM-002 `validate_sha256`). **Done.**
   - Structured `StorageError` (9 variants) with `category()` mapping to DESIGN.md 11.4 categories. **Done.**
5. Integration tests `crates/core/tests/storage.rs` in unique temporary directories (13 tests, A001–A003). **Done.**
6. Write `docs/project-storage.md` (layout, wire format, atomic write, locking strategy + limitations, migration policy, path/security rules, validation semantics). **Done.**
7. Run fmt/clippy/build/test; save evidence under `assignments/LM-003/evidence/`; update this file; commit and push to `main`. **Done** — see Verification.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| R001 | Requirements | Versioned project manifest, relative artifact paths, hashes and project initialization | Unit + integration tests | `init` creates versioned manifest + layout; artifact paths project-relative; SHA-256 hashes computed; reopening validates | `ProjectStore::init` creates `project.json` (CONTRACT_VERSION, canonical form) + 5 layout dirs, refuses clobber (`AlreadyInitialized`); `open` re-validates; `hash_artifact`/`hash_file` compute SHA-256 (known vectors tested); `revisions/*.json` records carry relative paths + optional `sha256`; `validate()` re-checks layout, records and hashes | `03-test.log` (storage.rs unit tests: sha256 vectors; `create_reopen_and_validate_round_trip`, `init_refuses_invalid_project_names`, `hash_file_matches_sha256_hex_of_contents`) | VERIFIED |
| R002 | Requirements | Atomic manifest writes where supported; documented locking strategy for concurrent writers | Integration tests + doc | Temp+rename atomic write; exclusive lock rejects conflicting writers with structured error; strategy documented in docs/project-storage.md | `atomic_write`: sibling tmp + flush + sync_all + rename (+ Unix dir fsync), tmp cleanup on failure; lock = create-new `project.lock` with pid/timestamp holder info, guard-drop release, `LockHeld{holder}` on conflict, stale locks not auto-broken (LM-015); strategy documented in `docs/project-storage.md` §3–4 | `03-test.log` (`conflicting_writers_are_rejected_by_the_lock`, `failed_write_leaves_the_project_intact`) | VERIFIED |
| R003 | Requirements | Migration dispatch and clear rejection of unknown future versions | Unit + integration tests | found > supported → structured FutureVersion rejection; found < supported → migration dispatch (unavailable until migrations registered) | `migrate_version` dispatch: equal → ok; greater → `FutureVersion{found,supported}`; less → `MigrationUnavailable` (no migrations registered; v1 is first); missing/out-of-range version → `CorruptManifest`; dispatch runs before full parse so version problems are structured | `03-test.log` (storage unit `migration_dispatch_classifies_versions`; `future_and_older_versions_are_rejected_clearly`, `corrupt_manifests_are_rejected_with_structured_errors`) | VERIFIED |
| R004 | Requirements | Validate paths against traversal and symlinks/junctions where supported; secrets and machine paths outside portable content | Integration tests + inspection | Traversal/absolute paths rejected; symlink/junction escapes rejected via canonicalization; only relative portable paths accepted; documented | Lexical rules (relative, no drive letter, no backslash, no `..`, normalized) → `PathEscape`; per-component canonicalization + root containment rejects symlink escapes, inner symlinks resolve; revision ids checked for file-name safety; persisted content is only relative paths + hashes; rules documented in `docs/project-storage.md` §6 | `03-test.log` (`lexical_path_escapes_are_rejected`, `symlink_escapes_are_rejected_but_inner_symlinks_work`, `unsafe_revision_ids_are_refused_as_file_names`) | VERIFIED |
| R005 | Scope boundaries | Full crash reconciliation and external edit handling are LM-015 — not implemented here | Inspection | No crash reconciliation / external-edit import logic; stale-lock and hash-mismatch handling deferred and documented | No reconciliation code: hash mismatch → structured `HashMismatch` error only; stale locks rejected, never auto-broken; both deferrals documented in `docs/project-storage.md` §4, §7, §8 | grep of `crates/core/src/storage.rs`, docs | VERIFIED |
| A001 | Acceptance criteria | Create, reopen and validate a project using temporary test directories | Integration tests | init → open → validate succeed in temp dirs; layout and manifest verified | `create_reopen_and_validate_round_trip`: init creates layout + canonical manifest, reopen equals original, `validate()` passes, re-init refused; runs in unique temp dir with cleanup | `03-test.log` (13 storage tests, 0 failures) | VERIFIED |
| A002 | Acceptance criteria | Tests exercise corrupt manifests, path escape attempts, conflicting writers and failed writes | Integration tests | Each case produces the matching structured error and leaves the project intact | Corrupt (non-JSON, missing version, out-of-range version) → `CorruptManifest`; future/older versions → `FutureVersion`/`MigrationUnavailable`; lexical + symlink escapes + unsafe file names → `PathEscape`; held/stale lock → `LockHeld`; read-only dir write → `Io` with original revision intact, no temp leftovers, project still opens | `03-test.log` (7 dedicated A002 tests) | VERIFIED |
| A003 | Acceptance criteria | Revision records retain parent IDs and hashes across reopen | Integration tests | After reopen, revisions() returns records with parent IDs and artifact sha256 hashes intact | `revisions_retain_parent_ids_and_hashes_across_reopen`: rev-2 keeps parent rev-1, rev-1 keeps backend version + artifact sha256 after reopen; `validate()` passes, tampering → `HashMismatch`, deletion → `NotFound`; file-name/id mismatch → `CorruptManifest` | `03-test.log` | VERIFIED |
| D001 | Verification | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` pass | CLI | exit 0 each | fmt exit 0; clippy exit 0 (no warnings); test exit 0 — 76 tests pass (50 core unit + 5 CLI + 8 fixture integration + 13 storage integration); build exit 0 | `02-build.log`, `03-test.log`, `04-fmt.log`, `05-clippy.log` | VERIFIED |
| D002 | Deliverable | Evidence saved under `assignments/LM-003/evidence/` | Inspection | Logs, environment, hashes | 00-verify-pack.log, 01-environment.txt, 02-build.log, 03-test.log, 04-fmt.log, 05-clippy.log, 06-artifact-hashes.txt (all exit 0); evidence dir is git-ignored except `.gitkeep`, reproduction commands recorded below | this directory | VERIFIED |
| D003 | Deliverable | `assignment-progress.md` updated; work committed and pushed | Inspection | Updated file; commits on `main` pushed to `origin/main` (authorized) | This file updated; commit `9e2f46a` created on `main` and pushed to `origin/main` (authorized); CI run `52344999972` passed on GitHub Actions (Ubuntu) | git log, `gh run view` | VERIFIED |

## Work completed

- Added `sha2` (0.10.9) to `[workspace.dependencies]` and `libremodeler-core` (third external dep; ADR 0004).
- Extended LM-002 records additively (v1-compatible): `ArtifactRecord.sha256` (optional, hex-validated); `Revision.backend_version` + `Revision.artifacts` with ownership/uniqueness validation; new constructor `try_new_with_hash` / `try_new_with_artifacts`; new fixture `revision_with_artifacts.json` (14 fixtures total) round-tripped in `crates/core/tests/fixtures.rs`.
- Implemented `crates/core/src/storage.rs`: `ProjectStore` (init/open/lock/save_revision/revisions/hash_artifact/validate), `StorageError` (9 structured variants + category mapping), `ProjectLock` guard, atomic write (tmp+fsync+rename), migration dispatch, path-security helpers; 5 unit tests.
- Added `crates/core/tests/storage.rs` — 13 integration tests covering A001–A003 in unique temp directories.
- Wrote `docs/project-storage.md` and `docs/adr/0004-sha2-hashing-dependency.md`; wired `storage` module + re-exports in `lib.rs`.
- Captured evidence under `assignments/LM-003/evidence/`.

## Verification

All commands run from the repo root on 2026-12-28 (Ubuntu 26.04.1, Rust/Cargo 1.93.1 distro toolchain; see `01-environment.txt`):

| Command | Result |
|---|---|
| `python3 tools/verify_assignment_pack.py` | exit 0 — "Pack valid: 34 assignments, ordered dependencies and design checksum" |
| `timeout 180s cargo build --workspace` | exit 0 |
| `timeout --kill-after=5s 120s cargo test --workspace` | exit 0 — 76 tests pass: 50 core unit, 5 CLI, 8 fixture integration, 13 storage integration; 0 failures |
| `cargo fmt --all -- --check` | exit 0 |
| `timeout --kill-after=5s 300s cargo clippy --workspace --all-targets -- -D warnings` | exit 0, no warnings |

Reproduction: the evidence logs contain the exact commands. Fixture and lockfile hashes are in `06-artifact-hashes.txt`. Evidence is excluded from Git by `.gitignore` (`assignments/*/evidence/*`); the files above are the record.

CI evidence (GitHub Actions, after push): run `52344999972` on `main` (commit `9e2f46a`) — "Rust checks (Ubuntu)" job succeeded in 24s. CI emits the same non-blocking `actions/checkout@v4` Node.js 20 deprecation annotation as prior runs; tracked as infrastructure follow-up, not an LM-003 defect.

Notes recorded during verification:

- The read-only-write test skips itself if permission bits are not enforced for the current user (e.g. root); it runs and passes as a normal user.
- Symlink-escape tests are `#[cfg(unix)]`; Windows junction behavior is implemented via canonicalization but not exercised by this environment's tests (documented limitation in `docs/project-storage.md` §8).
- LM-002 record extensions are additive within v1 per `docs/contract-compatibility.md` §4: old wire forms without `backend_version`/`artifacts`/`sha256` still deserialize (tested in `optional_record_fields_omit_on_the_wire_when_unset`).

## Decisions and limitations

- Dependencies: `sha2` (MIT OR Apache-2.0) is the third external dependency, required by the recorded-hash requirement; recorded in `docs/adr/0004-sha2-hashing-dependency.md`.
- Storage lives in `crates/core/src/storage.rs`; the `project-store` crate split from DESIGN.md 3.4's example layout is deferred (that section permits the split to change; storage depends on core contract types).
- Locking is advisory, single-file, no fencing; stale-lock recovery is LM-015 scope. `save_revision` does not acquire the lock — callers must follow lock discipline (documented).
- TOCTOU window between symlink resolution and file access remains; full reconciliation (incl. external-edit prompts) is LM-015 scope.
- Windows behavior is not claimed (per ADR 0002); path rules are portable and junction handling is implemented via canonicalization but untested here.
- `ProjectManifest` remains minimal (id + name); richer manifests are a future assignment's scope.
- No live backend/provider checks were run: none are configured in this environment. LM-003 has no backend dependencies, so this does not block completion.

## Handoff

LM-003 is complete with evidence. Next eligible assignment: **LM-004** (operation registry and schemas, per the assignment manifest) — do not start without user instruction.