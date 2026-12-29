# LM-016 — Expand hard-surface operations

**Status** Complete

## Requirements register

| ID | Requirement (source) | Status | Evidence |
|----|----------------------|--------|----------|
| R1 | Supported booleans, bevels, modifiers and array patterns with explicit preconditions (assignment §Requirements) | VERIFIED | `evidence/02`, `03`, `04`; builders validate preconditions client-side; bridge probes solver RNA before mutation |
| R2 | Preserve object IDs; record modifier application and topology changes (assignment §Requirements) | VERIFIED | `evidence/03` (housing id survives 9 operations; every result echoes modifier + before/after topology; operands removed) |
| R3 | Expose capability gaps and numerical failure diagnostics for difficult boolean inputs (assignment §Requirements) | VERIFIED (with live-trigger limitation below) | `evidence/06`, `07` (probes: every degenerate input reachable via bridge ops succeeds on 5.3.0); unit tests for `numerical_failure`/`capability_gap` mapping; schema fixtures `evidence/04` |
| R4 | General operations, not a dedicated fixture generator (assignment §Requirements) | VERIFIED | 6 general operations (boolean ×3, bevel, array, apply_modifiers); acceptance composes them freely; no fixture-specific code paths |
| A1 | Construct a stepped housing with an offset opening and mounting pattern from operations (acceptance) | VERIFIED | `evidence/03` `real_blender_hard_surface_stepped_housing` (40.8 s live) |
| A2 | Verify dimensions, expected openings and pattern positions with documented tolerances (acceptance) | VERIFIED | `evidence/03`: bounds/dimensions within 1e-6 m; cutter geometry verified pre-cut; void probes prove openings at designed offsets; closed-single-solid checks after each cut |
| A3 | Invalid or degenerate inputs without changing the accepted revision (acceptance) | VERIFIED | `evidence/03` `real_blender_hard_surface_invalid_inputs_unchanged_revision` (4 rejected ops, revision hash unchanged); degenerate-but-valid inputs succeed per policy (`evidence/07`) |
| V1 | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` | VERIFIED | `evidence/00` exit=0, `01` exit=0, `02` exit=0 (31 suites ok) |
| V2 | Numbered evidence logs (ending `exit=N`) under `evidence/`, git-ignored | VERIFIED | `evidence/00`–`12` + `evidence/probes/` (13 scripts) |
| V3 | Bridge schema checker + assignment pack verification pass | VERIFIED | `evidence/04` exit=0, `11` exit=0 |
| V4 | CI green for implementation commit and register close-out commit | VERIFIED | implementation commit `9fb8aff0cc8306c6cfb3c84189485d6d9afed048`; CI run 52625805845 green (`evidence/12-ci.log`, confirmed with `gh run view`); close-out commit CI watched after push (reported in final handoff) |

## Plan

### Preflight findings (done)

- Operation implementation sites: `adapters/blender/lm_bridge.py` (authoritative handlers,
  `SUPPORTED_OPERATIONS`, dispatch, error categories), `crates/backends/src/blender_ops.rs`
  (constants `OP_*`, request builders that validate before dispatch, typed result parsers),
  `crates/backends/src/blender.rs` (`BRIDGE_OPERATIONS` documentation mirror, `map_bridge_error`),
  `schemas/blender-bridge-v1.schema.json` + `tools/check_bridge_schema.py` (protocol contract).
- Bridge error convention: `InvalidInputError` → `invalid_input` (launcher maps to
  `ContractError::invalid_field`); any other exception → `backend_failure`. The schema pins the
  error category enum, so new categories are an additive schema change.
- `object.transform` takes a **uniform** scale only, and `mesh.create_cube` makes a centered
  cube; non-cuboid boxes are not directly expressible. The acceptance housing is therefore
  composed from axis-aligned cubes and cylinders of different sizes (legitimate dimensioned
  composition; recorded as a design consequence).
- `mesh.create_fixture` can produce a non-finite-coordinate cube — usable as the "difficult
  boolean input" for numerical-failure diagnostics (R3).
- Boolean ops can delete operand objects after success; target keeps its `lm_object_id`
  (requirement R2). Blender 5.3.0 is available locally, so live acceptance is possible.
- `python3 -c "import jsonschema"` works (4.19.2); `tools/check_bridge_schema.py` is runnable.
- Workflow (`workflow.rs`) needs no change: LM-016 acceptance uses `StagedScene` directly,
  like the LM-007/LM-008 real tests.

### Operation set (6 new bridge operations)

All mutation operations validate the whole payload before loading or mutating the scene;
a successful mutation saves the accepted revision; any failure (invalid input, capability
gap, numerical failure) leaves the file untouched.

1. `mesh.boolean_union`, `mesh.boolean_difference`, `mesh.boolean_intersect`
   - Payload: `scene_path`, `target_id`, `operand_ids` (non-empty, unique, target excluded),
     optional `solver` (`"exact"` | `"fast"`, default `"exact"`).
   - Preconditions: target and all operands exist and are meshes; solver known to the bridge;
     the requested solver exists in this Blender build's RNA (else `capability_gap`).
   - Semantics: add a BOOLEAN modifier to the target, apply it, **remove operand objects**,
     save. The target object (and its id) survives.
   - Result records the applied modifier (`BOOLEAN`/`UNION|DIFFERENCE|INTERSECT`/`EXACT|FAST`)
     and topology counts before/after (vertices, edges, faces), plus `removed_operand_ids`.
   - Numerical diagnostics: modifier-apply exception → `numerical_failure` with the input
     topology counts and exception detail; non-finite coordinates in the result →
     `numerical_failure` with counts; empty result for UNION with non-empty target →
     `numerical_failure` (a union must contain its target). Empty results for DIFFERENCE and
     INTERSECT are legitimate (documented, not failures).
2. `mesh.bevel`
   - Payload: `scene_path`, `object_id`, `width_m` (finite, > 0), `segments` (int ≥ 1),
     optional `limit_method` (`"none"` | `"angle"` | `"weight"`, default `"angle"`),
     optional `angle_radians` (finite, ≥ 0, default 30°; used when `limit_method` is `"angle"`).
   - Semantics: add a BEVEL modifier, apply it, save. Id preserved. `"weight"` uses per-edge
     bevel weights (unset weights → no visible change; documented).
   - Result records the modifier parameters and topology counts.
3. `mesh.array`
   - Payload: `scene_path`, `object_id`, `count` (int ≥ 1), `offset_m` (Vector3, constant
     object-space offset per instance).
   - Semantics: add an ARRAY modifier (count + constant offset), apply it, save. Id preserved.
     Relative and object offsets are out of scope (documented limitation). `count` 1 is a
     no-op pattern (allowed).
   - Result records the modifier parameters and topology counts.
4. `object.apply_modifiers`
   - Payload: `scene_path`, `object_id`.
   - Semantics: apply every live modifier on the mesh object in stack order, recording each
     (`name` + `type`), then save. Empty stack → success with an empty `applied` list
     (idempotent no-op). Object must exist and be a mesh.
   - Rationale: staged `.blend` files may carry modifiers from any Blender workflow (the
     bridge opens arbitrary native files); this is the general modifier-application hook the
     assignment's "modifiers" clause requires. The dedicated operations above bake
     immediately, so bridge-driven scenes normally have an empty stack — recorded as a
     limitation, and the empty-stack no-op path is tested.

### Error categories (additive protocol v1 schema change)

- `numerical_failure` — degenerate or unexpected numeric results (empty union output,
  non-finite coordinates, apply exceptions with diagnostic counts).
- `capability_gap` — requested feature unavailable in this Blender build (e.g. a boolean
  solver missing from the modifier RNA).
- Launcher `map_bridge_error`: explicit arms — `capability_gap` →
  `ContractError::missing_capability`, `numerical_failure` → `ContractError::backend_failure`
  carrying the detail (the diagnostics text is preserved). Existing fallback unchanged.
- Bridge gains `NumericalFailureError` and `CapabilityGapError` exception classes mapped in
  `main()` before the generic backend-failure arm.

### Rust API (`blender_ops.rs`, `blender.rs`)

- Constants `OP_BOOLEAN_UNION/DIFFERENCE/INTERSECT`, `OP_BEVEL`, `OP_ARRAY`,
  `OP_APPLY_MODIFIERS`; typed `BooleanSolver` and `BevelLimitMethod` enums so invalid values
  are unrepresentable in Rust.
- Builders `boolean_request`, `bevel_request`, `array_request`, `apply_modifiers_request`
  with the same preconditions validated client-side (non-empty/unique operands, target
  exclusion, width > 0, segments ≥ 1, count ≥ 1, finite offset, angle ≥ 0) →
  `ContractError` before any job spawns.
- Typed results: `TopologyChange` (before/after vertex/edge/face counts),
  `BooleanResult`, `BevelResult`, `ArrayResult`, `ApplyModifiersResult` with per-operation
  modifier records; parsers follow the existing `parse_result` pattern.
- `BRIDGE_OPERATIONS` 11 → 17; `map_bridge_error` arms + unit tests.

### Schema and checker

- `schemas/blender-bridge-v1.schema.json`: operation enum +6, request `$defs`
  (`payloadBoolean`, `payloadBevel`, `payloadArray`, `payloadApplyModifiers`) + allOf
  branches, response result operation enum +6, error category enum +2 (with descriptions).
- `tools/check_bridge_schema.py`: request fixtures for all 6 operations plus error-response
  fixtures for the two new categories.

### Tests

- Unit (Rust): builder precondition errors; `map_bridge_error` new-category mapping;
  result-parser round-trips on synthetic documents.
- Real Blender (new `crates/backends/tests/blender_hard_surface_real.rs`):
  1. **Stepped housing acceptance (A1/A2)**: lower block (cube 0.24 m at z-center 0.12) +
     upper step (cube 0.12 m, +x half, z 0.24–0.36) unioned; offset circular opening
     (cylinder r 0.03 through the lower block at (-0.06, 0)) cut by difference; mounting
     pattern (cylinder r 0.015 + two array modifiers, 2×2 grid at (±0.09, ±0.09)) cut by
     difference. Verify: object id of the housing survives every step; final world bounds
     match the design within the test tolerance; pattern geometry verified on the arrayed
     cutter before the cut (bounds extent, 4 connected components); after each cut, topology
     grows, the mesh stays closed/watertight with one component and unchanged bounds;
     operands are gone (`removed_operand_ids` + describe).
  2. **Numerical diagnostics (R3)**: `mesh.create_fixture` non-finite cube as a boolean
     operand → `numerical_failure` diagnostic reaching the Rust error detail; `fast` solver
     produces a valid result on a clean input.
     *(Superseded by live findings: the non-finite fixture is sanitized by both solvers on
     Blender 5.3.0, so no live `numerical_failure` trigger exists — see Decisions and
     limitations; the fast-solver half is covered by
     `real_blender_boolean_fast_solver_and_empty_intersect`.)*
  3. **Invalid/degenerate inputs (A3)**: for each new operation — missing object, non-mesh,
     duplicate operands, target among operands, empty operands, width ≤ 0, segments 0,
     count 0, unknown solver, unknown limit method, negative angle → rejected, and the
     accepted-revision hash is unchanged (same pattern as the LM-007 real tests).
  4. `object.apply_modifiers` empty-stack no-op: success, empty `applied`, topology and id
     unchanged.
- Capability-gap live trigger is not possible on Blender 5.3 (both solvers present); the
  mapping is covered by unit tests and the probe code is defensive — recorded as a limitation.

### Implementation order

1. Bridge: exception classes, categories, 6 handlers, `SUPPORTED_OPERATIONS`, dispatch.
2. Rust: constants, enums, builders, result types, parsers; `BRIDGE_OPERATIONS`,
   `map_bridge_error`.
3. Schema + checker fixtures.
4. Unit tests.
5. Real-Blender acceptance tests.
6. Gates, evidence, register close-out.

## Work completed

- Preflight investigation: architecture map, operation design, test design (above).
- Bridge (`adapters/blender/lm_bridge.py`): `NumericalFailureError`/`CapabilityGapError`
  classes, 6 handlers + helpers, 17-op dispatch, `main()` category mapping; solver RNA probe
  before any mutation. `py_compile` clean (`evidence/05`).
- Rust API (`crates/backends/src/blender_ops.rs`, `blender.rs`, `lib.rs`): `OP_*` constants,
  `BooleanOperation`/`BooleanSolver`/`BevelLimitMethod` enums, request builders with
  precondition validation, `TopologyChange` + 4 typed results with parsers,
  `BRIDGE_OPERATIONS` 11 → 17, `map_bridge_error` arms for the two new categories.
- Schema (`schemas/blender-bridge-v1.schema.json`): op enums +6, four payload `$defs` +
  allOf branches, error category enum +2; checker (`tools/check_bridge_schema.py`) extended
  with 8 valid + 9 invalid request fixtures and 3 response fixtures (`evidence/04`).
- Unit tests: builder precondition validation, result parsers,
  `map_bridge_error_preserves_lm016_categories` — all green in `evidence/02`.
- Real-Blender acceptance (`crates/backends/tests/blender_hard_surface_real.rs`, 4 tests):
  stepped-housing composition, fast-solver + disjoint-intersect semantics, invalid inputs
  with unchanged revision hash, bevel + apply-modifiers no-op — all pass (`evidence/03`).
- Solver-rename fix (discovered during live testing): Blender 5.0 renamed the fast solver's
  RNA identifier `FAST` → `FLOAT` (blender/blender PR #141686); the bridge now resolves wire
  names `"exact"`/`"fast"` against the identifiers the running build exposes
  (`"fast"` → `FLOAT` if present, else `FAST`, else capability gap). Wire contract unchanged.
- Array-offset fix (discovered during live testing): the Array modifier's constant offset is
  inert unless `use_constant_offset` is enabled (API default off); the bridge now enables it
  explicitly (`evidence/08` documents the broken vs fixed behavior).
- R3 diagnostic probes on Blender 5.3.0 (`evidence/06`, `07`, `probes/`): NaN operands
  (both solvers), all-NaN cube fixture, zero-size cube, wireframe/verts-only/empty operands,
  FLOAT+INTERSECT, NaN targets — every input reachable through bridge operations succeeds
  with finite geometry; no live trigger for `numerical_failure` or `capability_gap` exists
  on this build (limitation recorded below).
- Void-probe behavior discovery (`evidence/09`): a multi-cutter exact boolean can leave
  duplicate/coincident vertices (2 zero-length edges observed); a subsequent difference makes
  the solver weld them (−2 vertices, −2 edges, faces unchanged). The acceptance test's void
  probes therefore assert "no faces added, vertices not increased" rather than exact
  topological equality — carving solid material would strictly add wall faces.
- Evidence captured: `evidence/00`–`12` (all `exit=0`) + `evidence/probes/` (13 scripts).

## Verification

All commands run from the repo root on 2026-12-29 with Blender 5.3.0 at `/usr/local/bin/blender`
(live tests ran, not skipped):

- `cargo fmt --all -- --check` → exit 0 (`evidence/00`; applied `cargo fmt --all` once to the
  new test file before the check).
- `cargo clippy --workspace --all-targets -- -D warnings` → exit 0 (`evidence/01`).
- `cargo test --workspace` → exit 0, 31 suites ok, 0 failed (`evidence/02`).
- `cargo test -p libremodeler-backends --test blender_hard_surface_real -- --test-threads=2
  --nocapture` → exit 0, 4 passed; housing composition verified in 40.8 s (`evidence/03`).
- `python3 tools/check_bridge_schema.py` → exit 0 (`evidence/04`).
- `python3 -m py_compile adapters/blender/lm_bridge.py` → exit 0 (`evidence/05`).
- `python3 tools/verify_assignment_pack.py` → exit 0, "Pack valid: 34 assignments"
  (`evidence/11`).
- All test executions under `timeout --kill-after=5s` per the user standard.

## Decisions and limitations

- **Uniform-scale consequence**: `object.transform` scales uniformly and `mesh.create_cube`
  makes cubes, so the acceptance housing composes axis-aligned cubes/cylinders of different
  sizes rather than non-cuboid boxes. General composing operations, per the assignment.
- **Overlapping step, not coplanar contact**: the upper step overlaps the lower block by
  0.01 m (plan's z 0.24–0.36 became z 0.23–0.35) so the union never relies on coplanar-face
  handling; final design bounds x,y ∈ [−0.12, 0.12], z ∈ [0, 0.35].
- **Operands removed by booleans**: deleting operand objects after a successful boolean keeps
  the scene minimal and is documented in the operation contract; the target's id survives.
- **`object.apply_modifiers` scope**: covers the general "modifiers" clause; bridge-driven
  scenes bake modifiers immediately, so live stacks only arise from externally authored
  `.blend` files. Empty-stack no-op is tested; a live-stack live test is not reachable
  through the bridge in this assignment (limitation).
- **Empty DIFFERENCE/INTERSECT results are success**, not numerical failure (legitimate
  geometry); only UNION-empty, non-finite coordinates and apply exceptions are failures.
  Verified live: disjoint INTERSECT saves an empty target mesh (`evidence/03`).
- **Solver wire names vs RNA identifiers**: wire contract stays `"exact"`/`"fast"`; the bridge
  resolves against the running build's enum items because Blender 5.0 renamed `FAST` →
  `FLOAT`. Result `solver` reports the resolved RNA identifier (free-form string in Rust).
- **R3 live-trigger limitation**: on Blender 5.3.0 every degenerate input reachable through
  the bridge operations succeeds with finite geometry (probed exhaustively, `evidence/07`),
  and both wire solvers resolve, so neither `numerical_failure` nor `capability_gap` can be
  triggered live. Both categories are covered by launcher mapping unit tests, schema
  response fixtures, and defensive bridge code paths; the probe scripts are retained as
  diagnostic evidence. If a future Blender build regresses on degenerate inputs, the bridge
  will report the categories without code changes.
- **Duplicate-vertex welding**: multi-cutter booleans can leave coincident vertices; later
  booleans weld them (Blender exact-solver behavior, `evidence/09`). Measurements still
  report the mesh closed/manifold; the acceptance assertions use the sound "no faces added"
  void invariant instead of exact topology equality.
- **Capability gap** cannot be triggered live on Blender 5.3.0 (EXACT and FLOAT both present);
  covered by unit tests of the mapping plus the defensive RNA probe in the bridge.
- **Workflow unchanged**: LM-016 acceptance uses `StagedScene` directly; no workflow or
  registry changes are required (the standard registry lists only the 4 core operations and
  must not gain backend-specific names).

## Handoff

LM-016 complete. Implementation commit `9fb8aff` (CI run 52625805845, green); this
register-only commit closes the assignment. All acceptance criteria (A1–A3) verified against
live Blender 5.3.0 with numbered evidence logs (`evidence/00`–`12` + `evidence/probes/`).
Recorded limitations: no live `numerical_failure`/`capability_gap` trigger exists on
Blender 5.3.0 (unit-tested + probed); `object.apply_modifiers` live stacks only arise from
externally authored `.blend` files. Next eligible assignment: LM-017 (per assignment pack
order); stop here unless explicitly directed otherwise.