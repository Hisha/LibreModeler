# LM-012 — Progress

**Status**  Complete

## Baseline

HEAD `1ff4a1c` (= `origin/main`, LM-011 register close-out), clean tree.
Date 2026-12-29.

Dependencies LM-009 (reproducible inspection renders: `RenderView`,
`RenderArtifact`, `view.render` bridge op, seven-view workflow renders) and
LM-011 (provider contract in `core::provider`, `libremodeler-providers`
adapter with image payloads, capability gating/probing, structured-output
support, secrets/redaction) are complete, pushed and CI-green.

Environment: the owner-provided local OpenAI-compatible endpoint
(`http://192.168.10.25:8091/v1`, model `qwen4-35b-strata`, no API key) is
**live and verified multimodal** for this assignment: a probe with a 1x1 red
PNG returned `"Red"` with `finish=stop`, and a `response_format` json_schema
probe returned schema-valid JSON. The owner noted this endpoint is the same
model family used for LibreModeler development itself. Endpoint configuration
is supplied via runtime environment variables only and is never committed to
source (LM-011 R005 rule carries over).

## Objective

Deliver the visual observation service (DESIGN.md 5.1, 6, 10): ground model
observations in references and generated render images. Support a native
multimodal provider or a separately configured vision provider through the
same observation contract; pass actual images with identifiers and view
metadata; validate structured observations and retain image provenance;
represent discrepancy region, uncertainty and suggested action without
treating confidence as measurement; return inconclusive when images are
missing, incompatible or insufficient. Scope boundary (verbatim): "No
universal reconstruction or guaranteed image similarity."

## Design decisions (routine choices within DESIGN.md 3.4, 5.1, 5.2, 6, 10)

1. **Home — new `core::vision` module** (`crates/core/src/vision.rs`), not a
   separate `vision` crate. The observation contract is a shared domain
   contract (like `core::provider` and `core::checks`) and the service
   depends only on core types (`ProviderAdapter` trait, `RenderView`,
   evidence validators, `CancellationToken`, `sha2` already a core dep).
   DESIGN.md 3.4: "The exact crate split may change during implementation.
   Preserve these responsibility boundaries" and "Avoid splitting crates
   solely to match this example". Recorded in ADR 0007.
2. **Same contract for native multimodal and separate vision providers**
   (R001): `VisualObservationService` holds an `Arc<dyn ProviderAdapter>` —
   whichever adapter the caller supplies (the native multimodal planner's or
   a dedicated vision provider's) is irrelevant to the contract. The caller
   wires the arrangement; the observation path, validation and outcome
   semantics are identical.
3. **Confidence is qualitative, never a measurement** (R003):
   `ObservationConfidence` is an ordinal enum (`Low`/`Medium`/`High`),
   enforced by the response schema's enum constraint. No numeric confidence
   field exists anywhere in the contract (DESIGN.md 6.3: "Avoid treating a
   vision model's numeric confidence as a calibrated measurement").
4. **Outcome model** (R004; DESIGN.md 10.2): `observe()` returns
   `Result<ObservationOutcome, ObservationError>` where
   `ObservationOutcome = Observed(report) | Inconclusive(reason, detail)`.
   Inconclusive reasons: `MissingImages` (declared image file absent or
   unreadable), `IncompatibleImages` (checksum mismatch, unsupported media
   type, empty/oversized payload, path escape), `InsufficientImages` (no
   images, or a required role absent among usable images),
   `ProviderWithoutImageInput` (capability `Unavailable` — the text-only
   case), `UnreliableResponse` (no content, unparseable, schema-invalid, or
   referencing an image that was not supplied). Exchange-level failures
   (transport/timeout/cancellation/HTTP/auth/rate-limit/server/malformed/
   internal) propagate as `ObservationError::Provider(ProviderFailure)` so
   callers can distinguish "exchange failed" from "evidence inconclusive".
   Setup failures (e.g. image directory missing) are
   `ObservationError::Setup(ContractError)`. An inconclusive outcome is never
   a pass (DESIGN.md 10.2: "A required inconclusive check prevents an
   automatic pass").
5. **Text-only providers cannot pass autonomous visual acceptance** (A3):
   the service checks `capabilities().image_input_available()` before
   building the request; `Unavailable` short-circuits to
   `Inconclusive(ProviderWithoutImageInput)` without any exchange (mirrors
   the LM-011 gate, but at the observation-contract level so the *outcome*
   — not just a failure — is honest).
6. **Provenance retained end to end** (R002): the report carries, per
   supplied image, its id, role, view, path, declared sha256, media type and
   declared dimensions plus the verified byte count actually sent; plus
   provider provenance (descriptor ids, echoed model, capability states at
   observation time, finish reason). Image bytes are SHA-256 verified against
   the declared checksum before sending (DESIGN.md 6.1 reference-record
   fields; 6.3: observations "identify the reference and render IDs, relevant
   view or region").
7. **Structured observations**: the service builds a fixed `ResponseSchema`
   (`visual_observation`: array of objects with `image_id`, `region`,
   `discrepancy`, `uncertainty`, `confidence` enum, optional
   `suggested_action`). The schema is attached to the request when the
   provider's structured-output capability is available (LM-011 gate applies);
   otherwise the exact JSON shape is spelled out in the prompt instructions.
   **Local validation always runs** (DESIGN.md 5.2: "Validate every returned
   operation against the local schema even if the provider claims to enforce
   it"), including image-id membership against the supplied set and
   non-empty region/discrepancy/uncertainty.
8. **New typed id `ImageId`** ("image" kind) via the existing `typed_id!`
   macro (supporting change to `core::id`, required by R002 "images with
   identifiers").
9. **Image loading in the service**: specs carry project-relative paths
   (`validate_relative_path`), resolved under a caller-provided base
   directory with a canonicalized containment check (DESIGN.md 13.1 trust
   boundary); declared dimensions are metadata (explicit/unknown per
   DESIGN.md 6.1) — the service does **not** decode images or measure
   dimensions (no new dependency; geometry measurements take precedence for
   dimensional claims, DESIGN.md 6.3). "Incompatible" covers real-world
   inconsistencies found at load time, not declared-media-type typos (those
   are rejected at spec construction).
10. **Temperature**: left unset (`None`, endpoint default). The observation
    contract does not require deterministic sampling; reproducibility of the
    *renders* is LM-009's job. Documented as a limitation.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| R001 | Requirements | Support a native multimodal provider or a separately configured vision provider through the same observation contract | Unit tests + inspection | `VisualObservationService` works with any `ProviderAdapter` (`Arc<dyn ProviderAdapter>`); the observation path/validation/outcome semantics do not depend on which arrangement supplies the adapter; documented | `VisualObservationService::new(Arc<dyn ProviderAdapter>)`; tests exercise the service with the real `OpenAiCompatibleAdapter` and with mock adapters — no provider-specific code in core; arrangement is a caller wiring choice, documented in `docs/visual-observation.md` §1 and ADR 0007 | `02-test-workspace.log` (23 core vision tests incl. mock-adapter tests); `00-fmt.log`–`03-pack-verify.log` | COMPLETE |
| R002 | Requirements | Pass actual images with identifiers and view metadata; validate structured observations; retain image provenance | Unit tests (mock adapter request capture) + integration test through the real adapter + wire mock server | Real image bytes sent as provider image parts with id/role/view/sha256/dimension labels; observations validated against the fixed schema locally (including image-id membership); report retains per-image provenance and provider provenance | `ObservationImage` carries typed `ImageId`, role, optional `RenderView`, path, sha256, media type, declared dimensions; service loads + SHA-256-verifies bytes, sends image parts with per-image text labels, validates responses locally (schema + image-id membership + non-empty fields), and the report retains per-image provenance (id/role/view/path/declared sha256/media/declared dims/bytes sent) plus provider provenance (descriptor ids, model echo, capability states, schema requested, finish reason) | `02-test-workspace.log`; wire assertions in `crates/providers/tests/vision_service.rs`; live report `evidence/artifacts/report.json` | COMPLETE |
| R003 | Requirements | Represent discrepancy region, uncertainty and suggested action without treating confidence as measurement | Unit tests + schema inspection | `VisualObservation` carries `region`, `uncertainty`, optional `suggested_action`; confidence is the qualitative enum `low/medium/high` (schema-enforced); no numeric confidence anywhere in the contract | `VisualObservation` has `region`, `discrepancy`, `uncertainty`, `confidence: ObservationConfidence` (enum Low/Medium/High, schema-enforced), optional `suggested_action`; grep confirms no numeric confidence field exists anywhere in the contract | `06-scope-boundary.log` (grep + enum dump); unit tests in `02-test-workspace.log` | COMPLETE |
| R004 | Requirements | Return inconclusive when images are missing, incompatible or insufficient | Unit tests per reason case | `Inconclusive` outcome with the matching reason: `MissingImages` (file absent/unreadable), `IncompatibleImages` (checksum mismatch/unsupported media/empty/oversized/path escape), `InsufficientImages` (none supplied/required role absent), `ProviderWithoutImageInput`, `UnreliableResponse`; never an error masquerading as a pass | All five inconclusive reasons implemented with dedicated unit tests each (missing file, checksum mismatch, path escape, empty payload, no images, required role absent, text-only provider, malformed/schema-invalid/hallucinated response); exchange failures stay distinct as `ObservationError::Provider` | `02-test-workspace.log` (23 core vision tests, one per reason path) | COMPLETE |
| A001 | Acceptance criteria | Contract tests verify image payloads and observation validation | Unit tests (core) + integration test (providers crate, real adapter + std TcpListener mock server) | Tests assert: image parts carry the exact bytes/labels captured at the adapter boundary; valid observation JSON parses and validates; malformed JSON, schema violations, unknown image ids, empty required strings and wrong enums are rejected as `UnreliableResponse` | 23 core unit tests (payload capture, schema strictness, local validation, every inconclusive reason, text-only gate) + 5 full-stack integration tests over the std TcpListener mock server (exact image bytes and labels on the wire, `response_format` attachment, provenance, downgrade flow, malformed response, unknown image id) | `02-test-workspace.log` (28 tests: 23 core + 5 providers integration) | COMPLETE |
| A002 | Acceptance criteria | A live vision smoke test compares a known reference/render pair and records evidence when configured | Opt-in live run (`LIBREMODELOR_PROVIDER_LIVE=1` + endpoint env) against the owner-provided endpoint; fixtures generated deterministically in-test; full report + fixture artifacts saved under `evidence/` | When configured: probe, observe a known pair (reference: red block top-left; render: red block bottom-right), assert `Observed` with non-empty observations referencing supplied ids; save the report JSON and the two fixture PNGs under `assignments/LM-012/evidence/`. When unconfigured: loud skip, exit 0 | **Live run executed 2026-12-29** against the owner-provided endpoint: probe verified image_input + structured_output; known pair generated in-test by a dependency-free stored-deflate PNG encoder (64x64, red 24x24 block: reference top-left at (8,8), render bottom-right at (32,32)); outcome `Observed` with 2 observations referencing `ref-plate`/`render-plate`, `finish=stop`, model echo `qwen4-35b-a3b-ud-q4_k_xl`. The model correctly located the block in both images and identified the position shift with explicit uncertainty and a suggested re-render action. Report JSON + both fixture PNGs saved under `evidence/artifacts/`; PNGs verified structurally (valid signature/chunks/CRC) and semantically (red-pixel bboxes x8–31/y8–31 vs x32–55/y32–55). Skip path also exercised (exit 0, loud SKIP) | `05-live-vision.log`, `04-live-vision-skip.log`, `artifacts/report.json`, `artifacts/reference.png`, `artifacts/render.png` | COMPLETE |
| A003 | Acceptance criteria | A text-only provider cannot pass autonomous visual acceptance | Unit test with a text-only mock adapter (`image_input` `Unavailable`) | `observe()` returns `Inconclusive(ProviderWithoutImageInput)` without calling `complete()`; no code path yields `Observed` for such a provider | Service checks `capabilities().image_input_available()` **before any filesystem access or exchange**; text-only mock adapter → `Inconclusive(ProviderWithoutImageInput)` with zero `complete()` calls (unit test asserts the call counter); end-to-end integration test covers the LM-011 runtime-downgrade path (HTTP 400 image rejection → capability `Unavailable` → later observation inconclusive without an exchange) | `02-test-workspace.log` (`text_only_adapter_yields_inconclusive_without_any_exchange`, `image_rejection_downgrades_capability_and_blocks_later_observation`) | COMPLETE |
| D001 | Deliverable | `assignment-progress.md` maintained throughout | Inspection | Register updated with plans, actual results, decisions, limitations and handoff | this file | — | COMPLETE |
| D002 | Deliverable | Evidence saved under `assignments/LM-012/evidence/`; no credentials recorded | Inspection | Numbered logs ending `exit=N`; fixture artifacts for the live run; grep for credential-like strings clean; evidence dir git-ignored (only `.gitkeep` tracked) | Logs `00`–`07` + `artifacts/` (report.json, reference.png, render.png) saved; every log ends `exit=0`; git grep for endpoint/credential strings clean in source (endpoint IP appears only in progress registers per LM-011 precedent — environment baseline documentation, no credential exists); evidence dir git-ignored (`git check-ignore` confirmed; only `.gitkeep` tracked) | `06-scope-boundary.log`, `07-config-hygiene.log` | COMPLETE |
| D003 | Deliverable | Work committed and pushed; CI checked | Inspection | Commits pushed to `origin/main` (authorized); CI green on implementation SHA | Implementation `f4467e0` + lint fix `27d3518` pushed; CI run 52502172232 (`f4467e0`) failed at Lint (clippy 1.101 `chunks_exact_to_as_chunks` lint, newer than local 1.93.1 — fixed in `27d3518` using `as_chunks_mut`, stable since 1.88); CI run **52502923600** (`27d3518`) **success** (fmt/lint/build/test all green) | `08-ci.log` | COMPLETE |

## Work sequence

- [x] Read `DESIGN.md` (5.1, 5.2, 6, 10), `AGENTS.md`, this assignment;
      inspect existing code (LM-011 provider contract and adapter, LM-009
      render artifacts, checks/evidence/id patterns); probe the live
      endpoint's vision and structured-output support (both confirmed).
- [x] Write this register (In progress) with plan and requirement rows.
- [x] Core: `ImageId` in `id.rs`; `crates/core/src/vision.rs` (observation
      contract, schema/prompt builders, `VisualObservationService`,
      inconclusive semantics) + unit tests with a mock adapter (23 tests).
- [x] Integration test in `crates/providers` (real adapter + std TcpListener
      mock server): full-stack observation over the wire (5 tests).
- [x] Live vision smoke test (opt-in, deterministic in-test PNG fixtures,
      known reference/render pair, evidence artifacts saved) — live run
      executed and passed (A2 COMPLETE).
- [x] Docs: `docs/visual-observation.md`, ADR 0007 (vision module placement).
- [x] Run fmt/clippy/test + assignment-pack verifier; capture evidence `00`…`08`.
- [x] Close the register (Complete) with CI run ids; two-commit close-out;
      stop.

## Decisions and limitations

Decision record: the ten design decisions are listed above; the module
placement choice is recorded in `docs/adr/0007-vision-module.md` and the
contract behavior in `docs/visual-observation.md`.

Limitations (honest scope of what was verified):

1. **Live verification covers the known-pair baseline path only.** The live
   run exercised probe (image_input and structured_output both Verified)
   and one observation of a deterministic synthetic pair against the
   owner-provided endpoint. The model correctly located the block in both
   images and identified the positional shift — but this is one task, one
   endpoint, one run. Observation quality on arbitrary renders (LM-010
   workflow output) is unmeasured here; LM-013 integration should record
   more.
2. **The service never decodes images.** Declared dimensions are metadata;
   no pixel measurements are made or validated (DESIGN.md 6.3: geometry
   measurements take precedence for dimensional claims). If decoding lands
   later, it belongs with the evidence/tooling layer, not the observation
   contract (ADR 0007).
3. **Region descriptions are words, not coordinates.** The contract
   deliberately avoids inventing pixel geometry the provider cannot see;
   the system prompt instructs qualitative region language. The live model
   complied ("upper-left quadrant", "lower-right quadrant") with explicit
   uncertainty about exact displacement.
4. **Confidence is qualitative by design.** There is no numeric confidence
   field anywhere in the contract (schema-enforced enum
   `low/medium/high`); confidence must never be consumed as a calibrated
   measurement (DESIGN.md 6.3, 10.2).
5. **Temperature is left unset** (endpoint default); observation
   reproducibility is not guaranteed, while render reproducibility remains
   LM-009's concern.
6. **Model echo differs from the requested alias.** The live endpoint
   echoed `qwen4-35b-a3b-ud-q4_k_xl` for the requested `qwen4-35b-strata`
   (endpoint-side alias resolution). The report records the echo verbatim
   as provenance rather than asserting equality with the request.
7. **Reasoning-model token budgets.** The live test uses a 4096-token
   budget because the endpoint emits `reasoning_content` before visible
   content (LM-011 lesson); small budgets truncate mid-reasoning
   (`finish=Length`, empty content) and surface as
   `Inconclusive(UnreliableResponse)`, not as a transport error.
8. **The prompt fallback path is exercised only by mock tests.** Endpoints
   without `response_format` support receive the JSON shape spelled out in
   the system message; the live endpoint supports json_schema, so the
   fallback was not exercised against a real endpoint.
9. **Windows is unverified for this code** like the rest of the workspace;
   path handling uses the existing core validators and canonicalization,
   but no Windows CI runner exists.
10. **CI toolchain is newer than the local one.** CI installs
    `dtolnay/rust-toolchain@stable` (clippy 1.101 at the time of writing);
    the local toolchain is 1.93.1, which predates the
    `chunks_exact_to_as_chunks` lint that failed the first CI run (fixed in
    `27d3518` with `as_chunks_mut`, stable since 1.88 so compatible with the
    workspace `rust-version`). Local gates are therefore a necessary but not
    sufficient check; CI remains the authority. No rustup is available
    locally to pre-check newer lints (installing one would need owner
    authorization).

## Handoff

Read `assignment.md` and this register. LM-012 is implemented, tested
(unit + full-stack mock + live), documented (`docs/visual-observation.md`,
ADR 0007), committed (`f4467e0` + lint fix `27d3518`) and CI-green
(run 52502923600). The observation contract (`libremodeler_core::vision`)
is ready for orchestration (LM-013) to consume: a workflow can wire either
the native multimodal planner's adapter or a dedicated vision provider's
adapter into `VisualObservationService` and gate acceptance on `Observed`
outcomes (inconclusive never passes). Do not start LM-013 without an
explicit instruction.