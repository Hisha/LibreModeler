# ADR 0008 — Reference interpretation module (core::interpret); decode-free import; mask-based comparison

**Status:** Accepted (LM-017, 2026-12-29)
**Design sections:** 3.4, 6.1, 6.2, 6.3, 10

## Context

LM-017 introduces reference interpretation: importing raster references with
hashes, view labels, scale and dimension provenance; representing explicit,
inferred and unknown constraints and detecting conflicts; aligned silhouette
comparison where projection and scale are known; and recording assumptions
with clarification requests for consequential unknowns (DESIGN.md 6.1, 6.2,
6.4 step 1).

LM-012's ADR 0007 deliberately kept the observation contract decode-free and
anticipated the follow-up: "If image decoding lands later, it belongs with
the evidence/tooling layer, not in the observation contract." LM-017 is that
follow-up, so the same boundary must decide where interpretation lives and
what it may decode.

## Decision

- **The interpretation contract and service live in
  `crates/core/src/interpret.rs`** (module `libremodeler_core::interpret`):
  raster reference import, the constraint/conflict model
  (`DimensionClaim`, `InterpretationReport`, `InterpretationConflict`,
  `ClarificationRequest`) and the aligned silhouette comparison
  (`SilhouetteFrame`, `SilhouetteComparisonRequest`, `SilhouetteComparison`,
  `compare_silhouettes`). Record-level types that persist with a `Reference`
  (`DimensionProvenance`, `DeclaredDimension`, `ReferenceScale`) live in
  `records.rs` next to the record they extend. **No new workspace member**:
  the module depends only on existing core contracts and on `sha2` (already a
  core dependency), so it does not meet the ADR 0001 bar for a new crate and
  follows the ADR 0007 precedent.
- **`Reference` is enriched additively within contract v1.** The new fields
  (`sha256`, `media_type`, `width_px`, `height_px`, `view`, `scale`,
  `dimensions`, `notes`) are optional and omitted when unset, old documents
  and fixtures keep deserializing, and `CONTRACT_VERSION` stays `1`
  (docs/contract-compatibility.md §4). A new fixture
  (`fixtures/contracts/v1/reference_imported.json`) covers the new contract
  shape (§3).
- **Import stays decode-free.** Media type is sniffed from magic bytes
  (PNG/JPEG only in LM-017), pixel dimensions are read from container
  headers (PNG IHDR; JPEG SOF marker scan), and the SHA-256 is computed over
  the bytes; no pixel data is ever decompressed (ADR 0007). The original
  file is copied into `references/<reference_id>/` so originals are preserved
  (DESIGN.md 6.1); identical-content re-import is idempotent and differing
  content under the same id is rejected.
- **Silhouette comparison consumes pre-extracted binary masks
  (`SilhouetteFrame`).** Extracting silhouettes from rendered images or from
  raster drawings is pixel work and belongs to the evidence/tooling layer
  (ADR 0007), not core; the comparison service implements the deterministic
  part: calibration preconditions, IoU, centroid offsets in meters and
  differing-pixel counts, with `Pass`/`Fail` against caller thresholds. An
  uncalibrated comparison returns `Inconclusive` with no metric values, so it
  can never establish absolute dimensions (DESIGN.md 6.3, 10.2).
- **No automatic alignment.** Alignment is a documented precondition of a
  comparison (DESIGN.md 6.3: "only when alignment, projection, and scale are
  known or documented"), and the request carries the alignment description.
  The comparator measures the residual centroid offset instead of correcting
  it, so misalignment is detected and reported rather than silently hidden.
- **Unknown provenance carries no value.** `DeclaredDimension::value_m` is
  optional and must be absent when provenance is `unknown`; a consensus from
  multiple compatible claims is downgraded to `inferred`. The service never
  invents precision (DESIGN.md 10.2).

## Alternatives considered

- **Adding an image-decoding dependency to core** (e.g. `flate2` plus a
  hand-written PNG decoder): rejected for LM-017. The acceptance criteria
  need header metadata and mask comparison, not pixel decoding; the dependency
  would need license/platform review (ADR 0002) and would cross the ADR 0007
  boundary without an assignment requiring it. If a later assignment needs
  pixel work in core, this ADR is the place to revisit it.
- **Automatic centroid alignment inside the comparator**: rejected. It would
  mask exactly the misalignment the acceptance criteria require to be
  detected, and it contradicts DESIGN.md 6.3's precondition rule.
- **A separate raster-reference record type instead of extending `Reference`**:
  rejected. DESIGN.md 6.1 describes one reference record containing checksum,
  media type, dimensions, view label, scale information and notes; additive
  optional fields deliver that without a second record concept or a version
  bump.
- **Importing GIF/WebP as well**: not done in LM-017 — no header dimension
  parser is provided for them, and inventing one is outside the acceptance
  criteria. They remain known provider media types (vision path) only;
  recorded as a limitation.

## Consequences

- `libremodeler-core` grows one module (`interpret`) plus a storage API
  (`ProjectStore::save_reference`/`load_reference`/`references`); fmt,
  clippy and CI are unchanged apart from the new code.
- LM-018 (benchmark) and later interpretation work can import references and
  run deterministic comparisons without new dependencies.
- Silhouette extraction from real renders/drawings remains with the
  evidence/tooling layer (Blender bridge pixel access or a future tooling
  crate); core consumes `SilhouetteFrame` masks. Recorded as a handoff.
- Windows/Linux portability is trivial: pure Rust over `std`, no process
  launching, no native dependencies.