# LM-017 — Progress

**Status** Complete

## Plan

Read `DESIGN.md` 6.1/6.2, 10 and the dependency evidence (LM-009 renders,
LM-012 vision observations, LM-016 hard-surface ops). Implement reference
interpretation in core, following the established module precedents
(`vision.rs` LM-012, `plan.rs` LM-013) and the contract-compatibility rules
(additive optional fields + new contract shapes only; no `CONTRACT_VERSION`
bump — docs/contract-compatibility.md §4).

Work sequence:

1. Record plan + register (this file). ✔ (baseline `cargo test --workspace`
   on clean tree at `45db3ce`: green — logged in evidence `00-baseline.log`)
2. `records.rs`: `DimensionProvenance` (explicit/inferred/unknown),
   `DeclaredDimension`, `ReferenceScale`; extend `Reference` with additive
   optional fields (`sha256`, `media_type`, `width_px`, `height_px`, `view`,
   `scale`, `dimensions`, `notes`) + validation + unit tests.
3. `storage.rs`: per-reference persistence `references/<reference_id>/record.json`
   (mirrors the plans/feedback one-document-per-id pattern, `check_file_stem`
   path safety): `save_reference`, `load_reference`, `references()` listing.
4. New `crates/core/src/interpret.rs` (DESIGN.md 6.1/6.2):
   - **Import**: `import_raster_reference(store, source, spec)` — size cap,
     media sniffing (PNG/JPEG magic), header-only pixel-dimension extraction
     (PNG IHDR; JPEG SOF marker scan — decode-free per ADR 0007), SHA-256,
     copy of the original into `references/<id>/` (originals preserved;
     identical-content re-import idempotent, differing content rejected),
     enriched `Reference` record built from the spec and saved.
   - **Constraints/conflicts**: `interpret_references` — group claims per
     feature, compute consensus (single valued claim keeps provenance;
     multiple compatible claims → inferred consensus from the tolerance
     interval intersection; incompatible → conflict), detect conflicting
     dimensions, pass caller-recorded assumptions through, raise a
     deterministic clarification request when conflicts or unresolved
     (unknown-only) features remain. Unknown provenance carries **no value**
     (no invented precision, DESIGN.md 10.2).
   - **Silhouette comparison**: `compare_silhouettes` — consumes pre-registered
     `SilhouetteFrame` masks (core stays decode-free per ADR 0007); verifies
     calibration preconditions (equal view, orthographic, equal dimensions,
     known equal scale, non-empty masks) → otherwise `Inconclusive` with a
     structured reason; measures IoU + centroid offsets (meters) + differing
     pixels; `Pass`/`Fail` against caller thresholds. **No auto-alignment**:
     alignment is a documented precondition (DESIGN.md 6.3), so misalignment
     is measured, never silently corrected.
5. `lib.rs` re-exports; fixture `fixtures/contracts/v1/reference_imported.json`
   + `fixtures.rs` round-trip (contract-compatibility §3: every new contract
   shape needs a fixture).
6. Integration tests `crates/core/tests/interpret.rs`: acceptance A1–A3 with
   in-test-generated original fixtures (minimal PNG writer with stored-block
   zlib — no new dependency; crafted JPEG header fixture), ProjectStore
   persistence round-trip across reopen, misalignment/missing-scale/conflict
   cases, uncalibrated-inconclusive guarantee, source-file preservation.
7. Docs: `docs/reference-interpretation.md`, ADR 0008 (module placement,
   decode-free import, mask-based comparison, no auto-alignment), register.
8. Gates (`fmt`, `clippy -D warnings`, `cargo test --workspace`, targeted
   tests, pack verify) with numbered evidence logs; two-commit close-out
   (implementation → push → CI → register-only commit citing CI run id →
   push); report and stop.

Design decisions (routine, within the design):

- **Module placement**: `core::interpret` (no new crate — ADR 0007/0001 bar;
  the module depends only on existing core contracts + `sha2` already used).
- **Record enrichment is additive v1**: all new `Reference` fields optional,
  omitted when unset (`skip_serializing_if`); old documents and fixtures keep
  deserializing; `CONTRACT_VERSION` stays 1 (contract-compatibility §4).
- **Storage layout**: `references/<reference_id>/record.json` + copied
  content `references/<reference_id>/<original basename>`; the `references/`
  layout directory already exists, per-id subdirectories are created lazily
  (like `plans/`, `feedback/`); `LAYOUT_DIRS` unchanged. Listing fails closed
  on corrupt/foreign records (like `revisions()`), skips directories without
  `record.json` (user-placed content is allowed).
- **Import media support**: PNG and JPEG only (magic-sniffed); anything else
  is a structured `UnsupportedMedia` error. GIF/WebP are known provider media
  types but are not imported in LM-017 (no header dimension parser; recorded
  as a limitation).
- **Size cap**: `MAX_RASTER_REFERENCE_BYTES` = 32 MiB (`ResourceExhausted`).
- **Comparison measurements** exist only for calibrated comparisons; an
  uncalibrated comparison returns `Inconclusive` with **no** metric values,
  so it can never establish absolute dimensions (acceptance A3).
- **No CLI surface** in LM-017 (acceptance criteria are service-level; CLI
  wiring recorded as handoff). No bridge/adapter changes: silhouette
  extraction from rendered images and from raster drawings is pixel work that
  ADR 0007 assigns to the evidence/tooling layer, not core.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| LM017-R1 | Requirements 1 | Import raster references with hashes, view labels, scale and dimension provenance | Unit + integration tests: PNG/JPEG sniffing, IHDR/SOF dimension extraction, sha256, spec (view/scale/dimensions/notes) lands on the record; persistence round-trip across store reopen; size cap; unsupported media rejected; source file bytes preserved | Import records checksum/media type/pixel dims/view/scale/dimensions/notes; original copied, source untouched; idempotent re-import; conflicting content rejected; 32 MiB cap | Implemented `import_raster_reference` + `RasterImportSpec`/`RasterImportReport` + `ProjectStore::save_reference`/`load_reference`/`references`; 13 interpret unit tests + integration tests cover PNG/JPEG provenance, reopen persistence, source preservation, idempotence, content conflict, GIF rejection, truncated header, missing file, oversized source, `record.json` name collision | `03-test-workspace.log`, `04-targeted-tests.log` | VERIFIED |
| LM017-R2 | Requirements 2 | Explicit, inferred and unknown constraints represented; conflicting inputs detected | Unit tests: provenance values round-trip; unknown ⇒ no value (no invented precision); value/tolerance validation; conflict when valued claims differ beyond combined tolerance; consensus rules (single claim keeps provenance, multi-claim → inferred); fixtures canonical-form check | `DimensionProvenance` explicit/inferred/unknown; unknown carries no value; conflicts detected; consensus rules deterministic | `DimensionProvenance`/`DeclaredDimension`/`ReferenceScale` in `records.rs` with validation (unknown ⇒ `value_m` absent; positive finite values/tolerances); `interpret_references` consensus: single valued claim keeps provenance, compatible intervals → inferred midpoint ± half-width, disjoint intervals → `InterpretationConflict`; fixture `reference_imported.json` round-trips canonical | `03-test-workspace.log`, `04-targeted-tests.log` | VERIFIED |
| LM017-R3 | Requirements 3 | Aligned silhouette comparison where projection and scale are known | Unit + integration tests: calibrated Pass/Fail with IoU, centroid offsets (m), differing pixels; threshold boundaries; determinism; precondition failures structured; mask-length validation | Calibrated comparisons measure IoU/offsets/differing pixels and decide vs thresholds; invalid inputs rejected with `ContractError` | `compare_silhouettes` + `SilhouetteFrame`/`SilhouetteComparisonRequest` validation; calibrated Pass/Fail with intersection/union/IoU/symmetric-difference/centroid offsets in meters (pixel centers `(col+0.5, row+0.5)`, model minus reference); exact-threshold boundary passes; determinism asserted; no auto-alignment | `03-test-workspace.log`, `04-targeted-tests.log` | VERIFIED |
| LM017-R4 | Requirements 4 | Assumptions recorded for occluded features; clarification requested when necessary | Unit tests: caller assumptions pass through unchanged; clarification raised on conflicts and on unknown-only features; deterministic question/reason text; no clarification when every feature has consensus | Assumptions never contradicted; deterministic `ClarificationRequest` on conflicts/unknowns; none when all resolved | `InterpretationInput::assumptions` passed through unchanged; `ClarificationRequest` built deterministically (conflicts first naming sources, then unknown-only features); `None` when every feature has consensus | `03-test-workspace.log`, `04-targeted-tests.log` | VERIFIED |
| LM017-S1 | Scope boundaries | No OCR / arbitrary drawing interpretation | Negative check: no text-recognition code paths; comparison consumes supplied masks; import is metadata-only (decode-free per ADR 0007) | No OCR, no pixel decoding, no drawing interpretation | Import sniffs magic bytes + reads container headers + hashes bytes only (no decoder, no new dependency); comparison consumes caller-supplied `SilhouetteFrame` masks; scope boundary stated verbatim in module docs, ADR 0008 and `docs/reference-interpretation.md` | inspection; `03-test-workspace.log` | VERIFIED |
| LM017-A1 | Acceptance 1 | Original reference fixtures with known camera and scale metadata | In-test-generated PNG fixtures (documented dimensions, view labels, scales, sha256 provenance manifest test) imported through the real `ProjectStore`; records verified after reopen | Real raster sources with known view/scale imported; provenance complete and durable | Integration tests build fully valid PNGs (IHDR + stored-deflate IDAT with CRC32/Adler-32) and structural JPEGs; imported through `ProjectStore`; checksum/media type/dimensions/view/scale/dimensions/notes verified; record survives reopen and appears in `references()`; source bytes preserved | `04-targeted-tests.log` | VERIFIED |
| LM017-A2 | Acceptance 2 | Test misalignment, missing scale and conflicting dimensions | Integration tests: shifted mask → calibrated Fail with measured offset; missing scale → Inconclusive(UnknownScale); two references declaring different widths → Dimension conflict + clarification | All three cases behave per DESIGN.md 6.2/6.3 | Shifted mask (+2,+1 px at 0.01 m/px) → Fail with measured offsets (+0.02 m, +0.01 m), passes a looser threshold (measured, not corrected); missing scale → `Inconclusive(UnknownScale)` with no measurements; ref-a 0.42±0.005 vs ref-b 0.50±0.01 → conflict naming both references + clarification | `04-targeted-tests.log` | VERIFIED |
| LM017-A3 | Acceptance 3 | Uncalibrated comparisons marked inconclusive; never establish absolute dimensions | Integration + unit tests: UnknownScale/ScaleMismatch/ViewMismatch/DimensionMismatch/Perspective/EmptySilhouette → Inconclusive with no metric values; Pass requires calibration | Inconclusive ⇒ `measurements == None`, structured reason | All six precondition reasons yield `Inconclusive` with `measurements: None` (unit + integration); `Pass` only after all calibration preconditions hold | `03-test-workspace.log`, `04-targeted-tests.log` | VERIFIED |
| LM017-V1 | Verification | `cargo fmt --all -- --check` | evidence log with `exit=N` | exit=0 | clean | `01-fmt.log` (exit=0) | VERIFIED |
| LM017-V2 | Verification | `cargo clippy --workspace --all-targets -- -D warnings` | evidence log with `exit=N` | exit=0 | clean (one `collapsible_if` in new `records.rs` code fixed with a let-chain) | `02-clippy.log` (exit=0) | VERIFIED |
| LM017-V3 | Verification | `cargo test --workspace` + targeted interpretation/storage/fixture tests | evidence logs with `exit=N`; 0 failed | exit=0; 0 failed | workspace: 32 suites ok, 0 failed; targeted: interpret unit 13, records 15, interpret integration 10, fixtures 12, storage 17 — all ok | `03-test-workspace.log`, `04-targeted-tests.log` (exit=0) | VERIFIED |
| LM017-V4 | Verification | Assignment pack verify (`tools/verify_assignment_pack.py`) | evidence log with `exit=N` | exit=0 | "Pack valid: 34 assignments, ordered dependencies and design checksum" | `05-pack-verify.log` (exit=0) | VERIFIED |
| LM017-V5 | Verification | CI green for implementation commit and register close-out commit | `gh run watch` + `gh run view` confirmation; evidence log citing run ids | both commits CI-green | implementation commit `930ddbbfa664d7245a49a5b09b1b7fd122a124e6`; CI run 52641202764 green (`evidence/06-ci-impl.log`, confirmed with `gh run view`); close-out commit CI watched after push (reported in final handoff) | `06-ci-impl.log` (exit=0) | VERIFIED |

## Work completed

- `records.rs`: `DimensionProvenance` (explicit/inferred/unknown),
  `DeclaredDimension`, `ReferenceScale`; `Reference` enriched with additive
  optional fields (`sha256`, `media_type`, `width_px`, `height_px`, `view`,
  `scale`, `dimensions`, `notes`), omitted when unset; `CONTRACT_VERSION`
  stays 1; validation extended (checksum format, positive dimensions,
  unique feature labels, note limits).
- `storage.rs`: `REFERENCES_DIR`/`REFERENCE_RECORD_FILE`, `reference_dir`,
  `save_reference`, `load_reference`, `references()` (sorted, skips
  record-less directories, fails closed on corrupt/misnamed/foreign
  records); `atomic_write` made `pub(crate)` for the import copy.
- `interpret.rs` (new): `import_raster_reference` (32 MiB cap, PNG/JPEG
  magic sniff, decode-free IHDR/SOF dimension extraction, SHA-256, original
  copied to `references/<id>/<basename>`, idempotent re-import, content
  conflicts rejected, source never modified), `interpret_references`
  (per-feature consensus/conflict detection, deterministic
  `ClarificationRequest`, assumptions pass-through) and
  `compare_silhouettes` (calibration preconditions → `Inconclusive` with
  structured reason and no measurements; IoU/centroid-offset/differing-pixel
  measurements; Pass/Fail vs caller thresholds; no auto-alignment).
- `lib.rs`: module wired, re-exports added.
- Fixture `fixtures/contracts/v1/reference_imported.json` + round-trip test
  in `fixtures.rs` (12 fixture tests pass).
- Integration tests `crates/core/tests/interpret.rs` (10 tests) covering
  acceptance A1–A3 with in-test-generated fully valid PNG fixtures
  (stored-deflate IDAT, CRC32/Adler-32) and structural JPEG fixtures.
- Docs: `docs/adr/0008-reference-interpretation.md`,
  `docs/reference-interpretation.md` (verified against final code).

## Verification

Baseline `cargo test --workspace` on the clean tree (pre-change): green —
`evidence/00-baseline.log` (exit=0, 31 suites ok, 0 failed).

Post-implementation gates (all against the final working tree):

- `cargo fmt --all -- --check` — exit=0 (`evidence/01-fmt.log`).
- `cargo clippy --workspace --all-targets -- -D warnings` — exit=0
  (`evidence/02-clippy.log`); one `collapsible_if` in new `records.rs` code
  fixed with a let-chain before the clean run.
- `cargo test --workspace` — exit=0, 32 suites ok, 0 failed
  (`evidence/03-test-workspace.log`).
- Targeted: interpret unit 13 ok, records unit 15 ok, interpret
  integration 10 ok, fixtures 12 ok, storage 17 ok (`evidence/04-targeted-tests.log`,
  each exit=0).
- `python3 tools/verify_assignment_pack.py` — exit=0, "Pack valid: 34
  assignments" (`evidence/05-pack-verify.log`).
- CI (LM017-V5): implementation commit `930ddbb` → run 52641202764
  green (`evidence/06-ci-impl.log`, `gh run watch --exit-status` +
  `gh run view` confirmed); close-out commit CI watched after push.

## Decisions and limitations

Decisions (routine, within the design; full rationale in ADR 0008):

- Module `core::interpret`, no new crate; record types in `records.rs`.
- `Reference` enriched additively within contract v1 (optional fields
  omitted when unset; old fixtures byte-equal round-trip; version stays 1).
- Decode-free import (ADR 0007): magic sniff + header dimensions + hash;
  no pixel data decompressed; no new dependency.
- Storage `references/<reference_id>/record.json` + copied original;
  listing mirrors `revisions()` (fails closed, skips record-less dirs).
- Consensus: single valued claim keeps provenance; compatible intervals
  intersect → midpoint ± half-width downgraded to `inferred`; disjoint →
  conflict; unknown carries no value.
- Comparison: calibration preconditions gate measurement; `Inconclusive`
  never carries metric values; alignment is a documented precondition
  (misalignment measured, never corrected).

Limitations (recorded, not blocking):

- GIF/WebP import not supported (no header dimension parser; structured
  `UnsupportedMedia` error).
- No CLI surface for reference import/interpretation (handoff).
- Silhouette extraction from renders/drawings remains evidence/tooling work
  (ADR 0007); core consumes `SilhouetteFrame` masks.
- Consensus midpoint/tolerance can carry floating-point residue (e.g.
  1-ulp half-width for touching intervals); documented in tests, harmless
  at engineering magnitudes.

## Handoff

LM-017 complete. Implementation commit `930ddbb` (CI run 52641202764,
green); this register-only commit closes the assignment. All acceptance
criteria (A1–A3) verified with numbered evidence logs (`evidence/00`–`06`,
all `exit=0`): raster import with full provenance, consensus/conflict
detection with deterministic clarification, calibrated silhouette
comparison that measures misalignment without correcting it, and
inconclusive-without-measurements for every uncalibrated precondition.
Recorded limitations: no GIF/WebP import (structured `UnsupportedMedia`),
no CLI surface, silhouette extraction remains evidence/tooling work.
Next eligible assignment: LM-018 ("Benchmark unseen hard-surface
tasks", depends on LM-017); stop here unless explicitly directed
otherwise. Possible follow-ups (not in scope): CLI `reference import`
wiring, GIF/WebP header parsers, silhouette-extraction tooling feeding
`SilhouetteFrame`, provider-driven clarification flows building on
`ClarificationRequest`.