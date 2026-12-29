# Blender discovery, bridge and setup

**Implements:** LM-006 (DESIGN.md sections 3.2, 8.2, 13, 14); LM-008
geometry checks (DESIGN.md sections 7, 10, 11 — `mesh.inspect`,
`mesh.create_fixture`, promotion gate).
**Code:** `crates/backends/src/blender.rs` (launcher and discovery),
`crates/backends/src/blender_ops.rs` (typed operation payloads),
`crates/core/src/checks.rs` (check contract, evaluator, promotion gate),
`adapters/blender/lm_bridge.py` (Python bridge, embedded into the binary at
build time).
**Tests:** `crates/backends/tests/blender_bridge.rs` (fake-executable
integration), `crates/backends/tests/blender_real.rs` (real-Blender
integration; skips loudly when Blender is absent),
`crates/backends/tests/mesh_checks_real.rs` (LM-008 real-Blender geometry
checks; skips loudly when Blender is absent).

This document is normative for the LM-006 bridge protocol and launcher
behavior, the LM-008 geometry-check contract, and records the tested
Blender versions and installation configuration. A subprocess with a
restricted environment is **not** a security sandbox (DESIGN.md 13.2);
section 6 lists the isolation limits.

## 1. Architecture

LibreModeler launches one bounded Blender background process per job
(DESIGN.md 3.2: no persistent worker in LM-006):

```text
run_job(config, workdir, request)
  ├─ resolve executable            (config → LIBREMODELOR_BLENDER → PATH)
  ├─ write workdir/lm_bridge.py    (embedded, reviewed application code)
  ├─ write workdir/request.json    (protocol v1)
  ├─ remove stale workdir/response.json
  ├─ spawn: blender --background --disable-autoexec --factory-startup
  │           --python-exit-code 1 --python lm_bridge.py -- request.json response.json
  │           (argument array; minimal environment; cwd = workdir)
  ├─ stdout + stderr → workdir/blender.log        (diagnostics only)
  ├─ wait until config.job_timeout; on expiry kill + reap
  └─ parse + validate workdir/response.json       (the only protocol channel)
```

Discovery (`discover`) additionally probes `blender --version` and
`blender --help` (the latter to detect `--disable-autoexec` support) and
then runs one real `health` job. A `DiscoveryReport` is returned only when
every step succeeded, which means the bridge handshake completed on
protocol v1 — i.e. the bridge is compatible.

### Job directory contract

The caller provides a **project-specific, job-specific** working directory
(for example `<project>/.lm/jobs/<job_id>/`). The launcher creates it if
missing and owns exactly these files inside it:

| File | Role |
|------|------|
| `lm_bridge.py` | The embedded bridge script (rewritten every job). |
| `request.json` | The request sent to the bridge. |
| `response.json` | The structured result channel (written by the bridge; removed before each spawn so a stale document can never be read). |
| `blender.log` | Blender's stdout and stderr (diagnostics; never parsed as protocol data). |

Reusing one directory for concurrent jobs is not supported; the directory
must be exclusive to one job.

## 2. Bridge protocol v1

Both documents are single JSON objects. `protocol_version` must be `1` in
both directions; the bridge echoes `request_id` so responses can never be
cross-wired between jobs.

Request (launcher → bridge):

```json
{"protocol_version": 1, "request_id": "req-...", "operation": "health", "payload": {}}
```

- `operation` — the bridge is the authority on which operations it accepts;
  unknown operations are rejected with a structured `invalid_input` error.
  The current bridge implements `health`, the LM-007 scene operations and
  the LM-008 geometry operations (see
  [`BRIDGE_OPERATIONS`](../../crates/backends/src/blender.rs) and the
  payload table below).
- `payload` — optional plain data. It is never executed as code
  (DESIGN.md 13.2: no arbitrary model-generated Python). Scene operations
  require it as a JSON object; unknown payload fields are rejected per the
  versioned schema `schemas/blender-bridge-v1.schema.json`.

Response (bridge → launcher), success:

```json
{"protocol_version": 1, "request_id": "req-...", "status": "ok",
 "result": {"blender_version": "5.3.0", "blender_version_tuple": [5, 3, 0],
            "python_version": "3.13.13", "capabilities": ["health"]}}
```

Response, failure:

```json
{"protocol_version": 1, "request_id": "req-...", "status": "error",
 "error": {"category": "invalid_input", "detail": "..."}}
```

The launcher validates the envelope (protocol version, `request_id` echo,
`status`/`result`/`error` consistency) before trusting any content, and maps
bridge error categories onto `ContractError` categories: `invalid_input` →
`InvalidInput`, `backend_failure` → `BackendFailure`, anything else →
`BackendFailure` with the reported category in the detail.

Exit codes (with `--python-exit-code 1`): `0` script completed, `1` handled
error (a structured error response is still written), `2` usage error. The
response document is authoritative; the exit code is corroborating evidence
and is reported in the error detail when no valid response exists. Note that
Python exceptions exit **0** by default in Blender — the
`--python-exit-code 1` flag is therefore mandatory, and every job passes it.

### LM-007 scene operations

The versioned contract for requests and responses is
`schemas/blender-bridge-v1.schema.json` (JSON Schema draft 2020-12); the
bridge remains the authoritative runtime validator.

Every scene operation takes `scene_path`: an absolute path to the staged
native `.blend` file. The job opens that file when it exists and otherwise
starts from a cleared, deterministic empty scene. A successful mutation is
saved back to `scene_path` (the accepted revision); a rejected request
never touches the file because all validation — field presence, types,
finite positive dimensions, integer segment counts, object-id uniqueness
and existence, parent cycles, join rules, unknown fields — runs before any
mutation. Rejection details name the affected field or object id.

Object identity is the `lm_object_id` custom property on each object, which
survives save and reopen; display names are informational only and are
never an identity. Units are meters and radians throughout, in Blender's
native right-handed Z-up frame, which is the LibreModeler canonical frame
(no axis conversion). Rotations are XYZ Euler (X, then Y, then Z); scale is
uniform and strictly positive.

| Operation | Payload fields (besides `scene_path`) | Notes |
|-----------|--------------------------------------|-------|
| `scene.describe` | — | Read-only: reports every object (id, name, type, parent, world dimensions, world transform, vertex count) and never saves. |
| `mesh.create_cylinder` | `object_id`, `radius_m`, `height_m`, `segments` (≥ 3) | Exact dimensions `2·radius × 2·radius × height`. |
| `mesh.create_cube` | `object_id`, `size_m` | `size_m` is the edge length; dimensions `size³`. |
| `mesh.create_sphere` | `object_id`, `radius_m`, `segments` (≥ 3), `rings` (≥ 2) | UV sphere; bounding box `2·radius` per axis. |
| `mesh.create_fixture` | `object_id`, `kind` ∈ {`open_plane`, `nonfinite_cube`}, `size_m` | LM-008 deterministic acceptance fixtures: `open_plane` is a single quad (open surface, four boundary edges), `nonfinite_cube` is a cube with one NaN coordinate. The closed fixture class is `mesh.create_cube`. |
| `mesh.inspect` | `object_id` | LM-008 read-only geometry measurement (bounds, topology, finiteness); never saves. See [LM-008 geometry checks](#lm-008-geometry-checks). |
| `object.transform` | `object_id`, `translation_m[3]`, `rotation_radians[3]`, `scale` | Sets the world transform; the object must exist. |
| `object.set_parent` | `child_id`, `parent_id`, `keep_world_transform` (default `true`) | With `keep_world_transform`, the child's world transform is preserved across the re-parent. Self-parenting and cycles are rejected. |
| `object.join` | `target_id`, `source_ids` (non-empty, distinct, without the target) | Mesh objects only; sources are merged into the target and removed. |
| `view.render` | `view`, `output_path`, `width_px`, `height_px`, `device` | LM-009 deterministic inspection render (PNG). Read-only: `saved` is always `false`. See [LM-009 view rendering](#lm-009-view-rendering). |

### LM-008 geometry checks

`mesh.inspect` measures one tracked mesh object and returns a measurements
document (DESIGN.md 10.1 geometry evidence). It is strictly read-only: the
response's `saved` field is always `false` and the staged scene file is never
touched, so the accepted revision hash cannot change underneath a check run.

The measurements document carries:

- `bounds_min_m` / `bounds_max_m` — world-space axis-aligned bounds, **or
  `null`**. JSON cannot carry NaN, so the wire form uses `Option<[f64; 3]>`;
  the invariant is *bounds present ⟺ `nonfinite_coordinate_count == 0` and
  `vertex_count > 0`*. Bounds are reported only when the stored coordinates
  and the world transform are all finite.
- `vertex_count`, `edge_count`, `face_count` — mesh topology counts.
- `nonfinite_coordinate_count` — number of non-finite components among the
  **stored (object-space)** coordinates. Counting components, not world
  positions, is deliberate: `matrix_world @ v.co` poisons all three
  components under IEEE 754 (`0.0 * NaN = NaN`), which would overcount one
  NaN coordinate as three.
- `boundary_edge_count`, `nonmanifold_edge_count`, `loose_edge_count`,
  `loose_vertex_count`, `connected_component_count` — topology classification
  used by the applicability gate below.

`dimensions_m` and `closed` are **derived in core** from the measurements
(`GeometryMeasurements::dimensions_m()`, `is_closed()`), never wire fields:
a lying backend must not be able to assert its own dimensions. The
`mesh.create_fixture` result likewise carries no dimensions — a fixture's
dimensions are only meaningful once measured by `mesh.inspect`.

Check semantics (core module `checks.rs`; DESIGN.md 10.1–10.2):

- Every check carries a status — `pass`, `fail`, `skipped` or `inconclusive`
  — plus its value, the declared tolerance (for dimension checks) and any
  recorded reason.
- **Bounds**: absent bounds with vertices → `fail`; empty mesh → `skipped`;
  otherwise `pass`/`fail` on `min ≤ max` per axis.
- **Dimensions**: the spec must declare finite, non-negative expected
  extents *and* a tolerance (meters); a spec missing either is rejected at
  plan validation. Each axis must match within tolerance (boundary passes).
  Unavailable dimensions → `inconclusive`.
- **Finite coordinates**: `pass` iff the non-finite count is zero.
- **Manifold** is applicability-gated: it is only evaluated when the mesh
  warrants it. `face_count == 0` → `skipped`; non-finite coordinates →
  `inconclusive` (topology measurement is unreliable); boundary edges > 0 →
  `skipped` with the recorded reason "open mesh" (an open surface is not a
  defect, it is outside the check's applicability). Otherwise
  `pass`/`fail` on boundary, non-manifold and loose edge/vertex counts.
- **Self-intersection is the declared capability gap** (LM-008 scope
  boundary: advanced self-intersection detection is deferred): the check is
  always reported `skipped` with a reason naming the gap, and never blocks
  promotion. Callers that need it must not treat its absence as a pass.

Promotion gate (DESIGN.md 7.3): `decide_promotion` promotes a staged
revision **iff no required check is `fail` or `inconclusive`**. A required
check that is legitimately `skipped` (e.g. manifold on an open mesh) does
not block; optional checks never block. `StagedScene::promote(&report)`
applies the decision: `Promoted` records the staged file's hash as the
`promoted_revision`; `Rejected` leaves the state unchanged, which is how the
failed revision is marked unusable — automatic acceptance never advances on
an inconclusive required check.

### LM-009 view rendering

`view.render` produces one deterministic inspection image of the staged
scene (DESIGN.md 6.3). It is strictly read-only: the bridge links an
ephemeral camera and sun, renders, removes both in a `finally` block and
never saves — the response's `saved` field is always `false` and the
accepted revision hash cannot change across a render run.

Payload fields (besides `scene_path`):

- `view` — one of `front`, `back`, `left`, `right`, `top`, `bottom`,
  `perspective` (exactly the seven core `RenderView` variants; the
  assignment's front/side/top/perspective are a subset, side = left or
  right).
- `output_path` — absolute path of the PNG to write; must end in `.png`
  and differ from `scene_path`. The parent directory is created.
- `width_px`, `height_px` — image dimensions, each 1..=16384.
- `device` — `cpu` (Blender's default, headless-proven) or `gpu`. The
  gpu request sets Cycles' GPU device, but **a GPU is never required**:
  when no GPU compute device is available Blender falls back to CPU and
  the render completes (verified on a GPU-less machine).

Framing contract (probe-verified against Blender 5.3.0; pinned by the
real-Blender acceptance tests):

| View | Camera Euler (rad) | Looks toward |
|------|--------------------|--------------|
| `front` | (π/2, 0, 0) | +Y |
| `back` | (π/2, 0, π) | −Y |
| `left` | (π/2, 0, −π/2) | +X |
| `right` | (π/2, 0, π/2) | −X |
| `top` | (0, 0, 0) | −Z |
| `bottom` | (π, 0, 0) | +Z |
| `perspective` | (60°, 0, 45°) | (−√6/4, √6/4, −1/2) |

Framing uses the world-space AABB of the finite geometry (non-finite
vertices excluded; a scene with no finite geometry is rejected):

- Orthographic views: `ortho_scale = max(extent_u, extent_v · W/H) ·
  1.25`, where `extent_u`/`extent_v` are the AABB extents in the view
  plane (front/back: x-z, left/right: y-z, top/bottom: x-y).
- Perspective: `distance = radius / sin(half-FOV) · 1.25`, the exact
  bounding-sphere tangent cone (`sin`, not `tan`), with the half-FOV
  taken along the smaller resolution dimension because sensor_fit AUTO
  applies the sensor width to the larger dimension.
- Clip planes adapt to the scene scale (`clip_end = distance + radius +
  10`), so rendering works at any model scale.

The camera targets the AABB center at `center − direction · distance`;
the result records the full camera pose (location, rotation, projection,
ortho scale or lens/sensor), the framing geometry (bounds, center,
bounding radius, distance), the applied render settings and the sun
lighting, so a render can be audited without rerunning it.

Determinism and verification (Rust layer, `StagedScene::render_view`):

- Fixed render configuration: Cycles, 64 samples, seed 0, denoising
  off, 100 % resolution, transparent film, PNG RGBA 8-bit.
- Before spawning, the request is validated (absolute, clean output
  path with a `.png` suffix, dimension bounds, scene staged) and the
  staged revision file must exist.
- After the job, the output file must exist, be non-empty and be a
  well-formed PNG whose IHDR matches the requested dimensions; the
  launcher also cross-checks the echoed view/paths/dimensions/device and
  requires `saved == false`. A lying backend fails closed as
  `BackendFailure` — a missing or corrupt render can never be reported
  as a successful visual inspection.
- The verified file is then **normalized in place**: Blender writes five
  volatile timing `tEXt` chunks (`Date`, `RenderTime`,
  `cycles.ViewLayer.render_time`,
  `cycles.ViewLayer.synchronization_time`,
  `cycles.ViewLayer.total_time`) that change on every render even for
  identical input. The launcher strips them, recomputes all chunk CRCs
  and atomically rewrites the file, so two identical renders of one
  revision produce byte-identical images.
- The launcher records `image_sha256` (normalized bytes) and
  `revision_sha256` (the staged scene file), associating every render
  with the revision it reflects.

Dependency note for LM-010: `output_path` and `device` are bridge wire
extensions beyond the registry's standard `view.render` definition
(`view`, `width_px`, `height_px`); the CLI mapping must supply them.

### Argument parsing note

Inside Blender, `sys.argv` is the full command line; the bridge takes its
arguments after the **last** `--` (empirically confirmed on Blender 5.3.0,
2026-12-28). The bridge is always passed via `--python`; a bare positional
`.py` argument would be treated as a file to open and fails under
`--disable-autoexec`.

## 3. Safety flags

Every job passes:

| Flag | Purpose |
|------|---------|
| `--background` | No UI; headless operation. |
| `--disable-autoexec` | Disables automatic execution of embedded scripts from untrusted files (DESIGN.md 13.2). Support is detected during discovery via the `--help` output (`DiscoveryReport::autoexec_disable_supported`) and reported, not assumed. |
| `--factory-startup` | Ignores user startup configuration; deterministic, reproducible jobs. |
| `--python-exit-code 1` | Makes handled script errors exit non-zero (crash detection). |

## 4. Timeout, cancellation and cleanup

- Every job has a deadline (`BlenderConfig::job_timeout`, default 120 s).
- On expiry the launcher kills the child (`SIGKILL`) and reaps it, then
  fails with `ErrorCategory::ResourceExhausted`. `blender.log` is preserved
  in the job directory for diagnosis.
- A `try_wait` failure also kills and reaps before returning; no owned
  process is ever left behind by `run_job`.
- **Limitation:** only the direct child is tracked. A Blender process that
  spawns descendants (e.g. render workers) is not killed by the launcher;
  those descendants may outlive the job. Persistent workers are future
  scope (DESIGN.md 3.2) with their own cleanup guarantees.
- LM-006 has no cross-process cancellation channel: cancellation between
  processes is the run engine's durable marker (LM-005), not a signal to
  Blender.

## 5. Environment minimization

The child starts with `env_clear()` plus only these forwarded variables
(DESIGN.md 13.2): `PATH`, `HOME`, `USERPROFILE`, `SYSTEMROOT`, `WINDIR`,
`TEMP`, `TMP`, `LANG`, `LC_ALL`. Everything else in the parent environment
is removed. The bridge performs no network access, and the launcher opens no
sockets; local operation works without external network access
(DESIGN.md 13.3).

## 6. Isolation limits (read before trusting backend output)

A dedicated subprocess with a minimal environment and disabled script
auto-execution reduces exposure but is **not a sandbox** (DESIGN.md 13.2):

- The Blender process runs with the user's full OS privileges and can read
  and write anything the user can.
- `--disable-autoexec` stops *automatic* execution of embedded scripts in
  files; it does not prevent the reviewed bridge (which is part of the
  application) from doing what it does, and it is not a defense against a
  compromised Blender binary.
- Filesystem isolation is enforced at the application layer: paths must be
  resolved and validated against approved project/input locations before
  being sent in requests (DESIGN.md 13.1).
- Use OS-level isolation (containers, sandboxes) for untrusted inputs where
  the platform supports it; document what it does and does not cover.

Backend responses (including `response.json` content) are untrusted input:
the launcher validates schema, protocol version and request-id echo before
use, and callers must still validate sizes and paths before acting on
results.

## 7. Installation and configuration

### Tested versions

| Blender | Platform | Build | Result |
|---------|----------|-------|--------|
| 5.3.0 | Linux x64 (this repo's development container) | hash `02f0899d78e3`, built 2026-11-10 | Discovery, health probe, error round-trip, timeout handling all verified (LM-006 evidence). |

No other Blender version has been tested. The bridge uses only stable
`bpy` APIs (`bpy.app.version`, `bpy.app.version_string`) and the standard
library; older versions (2.90+) are expected to work but are **untested**.

### Linux

1. Install Blender 5.3.0 (or a newer tested release), e.g. from
   <https://www.blender.org/download/> or the distro package.
2. Make sure the executable is reachable, in this order of preference:
   - explicit configuration (`BlenderConfig::executable`),
   - the `LIBREMODELOR_BLENDER` environment variable pointing at the
     executable,
   - `blender` on `PATH`.
   A configured or environment-provided path that does not exist fails with
   `InvalidInput`; the launcher never silently falls back from a
   misconfigured path.
3. Verify: `blender --version` prints a `Blender <major>.<minor>.<patch>`
   line, and `blender --help | grep disable-autoexec` finds the flag.

### Windows (documented, untested)

No Windows host was available for LM-006, so the following is **not
verified by execution** and must be re-verified on a Windows machine before
being relied on:

1. Install Blender from <https://www.blender.org/download/> (the installer
   or the Microsoft Store build both work).
2. Configuration is identical: `BlenderConfig::executable`,
   `LIBREMODELOR_BLENDER`, or `blender.exe` on `PATH` (the launcher checks
   `blender.exe` first on Windows).
3. The environment allowlist includes the Windows-specific variables
   (`USERPROFILE`, `SYSTEMROOT`, `WINDIR`, `TEMP`, `TMP`).
4. Expected differences to check: path separators in job directories (the
   code uses `PathBuf` throughout), process kill semantics (the launcher
   uses `std::process`, which maps to TerminateProcess on Windows), and
   the `--disable-autoexec` flag spelling in `--help` output.

## 8. Error categories

| Condition | Category |
|-----------|----------|
| No executable resolvable; configured/env path missing or not executable; invalid request; unwritable working directory | `InvalidInput` |
| Deadline expired (child killed and reaped) | `ResourceExhausted` |
| Spawn failure; exit without a valid response; malformed or protocol-incompatible response; bridge-reported `backend_failure`; unparsable `--version` output | `BackendFailure` |

## 9. Scope boundaries (LM-006, LM-007, LM-008, LM-009)

- No persistent worker: one bounded process per job (DESIGN.md 3.2).
- No arbitrary model-generated Python: the bridge is reviewed application
  code embedded in the binary; request payloads are data only.
- No network service: neither the launcher nor the bridge opens sockets.
- LM-006 delivers discovery and the bridge; LM-007 adds the composable
  scene operations above (primitives, transforms, parent/join composition)
  plus the staged-native-file lifecycle and the versioned protocol schema.
- LM-007 has no specialized object generators (e.g. no gear or bracket
  builders) and no `BackendAdapter` registry wiring yet; those remain later
  assignments.
- LM-008 adds read-only geometry measurement (`mesh.inspect`),
  deterministic acceptance fixtures (`mesh.create_fixture`; the closed
  fixture class is `mesh.create_cube`), the core check contract
  (`checks.rs`: bounds, dimensions, finite coordinates, applicability-gated
  manifold) and the staged-promotion gate. **Declared capability gap:**
  advanced self-intersection detection is deferred — the check always
  reports `skipped` and never blocks (LM-008 scope boundary).
- The check gate is not wired into `RunEngine` (out of LM-008 scope): the
  evaluator and `StagedScene::promote` are the integration points for later
  assignments. Pure evaluation leaves evidence references empty; callers
  attach them (DESIGN.md 11).
- LM-009 adds deterministic inspection view rendering (`view.render`):
  seven fixed cameras with documented framing rules, CPU/GPU device
  selection that never requires a GPU, and launcher-side verification,
  normalization and image/revision hashes. **Photorealistic rendering and
  automated visual judgments are deferred to later work** (LM-009 scope
  boundary): the operation delivers reproducible inspection images and
  audit metadata, not image-quality judgments. CLI wiring is LM-010 and
  image consumption is LM-012.