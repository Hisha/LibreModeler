# LM-007 — Progress

**Status**  Complete

## Plan

Baseline: HEAD `8129d08` (LM-006 complete, pushed, CI-green), clean tree, 185/185 workspace tests. Environment: Blender 5.3.0 at `/usr/local/bin/blender` (build 2026-11-10, embedded Python 3.13.13); real-Blender integration is possible here (CI has no Blender and skips). Date 2026-12-28.

LM-006 left the bridge speaking protocol v1 with a single `health` operation and deliberately deferred protocol-schema work "until LM-007 adds operations". LM-007 is that point: add composable mesh operations to the bridge, add typed Rust-side support, and exercise the staged-revision flow (stage native file → operate → save revision → reopen) against real Blender.

### Design decisions (routine choices within DESIGN.md 7, 8.2, 11.2)

1. **Operation set** (bridge `SUPPORTED_OPERATIONS`, domain-level names, no engine prefix):
   - Primitives: `mesh.create_cylinder` (`radius_m`, `height_m`, `segments`, `object_id` — matches the LM-004 core registry schema and the DESIGN.md 7.2 example), `mesh.create_cube` (`size_m`, `object_id`), `mesh.create_sphere` (`radius_m`, `segments`, `rings`, `object_id`).
   - Transforms: `object.transform` (`object_id`, `translation_m[3]`, `rotation_radians[3]`, `scale`) — meters, radians, uniform positive scale, exactly the core `Transform` shape.
   - Object identity / inspection: `scene.describe` (lists every object with its stable `object_id`, name, transform and bounding-box dimensions).
   - Composition: `object.set_parent` (`child_id`, `parent_id`, keep-world-transform), `object.join` (`target_id`, `source_ids[]`).
   - Every mesh operation payload carries `scene_path` (the staged native `.blend` file). The bridge requires an absolute path (job working directories differ from the scene directory); the Rust-side builders enforce the same invariant locally.

2. **Staged native files / revisions** (DESIGN.md 7.3): a bridge job loads `scene_path` when the file exists, otherwise starts from a cleared (empty) scene; it applies exactly one operation and **saves back to `scene_path` only on success**. Validation runs before any mutation, so a rejected request never touches the file. A Rust `StagedScene` helper owns the stage → operate → commit/reopen lifecycle and exposes the accepted-file hash (via core `storage::hash_file`) so tests can prove rejected operations leave the accepted revision unchanged.

3. **Object identity** (DESIGN.md 7.2: stable IDs, not display names): each object stores a custom property `lm_object_id`; all lookups, transforms, parenting and joins key on that property. Custom properties persist in the `.blend` file, so identity survives save/reopen.

4. **Units / coordinate space** (DESIGN.md 5, 7): Blender's native frame is right-handed Z-up, matching the LibreModeler canonical frame — no axis conversion. Lengths in meters, angles in radians (XYZ Euler, X-then-Y-then-Z, matching core `Transform.rotation_radians`), uniform scale. Every payload field name carries its unit suffix (`_m`, `_radians`).

5. **Validation / rejection** (DESIGN.md 7.2: "a rejected request must leave the project unchanged"): validated twice — Rust-side typed builders reject bad arguments before a job is even spawned, and the bridge re-validates (it is the operation authority, per the LM-006 decision) before mutating and saves nothing on failure. Errors are structured (`invalid_input`) and name the affected object ID(s).

6. **Scope boundary**: fixed handler table only; payload is data, never code; no network; no specialized object generators. (Satisfies S001.)

7. **Tests**: real-Blender acceptance test in a new `crates/backends/tests/blender_ops_real.rs` (dimensioned cylinder + transformed objects, save/reopen, ID/transform/dimension checks within declared tolerances, invalid-operation hash-invariance); fake-executable tests in `blender_bridge.rs` for the new request/result round-trips and rejection paths; unit tests for the new `blender_ops` Rust module (payload builders, validation, result parsers, staging).

### Work sequence

1. Record plan + register (this file).
2. Extend `adapters/blender/lm_bridge.py`: new operations, scene load/save, `lm_object_id` identity, pre-mutation validation, affected-ID reporting.
3. Add `crates/backends/src/blender_ops.rs`: typed payload builders + validation, result parsers, `StagedScene`; update `BRIDGE_OPERATIONS` in `blender.rs`; wire `lib.rs`.
4. Tests: real-Blender acceptance + fake-executable + unit.
5. Verification (`fmt`, `clippy -D warnings`, `cargo test --workspace`, pack verify), evidence under `assignments/LM-007/evidence/`, update register, two-commit convention (implementation commit → push → CI → progress commit), report and stop.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| R001 | Requirements | Primitives with explicit units and coordinate spaces | Bridge + real-Blender tests | `mesh.create_cylinder`/`create_cube`/`create_sphere` create dimensioned primitives in meters, Z-up right-handed | Implemented in `lm_bridge.py` + typed builders in `blender_ops.rs`; real test creates cylinder r=0.5 h=2.0 (32 segments) and checks `dimensions_m` ≈ [1, 1, 2] within 1e-6, plus sphere and cube steps | `07-real-blender.log`, `03-test.log` | VERIFIED |
| R002 | Requirements | Transforms with explicit units and coordinate spaces | Bridge + real-Blender tests | `object.transform` sets translation (m), rotation (rad, XYZ), uniform scale; verified after save/reopen within tolerance | Real test transforms the cylinder (translation [1,2,3], rotation π/2 about Y, scale 2) and re-verifies after save+reopen: world translation, Euler rotation and dimensions within declared `TOLERANCE = 1e-6` | `07-real-blender.log`, `03-test.log` | VERIFIED |
| R003 | Requirements | Object identity operations | Bridge + real-Blender tests | Stable `object_id` via `lm_object_id` custom property; `scene.describe` reports IDs/transforms/dimensions; identity survives save/reopen | `lm_object_id` custom property on every object; all lookups key on it; `scene.describe` reports id/name/type/parent/world dimensions/world transform/vertex count; real test re-describes after reopen and matches every id | `07-real-blender.log`, `03-test.log` | VERIFIED |
| R004 | Requirements | Basic composition: parent relationships and joining | Bridge + real-Blender tests | `object.set_parent` and `object.join` compose objects correctly | `object.set_parent` (keep-world via `matrix_parent_inverse`) and `object.join` (mesh-only, target kept, sources removed) implemented; real test parents cube-b under cube-a keeping world transform, then joins cube-b into cube-a and verifies vertex counts and remaining ids after reopen | `07-real-blender.log`, `03-test.log` | VERIFIED |
| R005 | Requirements | Execute against staged native files, save successful revisions and reopen them | Real-Blender tests | Operations load/operate/save a staged `.blend`; successful revision saved; reopened file verifies | `StagedScene` (job dir `job-NNNN`, `accepted_revision_hash()` via core `hash_file`); bridge loads `scene_path` when present else clears to empty baseline, saves back only on success; real test runs ~17 jobs across the full lifecycle with reopen checks | `07-real-blender.log`, `08-stress.log`, `03-test.log` | VERIFIED |
| R006 | Requirements | Reject invalid arguments before modifying accepted files; report affected IDs | Bridge + real-Blender tests | Validation before mutation; structured error names affected ID(s); accepted revision hash unchanged | Two-layer validation (Rust builders fail fast; bridge re-validates pre-mutation incl. unknown-field rejection per the versioned schema); real test proves hash invariance for duplicate id, missing object, parent cycle, ghost join source and unknown payload field, each error naming the affected id/field | `07-real-blender.log`, `03-test.log`, `09-schema-check.log` | VERIFIED |
| S001 | Scope boundaries | No specialized object generator or arbitrary Python execution | Inspection | Fixed handler table; payload is data only; no network; primitives are generic/parameterized | Fixed dispatch table in `lm_bridge.py` (8 operations); payloads are plain JSON data passed to `bpy` primitive operators; no `eval`/`exec`/network in bridge or launcher; no gear/bracket-style generators | inspection; `docs/blender-setup.md` §9 | VERIFIED |
| A001 | Acceptance criteria | Real Blender tests create a dimensioned cylinder and transformed objects, save and reopen | Real-Blender test | Test passes against installed Blender 5.3.0 | `blender_ops_real.rs::mesh_lifecycle_stages_operates_saves_and_reopens` passes against Blender 5.3.0 (21.8 s, ~17 jobs); stable across 3 consecutive runs | `07-real-blender.log`, `08-stress.log` | VERIFIED |
| A002 | Acceptance criteria | Verify object IDs, transforms and dimensions within declared test tolerances | Real-Blender test | Test passes; tolerances declared in test source | Test declares `TOLERANCE = 1e-6` (meters/radians) and checks ids, world translation, XYZ Euler rotation, dimensions and parent links after reopen | `crates/backends/tests/blender_ops_real.rs`, `07-real-blender.log` | VERIFIED |
| A003 | Acceptance criteria | Invalid operations leave the accepted revision hash unchanged | Real-Blender test | Test passes; `hash_file` before == after | Five rejection cases each assert `accepted_revision_hash()` equals the pre-rejection hash and the error names the affected id/field | `07-real-blender.log`, `03-test.log` | VERIFIED |
| D001 | Verification | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `python3 tools/verify_assignment_pack.py` pass | CLI | exit 0 each | All four exit 0 (all with `timeout --kill-after=5s`); additionally `tools/check_bridge_schema.py` passes (schema + 30 contract cases) | `00-verify-pack.log`, `04-fmt.log`, `05-clippy.log`, `03-test.log`, `09-schema-check.log` | VERIFIED |
| D002 | Deliverable | Evidence saved under `assignments/LM-007/evidence/` | Inspection | Logs/reports/artifacts present (git-ignored; commands + results recorded here) | `00`–`09` present: pack verify, environment, build, full workspace test (197 passed), fmt, clippy, artifact sha256s, real-Blender `--nocapture` log, stress runs, schema check | `assignments/LM-007/evidence/` | VERIFIED |
| D003 | Deliverable | `assignment-progress.md` updated; work committed and pushed | Inspection | Updated file; commits on `main` pushed to `origin/main`; CI checked | Implementation commit `d03c8d508f78b368f99c62f6315e053a1dc0468c` pushed to `origin/main`; CI run `52393111108` completed **success** on that SHA (only the known non-blocking Node.js 20 deprecation annotation for `actions/checkout@v4`); this progress-only commit closes the register | `gh run view 52393111108`, git log | VERIFIED |

## Work completed

1. **Bridge** (`adapters/blender/lm_bridge.py`): added `scene.describe`, `mesh.create_cylinder`, `mesh.create_cube`, `mesh.create_sphere`, `object.transform`, `object.set_parent`, `object.join` on top of LM-006's `health`. Scene lifecycle: load `scene_path` when it exists, else clear to a deterministic empty baseline; save back via `save_as_mainfile` only on success; all validation (types, finite positive dimensions, integer segment counts, id uniqueness/existence, parent cycles, join rules, unknown fields) runs before any mutation. Identity: `lm_object_id` custom property (survives save/reopen). Keep-world parenting via `matrix_parent_inverse = Identity(4)`. Errors: new `InvalidInputError` → structured `invalid_input` responses naming the affected field/id. Unknown payload fields rejected per the versioned schema (DESIGN.md 7.2).
2. **Rust backends** (`crates/backends/src/blender_ops.rs`, new): typed request builders with local fail-fast validation (`create_cylinder_request`, `create_cube_request`, `create_sphere_request`, `transform_request`, `set_parent_request`, `join_request`, `describe_request`), typed result parsers reusing core `Transform`/`ObjectId` (`create_result`, `transform_result`, `set_parent_result`, `join_result`, `describe_result`, `DescribeResult`/`ObjectRecord`), and `StagedScene` (fresh `job-NNNN` stage dir per run, `run()`, `accepted_revision_hash()` via core `hash_file`). `BRIDGE_OPERATIONS` in `blender.rs` updated to the 8 operations; `lib.rs` wires the module and re-exports.
3. **Versioned schema** (`schemas/blender-bridge-v1.schema.json`, new — the LM-006 deferred item): JSON Schema draft 2020-12 for requests and responses; per-operation payload definitions with `additionalProperties: false` mirroring the bridge's unknown-field rejection; token/number/vector defs; response envelope subschema. Checked by new permanent tool `tools/check_bridge_schema.py` (schema self-check + 11 valid / 16 invalid request cases + 3 response cases).
4. **Tests**: `crates/backends/tests/blender_ops_real.rs` (new) — real-Blender acceptance lifecycle: dimensioned cylinder → transform → describe/reopen (id, translation, Euler rotation, dimensions within `TOLERANCE = 1e-6`) → cube composition with keep-world parenting + join → 5 invalid operations each proving accepted-revision hash invariance with the affected id named in the error. `blender_bridge.rs`: `OPS_BODY` fake + 2 tests (typed round-trip through launcher/parsers; rejected op leaves revision untouched). `blender_ops.rs`: 9 unit tests.
5. **Docs** (`docs/blender-setup.md`): protocol section now documents the 8 operations, the staged-scene lifecycle, identity/units/coordinate conventions, the per-operation payload table and the schema file; scope-boundaries section updated for LM-007.
6. End-to-end probe driver (`/tmp/opencode/lm007_probe/e2e_driver.py`, not committed) re-run green against the final bridge: every operation plus duplicate-id, ghost-id, cycle, self-parent, zero/negative-arg and relative-path rejections with hash invariance.

## Verification

All commands run with `timeout --kill-after=5s`; all exit 0; logs under `assignments/LM-007/evidence/` (git-ignored; hashes recorded in `06-artifact-hashes.txt`).

- `python3 tools/verify_assignment_pack.py` → `00-verify-pack.log`: "Pack valid: 34 assignments".
- `cargo build --workspace` → `02-build.log`.
- `cargo fmt --all -- --check` → `04-fmt.log` (empty; clean).
- `cargo clippy --workspace --all-targets -- -D warnings` → `05-clippy.log` (clean after two fixes: needless `Ok(?...)`, `approx_constant` → `FRAC_PI_2`).
- `cargo test --workspace --no-fail-fast` → `03-test.log`: **197 passed, 0 failed** across 16 suites (baseline 185 + 12 new: 9 `blender_ops` unit, 2 fake-executable, 1 real-Blender). Real-Blender suites run here (CI has no Blender and skips them gracefully).
- `cargo test -p libremodeler-backends --test blender_ops_real --test blender_real -- --nocapture` → `07-real-blender.log`: LM-007 lifecycle passes in 21.8 s against Blender 5.3.0 (`/usr/local/bin/blender`, build 2026-11-10); LM-006 discovery/unsupported-op tests still green and now report all 8 capabilities.
- Stress: the same real-Blender suites re-run twice more → `08-stress.log`: both runs identical and green (3 consecutive full-lifecycle runs total, 21.8 s each).
- `python3 tools/check_bridge_schema.py` → `09-schema-check.log`: schema is a valid Draft2020-12 schema; all 30 contract cases behave as specified.

CI (remote verification of the pushed implementation commit): `gh run watch 52393111108 --exit-status` on commit `d03c8d508f78b368f99c62f6315e053a1dc0468c` → `status: completed`, `conclusion: success` (`gh run view`). The run emits only the pre-existing non-blocking Node.js 20 deprecation annotation for `actions/checkout@v4` (infrastructure follow-up, not an assignment defect). CI has no Blender, so the real-Blender suites skip there; their acceptance evidence is the local `07`/`08` logs above.

## Decisions and limitations

- **Unknown-field rejection added to the bridge** (beyond the original plan): DESIGN.md 7.2 says "reject unknown fields or operations according to the versioned schema", and the schema's `additionalProperties: false` would be a lie if the bridge ignored extra fields. The bridge now rejects unknown payload fields with the field names in the error; covered by the real test and the schema checker.
- **Schema validation of the response envelope** uses the `$defs/response` subschema directly: in draft 2020-12 a `$ref` sibling does not replace the enclosing schema's keywords, so wrapping the top-level request schema would apply request rules to responses.
- **`obj.dimensions` semantics**: Blender reports the local bounding box × scale, not the world AABB; the real test's expectations are written accordingly (the 1×1×2 m cylinder at scale 2 reports [2, 2, 4] — documented in the test).
- **Rotation comparison uses abs tolerance**: quaternion→Euler conversion yields `-0.0` artifacts; `TOLERANCE = 1e-6` is applied with `abs()` on each component.
- **Join is mesh-only and validated pre-mutation** (target/sources must exist, be meshes, sources distinct and exclude the target); sources are merged into the target and removed, keeping the target's `lm_object_id`.
- **CI has no Blender**: `blender_real.rs`/`blender_ops_real.rs` skip there; the LM-007 real-Blender acceptance evidence necessarily comes from this local environment (recorded in `07`/`08`).
- **Limitation**: only Blender 5.3.0 tested (as in LM-006); older versions untested. No `BackendAdapter` registry wiring or specialized generators — later assignments (documented in `docs/blender-setup.md` §9).

## Handoff

Read `assignment.md` and this plan. Dependencies (LM-006) are satisfied. Update this file throughout the task, especially before context compaction or stopping.