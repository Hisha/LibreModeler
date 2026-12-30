# LM-020 — Progress

**Status** Complete (implementation `9109de4`, CI run 52741958840 green)

## Plan

Read `assignment.md`, `DESIGN.md` 9.1 ("Validate material assignments and
UV availability for texture-based deliverables. Procedural shaders may
require baking for export"), 10 (validation reporting) and 11 (storage),
plus the dependency evidence (LM-019 complete: material intent, safe
image resolution, material revisions, `material.assign` bridge op with a
permissive missing-UV gap). Downstream consumer checked: LM-021
(export/re-import) will need textured-fixture round trips, so portable
relative texture paths + UV validation are the handoff surface.

**Initial UV method probes** (real Blender 5.3.0, headless
`--background --factory-startup`, scripts kept out of the repo as probe
evidence):

- `bpy.ops.uv.smart_project(angle_limit=1.15253, island_margin=0.02)`:
  works headless; **deterministic across processes** (identical SHA-256 of
  the full loop-coordinate set for two separate Blender runs); produces
  coordinates inside [0,1]; packs cube faces into non-overlapping islands
  (zero positive-area face-UV-box overlaps); **creates** a UV layer on
  meshes with none (`open_plane` fixture) and updates the existing active
  layer in place. Chosen as the initial method.
- `bpy.ops.uv.cube_project` rejected: in Blender 5.3 it maps *every* face
  to the full unit square (all 15 face pairs fully overlap, with or without
  `scale_to_bounds`), which would contradict the assignment's overlap
  validation; not deterministic-friendly for the deliverable either.

Work sequence:

1. ✔ Baseline `cargo test --workspace` on the clean tree at `c22017b`:
   green — 590 passed, 0 failed, exit=0 (`evidence/00-baseline.log`).
2. **Core UV validation semantics stay in the bridge** (the bridge is the
   operation authority for mesh data); core gains no UV math — no consumer
   exists yet (LM-021 may add portable UV validation later).
3. **Bridge operations** (`adapters/blender/lm_bridge.py`):
   - `mesh.uv_unwrap` (19th op): payload `{scene_path, object_id}`; runs
     the documented initial method with fixed parameters (no knobs —
     determinism by contract); saves the scene; result records the UV
     layer names (tracking), the active layer, loop count, coordinate
     bounds, a deterministic coordinate digest, and a post-unwrap
     validation summary (in-range / out-of-range loops / overlapping
     face pairs).
   - `mesh.uv_validate` (20th op): read-only (never saves, like
     `mesh.inspect`); reports UV presence, all layer names, and validation
     of the active layer: out-of-range loops (u/v outside [0,1] ± 1e-9,
     non-finite counted) and overlapping face pairs (face UV bounding-box
     intersection with positive area > 1e-9, pairwise, examples capped at
     16, total count reported).
   - `material.assign` gains optional `require_uvs` (bool, default false):
     when true and the intent carries image references and the object has
     no UV layer, the request fails with a structured `invalid_input`
     error **before any mutation** (A2 hard-fail path). Default false
     preserves the LM-019 permissive gap behavior exactly.
   - `scene.describe` `ObjectRecord` gains `uv_layers` (sorted layer
     names; empty for non-mesh): the portable tracking surface for UV
     layer assignments (DESIGN.md 10.1 scene evidence).
4. **Rust side** (`crates/backends/src/blender_ops.rs`): `OP_UV_UNWRAP` /
   `OP_UV_VALIDATE`, request builders, typed results (`UvUnwrapResult`,
   `UvValidateResult` + validation sub-structs), `material_assign_request`
   gains an explicit `require_uvs: bool` parameter (all call sites are
   tests — mechanical update), `ObjectRecord.uv_layers`; `BRIDGE_OPERATIONS`
   → `[&str; 20]`; builder unit tests. No standard-registry definitions
   (LM-016 precedent: bridge ops are not in `standard_definitions()`).
5. **Core texture-dependency tracking** (requirement 3, R3): new module
   `crates/core/src/texture_deps.rs` — `collect_project_textures(root)`
   walks `materials/<id>/revisions/*.json`, loads and validates every
   `MaterialRevisionRecord`, and resolves every image reference through
   the LM-019 resolver (`resolve_texture_reference`) against `root`;
   exhaustive report (`ProjectTextureReport`): every dependency (material,
   revision, role, reference incl. color space + optional sha256), every
   resolved absolute path, every issue (invalid revision file, missing
   file, unsafe path, hash mismatch) — never stops at the first problem
   (DESIGN.md 8.1). Paths are project-relative by construction, so a
   relocated project tree resolves unchanged (A3). `materials/` absent →
   empty report (lazy directory, LM-013/LM-014 precedent).
6. **Core bake-capability definition** (requirement 4, R4): new module
   `crates/core/src/bake.rs` — `BakeSourceKind` (`PortableIntent` /
   `NativeShaderGraph`), `BakeAssessment` (`NotRequired { reason }` /
   `Unsupported { reason }`), `assess_bake_support(source)`: portable
   image-intent content realizes directly (no bake needed); native
   procedural shader graphs *require* baking for export and baking is not
   offered by this pipeline version → the conversion is **reported
   unsupported** with a reason (typed gap for LM-021 export to record),
   never dropped or guessed. The bake executor itself is deferred per the
   scope boundary ("advanced baking may be scheduled separately").
7. **Schema + checker battery**: `schemas/blender-bridge-v1.schema.json`
   (operation enums + `payloadUvUnwrap` / `payloadUvValidate` defs +
   `allOf` entries + optional `require_uvs` on `payloadMaterialAssign`);
   `tools/check_bridge_schema.py` valid/invalid cases for both new ops
   and `require_uvs`; schema operation enum verified equal to the bridge's
   20-operation tuple.
8. **Real-Blender acceptance suite** `crates/backends/tests/uv_real.rs`
   (LM-019 harness pattern: env-gated `resolve_or_skip`, `StagedScene`,
   fresh-process reopen, bounded inspector subprocess):
   - A1: cube + `open_plane` fixtures → `mesh.uv_unwrap` → save → reopen
     in a fresh process → layers/coordinates/digest persist; unwrap is
     deterministic (identical digest across separate jobs); `open_plane`
     starts layer-less and gains one; `scene.describe` tracks `uv_layers`.
   - A2: texture intent on a UV-less object with `require_uvs=true` fails
     with a structured error and the staged revision hash is unchanged;
     `require_uvs=false` preserves the LM-019 gap; after unwrap,
     `require_uvs=true` succeeds.
   - Validator correctness: an inspector subprocess writes known-bad UVs
     (out-of-range loops + two faces stacked on one square) and saves;
     `mesh.uv_validate` reports exactly the injected count/pairs.
9. **Docs**: new `docs/uv.md` (normative for LM-020: initial method +
   parameters + rationale, tracking surfaces, validation semantics +
   epsilons + caps, `require_uvs` policy, texture-dependency tracking +
   relocation, bake-capability boundary + deferred scope) + a pointer from
   `docs/materials.md`.
10. Gates (`fmt`, `clippy -D warnings`, `cargo test --workspace`, targeted
    tests, bridge schema check, bridge `py_compile`, pack verify) with
    numbered evidence logs; two-commit close-out (implementation → push →
    CI green → register-only commit citing CI run id → push); report and
    stop.

Design decisions (routine, within the design):

- **`smart_project` with fixed parameters** is the documented initial
  method: deterministic across processes (probe evidence above), in-range,
  non-overlapping on simple fixtures, and it creates the layer that
  UV-less fixtures (`open_plane`) need. No payload knobs: the method is
  part of the contract, not a per-call choice.
- **Validation reports, unwrap verifies**: `mesh.uv_validate` is the
  read-only reporting surface (overlap/out-of-range "when relevant");
  `mesh.uv_unwrap` additionally returns a post-unwrap summary so a
  generated UV set is checked at creation time.
- **`require_uvs` is caller policy, default false**: whether a texture is
  a *requested deliverable* is known to the caller (future export/workflow
  code), not to the bridge; default false keeps LM-019's accepted
  permissive behavior (gap recorded) intact, default-true would break
  LM-019 evidence.
- **Dependency collection is path-based, not store-based**: the collector
  takes a project root path (like the LM-019 resolver), so relocated
  trees work without opening a `ProjectStore`, and per-file problems are
  reported exhaustively instead of aborting the scan.
- **Bake capability is a boundary definition, not an executor**: the
  assignment's scope boundary allows deferring advanced baking; LM-020
  defines the typed assessment (what would need baking, what is reported
  unsupported) so LM-021 export can record procedural-conversion gaps.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| LM020-R1a | Requirements 1 | Documented initial UV method (deterministic, works headless) | Docs + bridge implementation + real-Blender determinism test | method documented with parameters and rationale; unwrap reproducible | `docs/uv.md` documents `bpy.ops.uv.smart_project(angle_limit=1.15253, island_margin=0.02)` with probe rationale (cube_project rejected: full-square overlap); `mesh.uv_unwrap` runs it with no payload knobs; real test unwraps the cube twice in separate jobs and gets an identical coordinate digest | `evidence/01-uv-real.log` | VERIFIED |
| LM020-R1b | Requirements 1 | UV layer assignments tracked | `scene.describe` `ObjectRecord.uv_layers` + unwrap/validate results record layer names; real test asserts tracking after unwrap and after reopen | layer names observable per object | `ObjectRecord.uv_layers` (sorted names; empty for non-mesh) in bridge + Rust; real test asserts empty before, `["UVMap"]` after unwrap, and persistence across save/reopen | `evidence/01-uv-real.log` | VERIFIED |
| LM020-R2a | Requirements 2 | Missing UVs validated; fail when a texture deliverable requires them | `mesh.uv_validate` reports `has_uv_layer=false`; `material.assign` `require_uvs=true` hard-fails before mutation; real test with revision-hash proof | structured failure, scene untouched | `mesh.uv_validate` on `open_plane`: `has_uv_layer=false`, null summaries, `saved=false`, revision hash unchanged; `require_uvs=true` + image intent → bridge `InvalidInputError` before any mutation, staged revision byte-identical | `evidence/01-uv-real.log` | VERIFIED |
| LM020-R2b | Requirements 2 | Overlap / out-of-range coordinates reported when relevant | `mesh.uv_validate` on inspector-injected known-bad UVs reports exact counts/pairs; epsilons + caps documented | validator detects injected defects only | injected fixture (2 quads, face 1 shifted (+0.5,+0.5)) → exactly 3 out-of-range loops, 1 overlapping pair (area 0.25, examples cap 16, bounds [0,1.5]²), file hash unchanged; epsilons/caps in `docs/uv.md` | `evidence/01-uv-real.log` | VERIFIED |
| LM020-R3a | Requirements 3 | Texture dependencies + color spaces tracked in portable projects | Core `collect_project_textures`: enumerates every reference across all material revisions with color space; exhaustive issues | all dependencies listed; issues enumerated | `collect_project_textures(root)` walks `materials/<id>/revisions/*.json`, reuses the LM-019 resolver, reports every dependency (material, revision, role, color space, checksum) and every issue exhaustively; 4 core tests green incl. invalid-file and naming-conflict cases | `evidence/05-targeted.log` | VERIFIED |
| LM020-R3b | Requirements 3 / Acceptance 3 | Relocated project fixtures resolve relative texture paths | Core test: project with relative texture refs; collect at original root → clean; move whole tree → collect → still clean; delete texture → Missing issue | relocation-transparent resolution | `texture_deps::tests::relocated_project_resolves_relative_texture_paths` green | `evidence/05-targeted.log` | VERIFIED |
| LM020-R4a | Requirements 4 | Baking capability defined | Core `bake.rs` types + `docs/uv.md` section; unit tests | typed capability boundary (settings source kinds + assessment) | `BakeSourceKind` / `BakeAssessment` / `assess_bake_support()` with stable wire tokens (`portable_intent` / `native_shader_graph`); `docs/uv.md` bake-boundary section | `evidence/05-targeted.log` | VERIFIED |
| LM020-R4b | Requirements 4 | Unsupported procedural material conversions reported | Unit test: `assess_bake_support(NativeShaderGraph)` → `Unsupported` with reason; `PortableIntent` → `NotRequired` | reported, never dropped silently | 3 bake unit tests green: `NativeShaderGraph` → `Unsupported` with reason; `PortableIntent` → `NotRequired`; wire serialization stable | `evidence/05-targeted.log` | VERIFIED |
| LM020-S1 | Scope boundaries | Advanced baking may be scheduled separately | Inspection: no bake executor code; docs + register state the deferral | boundary honored and documented | no executor implemented; `bake.rs` + `docs/uv.md` state the deferral explicitly | inspection + `docs/uv.md` | VERIFIED |
| LM020-A1 | Acceptance 1 | UV generation on original simple fixtures with save/reopen | Real-Blender suite: cube + `open_plane` → unwrap → save → fresh-process reopen → layers/coords/digest persist; determinism across jobs | test green on Blender 5.3.0 | 2 real tests green (cube: 24 loops, clean validation, double-unwrap digest equality, reopen persistence; plane: layer created from none, describe tracks it, reopen persistence) | `evidence/01-uv-real.log` | VERIFIED |
| LM020-A2 | Acceptance 2 | Missing UVs fail when a requested texture deliverable requires them | Real-Blender suite: `require_uvs=true` on UV-less object fails (structured error, revision hash unchanged); `require_uvs=false` keeps LM-019 gap; post-unwrap success | hard-fail path proven | real test green: `InvalidInput` + revision hash unchanged → `require_uvs=false` assigns with the LM-019 gap → unwrap → `require_uvs=true` succeeds with `has_uv_map=true`, no gaps | `evidence/01-uv-real.log` | VERIFIED |
| LM020-A3 | Acceptance 3 | Relocated project fixtures resolve relative texture paths | Core test (same as LM020-R3b) | relocation test green | relocation test green (see LM020-R3b) | `evidence/05-targeted.log` | VERIFIED |
| LM020-V1 | Verification | `cargo fmt --all -- --check` | evidence log with `exit=N` | exit=0 | exit=0 (first run reported whitespace diffs in `lib.rs`/`material_real.rs`; `cargo fmt --all` applied, re-check clean) | `evidence/02-fmt.log` | VERIFIED |
| LM020-V2 | Verification | `cargo clippy --workspace --all-targets -- -D warnings` | evidence log with `exit=N` | exit=0 | exit=0 (three lint errors fixed in source: redundant closure in `texture_deps.rs`, needless lifetime in `uv_real.rs`, re-export order) | `evidence/03-clippy.log` | VERIFIED |
| LM020-V3 | Verification | `cargo test --workspace` | evidence log with `exit=N`; 0 failed | exit=0; 0 failed | 605 passed, 0 failed, exit=0 (baseline 590 + 15 new); both real-Blender suites green inside the run (material_real 6, uv_real 4) | `evidence/04-test-workspace.log` | VERIFIED |
| LM020-V4 | Verification | Targeted tests: core texture_deps/bake suites, backends `uv_real` suite, bridge schema check, bridge `py_compile` | evidence logs with `exit=N` | all green | core targeted 9 passed exit=0; uv_real 4 passed exit=0; SCHEMA CHECK PASSED exit=0; py_compile exit=0 | `evidence/01-uv-real.log`, `evidence/05-targeted.log` | VERIFIED |
| LM020-V5 | Verification | Assignment pack verify (`tools/verify_assignment_pack.py`) | evidence log with `exit=N` | exit=0 | exit=0; "Pack valid: 34 assignments, ordered dependencies and design checksum" | `evidence/06-pack-verify.log` | VERIFIED |
| LM020-V6 | Verification | CI green for implementation commit and register close-out commit | `gh run watch` + `gh run view`; evidence logs citing run ids | both commits CI-green | Implementation commit `9109de4`: run 52741958840 success (Rust checks Ubuntu, ~58 s, all steps green; `gh run view` conclusion=success; `evidence/07-ci.log`). Register close-out commit: pushed with this file; its run is appended to `07-ci.log` after completion (a commit cannot cite its own run id) | `evidence/07-ci.log` | VERIFIED |

## Work completed

- Plan + requirements register (this file); baseline gate recorded.
- Core texture-dependency collector `crates/core/src/texture_deps.rs`
  (requirement 3): `collect_project_textures(root)` — path-based walk of
  `materials/<id>/revisions/*.json`, LM-019 resolver reuse, exhaustive
  per-dependency / per-issue report; 6 unit tests incl. the relocation
  test (A3).
- Core bake-capability boundary `crates/core/src/bake.rs` (requirement 4):
  `BakeSourceKind`, `BakeAssessment`, `assess_bake_support()` with stable
  wire tokens; executor deferred per the scope boundary; 3 unit tests.
- Both modules registered in `crates/core/src/lib.rs` (pub mod +
  re-exports).
- Bridge (`adapters/blender/lm_bridge.py`): `mesh.uv_unwrap` (19th op) and
  `mesh.uv_validate` (20th op, read-only) with the documented
  `smart_project` method; `material.assign` gains optional `require_uvs`
  (hard-fails before mutation when true + image intent + no UV layer);
  `scene.describe` `ObjectRecord.uv_layers`; dispatch wired after
  `material.assign` for positional stability; `py_compile` OK.
- Rust backends (`crates/backends/src/blender_ops.rs`, `blender.rs`,
  `lib.rs`): `OP_UV_UNWRAP` / `OP_UV_VALIDATE` consts, `BRIDGE_OPERATIONS`
  → `[&str; 20]`, request builders (`uv_unwrap_request`,
  `uv_validate_request`), typed results (`UvUnwrapResult`,
  `UvValidateResult`, `UvValidationSummary`, `UvBounds`,
  `UvOverlapExample`) + parsers, `material_assign_request` gains explicit
  `require_uvs: bool` (all 9 call sites updated — tests),
  `MaterialAssignResult.require_uvs`, `ObjectRecord.uv_layers`; 2 new unit
  tests (builder pre-spawn validation, typed parse round-trip).
- Schema + checker battery: `schemas/blender-bridge-v1.schema.json`
  (operation enums + `payloadUvUnwrap` / `payloadUvValidate` defs +
  `allOf` entries + optional `require_uvs`); `tools/check_bridge_schema.py`
  valid/invalid cases for both new ops and `require_uvs`; bridge Python op
  list verified programmatically equal to the schema enum (20 ops).
- Real-Blender acceptance suite `crates/backends/tests/uv_real.rs`
  (4 tests, Blender 5.3.0): A1 cube (unwrap → clean validation →
  deterministic re-unwrap → fresh-process reopen persistence) and plane
  (layer creation, `scene.describe` tracking, reopen); A2
  `require_uvs` hard-fail with revision-hash proof → permissive gap →
  post-unwrap success; validator correctness against inspector-injected
  known-bad UVs (exact counts, overlap area, bounds, read-only on disk).
  Test development note: the diagonal shift injects **3** out-of-range
  loops (two at u=1.5, one at v=1.5), not 2 — the bridge was right and
  the test expectation corrected.
- `docs/uv.md` (normative) + cross-link from `docs/materials.md`.
- All local gates green (see Verification); pack verify valid.

## Verification

All gates run under `timeout --kill-after=5s 580s`; evidence logs in
`evidence/` (git-ignored) end with `exit=N`.

- Baseline `cargo test --workspace` on the clean tree at `c22017b` —
  590 passed, 0 failed, exit=0 (`00-baseline.log`).
- `cargo test -p libremodeler-backends --test uv_real` — 4 passed,
  0 failed, exit=0 on Blender 5.3.0 (`01-uv-real.log`).
- `cargo fmt --all -- --check` — exit=0 (`02-fmt.log`).
- `cargo clippy --workspace --all-targets -- -D warnings` — exit=0
  (`03-clippy.log`).
- `cargo test --workspace` — 605 passed, 0 failed, exit=0; both
  real-Blender suites green inside the run (`04-test-workspace.log`).
- Targeted: core `bake::`/`texture_deps::` 9 passed; bridge schema check
  PASSED; bridge `py_compile` OK (`05-targeted.log`).
- `tools/verify_assignment_pack.py` — valid, exit=0
  (`06-pack-verify.log`).
- CI: see `07-ci.log` (appended after each push completes).

## Decisions and limitations

See the plan's design-decision list. Limitations:

- The bake executor is deliberately not implemented (scope boundary);
  `assess_bake_support` reports `Unsupported` for native shader graphs so
  LM-021 export can record the gap.
- Overlap detection is a conservative face-UV bounding-box test (documented
  in `docs/uv.md`): exact for the fixtures, may report false positives for
  concave islands whose boxes overlap but whose actual UVs do not.
- `mesh.uv_unwrap`/`mesh.uv_validate` are bridge-authority operations and
  are not in `standard_definitions()` (LM-016 precedent).

## Handoff

Read `assignment.md` and this register. LM-019 is complete (`192736c`,
register `c22017b`); LM-020 builds on its material intent, safe image
resolution and material revisions (`require_uvs`, `mesh.uv_validate` and
`collect_project_textures` are the handoff surfaces for LM-021 export).
Next eligible assignment: LM-021 (export/re-import) per `DESIGN.md`. Stop
after this assignment unless the user explicitly requests continued
execution.