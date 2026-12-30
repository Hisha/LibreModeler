# Asset export and re-import checks

**Implements:** LM-021 (DESIGN.md sections 7.4, 8.1, 10.1, 10.2, 11.2).
**Code:** `crates/core/src/asset_delivery.rs` (typed delivery report,
conversion records, comparison checks and tolerances),
`crates/backends/src/blender_ops.rs` (request builders with pre-spawn
gates, tested format set, typed results), `adapters/blender/lm_bridge.py`
(bridge operations `asset.export` and `asset.reimport`).
**Schema:** `schemas/blender-bridge-v1.schema.json` (`asset.export` /
`asset.reimport` payload definitions; the operation enums of both the
request and the response envelope).

This document is normative for LM-021 behavior: the tested export format
set, the new-path export policy, the isolated re-import contract, the
delivery report's three evidence sections, the recorded conversions and
known losses, and the comparison tolerances. It builds on
[`materials.md`](materials.md) (material intent and safe image
resolution) and [`uv.md`](uv.md) (the UV layer the exported textures
need).

## 1. Tested format set ("advertise formats only when tested")

The bridge accepts exactly one export format:

| Format | Status | Artifact extension |
| ------ | ------ | ------------------ |
| `glb`  | tested (export → isolated re-import fidelity evaluation on real Blender 5.3.0, `crates/backends/tests/export_real.rs`) | `.glb` |

A format enters the tested set only after it has passed that evaluation
and is listed here. **FBX, STL and STEP are deliberately absent**: LM-021
scopes them as requiring separate capability/fidelity evaluation.
Requesting an untested format is a structured capability gap —
`ContractError::missing_capability` (`ErrorCategory::MissingCapability`)
— raised twice: pre-spawn by the Rust request builder
(`TESTED_EXPORT_FORMATS`) and at the bridge itself
(`TESTED_EXPORT_FORMATS` in `lm_bridge.py`). An untested format never
produces a silent success and never writes an untested artifact.

## 2. Export contract (`asset.export`)

`asset.export` writes a GLB artifact for tracked mesh objects
(`object_ids` selects a subset; omitting it exports every tracked mesh
object that carries the stable `lm_object_id`).

**New paths by default (DESIGN.md 11.2).** The target must be an
absolute path carrying the format's extension and must differ from the
native scene path. An existing target is **refused** with a structured
`invalid_input` error unless `overwrite: true` explicitly authorizes
replacing it. Blender's own exporter overwrites silently (probe-verified
on 5.3.0), so the bridge enforces the policy itself: the exporter writes
a unique temporary file in the target's directory, then `os.link`
(default — fails `EEXIST` if the target appeared meanwhile, a race-safe
refusal) or `os.replace` (authorized overwrite) places it, and the
temporary file is always removed — a failed export never leaves a stray
artifact and never overwrites anything.

**Export is read-only against the native source.** The scene is loaded,
measured and exported, but never saved: the response's `saved` field is
always false, and the staged revision hash is unchanged after every
export (the acceptance suite re-hashes and asserts this).

**Explicit exporter settings.** The contract passes every relevant
glTF exporter parameter explicitly instead of relying on the operator's
defaults, so artifact content is reproducible across Blender builds.
Settings are intersected with the running build's RNA properties; a build
missing a *required* setting (`export_format`, `export_apply`,
`export_yup`, `export_texcoords`, `export_normals`, `export_materials`,
`check_existing`) reports a structured capability gap. The full set
(`GLTF_EXPORT_SETTINGS` in the bridge): apply modifiers, Y-up
conversion, texcoords, normals, no tangents, full material export,
`AUTO` image encoding (source PNG in → PNG in the GLB), no cameras,
lights, animations, skins, morphs, extras, attributes, GPU instances or
compression, and `check_existing: False` so the bridge's target policy
is the only overwrite gate.

**Facts recorded.** The response carries the artifact's byte size and
SHA-256, the glTF container facts parsed from the GLB header/JSON chunk
(version, generator, mesh/material/image/node counts), the scene unit
settings at export time, warnings (e.g. image dependencies on a mesh
without UV coordinates), and per-object facts measured on the native
scene **before** export — vertex/face/loop/triangle counts, dimensions,
UV layers, modifier count and the materials with their Principled
constants and image dependencies. These per-object facts double as the
native-source measurements of the delivery report (section 4).

## 3. Isolated re-import (`asset.reimport`)

`asset.reimport` imports an artifact and measures it in an **isolated
workspace**:

- the payload carries **no scene path** — the schema refuses one;
- the job runs in a fresh factory-startup Blender process (every bridge
  job is one);
- the handler first clears the startup scene (every object, then the
  orphaned meshes, materials and images — the response's
  `cleared_datablocks` records the counts as isolation evidence), so the
  measurements reflect only what the artifact imported;
- the operation is read-only: nothing is saved (`saved` is always false).

Per object it measures vertex/edge/face/loop/triangle counts,
dimensions, world-space bounds (with the `measure_mesh` finiteness
discipline — `null` when coordinates are not finite), UV layers, and
the materials rebuilt from the artifact with their Principled constants
and image dependencies (including the `packed` flag: a GLB embeds its
images, so the external file dependency no longer exists as a file).

## 4. Delivery report (core `asset_delivery`)

`DeliveryReport` keeps the three evidence sources DESIGN.md 10.1 asks
to keep apart, so no section can silently stand in for another:

- **`native`** — the staged `.blend` path, the SHA-256 of the accepted
  revision at export time, and the pre-export per-object measurements;
- **`export`** — the artifact format, path, SHA-256, byte size, glTF
  container facts, scene units, per-object facts and warnings;
- **`reimport`** — the isolated-workspace measurements of the artifact.

Every conversion the delivery performed is recorded
(`ConversionRecord`) with its aspect (`units`, `axes`, `materials`,
`dependencies`, `geometry`) and an explicit lossy flag — a loss is never
reported as lossless by omission (DESIGN.md 7.4):

| Aspect | Lossy | What survives |
| ------ | ----- | ------------- |
| Units  | no | meters in, meters out (`scale_length` 1.0; glTF's unit convention is meters) |
| Axes   | no | Z-up right-handed → glTF Y-up right-handed via `export_yup`; the importer converts back |
| Materials | yes | Principled constants and image textures survive; procedural node graphs beyond the portable constants do not (the LM-019/020 bake boundary) |
| Dependencies | no | external images embed losslessly in the GLB buffer (`AUTO` keeps the encoding); the source files stay untouched; re-imported images are packed |
| Geometry | yes | polygons triangulate into glTF primitives and the modifier stack is applied; neither survives the artifact |

### 4.1 Comparison checks and tolerances

`compare_object` compares the native pre-export measurements against
the re-imported ones — the "supported measurements" of DESIGN.md 10.1
for a GLB delivery. Tolerances are documented constants (DESIGN.md
10.2), not invented precision:

| Check | Tolerance | Rationale |
| ----- | --------- | --------- |
| `dimensions` | `TOLERANCE_DIMENSIONS_M = 1e-4` m per axis | float32 glTF accessor quantization plus the Y-up↔Z-up round trip, far below modeling relevance |
| `base_color` / `roughness` / `metallic` | `TOLERANCE_FACTOR = 1e-3` | glTF stores factors as float32 (~6e-8 round-trip shift); the band catches real material changes. **Node-driven inputs** (a Principled socket wired to a node) report `None` on both sides — the exporter omits the factor for linked inputs (probe-verified: a texture-driven Base Color carries no `baseColorFactor`) — and a `None` pair passes as "no portable constant"; a presence mismatch (one side linked, the other constant) fails, because the artifact changed what drives the input. The texture itself is covered by the `image_colorspaces` check |
| `triangulated_face_count` | exact | the native tessellation-equivalent `Σ(face vertices − 2)` equals the re-imported face count (glTF primitives are triangles) |
| `uv_layer_count` | exact | layer *names* may differ between the native unwrap and the glTF import; the count is the supported measurement |
| `material_names` | exact | names survive the GLB material round trip |
| `image_colorspaces` | exact | per material, the image color-space multiset is preserved (sRGB / Non-Color tags survive) |

Vertex and loop counts are deliberately **not** compared for equality:
tessellation and per-face-corner splitting can legitimately change them
(a native 6-quad/24-loop cube re-imports as 12 triangles/36 loops); the
evidence sections record the raw values either way.

## 5. Known losses (probe-verified on Blender 5.3.0)

- **Quad/n-gon topology.** The exporter triangulates: a native 6-face
  cube exports as 12 triangles. The triangulation-aware face-count check
  (section 4.1) is the supported comparison; raw face counts differ by
  design.
- **Modifier history.** `export_apply` bakes the modifier stack; the
  applied history does not survive the artifact.
- **Procedural shaders.** Only Principled BSDF constants and image
  textures are portable; anything beyond crosses the bake boundary
  ([`uv.md`](uv.md) section 6) and is recorded as a materials loss.
- **Loop/vertex counts** change under tessellation (section 4.1).

## 6. Native preservation

Exports and re-imports never write the native source: `asset.export`
never saves the scene, `asset.reimport` never loads it, and both report
`saved: false`. The acceptance suite re-hashes the staged revision
before and after every delivery step and requires it unchanged
(DESIGN.md 11.2: deliverables never replace or mutate native sources).

## 7. Verification

- Core unit tests (`crates/core/src/asset_delivery.rs`): report
  validation (stale contract version, malformed hashes, relative paths,
  inconsistent counts, empty conversions/comparison), JSON round trip,
  conversion-record note enforcement, and the comparison — passing on
  an exact round trip and failing on real breaks (dimension drift, wrong
  tessellation count, color-space flip, factor drift beyond/inside the
  band, missing material).
- Backend unit tests (`crates/backends/src/blender_ops.rs`): the
  builders' pre-spawn gates (untested formats, relative/extension-less
  targets, target == scene, duplicate ids, missing artifacts) and typed
  result parsing (including cross-operation rejection).
- Real-Blender acceptance suite `crates/backends/tests/export_real.rs`
  (Blender 5.3.0; skips loudly when no executable is available):
  **A1** an original textured fixture (cube + documented unwrap +
  sRGB albedo and Non-Color normal map, `require_uvs: true`) exports to
  a new path, re-imports into an isolated workspace, all supported
  measurements pass within the documented tolerances, and the native
  revision hash is unchanged; **A2** untested formats are structured
  capability gaps (builder and bridge) that write nothing, an existing
  target is refused with the sentinel intact and no stray temporary
  artifacts, and `overwrite: true` is the only replacement path;
  **A3** the assembled `DeliveryReport` distinguishes the three evidence
  sections (each matching its own artifact on disk), records all five
  conversion aspects with losses included, and round-trips through JSON.
- Bridge schema battery: `tools/check_bridge_schema.py` validates the
  `asset.export` / `asset.reimport` payload definitions (valid and
  invalid cases: untested formats, relative/extension-less targets,
  non-boolean `overwrite`, empty `object_ids`, missing `glb_path`,
  payload-level scene paths) and the response envelope samples against
  `schemas/blender-bridge-v1.schema.json`.
