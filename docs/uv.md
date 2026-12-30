# UV generation, validation and texture dependencies

**Implements:** LM-020 (DESIGN.md sections 9.1, 10, 11).
**Code:** `crates/core/src/texture_deps.rs` (project texture dependency
tracking), `crates/core/src/bake.rs` (bake capability boundary),
`crates/backends/src/blender_ops.rs` (request builders, typed results,
`require_uvs` policy, `ObjectRecord.uv_layers`), `adapters/blender/lm_bridge.py`
(bridge operations `mesh.uv_unwrap` and `mesh.uv_validate`).
**Schema:** `schemas/blender-bridge-v1.schema.json` (`mesh.uv_unwrap` /
`mesh.uv_validate` payload definitions; `require_uvs` on
`payloadMaterialAssign`).

This document is normative for LM-020 behavior: the documented initial UV
method, UV layer assignment tracking, UV validation semantics, the
missing-UV failure policy for texture deliverables, project-level texture
dependency tracking, and the bake-capability boundary. It builds on
[`materials.md`](materials.md) (material intent, safe image resolution,
material revisions). The verified UV layer is what the GLB export carries
into the artifact; the export and re-import checks are documented in
[`export.md`](export.md).

## 1. Initial UV method (`mesh.uv_unwrap`)

The documented initial UV method is:

```python
bpy.ops.uv.smart_project(angle_limit=1.15253, island_margin=0.02)
```

with **fixed parameters that are part of the operation contract, not
per-call knobs** (the payload carries only `scene_path` and `object_id`;
the schema refuses any extra field). Rationale, verified against real
Blender 5.3.0 in headless mode (`--background --factory-startup`):

- **Deterministic across processes.** Two separate Blender runs unwrapping
  the same geometry produce byte-identical loop coordinates (identical
  SHA-256 of the full coordinate set). The bridge reports a deterministic
  `coordinates_sha256` digest so callers can pin and compare results.
- **In range.** Smart-project packing keeps coordinates inside `[0, 1]`
  on the simple fixtures exercised here.
- **Non-overlapping on simple fixtures.** A cube's faces pack into
  non-overlapping islands (zero positive-area face-UV-box overlaps), so
  the generated set satisfies the overlap validation of section 3 at
  creation time.
- **Creates the layer UV-less meshes need.** On a mesh without any UV
  layer (the `open_plane` fixture class), the operation *creates* the
  layer; on a mesh with one, it updates the existing active layer in
  place.

`bpy.ops.uv.cube_project` was probed and **rejected**: in Blender 5.3 it
maps every face to the full unit square (all face pairs fully overlap,
with or without `scale_to_bounds`), which would contradict the overlap
validation below.

The operation runs the unwrap, validates the result (section 3), and only
then saves the staged scene — a failed unwrap never writes the accepted
revision. The result records the layer assignment, the active layer, the
loop count, the coordinate digest and the post-unwrap validation summary.

## 2. UV layer assignment tracking

UV layer assignments are tracked on two portable surfaces:

- **`scene.describe`** — every `ObjectRecord` carries `uv_layers`: the
  sorted names of every UV layer on the mesh (empty for non-mesh objects
  and for meshes without UV layers). This is the scene-evidence surface
  (DESIGN.md 10.1).
- **`mesh.uv_unwrap` / `mesh.uv_validate` results** — every result records
  `uv_layers` (all layer names) and `active_uv_layer`, so a texture
  workflow can observe which layers an object carries and which one is
  active after any operation.

## 3. UV validation (`mesh.uv_validate`)

`mesh.uv_validate` is **read-only** (like `mesh.inspect`: `saved` is
always false; the accepted revision is never written). It reports, for
the active UV layer:

- **Presence** — `has_uv_layer`, plus the layer names and the active
  layer (`null` without one).
- **Out-of-range coordinates** — loops whose `u` or `v` lies outside
  `[0, 1]` beyond a `1e-9` epsilon; non-finite coordinates are counted
  too. The count is exact (`out_of_range_loops`); `in_range` is the
  boolean summary (`null` without an active layer).
- **Overlapping face pairs** — pairs of faces whose UV *bounding boxes*
  intersect with positive area beyond a `1e-9` epsilon (positive area in
  both axes). This is a conservative approximation: it can report
  overlap for faces whose triangles do not actually overlap, never the
  reverse. The total pair count (`overlapping_face_pairs`) is exact; up
  to 16 examples (`overlap_examples`, with face indices and overlap
  area) are reported so a pathological mesh cannot flood the protocol.
- **Bounds** — min/max over the finite coordinates of the active layer
  (`null` without one).

`mesh.uv_unwrap` additionally returns the same validation summary for
the UV set it just generated, so a generated set is checked at creation
time.

The bridge is the operation authority for mesh data; core gains no UV
math because no core consumer exists yet (LM-021 export may add portable
UV validation later).

## 4. Missing UVs and texture deliverables (`require_uvs`)

Whether a texture is a *requested deliverable* is known to the caller
(future export/workflow code), not to the bridge. `material.assign`
therefore carries an optional `require_uvs` boolean (default `false`):

- **`require_uvs: true`** — when the intent carries image references and
  the target object has no UV layer, the request fails with a structured
  `invalid_input` error **before any mutation** (the scene file is never
  touched; the staged revision hash is unchanged). This is the
  LM-020 acceptance path: *missing UVs fail when a requested texture
  deliverable requires them*.
- **`require_uvs: false` (default)** — preserves the LM-019 permissive
  behavior exactly: the material is assigned and linked, and the
  missing-UV gap is recorded in the result (`has_uv_map: false`,
  `unsupported_features`).

The Rust builder (`material_assign_request`) takes `require_uvs`
explicitly and always sends it; the bridge result echoes it back.

## 5. Texture dependency tracking in portable projects

`collect_project_textures(root)` (core, `texture_deps.rs`) walks
`materials/<material_id>/revisions/*.json`, loads and validates every
`MaterialRevisionRecord`, and resolves every image reference through the
LM-019 resolver (`resolve_texture_reference`) against `root`. The report
(`ProjectTextureReport`) is exhaustive (DESIGN.md 8.1: fail clearly, or
report *all* problems):

- every **dependency** — material, revision, role, and the full
  `TextureReference` (project-relative path, explicit color space,
  optional SHA-256 provenance);
- every **resolved absolute path** for references that resolved safely;
- every **issue** — invalid revision file (unreadable, unparseable,
  failing validation, or contradicting its location), missing image
  file, unsafe path, checksum mismatch. Collection never stops at the
  first problem.

Dependency paths are project-relative by construction (LM-019 resolver
rules), so a project tree that is **relocated** as a whole keeps
resolving: resolution is always checked against the root the caller
passes, never against a stored absolute path. A project without a
`materials/` tree yields an empty report (the directory is created
lazily, LM-019).

The collector takes a plain root path rather than a `ProjectStore`, so a
relocated tree can be scanned without opening a store.

## 6. Bake capability boundary (core, `bake.rs`)

DESIGN.md 9.1: *"Procedural shaders may require baking for export."*
LM-020 **defines the capability boundary and reports unsupported
conversions**; the bake executor itself is deferred by the assignment
scope boundary (*"advanced baking may be scheduled separately if not
required for the initial method"*). What is fixed:

- **`BakeSourceKind`** — the kinds of material content a bake would
  convert: `PortableIntent` (a portable `MaterialIntent`: constants plus
  image references) or `NativeShaderGraph` (a backend-native procedural
  shader graph, e.g. Blender procedural nodes).
- **`assess_bake_support(source)`** — the assessment:
  - `PortableIntent` → `NotRequired`: the intent is image-based by
    construction (LM-019 supported set) and realizes directly on a
    backend; no bake step is required.
  - `NativeShaderGraph` → `Unsupported`: converting native procedural
    content to a portable project *requires* baking to image textures,
    which this pipeline version does not implement. The conversion is
    **reported unsupported with a reason** — a typed gap downstream
    consumers (LM-021 export, workflows) record instead of dropping or
    guessing (DESIGN.md 7.4).

There is deliberately no bake executor and no `BakeTarget` type yet:
those are speculative until a bake assignment exists.

## 7. Verification

- Core unit tests: texture dependency collection (tracking, color
  spaces, exhaustive issues, invalid revision files, naming conflicts),
  **relocation transparency** (move the whole project tree → still
  resolves), bake-capability assessment and serialization
  (`cargo test -p libremodeler-core`).
- Backend unit tests: UV request builders, typed result parsers,
  `require_uvs` payload field, `ObjectRecord.uv_layers` parsing
  (`cargo test -p libremodeler-backends --lib`).
- Real-Blender acceptance suite `crates/backends/tests/uv_real.rs`
  (Blender 5.3.0; skips loudly when no executable is available):
  cube + `open_plane` fixtures → `mesh.uv_unwrap` → save → **reopen in a
  fresh Blender process** → layers/coordinates/digest persist and the
  digest is deterministic across separate jobs; `scene.describe` tracks
  `uv_layers`; `require_uvs: true` on a UV-less object fails with a
  structured error and the staged revision hash is unchanged,
  `require_uvs: false` keeps the LM-019 gap, and after unwrap
  `require_uvs: true` succeeds; the validator reports exactly the
  out-of-range loops and overlapping face pairs injected by an inspector
  subprocess.
- Bridge schema battery: `tools/check_bridge_schema.py` validates the
  `mesh.uv_unwrap` / `mesh.uv_validate` payload definitions and the
  `require_uvs` field (valid and invalid cases) against
  `schemas/blender-bridge-v1.schema.json`.