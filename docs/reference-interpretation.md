# Reference interpretation

**Implements:** LM-017 (DESIGN.md sections 6.1, 6.2, 10; ADR 0008).
**Code:** `crates/core/src/interpret.rs` (import, constraints, comparison),
`crates/core/src/records.rs` (reference record enrichment),
`crates/core/src/storage.rs` (reference persistence),
`crates/core/tests/interpret.rs` (acceptance tests),
`fixtures/contracts/v1/reference_imported.json` (contract fixture).
**Predecessors:** the reference record of LM-002, the render provenance of
LM-009 (`docs/backend-adapter-contract.md`), the observation contract of
LM-012 (`docs/visual-observation.md`, ADR 0007).

This document describes the reference interpretation service and is
normative for LM-017 behavior. Scope boundary (assignment, verbatim):
"Automatic OCR and arbitrary drawing interpretation are not required." The
service imports dimensioned references with provenance, represents explicit,
inferred and unknown constraints, detects conflicts, and runs deterministic
silhouette comparisons where projection and scale are known. It does not
recognize text, interpret arbitrary drawings, or decode image pixels
(DESIGN.md 6.3: "Geometry measurements take precedence for dimensional
claims").

## 1. Placement and arrangement

- The contract and service live in `libremodeler_core::interpret`; the
  record-level types that persist with a `Reference` (`DimensionProvenance`,
  `DeclaredDimension`, `ReferenceScale`) live in `libremodeler_core::records`
  (ADR 0008). No new crate: the module depends only on existing core
  contracts and `sha2`.
- Interpretation is caller-driven: callers supply references, claims and
  assumptions; the service validates, groups, detects conflicts and reports.
  It never executes operations or edits records beyond the import copy.

## 2. Reference records and provenance

A `Reference` (LM-002) carries, in addition to its identity and URI
(additive optional fields, omitted when unset — contract v1 is unchanged):

- `sha256`: content checksum (64 lowercase hex characters);
- `media_type`: e.g. `image/png`, `image/jpeg`;
- `width_px` / `height_px`: pixel dimensions of raster content;
- `view`: an optional `RenderView` label associating the reference with a
  front/side/top/perspective view (DESIGN.md 6.2: views are associated with
  camera information *where known*; pose-level camera data is not part of
  the reference record);
- `scale`: `ReferenceScale { meters_per_px, provenance }` — the drawing
  scale, finite and positive;
- `dimensions`: `Vec<DeclaredDimension>` — dimensions declared on the
  reference;
- `notes`: user-provided notes (DESIGN.md 6.1).

Every dimension and scale value carries a `DimensionProvenance`:
`explicit` (stated by the user or on the drawing), `inferred` (derived by
the caller) or `unknown`. **An unknown dimension carries no value**:
`DeclaredDimension::value_m` must be absent when provenance is `unknown`.
The service never invents precision (DESIGN.md 10.2).

## 3. Raster import

`import_raster_reference(store, source, spec)`:

1. Reads the source file with a size cap (`MAX_RASTER_REFERENCE_BYTES`,
   32 MiB; larger files are `ResourceExhausted`).
2. Sniffs the media type from magic bytes. PNG (`image/png`) and JPEG
   (`image/jpeg`) are supported; anything else is rejected with a structured
   `UnsupportedMedia` error. GIF/WebP are known provider media types but are
   not imported (no header parser; recorded limitation).
3. Extracts pixel dimensions from container headers only — PNG IHDR or a
   bounded JPEG SOF marker scan. No pixel data is decompressed (ADR 0007:
   image decoding belongs with the evidence/tooling layer).
4. Computes the SHA-256 of the bytes.
5. Copies the original into the project at
   `references/<reference_id>/<basename>` (originals are preserved,
   DESIGN.md 6.1). Re-importing the same id with identical content is
   idempotent; identical id with differing content is rejected. The source
   file is never moved or modified.
6. Builds the enriched `Reference` from the spec (`label`, `view`, `scale`,
   `dimensions`, `notes`), validates it and saves it via
   `ProjectStore::save_reference` (`references/<reference_id>/record.json`).

The returned `RasterImportReport` carries the saved, enriched `Reference`
(including the measured provenance and the project-relative URI of the
stored content) plus a `content_copied` flag saying whether this import
copied the source or found an identical copy already in place.

## 4. Constraints, consensus and conflicts

`interpret_references(input)` groups every claim per feature (references'
declared dimensions first, then caller-supplied `user_claims`):

- **Consensus**: a single valued claim keeps its value and provenance.
  Multiple claims are compatible when their tolerance intervals
  (`value ± tolerance`, absent tolerance = point) intersect; the consensus
  is then the interval midpoint with half-width as tolerance, downgraded to
  `inferred` provenance (multi-source consensus is never explicit).
- **Conflict**: valued claims whose intervals do not intersect produce an
  `InterpretationConflict` listing all claims of the feature. Unknown-provenance
  claims never conflict (they carry no value).
- **Unresolved features**: features with no consensus (unknown-only or
  conflicting) are reported in `unresolved_features`.

## 5. Assumptions and clarification

Caller-recorded assumptions (e.g. for occluded features DESIGN.md 6.2:
"Treat unseen surfaces and occluded details as uncertain") pass through the
report unchanged; the service never contradicts them.

A deterministic `ClarificationRequest` (question + reason) is raised when
conflicts exist or when unresolved features remain — i.e. when conflicting
references or consequential unknowns prevent a justified decision
(DESIGN.md 6.2: "Ask the user when conflicting references or consequential
unknowns prevent a justified decision"). When every feature has a consensus,
no clarification is requested.

## 6. Aligned silhouette comparison

`compare_silhouettes(request)` compares two `SilhouetteFrame`s — a binary
mask with `view`, pixel dimensions, optional `meters_per_px` and a
provenance source (`Reference`, `Render`, or `Synthetic`):

- **Calibration preconditions** (DESIGN.md 6.3: "Use deterministic image
  comparisons only when alignment, projection, and scale are known or
  documented"). The request must document the alignment (`alignment`,
  non-empty). When any of the following holds, the result is
  `Inconclusive` with a structured reason and **no metric values**:
  - `ViewMismatch` — the frames represent different views ("Do not compare
    unrelated views as if they were aligned");
  - `PerspectiveProjection` — either frame is a perspective view (silhouette
    comparison requires orthographic projection);
  - `DimensionMismatch` — the pixel grids differ;
  - `UnknownScale` — either frame lacks `meters_per_px` (uncalibrated
    comparisons never establish absolute dimensions);
  - `ScaleMismatch` — the frames declare different scales;
  - `EmptySilhouette` — either frame has no set pixels.
- **Measurement** (calibrated frames only): intersection/union pixel counts,
  IoU, the symmetric-difference count, and the signed silhouette-centroid
  offset in meters (pixel centers at `(col + 0.5, row + 0.5)`; model minus
  reference). The comparator performs **no automatic alignment**: alignment
  is a precondition, so misalignment is measured and reported, never
  silently corrected.
- **Verdict**: `Pass` when IoU ≥ `iou_threshold` and both centroid offsets
  are within `max_offset_m`; otherwise `Fail` (with measurements). Visual
  similarity scores cannot establish engineering accuracy by themselves
  (DESIGN.md 10.2); geometry measurements take precedence.

Invalid requests (mask length ≠ `width_px * height_px`, thresholds out of
range, non-finite values) fail with `ContractError` — they are caller errors,
not inconclusive outcomes.

## 7. Persistence

`ProjectStore` persists reference records at
`references/<reference_id>/record.json` (one document per id, atomic write,
`check_file_stem` path safety — the same pattern as `plans/` and
`feedback/`):

- `save_reference(&Reference)` — validates, checks project ownership, writes;
- `load_reference(&ReferenceId)` — `NotFound`/corrupt/foreign documents fail
  closed;
- `references()` — lists all records sorted by id; directories without
  `record.json` are skipped (user-placed content under `references/` is
  allowed); corrupt, misnamed or foreign records fail closed, mirroring
  `revisions()`.

## 8. Boundaries and handoff

- **Decode-free**: import reads headers and hashes bytes; comparison consumes
  masks. Extracting silhouettes from rendered images (Blender bridge pixel
  access) or from raster drawings is evidence/tooling work assigned by ADR
  0007, not core.
- **No OCR, no drawing interpretation** (scope boundary); declared dimensions
  come from callers/references, never from recognized text.
- **No CLI surface** in LM-017; CLI wiring (`reference import` etc.) is a
  handoff item.
- Import supports PNG and JPEG; GIF/WebP import is future work.