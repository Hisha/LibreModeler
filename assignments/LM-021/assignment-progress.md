# LM-021 — Progress

**Status** Complete (implementation `db1ebd4`, CI run 52753427896 green; register close-out `0ca868a`, CI run 52753630032 green)

## Plan

Read `assignment.md`, `DESIGN.md` 7.4 (scene/asset representation: record
conversions, losses, ownership; never assume a lossless round trip), 8.1
(adapter contract: "exporting supported formats with conversion warnings"),
8.2 (Blender first), 10.1/10.2 (deliverable evidence: export existence,
re-import checks, units, missing dependencies; documented tolerances),
11.1/11.2 (`exports/` layout dir; "export to new paths by default unless
overwrite is authorized"), and 15 M4 exit evidence. Dependency evidence
checked: LM-010 complete (deterministic vertical slice, run reports),
LM-019 complete (`192736c`/`c22017b`: material intent, safe image
resolution, `material.assign`, material revisions), LM-020 complete
(`9109de4`/`f73934b`: UV unwrap/validate, `require_uvs`, texture
dependency tracking, bake-capability boundary).

**glTF capability probes** (real Blender 5.3.0, headless
`--background --factory-startup`; probe scripts kept out of the repo as
probe evidence, `/tmp/opencode/lm021-probe/`):

- `bpy.ops.export_scene.gltf(filepath=..., export_format='GLB')` works
  headless; `bpy.ops.import_scene.gltf(filepath=...)` works headless.
- Round-trip fidelity (2 m cube + material): dimensions exact
  (2.0×2.0×2.0), vertex count exact (24), **quads triangulate**
  (6 quads → 12 triangles — a known loss to record), UV layer preserved
  ("UVMap", TEXCOORD_0), material name preserved, `baseColorFactor` /
  `roughnessFactor` / `metallicFactor` preserved within float32
  quantization.
- Textured fixture (plane, albedo sRGB + normal Non-Color images): both
  images embedded in the GLB (mimeType preserved), `baseColorTexture` +
  `normalTexture` wired, re-import rebuilds the Principled BSDF, both
  image nodes with **color spaces preserved** (sRGB / Non-Color), images
  packed, sizes preserved, NormalMap node recreated.
- glTF is Y-up; the exporter/importer convert transparently (node matrix
  null for identity fixtures; dimensions round-trip exactly). Units:
  glTF spec is meters; our fixtures are meters (scale_length 1.0).
- **Blender's exporter silently overwrites** an existing target file
  (probe re-export succeeded) → the bridge must enforce the new-path /
  no-overwrite policy itself (LM021-R4).
- `health` reports `capabilities = SUPPORTED_OPERATIONS`, so new ops are
  advertised automatically; format advertising = the tested-format set
  enforced by `asset.export` (only `glb`), everything else fails with
  `capability_gap`.
- RNA defaults were not readable via the probe API → the bridge passes
  **every relevant exporter parameter explicitly** (deterministic
  contract, no reliance on defaults).

Work sequence:

1. ✔ Baseline `cargo test --workspace` on the clean tree at `f73934b`
   (evidence `00-baseline.log`).
2. **Core delivery report** (new module `crates/core/src/asset_delivery.rs`):
   typed evidence with three distinguished sections — `NativeSourceEvidence`
   (scene path + sha256, per-object measurements before export),
   `ExportEvidence` (format, path, sha256, byte size, glTF version +
   generator, per-object export facts, embedded images, `ConversionRecord`
   list) and `ReimportEvidence` (isolated-workspace measurements) — plus
   `RoundTripComparison` (per-object check outcomes with documented
   tolerances) and `DeliveryReport` combining them. `ConversionRecord`
   aspects: `units`, `axes`, `materials`, `dependencies`, `geometry`,
   each with `lossy: bool` + note. Documented tolerances (DESIGN 10.2):
   counts exact; dimensions ≤ 1e-4 m absolute; color/roughness/metallic
   factors ≤ 1e-3 per channel (float32 quantization); native triangles
   (Σ per-face `verts−2`) compared against re-imported polygon count.
   JSON serde + validation; unit tests.
3. **Bridge operations** (`adapters/blender/lm_bridge.py`, 21st + 22nd,
   appended after `mesh.uv_validate`):
   - `asset.export`: payload `{scene_path, object_ids?, format,
     target_path, overwrite?}`. Format gate: only the tested set
     `{glb}` → anything else raises `CapabilityGapError` ("advertise
     other formats only when tested"). Target policy: existing target +
     `overwrite` not true → `InvalidInputError` (new path by default);
     target == native scene path → rejected (native protection).
     Atomic no-overwrite write: export to a unique temp file in the
     target's directory, then `os.link` to the target (fails EEXIST if
     it appeared), then unlink the temp — single-writer stages keep this
     race-free by construction. The native `.blend` is **never saved**
     (export is read-only against it). Explicit exporter parameters
     (no defaults relied on): `export_format='GLB'`, `export_apply=True`
     (modifier stacks applied — history loss recorded), `export_yup=True`
     (Z-up→Y-up recorded), `export_texcoords=True`, `export_normals=True`,
     `export_tangents=False`, `export_materials='EXPORT'`,
     `export_image_format='AUTO'`, cameras/lights/animations/skins/morph/
     GN/draco/meshopt/compressed-images all False, `export_extras=False`
     (internal tracking ids stay out of deliverables),
     `check_existing=False` (the bridge enforces its own policy),
     `use_selection` when `object_ids` given (tracked ids; unknown id →
     invalid_input). Result facts: byte size, sha256, glTF version +
     generator, scene unit facts (`system`, `scale_length`, `length_unit`),
     per-object `{object_id, name, vertices, faces, loops, dimensions_m,
     uv_layers}`, materials `{name, images: [{name, mime, source_path,
     colorspace}]}`, warnings (e.g. object without UV layer).
   - `asset.reimport`: payload `{glb_path}`. **Isolated workspace**: a
     fresh bridge process (factory startup), the handler first removes
     every object/datablock from the startup scene (the native file is
     never loaded — no `scene_path` in the payload), imports the GLB, and
     measures the created objects: name, vertices/edges/polygons/loops,
     triangles (Σ `verts−2`), dimensions, world bounds, UV layers,
     material slots `{name, base_color, roughness, metallic, images:
     [{name, colorspace, size, packed}]}`. Read-only (`saved=false`),
     like `mesh.uv_validate`.
4. **Rust side** (`crates/backends/src/blender_ops.rs`): `OP_ASSET_EXPORT`
   / `OP_ASSET_REIMPORT`, request builders (format token validated against
   the tested set before spawning; target path absolute; `object_ids`
   tokens), typed results (`AssetExportResult`, `AssetReimportResult` +
   sub-structs) and parsers, `BRIDGE_OPERATIONS` → `[&str; 22]`; builder
   unit tests (pre-spawn validation), parser unit tests.
5. **Schema + checker battery**: operation enums (request + response) +=
   2; `$defs` `payloadAssetExport` / `payloadAssetReimport` + allOf
   entries; response samples; valid/invalid battery cases (unsupported
   format shape, relative target path, non-boolean overwrite, missing
   glb_path, unknown payload fields).
6. **Real-Blender acceptance suite**
   `crates/backends/tests/export_real.rs` (LM-019/020 harness pattern;
   original PNG fixtures via the hand-rolled encoder):
   - **A1 round trip**: textured fixture (plane or cube + `mesh.uv_unwrap`
     + `material.assign` with albedo sRGB + normal Non-Color,
     `require_uvs=true`) → snapshot native evidence (`mesh.inspect` +
     `scene.describe` + native file hash) → `asset.export` to a fresh
     path → `asset.reimport` in a fresh process → compare dimensions,
     counts (triangulation-aware), UV preservation, material name, image
     color spaces, base-color factor; assert the native `.blend` hash is
     unchanged; assemble a `DeliveryReport`, write it to a fresh path,
     and assert the three evidence sections are distinguished and the
     comparison passes.
   - **A2 failures**: unsupported format (`stl`) → `capability_gap`,
     nothing written; existing target + default policy → `invalid_input`,
     sentinel content intact, native unchanged; `overwrite=true` →
     succeeds (documented opt-in); target == scene path → rejected.
   - **A3 report shape**: the written report JSON distinguishes
     `native`, `export`, `reimport` (+ `comparison`) with the recorded
     hashes/measurements.
7. **Docs**: new `docs/export.md` (normative: tested formats and the
   advertise-when-tested rule, conversion records — units, axes,
   materials, dependencies, losses — isolation model, new-path/overwrite
   policy, tolerances, bake-boundary interaction) + cross-links from
   `docs/materials.md` / `docs/uv.md`.
8. Gates (`fmt`, `clippy -D warnings`, `cargo test --workspace`, targeted
   tests, bridge schema check, bridge `py_compile`, pack verify) with
   numbered evidence logs; copy the small generated fixture artifacts
   (GLB + report JSON) into `evidence/`; two-commit close-out
   (implementation → push → CI green → register-only commit citing the CI
   run id → push); report and stop.

Design decisions (routine, within the design):

- **Two bridge ops, not a `BackendAdapter::export` implementation**: the
  Blender backend in this repo is driven through `StagedScene` + bridge
  requests (LM-010…LM-020 pattern); the core `BackendAdapter::export`
  trait method (LM-004) stays as the engine-agnostic contract the mock
  implements. The bridge ops are namespaced asset-delivery operations
  with their own schemas, exactly as LM-016 prescribes.
- **Format gate in the bridge**: "advertise other formats only when
  tested" is enforced at runtime — `asset.export` accepts only `glb`
  (tested on Blender 5.3.0) and answers `capability_gap` for `fbx`/`stl`/
  `step`/anything else; `docs/export.md` states the tested set. No
  FBX/STL/STEP code (scope boundary).
- **Atomic no-overwrite via temp + hard link**: Blender's exporter
  overwrites silently (probe), so the bridge exports to a unique temp
  file and `os.link`s it into place — EEXIST becomes a structured
  `invalid_input` error even under a race. `overwrite=true` is the
  explicit authorization DESIGN 11.2 requires.
- **Isolation by process boundary**: re-import runs in a fresh factory-
  startup Blender process that never loads the native file; the handler
  first clears the startup scene. That is the strongest isolation this
  harness offers without a second machine/user account (documented
  limitation, DESIGN 8.2 "document limitations of isolation").
- **Comparison tolerances are documented constants** (counts exact,
  1e-4 m dimensions, 1e-3 color factors) — DESIGN 10.2 requires defaults
  tied to the task type, not invented precision; triangulation-aware
  face counting avoids a false loss report.
- **Conversion records are facts + design constants**: the bridge reports
  observable facts (units, embedded images, applied modifiers, UV
  presence); the Rust side assembles `ConversionRecord`s (units m→m
  lossless; axes Z-up→Y-up lossless via exporter; materials Principled→
  metallic-roughness lossy for procedural graphs — bake boundary from
  LM-020; dependencies external file→embedded lossless for PNG/AUTO;
  geometry quads→triangles lossy; modifier history applied lossy).
- **Report assembly lives in the caller (tests/workflow)**, core provides
  typed `DeliveryReport` + validation: no project-store coupling needed
  for LM-021 (LM-020's `collect_project_textures` remains the
  project-level dependency surface).

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| LM021-R1a | Requirements 1 | GLB export implemented and exercised on real Blender | Bridge `asset.export` + real-Blender suite round trip | GLB written with mesh/material/texture content; tests green on Blender 5.3.0 | GLB written (2792 bytes, sha256 020dd21a…617b) with embedded images; round-trip test green on 5.3.0 | `14-export-real-final.log` | PASS |
| LM021-R1b | Requirements 1 | Other formats advertised only when tested | Format gate in bridge (`capability_gap` for non-tested) + docs; real test with `stl` | only `glb` accepted; others structured capability-gap errors | `stl` refused with `MissingCapability`; `TESTED_EXPORT_FORMATS = ["glb"]` in bridge and Rust builder | `14-export-real-final.log` | PASS |
| LM021-R2a | Requirements 2 | Units and axes conversions recorded | `ConversionRecord` aspects in report; bridge returns unit facts | units (m→m) + axes (Z-up→Y-up) recorded with lossy flags | both aspects recorded (units lossless, axes lossless via exporter); unit facts (`system`, `scale_length`, `length_unit`) in export result | `14-export-real-final.log` (`artifact-delivery-report.json` shape) | PASS |
| LM021-R2b | Requirements 2 | Material and dependency conversions recorded | Report conversion records + embedded-image facts (name, mime, source path, color space) | material + dependency conversions recorded | material (Principled→metallic-roughness, lossy for procedural) and dependency (external→embedded, lossless) records present; image facts (mime, source path, color space) in evidence | `14-export-real-final.log` | PASS |
| LM021-R2c | Requirements 2 | Known losses recorded | Conversion records: triangulation, modifier history applied, procedural-material bake boundary (LM-020) | losses recorded, never assumed lossless | quads→triangles + modifier history recorded lossy; bake boundary documented in `docs/export.md`; node-driven factor semantics documented | `14-export-real-final.log`, `docs/export.md` §5 | PASS |
| LM021-R3a | Requirements 3 | Re-import into an isolated workspace | `asset.reimport` in a fresh factory-startup process; native file never loaded | isolated import; native untouched | fresh factory-startup process; startup datablocks cleared; native `.blend` hash unchanged after every test | `14-export-real-final.log` | PASS |
| LM021-R3b | Requirements 3 | Geometry checks on re-import | Comparison: counts (triangulation-aware), dimensions, bounds within documented tolerances | checks pass on the fixture; mismatches would fail | dimensions exact within 1e-4 m; triangulated face count exact (native Σ(verts−2) == re-imported faces) | `14-export-real-final.log` | PASS |
| LM021-R3c | Requirements 3 | Material checks on re-import | Comparison: material name, base color/roughness/metallic factors, image color spaces, UV layers | checks pass on the fixture | name/factors/color spaces/UV layer count all pass; node-driven inputs compared as "no portable constant" (None/None), presence mismatch fails — unit-tested | `14-export-real-final.log`, `17-core-asset-delivery.log` | PASS |
| LM021-R4a | Requirements 4 | Outputs written to new paths by default | Bridge target policy + atomic temp/link; real tests: existing target refused, `overwrite=true` opt-in works | default never overwrites; explicit authorization required | existing target + default → `InvalidInput`, sentinel intact; `overwrite=true` replaces via os.replace; temp+hard-link placement (EEXIST refusal) | `14-export-real-final.log` | PASS |
| LM021-R4b | Requirements 4 | Native source files preserved | Export/re-import are read-only against the `.blend`; real tests assert native hash unchanged | native hash identical after export + re-import | native hash asserted unchanged after export and after re-import in every test | `14-export-real-final.log` | PASS |
| LM021-A1 | Acceptance 1 | Round-trip an original textured fixture; compare supported measurements | Real suite: unwrap + material.assign (2 images) → export → reimport → compare | all compared checks pass; native preserved | all checks pass (dimensions, triangulated counts, UV, material name, color spaces, factors); native preserved | `14-export-real-final.log` | PASS |
| LM021-A2 | Acceptance 2 | Unsupported features and failed exports without overwriting existing files | Real suite: `stl` rejected, existing-target refused (sentinel intact), target==scene rejected | no existing file overwritten on any failure path | all failure paths refused with structured errors; sentinel content and native file byte-identical; no stray `.lm-export-*` temps | `14-export-real-final.log` | PASS |
| LM021-A3 | Acceptance 3 | Reports distinguish native source, export and re-import evidence | Real suite: `DeliveryReport` JSON written; sections `native`/`export`/`reimport`/`comparison` asserted distinct with correct content | three evidence sections distinguishable | report JSON (4284 bytes, sha256 3da6f408…058f) distinguishes all four sections; JSON round trip asserted | `14-export-real-final.log` | PASS |
| LM021-S1 | Scope boundaries | FBX, STL and STEP require separate capability/fidelity evaluation | Inspection: no FBX/STL/STEP implementation or advertisement; docs state the boundary | boundary honored | no FBX/STL/STEP code; gate refuses them at runtime; `docs/export.md` states the boundary | inspection, `14-export-real-final.log` | PASS |
| LM021-V1 | Verification | `cargo fmt --all -- --check` | evidence log with `exit=N` | exit=0 | exit=0 (post-fmt) | `06-fmt.log`, `11-fmt-final.log`, `15-fmt-confirm.log` | PASS |
| LM021-V2 | Verification | `cargo clippy --workspace --all-targets -- -D warnings` | evidence log with `exit=N` | exit=0 | exit=0 after fixing collapsible-if/useless-conversion/assertion-on-const lints | `09-clippy.log` (failed attempts `07`, `08`) | PASS |
| LM021-V3 | Verification | `cargo test --workspace` | evidence log with `exit=N`; 0 failed | exit=0; 0 failed | exit=0; 619 passed / 0 failed (baseline 605 + 14 new) | `10-workspace-tests.log` | PASS |
| LM021-V4 | Verification | Targeted tests: core asset_delivery suite, backends `export_real` suite, bridge schema check, bridge `py_compile` | evidence logs with `exit=N` | all green | core 7/7; export_real 4/4 on Blender 5.3.0; schema battery PASSED; py_compile OK | `17-core-asset-delivery.log`, `14-export-real-final.log`, `12-schema-battery.log`, `16-bridge-pycompile.log` | PASS |
| LM021-V5 | Verification | Assignment pack verify (`tools/verify_assignment_pack.py`) | evidence log with `exit=N` | exit=0 | exit=0; 34 assignments, ordered dependencies, design checksum valid | `13-assignment-pack.log` | PASS |
| LM021-V6 | Verification | CI green for implementation commit and register close-out commit | `gh run watch`/`gh run view`; evidence log citing run ids | both commits CI-green | Implementation commit `db1ebd4`: run 52753427896 success (Rust checks Ubuntu, 47 s, all steps green; `gh run view` conclusion=success). Register close-out commit `0ca868a`: run 52753630032 success (conclusion=success; appended to `evidence/18-ci.log` after completion — a commit cannot cite its own run id). Both `gh run watch --exit-status` clean | `18-ci.log` | PASS |

## Work completed

- Plan + requirements register (this file); glTF capability probes recorded above.
- Core `asset_delivery.rs`: typed `NativeSourceEvidence` / `ExportEvidence` /
  `ReimportEvidence`, `ConversionRecord` (units/axes/materials/dependencies/
  geometry, each with lossy flag), `RoundTripComparison` with documented
  tolerances, `DeliveryReport` + JSON serde + validation; 7 unit tests
  including node-driven factor semantics (None/None passes as "no portable
  constant", presence mismatch fails).
- Bridge ops `asset.export` (21st) and `asset.reimport` (22nd) in
  `adapters/blender/lm_bridge.py`: format gate, new-path/overwrite policy
  with atomic temp+hard-link placement (exporter extension-appending probe:
  temp suffix `.glb`), explicit exporter parameters, isolated
  factory-startup re-import with startup-scene clearing, native material
  facts read the way the exporter consumes them.
- Rust: `OP_ASSET_EXPORT` / `OP_ASSET_REIMPORT` builders, typed results,
  parsers, `TESTED_EXPORT_FORMATS`, `BRIDGE_OPERATIONS` → 22; schema +
  checker battery extended; `docs/export.md` normative doc + cross-links
  from `materials.md` / `uv.md`.
- Real-Blender acceptance suite `crates/backends/tests/export_real.rs`
  (A1 round trip, A2 failure/overwrite paths, A3 report shape, tolerance
  constants test) — 4/4 green on Blender 5.3.0.

## Verification

- Baseline `cargo test --workspace` at `f73934b`: 605 passed (`00-baseline.log`).
- Final gates, all `exit=0`: fmt (`06`, `11`, `15`), clippy `-D warnings`
  (`09`), workspace tests 619/0 (`10`), schema battery (`12`), pack verify
  (`13`), py_compile (`16`), core asset_delivery 7/7 (`17`), export_real
  4/4 on Blender 5.3.0 (`14`, with artifact hash pins).
- Failed intermediate runs kept as evidence: `01`–`03` (exporter temp-file
  extension appending), `02` (node-driven base-color default comparison),
  `05`/`07`/`08` (fmt diff, clippy lints) — each root-caused and fixed
  before the green runs.

## Decisions and limitations

- See the plan's design-decision list.
- **Node-driven material factors** (new, probe-driven): when a Principled
  input is linked to a node, the glTF exporter omits the corresponding
  factor (probe: texture-driven Base Color exports `baseColorTexture` with
  no `baseColorFactor`; the re-imported socket carries a fresh default
  `[0.8, 0.8, 0.8]` with the texture linked). Comparing socket defaults
  would be a false failure, so `principled_constants` reports `None` per
  linked input on both sides; the comparison passes a `None`/`None` pair
  ("no portable constant") and fails a presence mismatch (texture loss).
  Texture fidelity is covered by the `image_colorspaces` check.
- **Isolation limitation**: process boundary + startup-scene clearing is
  the strongest isolation this harness offers without a second machine or
  user account (DESIGN 8.2 "document limitations of isolation").
- **Artifacts are hash-pinned, not committed**: the GLB and report JSON
  live in the TestDir (removed on drop) and are pinned by sha256 in
  `14-export-real-final.log` — the LM-020 evidence convention; the
  evidence directory is git-ignored anyway.

## Handoff

Read `assignment.md` and this register. LM-020 is complete (`f73934b`);
this assignment builds on its UV/texture surfaces (`require_uvs`,
`mesh.uv_validate`, `collect_project_textures`, bake assessment). Stop
after this assignment unless the user explicitly requests continued
execution.