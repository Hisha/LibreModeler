# Visual observation service

**Implements:** LM-012 (DESIGN.md sections 5.1, 6, 10; ADR 0007).
**Code:** `crates/core/src/vision.rs` (contract and service),
`crates/providers/tests/vision_service.rs` (full-stack mock tests),
`crates/providers/tests/vision_live.rs` (opt-in live smoke test).
**Predecessor:** the provider contract of LM-011
(`docs/provider-contract.md`, ADR 0006).

This document describes the visual observation service and is normative
for LM-012 behavior. Scope boundary (assignment, verbatim): "No universal
reconstruction or guaranteed image similarity." The service reports
grounded observations about supplied images; it does not reconstruct
models, compute similarity scores, or establish engineering accuracy
(DESIGN.md 10.2).

## 1. Placement and arrangement

- The contract and service live in `libremodeler_core::vision` (ADR
  0007); orchestration and any future caller depend on the contract, not
  on an adapter crate.
- `VisualObservationService` holds an `Arc<dyn ProviderAdapter>`. A
  native multimodal provider and a separately configured vision provider
  (DESIGN.md 5.1) are wiring choices of the caller: the observation path,
  validation and outcome semantics are identical for both. No
  provider-specific code or wire format exists in core (DESIGN.md 5.2).

## 2. Input contract

An `ObservationRequest` carries:

- `images`: `ObservationImage` declarations — a typed `ImageId`, a role
  (`Reference` or `Render`), an optional `RenderView` label, a
  project-relative path, the expected SHA-256, the media type (one of
  `KNOWN_IMAGE_MEDIA_TYPES`), and optional declared dimensions. The
  declaration mirrors the reference-record fields of DESIGN.md 6.1;
  declared dimensions are metadata — the service never decodes images or
  measures dimensions (DESIGN.md 6.3: "Geometry measurements take
  precedence for dimensional claims").
- `required_roles`: roles that must be present among the *usable* images
  for the observation to be meaningful (e.g. a reference/render
  comparison).
- `task`: the question or comparison the observations must serve.
- `max_output_tokens`: the token budget for the exchange.

Construction validates paths (`validate_relative_path`), checksums
(`validate_sha256`), media types, dimension consistency and unique image
ids; `observe()` re-validates defensively because fields are public.

## 3. Image loading and trust boundaries

Before any exchange, every declared image is loaded from the
caller-provided base directory:

- the resolved path must stay inside the base directory, even across
  symlinks (DESIGN.md 13.1);
- the file must be a regular, non-empty file at or below
  `MAX_PROVIDER_IMAGE_BYTES` (the cap is checked from metadata, before
  reading);
- the actual SHA-256 must match the declared checksum.

A failure at any step yields an inconclusive outcome (section 5), never a
partial observation set.

## 4. Request construction and structured output

The provider request carries:

- a **system message** spelling out the ground rules of DESIGN.md 6.3 —
  region in words, explicit uncertainty, qualitative confidence, no
  dimensional claims without scale — and the exact JSON shape
  (`{"observations": [...]}`);
- a **user message** with the task, then, per image, a text label
  (`id`, `role`, `view`, `sha256`, `media`, `declared_size`) followed by
  the actual image part (LM-011 `ProviderImage`, sent as a `data:` URL by
  adapters);
- the fixed `visual_observation` response schema when — and only when —
  the provider's structured-output capability is available (the LM-011
  gate). Endpoints without `response_format` support still work through
  the prompt fallback, because the system message always spells out the
  JSON shape.

The schema is strict (unknown fields rejected) and enumerates the
confidence values. **Local validation always runs**, regardless of
whether the provider claims to enforce anything (DESIGN.md 5.2), and
additionally checks that every observation's `image_id` matches a
supplied image and that required text fields are non-empty.

## 5. Outcomes

`observe()` returns `Result<ObservationOutcome, ObservationError>`:

- `ObservationOutcome::Observed(report)` — an `ObservationReport` with
  the task, per-image provenance (id, role, view, path, declared
  checksum, media type, declared dimensions, bytes actually sent), the
  validated observations, and provider provenance (descriptor ids, echoed
  model, capability states after the exchange, whether the schema was
  requested, finish reason).
- `ObservationOutcome::Inconclusive(reason, detail)` — the evidence state
  itself, one of:
  - `MissingImages` — a declared file is absent or unreadable;
  - `IncompatibleImages` — checksum mismatch, unsupported media type,
    empty or oversized payload, path escape;
  - `InsufficientImages` — no images supplied, or a required role absent
    among the usable images;
  - `ProviderWithoutImageInput` — the provider's image-input capability
    is `Unavailable` (section 6);
  - `UnreliableResponse` — no content, unparseable, schema-invalid, or
    referencing an image that was not supplied.

  An inconclusive outcome is **never a pass** (DESIGN.md 10.2: "A
  required inconclusive check prevents an automatic pass").
- `ObservationError::Provider(failure)` — the exchange itself failed
  (transport, timeout, cancellation, HTTP status, malformed envelope);
  callers may retry. Distinct from the evidence state above.
- `ObservationError::Setup(error)` — the image directory or request state
  is invalid; no evidence was produced.

## 6. Confidence is not a measurement

`ObservationConfidence` is the ordinal enum `low`/`medium`/`high`,
enforced by the response schema and the prompt contract. There is **no
numeric confidence field anywhere in the contract** (DESIGN.md 6.3:
"Avoid treating a vision model's numeric confidence as a calibrated
measurement"). Each observation additionally carries an explicit
`uncertainty` field — what cannot be determined from the images — and an
optional bounded `suggested_action`.

## 7. Text-only providers cannot pass visual acceptance

The service checks `capabilities().image_input_available()` before any
filesystem access or exchange. A provider whose image-input capability is
`Unavailable` (never declared, or downgraded by runtime evidence such as
an HTTP 400 image rejection — LM-011) yields
`Inconclusive(ProviderWithoutImageInput)` and can never produce
`Observed`. This is the observation-contract-level guarantee of
assignment criterion A3 and of DESIGN.md 5.1: "Text-only descriptions
supplied at startup do not satisfy the visual feedback requirement."

## 8. Verification

- **Contract tests (A1):** `crates/core/src/vision.rs` unit tests with a
  mock adapter — payload labels and bytes, schema strictness, local
  validation, every inconclusive reason, the text-only gate.
- **Full-stack tests (A1):** `crates/providers/tests/vision_service.rs` —
  the real `OpenAiCompatibleAdapter` and the real service against the
  std-library mock HTTP server: exact image bytes on the wire, labels,
  `response_format` attachment, provenance, downgrade-then-inconclusive
  flow, malformed and hallucinated responses.
- **Live smoke test (A2):** `crates/providers/tests/vision_live.rs`,
  inert unless `LIBREMODELOR_PROVIDER_LIVE=1`. It generates a
  deterministic known reference/render pair in-test (64x64 white fields,
  one red 24x24 block — top-left in the reference, bottom-right in the
  render) with a dependency-free stored-deflate PNG encoder, probes the
  configured endpoint, runs a full observation and asserts `Observed`
  with observations referencing the supplied ids. The report JSON is
  printed; with `LIBREMODELOR_LIVE_EVIDENCE_DIR` set, the fixture PNGs
  and report are saved there. Endpoint configuration comes exclusively
  from environment variables and is never committed.

## 9. Limitations

- The service does not decode images: declared dimensions are metadata,
  and no pixel measurements are made or validated.
- Temperature is left unset (endpoint default); observation reproducibility
  is not guaranteed, while render reproducibility remains LM-009's
  concern.
- Region descriptions are words, not coordinates: the contract
  deliberately avoids inventing pixel geometry the provider cannot see.