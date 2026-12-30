# LM-019 — Progress

**Status** Complete (implementation `192736c`, CI run 52732326300 green)

## Plan

Read `assignment.md`, `DESIGN.md` 9.1/10 (plus 7.2 — which lists
"assigning a material" among the general operations — and 7.4/11.1 for
revision/storage context) and the dependency evidence (LM-016 complete:
general operation set + real-Blender test pattern; LM-006/007/008: bridge
protocol + staged-scene lifecycle). Baseline `cargo test --workspace` on
the clean tree at `6847239`: green — 558 passing test lines, exit=0
(`evidence/00-baseline.log`).

Work sequence:

1. ✔ Baseline + register (this file).
2. ✔ **Core material intent** `crates/core/src/material.rs` (pure domain
   logic, no engine code — ADR 0005 direction): `ColorSpace` (srgb /
   non_color), `TextureReference` (safe project-relative path + explicit
   color space + optional sha256), `MaterialIntent` (base color RGBA,
   roughness, metallic constants; optional base-color/roughness images and
   normal-map image), fail-closed validation; new typed ids `MaterialId` /
   `MaterialRevisionId` (id.rs macro), `MaterialAssignment`.
3. ✔ **Safe image resolution + dependency report** (requirement 2):
   resolution stays inside the project root (lexical + canonical
   containment, symlink escapes rejected); rejects absolute paths, `..`
   segments, null bytes; `resolve_intent_images` reports every missing
   file and hash mismatch with reasons, never stopping at the first
   (DESIGN.md 9.1 "track ... missing resources", 8.1 fail clearly or
   report).
4. ✔ **Material revisions** (requirement 4): `MaterialRevisionRecord` with
   its own parent lineage, self-contained intent document, and an *optional*
   link to the base-geometry revision it was applied against. Persisted
   under `materials/<material_id>/revisions/<revision_id>.json` — lazily
   created directory, deliberately NOT in `LAYOUT_DIRS` (the LM-013 plans /
   LM-014 feedback precedent keeps existing project layouts valid).
   `ProjectStore::save_material_revision` / `load_material_revision` /
   `material_revisions` with the existing integrity checks (file-name ↔ id,
   foreign-project, version migration dispatch).
5. ✔ **Blender realization** (requirement 3): new bridge operation
   `material.assign` (DESIGN.md 7.2 general operation). Payload carries the
   intent with absolute image paths (the bridge is the operation authority
   and re-validates); realizes a Principled BSDF (Base Color / Roughness /
   Metallic inputs; Normal Map node for the normal image) with explicit
   color spaces (sRGB / Non-Color); checks UV availability and records a
   warning when a texture is assigned to an object without a UV layer
   (DESIGN.md 9.1); records unsupported features instead of dropping them
   silently (DESIGN.md 7.4) — e.g. base-color alpha < 1 (transparency not
   realized without blend settings). Rust side: request builder + result
   type in `blender_ops.rs`, `BRIDGE_OPERATIONS` mirror, bridge protocol
   schema (`schemas/blender-bridge-v1.schema.json`) + `check_bridge_schema`
   battery. No standard-registry definition (LM-016 precedent: bridge ops
   are not in `standard_definitions()`; the bridge is the authority).
6. ✔ **Tests**: deterministic core suites (validation, resolution, revision
   storage — CI-inclusive) + real-Blender suite
   `crates/backends/tests/material_real.rs` (env-gated, LM-016 pattern):
   assign → save → **reopen** → verify material/values/color spaces/
   assignment survive; missing texture; invalid ranges; color-space
   metadata round trip; render a material inspection fixture with recorded
   settings. Test textures are small **original** PNGs generated in-test by
   the established hand-rolled PNG encoder (no automatic texture creation —
   deferred by the scope boundary; provenance recorded).
7. ✔ Docs: new `docs/materials.md` (normative for LM-019 behavior) +
   register updates.
8. ✔ Gates (`fmt`, `clippy -D warnings`, `cargo test --workspace`, targeted
   tests, bridge schema check, bridge py_compile, pack verify) with
   numbered evidence logs; two-commit close-out (implementation → push →
   CI → register-only commit citing CI run id → push); report and stop.

Design decisions (routine, within the design):

- **Intent is backend-neutral**: core models material *intent* only; the
  Blender shader graph is a realization detail (DESIGN.md 9.1 first
  sentence). Color spaces are explicit per image reference because the
  assignment requires it and Blender's image color space is the realization
  target.
- **Minimal supported set** (assignment requirement 1 + scope boundary):
  base color / roughness / metallic constants, optional base-color and
  roughness images, optional normal-map image. Metallic images, advanced
  shader graphs, and automatic texture creation are out of scope (deferred,
  stated in docs + register).
- **Independent material lineage**: material revisions live in their own
  store (`materials/`) with their own parent chain; the geometry link is
  optional metadata, so a clean base asset can later gain paint/markings/
  wear stages without touching geometry revisions (DESIGN.md 9.1
  manufactured-asset note).
- **Missing dependencies fail clearly or are reported** (DESIGN.md 8.1):
  the core resolver reports before dispatch; the bridge also verifies at
  execution time and errors structurally.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| LM019-R1a | Requirements 1 | Intent models base color, roughness, metallic with finite 0..1 ranges | Unit tests: valid intent constructs; out-of-range/non-finite rejected | invalid ranges fail closed with structured errors | `valid_intent_constructs_and_round_trips`, `out_of_range_components_are_rejected`, `non_finite_components_are_rejected`, `deserialization_bypass_is_caught_by_validate` pass | `cargo test -p libremodeler-core --lib material`: 17 passed, exit=0 | VERIFIED |
| LM019-R1b | Requirements 1 | Normal-map image reference modeled; every image reference carries an explicit color space (srgb / non_color) | Unit tests: intent with normal map + images serializes with color spaces; missing color space impossible by type | color space explicit and validated | `color_space_is_explicit_and_serialized`, `image_roles_are_ordered_and_wire_stable` pass; `ColorSpace` has no `Default`, `TextureReference` requires it explicitly (type-level) | same run as LM019-R1a | VERIFIED |
| LM019-R1c | Requirements 1 | Assignment modeled (object id ↔ material intent) | Unit test: assignment type validates object/material ids | valid + invalid cases | `assignment_pairs_validated_ids` passes; ids validated by typed-ID constructors | same run as LM019-R1a | VERIFIED |
| LM019-R2a | Requirements 2 | Image references resolve safely: project-relative only; absolute paths, `..` traversal, null bytes rejected; resolution stays inside project root | Unit tests: each unsafe form rejected; nested refs resolve inside root | unsafe forms fail closed | `unsafe_paths_are_rejected` (9 forms), `nested_reference_resolves_inside_root`, `deserialized_unsafe_path_is_reported_not_trusted`, `symlink_escape_is_reported` pass | same run as LM019-R1a | VERIFIED |
| LM019-R2b | Requirements 2 | Missing dependencies reported: resolver lists missing files and hash mismatches with reasons | Unit tests on temp dirs: present/missing/mismatched cases | report enumerates every missing/mismatched image | `missing_files_are_reported` (2 issues enumerated in one report), `hash_mismatches_are_reported_with_both_digests` pass | same run as LM019-R1a | VERIFIED |
| LM019-R3a | Requirements 3 | Blender realizes supported intent: Principled BSDF base color/roughness/metallic, image texture nodes with explicit color space, Normal Map chain for normal image | Real-Blender test: assign → save → reopen → read back material values + color spaces | realized values and color spaces survive the native round trip | `real_blender_material_assign_persists_and_reopens` passes: assign v1 → reassign v2 (datablock reused in place, same material name) → fresh Blender process reopens the saved .blend: Principled base color/roughness/metallic hold the v2 values (±1e-6), sRGB + Non-Color color spaces and decoded 8×8 image sizes survive, base-color texture→Base Color and Normal-Map→Principled-Normal link chains verified, exactly one tagged image datablock per image with users ≥ 1 (stale generation cleaned), exactly one material slot | `evidence/01-material-real.log`: 6 passed, exit=0 (Blender 5.3.0) | VERIFIED |
| LM019-R3b | Requirements 3 | Unsupported features recorded, not dropped silently (e.g. base-color alpha < 1 → transparency not realized) | Real-Blender test: alpha < 1 case records the unsupported feature | result carries the recorded feature + reason | `real_blender_alpha_below_one_is_recorded_not_hidden` passes: alpha 0.5 intent records exactly one gap naming "transparency not realized" and the requested alpha (0.500000); reopened file shows the Alpha socket at 1.0 (realized opaque, blend settings untouched) with the RGB components preserved | same run as LM019-R3a | VERIFIED |
| LM019-R3c | Requirements 3 | UV availability checked for texture-based realization (DESIGN.md 9.1): warning recorded when object lacks a UV layer | Real-Blender test: texture assigned to a UV-less object records the warning | warning present, material still assigned | `real_blender_texture_without_uv_map_records_gap` passes: `open_plane` fixture (built via `from_pydata`, uv_layers=0) with a base-color texture records exactly one "no UV map" gap; reopened file shows uv_layers=0 yet the material still assigned (1 slot) with the texture linked | same run as LM019-R3a | VERIFIED |
| LM019-R4a | Requirements 4 | Material revisions traceable: own parent lineage, persisted + reloaded with integrity checks | Unit/integration tests on ProjectStore temp dirs: lineage chain, misnamed/foreign/corrupt docs rejected | lineage round-trips; integrity enforced | `material_revision_round_trip_across_reopen`, `foreign_material_revisions_are_refused`, `invalid_material_revisions_are_refused`, `material_revision_file_name_must_match_revision_id`, `unsafe_material_ids_are_rejected_by_storage`, `future_version_material_revisions_are_rejected`, `material_revisions_of_unknown_material_are_empty` pass | `cargo test -p libremodeler-core --test storage material`: 7 passed, exit=0 | VERIFIED |
| LM019-R4b | Requirements 4 | Material revisions independent of base geometry: material revisions evolve without geometry revisions; optional geometry link recorded | Integration test: two material revisions with no geometry change in between; geometry link optional | lineage independent; link recorded when given | round-trip test: rev-1 root (no parent, no geometry link) → rev-2 (parent rev-1, geometry link rev-000001); both survive reopen; geometry link optional by type (`Option`) | same run as LM019-R4a | VERIFIED |
| LM019-S1 | Scope boundaries | Advanced shader graphs and automatic texture creation deferred | Inspection: no shader-graph/texture-generation code; docs + register state the boundary | boundary honored and documented | Inspection: the bridge realizes a fixed supported set (Principled BSDF + role-based image links + Normal Map); no shader-graph construction or texture-generation code exists anywhere in the workspace; test PNGs are small *original* in-test fixtures with provenance recorded in the module docstring (fixture generation for tests, not a product feature); `docs/materials.md` §4 "Deferred scope" states the boundary; the schema restricts payloads to the supported intent fields (unknown fields rejected) | boundary honored and documented | VERIFIED |
| LM019-A1 | Acceptance 1 | Blender integration test assigns materials and reopens the native file | Real-Blender suite: assign → save .blend → reopen → verify material assignment survived | test green on Blender 5.3.0 | `real_blender_material_assign_persists_and_reopens` green on Blender 5.3.0: material datablock, Principled values, color spaces, link structure and slot assignment all verified after reopening the native file in a fresh process | `evidence/01-material-real.log`: 6 passed, exit=0 | VERIFIED |
| LM019-A2 | Acceptance 2 | Tests for missing textures, invalid ranges and color-space metadata | Unit + real-Blender tests covering all three cases | all three cases tested | Missing textures: `real_blender_missing_textures_are_reported` (builder enumerates *both* missing paths in one structured error before any job dispatches; bridge re-validates absolute paths at execution time; staged revision hash unchanged) plus core `missing_files_are_reported` / `hash_mismatches_are_reported_with_both_digests`. Invalid ranges: `real_blender_invalid_ranges_and_color_spaces_are_rejected` (6 bridge cases — roughness > 1, base_color component < 0, 3-component vector, unknown intent field, image without color space, unknown color-space token — all `invalid_input` with the offending field named, revision unchanged) plus builder re-validation of a bypassed struct. Color-space metadata: explicit per reference by type (LM019-R1b), realized sRGB/Non-Color verified after reopen (LM019-R3a), schema battery rejects missing/unknown tokens | all three cases tested | `evidence/01-material-real.log` + `evidence/05-targeted.log` | VERIFIED |
| LM019-A3 | Acceptance 3 | Render a material inspection fixture with recorded settings | Real-Blender test: material scene rendered; render artifact + recorded settings (device/samples/resolution) saved to evidence | render saved; settings recorded | `real_blender_material_inspection_render_records_settings` green: materialized cube rendered through the deterministic pipeline; settings asserted and echoed to the gate log — CYCLES/CPU, 64 samples, seed 0, 96×72, PNG RGBA 8-bit, denoising off, film transparent; `image_sha256` and the post-assignment `revision_sha256` recorded in evidence. The render artifact is a temporary test output (TestDir removed on drop) pinned by hash rather than a committed binary (`.gitignore` excludes assignment evidence; LM-018 precedent: only `.gitkeep` tracked) | `evidence/01-material-real.log` (evidence line with all settings + hashes) | VERIFIED |
| LM019-V1 | Verification | `cargo fmt --all -- --check` | evidence log with `exit=N` | exit=0 | first check reported whitespace-only diffs in the new files; `cargo fmt --all` applied, re-check clean | `evidence/02-fmt.log`: exit=0 | VERIFIED |
| LM019-V2 | Verification | `cargo clippy --workspace --all-targets -- -D warnings` | evidence log with `exit=N` | exit=0 | 0 warnings, 0 errors (all four crates checked) | `evidence/03-clippy.log`: exit=0 | VERIFIED |
| LM019-V3 | Verification | `cargo test --workspace` | evidence log with `exit=N`; 0 failed | exit=0; 0 failed | 590 passed, 0 failed across all suites; real-Blender suites executed on Blender 5.3.0 (not skipped), including `material_real` 6/6 | `evidence/04-test-workspace.log`: exit=0 | VERIFIED |
| LM019-V4 | Verification | Targeted tests: core material suites, backends material suite, bridge schema check, bridge py_compile | evidence logs with `exit=N` | all green | core `--lib material` 17 passed; core `--test storage material` 7 passed; backends `material_real` 6 passed (separate log 01); `check_bridge_schema.py` SCHEMA CHECK PASSED (3 valid + 10 invalid material cases + material response accepted/rejected as required); `py_compile` OK | `evidence/05-targeted.log` + `evidence/01-material-real.log`: exit=0 | VERIFIED |
| LM019-V5 | Verification | Assignment pack verify (`tools/verify_assignment_pack.py`) | evidence log with `exit=N` | exit=0 | "Pack valid: 34 assignments, ordered dependencies and design checksum" | `evidence/06-pack-verify.log`: exit=0 | VERIFIED |
| LM019-V6 | Verification | CI green for implementation commit and register close-out commit | `gh run watch` + `gh run view`; evidence logs citing run ids | both commits CI-green | Implementation commit `192736c`: run 52732326300 green (Rust checks Ubuntu, ~51 s; `gh run watch --exit-status` exit=0; only the pre-existing non-fatal Node.js 20 annotation) — `evidence/07-ci.log`. Register close-out commit: pushed with this file; a commit cannot cite its own run id, so its run is appended to `07-ci.log` after completion | both commits CI-green | VERIFIED |

## Work completed

- Core material intent module `crates/core/src/material.rs` (plan steps
  2–3): `ColorSpace`, `ImageRole`, `TextureReference`, `MaterialIntent`,
  `MaterialAssignment`, `MaterialRevisionRecord`, `ImageDependencyIssue`,
  `ResolvedImage`, `ImageDependencyReport`, `resolve_texture_reference`,
  `resolve_intent_images`; unit tests (17) green.
- Typed ids `MaterialId` / `MaterialRevisionId` in `crates/core/src/id.rs`
  (+ lib.rs re-exports; id.rs unit tests updated).
- Material revision persistence in `crates/core/src/storage.rs` (plan step
  4): `MATERIALS_DIR` / `MATERIAL_REVISIONS_DIR` constants,
  `save_material_revision` / `load_material_revision` / `material_revisions`
  with stem-safety, project-ownership, name↔id and version-migration
  checks; integration tests (7) green. `materials/` deliberately not in
  `LAYOUT_DIRS`.
- Blender bridge operation `material.assign` (`adapters/blender/lm_bridge.py`,
  plan step 5): `MATERIAL_ID_PROPERTY` datablock tracking, `COLOR_SPACES`
  wire→Blender mapping (srgb→sRGB, non_color→Non-Color),
  `require_material_intent` (reports *all* missing image files together),
  `handle_material_assign` (find/create by material id, deterministic node
  rebuild, role-based image wiring — base_color→Base Color,
  roughness→Roughness, normal→Normal Map→Normal — explicit color spaces,
  stale tagged-image cleanup, UV check, alpha-gap recording, idempotent
  slot attach, save after mutations); `SUPPORTED_OPERATIONS` 17→18;
  `py_compile` OK.
- Rust request builder + typed result (`crates/backends/src/blender_ops.rs`):
  `OP_MATERIAL_ASSIGN`, `material_assign_request` (re-validates the intent,
  resolves every image reference through the core resolver *before*
  dispatch, refuses with one structured error enumerating all issues via
  `describe_issues()`), `AssignedImageRecord` / `MaterialAssignResult` /
  `material_assign_result`; `BRIDGE_OPERATIONS` → `[&str; 18]`; 3 in-file
  builder unit tests (resolved payload, exhaustive missing-image report,
  intent/scene-path re-validation).
- Schema + checker battery: `schemas/blender-bridge-v1.schema.json`
  (operation enums request+response, `allOf` entry, `$defs`
  `textureReference` / `materialIntent` / `payloadMaterialAssign`);
  `tools/check_bridge_schema.py` adds 3 valid + 10 invalid material cases
  and a material response sample; schema enum verified equal to the
  bridge's 18-operation tuple.
- Real-Blender acceptance suite `crates/backends/tests/material_real.rs`
  (plan step 6, 6 tests): assign→reassign→reopen persistence, alpha gap,
  missing-UV gap, missing textures (builder + bridge re-validation),
  invalid ranges/color spaces, material inspection render with recorded
  settings; hand-rolled *original* PNG encoder (stored deflate blocks,
  Adler-32 per RFC 1950) with in-test provenance; fresh-process reopen
  inspection via a bounded Blender subprocess (deadline + kill).
- `docs/materials.md` (plan step 7): normative LM-019 behavior, deferred
  scope stated.
- All local gates green (see Verification); pack verify valid.

## Verification

All gates run under `timeout --kill-after=5s 580s`; evidence logs in
`evidence/` (git-ignored) end with `exit=N`.

- Baseline `cargo test --workspace` on the clean tree at `6847239` —
  558 passing test lines (exit=0, `00-baseline.log`).
- `cargo test -p libremodeler-core --lib material` — 17 passed, 0 failed
  (exit=0, `05-targeted.log`).
- `cargo test -p libremodeler-core --test storage material` — 7 passed,
  0 failed (exit=0, `05-targeted.log`).
- `cargo test -p libremodeler-backends --test material_real -- --nocapture`
  — 6 passed, 0 failed on Blender 5.3.0 (exit=0, `01-material-real.log`,
  11.7 s); includes the LM019-A3 evidence line (render settings +
  image/revision hashes). Development note: the first run was 5/6 because
  the test PNG encoder used modulus 65535 for the zlib Adler-32 checksum;
  the RFC 1950 modulus is 65521 — one-line fix, suite green as recorded.
- `cargo fmt --all -- --check` — exit=0 (`02-fmt.log`; whitespace-only
  diffs in the new files applied first).
- `cargo clippy --workspace --all-targets -- -D warnings` — exit=0
  (`03-clippy.log`).
- `cargo test --workspace` — 590 passed, 0 failed across all suites,
  real-Blender suites executed on Blender 5.3.0 (exit=0,
  `04-test-workspace.log`).
- `python3 tools/check_bridge_schema.py` — SCHEMA CHECK PASSED
  (exit=0, `05-targeted.log`).
- `python3 -m py_compile adapters/blender/lm_bridge.py` — OK (exit=0,
  `05-targeted.log`).
- `python3 tools/verify_assignment_pack.py` — "Pack valid: 34 assignments,
  ordered dependencies and design checksum" (exit=0,
  `06-pack-verify.log`).
- CI for implementation commit `192736c`: run 52732326300 green (Rust
  checks on Ubuntu, ~51 s; `gh run watch --exit-status` exit=0, confirmed
  with `gh run view`; the only annotation is the pre-existing non-fatal
  Node.js 20 deprecation warning for `actions/checkout@v4`) —
  `07-ci.log`. CI for this register-only commit is triggered by its push;
  its run id is appended to `07-ci.log` on completion (a commit cannot
  cite its own run id).

## Decisions and limitations

Decisions (routine, within the design; see also the plan):

- Material *intent* is backend-neutral in core; the Blender node tree is
  a realization detail (DESIGN.md 9.1). Color spaces are explicit per
  image reference by type — no default, no inference.
- `material.assign` is a bridge operation (the 18th); no standard-registry
  definition (LM-016 precedent: bridge ops are not in
  `standard_definitions()`; the bridge is the operation authority).
- The Rust builder resolves every image reference through the core
  resolver before dispatch and fails with one structured error listing all
  issues; the bridge re-validates image existence at execution time as
  well (defense in depth — a rejected request never mutates the staged
  revision, verified by revision-hash comparison in the tests).
- Material datablocks are tracked with the custom property
  `lm_material_id`; reassignment rebuilds the node tree deterministically
  and removes stale tagged image datablocks (users == 0), so material
  revisions evolve independently of base geometry revisions and reassign
  is idempotent per material id.
- Unsupported features are recorded in the result, never dropped silently
  (DESIGN.md 7.4): alpha < 1 → realized opaque (Alpha socket stays 1.0,
  blend settings untouched); texture on a UV-less object → still assigned
  and linked, gap recorded (DESIGN.md 9.1 UV-availability check).
- Render artifacts are temporary test outputs pinned by SHA-256 in the
  evidence log rather than committed binaries (`.gitignore` excludes
  assignment evidence; LM-018 tracks only `.gitkeep` there).

Limitations (deferred by the LM-019 scope boundary or recorded as gaps):

- Advanced shader graphs (multi-node networks, layered or procedural
  shaders beyond the supported roles) and automatic texture creation are
  not implemented; the bridge realizes exactly the supported intent set
  (constants + base-color/roughness/normal image roles) and records
  anything else as a gap. Stated in `docs/materials.md` §4.
- Transparency is not realized: base-color alpha < 1 produces a recorded
  gap and an opaque material (blend-mode settings are out of scope).
- Image content integrity is checked only when a reference carries a
  `sha256`; unchecksummed references are resolved by path safety alone.

## Handoff

Read `assignment.md`, `DESIGN.md` 9.1/10 and this register. All
requirements, scope boundaries, acceptance criteria and verification
gates are complete with evidence (see the requirement register above and
`evidence/`). Implementation commit `192736c` ("LM-019: implement material
intent and Blender shading"); CI run 52732326300 green (Rust checks on
Ubuntu, ~51 s; the run annotation is the pre-existing non-fatal Node.js 20
deprecation warning for `actions/checkout@v4`). This register-only commit
closes the assignment; its own CI run id is appended to the git-ignored
`evidence/07-ci.log` after the push. Next eligible assignment: the one
ordered after LM-019 in the assignment pack.