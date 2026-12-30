# Material intent and shading

**Implements:** LM-019 (DESIGN.md sections 9.1, 10).
**Code:** `crates/core/src/material.rs` (intent, color spaces, image
resolution, material revisions), `crates/core/src/storage.rs` (revision
persistence), `crates/backends/src/blender_ops.rs` (request builder and
typed result), `adapters/blender/lm_bridge.py` (realization, bridge
operation `material.assign`).
**Schema:** `schemas/blender-bridge-v1.schema.json` (`material.assign`
payload and response definitions).

This document is normative for LM-019 behavior: portable material intent,
safe image resolution, material revision lineage, and the Blender shading
realization. Per DESIGN.md 9.1, material *intent* is modeled separately
from backend-specific shader graphs; the Blender node tree is a
realization detail, never the source of truth. How these materials
survive a GLB export and re-import check is documented in
[`export.md`](export.md).

## 1. Material intent (core)

`MaterialIntent` is the portable, backend-neutral description of a
material's appearance. Supported fields (assignment requirement 1):

- **Constants:** base color (RGBA, each component finite and in `0..=1`),
  roughness (`0..=1`), metallic (`0..=1`).
- **Images:** optional base-color image and roughness image (role
  `base_color` / `roughness`), and an optional normal-map image (role
  `normal`).

Every image reference is a `TextureReference` carrying:

- a **project-relative path** (safe by construction — section 2),
- an **explicit color space**: `srgb` or `non_color` (wire tokens). There
  is no default and no implicit inference; the type requires the color
  space to be stated (requirement 1: "explicit color spaces"). The
  conventional mapping is sRGB for albedo-type images and Non-Color for
  data images such as normal maps, but the intent states it either way,
- an optional `sha256` content digest; when present the resolver verifies
  it (section 2).

Validation is fail-closed: out-of-range components, non-finite values,
wrong component counts and unknown fields are rejected with structured
`ContractError`s (`ErrorCategory::InvalidInput`), including documents that
bypass the constructors via deserialization (`MaterialIntent::validate`
re-checks everything the wire could smuggle in).

`MaterialAssignment` pairs a typed `ObjectId` with a `MaterialId` and the
intent; both ids are validated tokens.

## 2. Safe image resolution and dependency reports

`resolve_texture_reference` / `resolve_intent_images` resolve image
references against a project root (requirement 2: "resolve image
references safely and report missing dependencies"):

- Paths must be **project-relative**; absolute paths, `..` segments and
  null bytes are rejected. Resolution is checked both lexically and via
  canonicalization, so symlink escapes outside the project root are
  reported, not followed.
- When a reference carries a `sha256`, the file content is hashed and a
  mismatch is an issue naming both digests.
- The resolver **never stops at the first problem**: it returns an
  `ImageDependencyReport` listing every issue (`ImageDependencyIssue`)
  with a reason per missing or mismatched file, plus the successfully
  resolved images. `describe_issues()` renders the full list. This is
  DESIGN.md 8.1 behavior: fail clearly, or report all problems.

The Rust request builder for `material.assign` calls the resolver
*before* dispatching any job and refuses the request with a single
structured error enumerating every issue. The bridge re-validates image
existence at execution time as well (defense in depth: the bridge is the
operation authority and never trusts a request because it was built by a
typed API).

## 3. Material revisions (core + storage)

Material revisions are traceable **independently of base geometry**
(requirement 4; DESIGN.md 9.1 "keep base geometry and material revisions
independently traceable"):

- `MaterialRevisionRecord` carries its own parent lineage
  (`parent: Option<MaterialRevisionId>` — a root revision has none), the
  full self-contained intent document, and an **optional** link to the
  base-geometry revision it was applied against
  (`geometry_revision: Option<...>`). The geometry link is metadata only:
  a material revision never requires a geometry revision to exist, so a
  clean base asset can later gain paint, markings, wear and damage as
  separate material stages without touching geometry revisions.
- Persistence layout: `materials/<material_id>/revisions/<revision_id>.json`
  inside the project store. The `materials/` tree is created lazily and
  is deliberately *not* part of the required project layout (`LAYOUT_DIRS`)
  — existing projects remain valid without it (LM-013/LM-014 precedent).
- `ProjectStore::save_material_revision` / `load_material_revision` /
  `material_revisions` enforce the existing integrity rules: file name
  must match the revision id, documents must belong to the project,
  unknown or future contract versions are rejected (`UnsupportedVersion`),
  and unsafe material ids are refused by storage.

## 4. Blender realization (`material.assign`)

The bridge operation `material.assign` (DESIGN.md 7.2 general operation;
18th operation in the versioned schema) realizes a `MaterialIntent` on a
staged scene. The payload carries the intent with **absolute** image
paths (already resolved by the core resolver) plus the target object and
material ids; the target must be a mesh object.

Realization (requirement 3: "translate supported intent to Blender
materials and record unsupported features"):

- The material datablock is tracked with the custom property
  `lm_material_id`. Assigning the same material id again **evolves the
  datablock in place** (the node tree is rebuilt deterministically:
  existing nodes are cleared and a fresh Principled BSDF + Material
  Output are created), so reassignment is idempotent per material id and
  material revisions evolve without geometry revisions. Stale image
  datablocks tagged with the material id and no longer used are removed.
- **Constants** map to Principled BSDF inputs: Base Color (RGBA),
  Roughness, Metallic.
- **Images** become Image Texture nodes with the color space taken from
  the intent — wire token `srgb` → Blender `sRGB`, `non_color` →
  `Non-Color` — and linked by role: base-color/roughness images drive the
  corresponding Principled inputs; the normal image goes through a
  tangent-space **Normal Map** node into the Principled Normal input.
- **Unsupported features are recorded, not dropped silently** (DESIGN.md
  7.4), in the result's `unsupported_features` list:
  - base-color alpha below 1: transparency is *not* realized (blend
    settings are not changed by this assignment); the material is
    realized opaque — the Alpha socket stays 1.0 and the Base Color alpha
    is forced to 1 — and the gap names the requested alpha;
  - a texture assigned to an object **without a UV layer**: the material
    is still assigned and linked, but the gap records the missing UV
    coordinates (DESIGN.md 9.1 UV-availability check). LM-020 added the
    hard-fail path for texture *deliverables*: with `require_uvs: true`
    the request fails before any mutation, and UVs can be generated with
    the documented initial method (`mesh.uv_unwrap`) — see
    [`uv.md`](uv.md).
- The result (`MaterialAssignResult`) records the material name, decoded
  image dimensions and color spaces, the UV check outcome, the unsupported
  features and whether the revision was saved.

Failure behavior: missing images, unknown fields, out-of-range constants,
malformed vectors and unknown color-space tokens are rejected with
structured `invalid_input` errors **before any mutation**, so a rejected
request never touches the staged revision.

### Deferred scope

Per the LM-019 scope boundary, **advanced shader graphs** (multi-node
networks, layered shaders, procedural textures beyond the supported
roles) and **automatic texture creation** (procedural or generated
texture content) are deferred and intentionally absent: the bridge
realizes exactly the supported intent set above and records anything
else as a gap. Test textures in the acceptance suite are small *original*
PNGs generated in-test by the repository's hand-rolled encoder
(`crates/backends/tests/material_real.rs`), which is fixture generation
for tests — not automatic texture creation as a product feature.

## 5. Verification

- Core unit/integration tests: intent validation, color-space
  serialization, safe path resolution (including symlink escapes),
  dependency reports, revision lineage round trips and storage integrity
  (`cargo test -p libremodeler-core`).
- Real-Blender acceptance suite `crates/backends/tests/material_real.rs`
  (Blender 5.3.0; skips loudly when no executable is available):
  assign → save → **reopen the native file in a fresh Blender process** →
  verify the material datablock, Principled values, image color spaces,
  Normal Map link structure and slot assignment survive; reassignment
  evolves the datablock in place; alpha < 1 and missing-UV gaps are
  recorded; missing textures and invalid ranges/color spaces are rejected
  without touching the revision; and a material inspection fixture
  renders through the deterministic pipeline (Cycles/CPU, 64 samples,
  seed 0, PNG RGBA 8-bit) with the settings and the post-assignment
  revision hash recorded in the test log. Render artifacts are temporary
  test outputs pinned by SHA-256 in the evidence log rather than binary
  files in source control (`.gitignore` excludes assignment evidence).
- Bridge schema battery: `tools/check_bridge_schema.py` validates the
  `material.assign` payload/response definitions (valid and invalid
  cases) against `schemas/blender-bridge-v1.schema.json`.