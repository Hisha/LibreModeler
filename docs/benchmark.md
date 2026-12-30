# Hard-surface benchmark

**Implements:** LM-018 (DESIGN.md sections 10.4, 14, 15 M3, 16).
**Code:** `crates/core/src/benchmark.rs` (specification, generalization
check, acceptance evaluation, trial records and report),
`crates/backends/src/benchmark.rs` (spec-driven real-geometry builder).
**Fixture specification:** `fixtures/benchmark/v1/fixture_spec.json`.
**Tests:** `crates/core/tests/benchmark_spec.rs` (deterministic suite, always
runs), `crates/backends/tests/benchmark_hard_surface_real.rs` (real-Blender
suite; skips loudly when Blender is absent),
`crates/providers/tests/benchmark_live.rs` (env-gated live evaluation).

This document describes the LM-018 generalization benchmark: a versioned
fixture family, a pre-defined evaluation protocol, three evidence tiers and
the published reports. It is normative for LM-018 behavior.

> **Scope boundary (verbatim, assignment LM-018):**
> "No claim of universal reconstruction based on a single fixture."

## 1. The fixture family

The benchmark family is the **stepped housing** of DESIGN.md 16 (a main block
with a smaller step, one through-opening and a mounting-hole pattern), the
same family the LM-016 acceptance test composes from general
cube/cylinder/boolean/array operations. The versioned specification
(`fixtures/benchmark/v1/fixture_spec.json`, `spec_version` `1.0.0`) declares:

- **Three fixtures** — the `original` reference and two **held-out**
  variations (`heldout_a` compact reversed, `heldout_b` grand offset). The
  held-out variations differ in dimensions and arrangement only (block size,
  step direction, opening radius/position, pin radius, grid pitch) and are
  expressed purely as data.
- **Feature dimensions** per fixture, including the overall extents, which
  must agree with the acceptance thresholds (a single consistent source of
  truth, validated fail-closed at load time).
- **Acceptance thresholds** per fixture: expected bounds, extents, closed
  solid, connected-component count and comparison tolerance (1e-6 m, the
  LM-016 float32 convention).
- **View alignment**: 512×512 front/top/right/perspective views, declared in
  the spec.
- **Operation plans**: each fixture is composed by an ordered list of steps
  drawn **only** from the fixed general operation registry (17 operations;
  `general_operations` in the spec). No fixture may reference an operation
  outside the registry.
- **Trial protocol** (section 2), defined in the versioned spec *before* any
  evaluation runs (DESIGN.md 16).

### Generalization property (no special-purpose operations)

The structural generalization check (`check_generalization`) proves, from the
specification alone:

1. every fixture — original and held-out — composes only from operations in
   the general registry; and
2. the held-out variations reuse the original's operation *names*, so they
   cannot be encoded as special-purpose operations.

The real-geometry builder (`backends::benchmark::FixtureBuilder`) enforces
the same property at execution level: it dispatches **solely** on the general
operation name (`mesh.create_cube`, `mesh.create_cylinder`,
`object.transform`, the three `mesh.boolean_*`, `mesh.array`, `mesh.inspect`)
with no per-fixture branching and no fixture-id matching. Unknown operations
are rejected with a structured error.

## 2. The trial protocol (pre-defined, versioned)

The protocol lives in the spec's `trial_protocol` section and was authored
before any evaluation run. The live tier reads it from the spec — nothing is
hardcoded in the test:

| Setting | Value |
|---|---|
| Minimum trials per fixture | 3 |
| Baseline arm | `deterministic-no-provider` — the documented no-provider path: the same bounded feedback loop with the deterministic `DimensionPolicy` and **no** inspector (zero endpoint calls) |
| Guided arm | `feedback-loop-visual-inspection` — the identical loop plus the live `VisualInspector`; `max_cycles` 2, `max_inferences` 2 |
| Model settings | environment-sourced only (`LIBREMODELOR_PROVIDER_*`); nothing committed |
| Scoring | a trial passes when the loop completes and the achieved geometry meets the fixture's acceptance thresholds; completion rate = completed / total; iterations and interventions counted from the loop record; the report publishes failures and limitations alongside the results |

Both arms run under **comparable settings**: the same fixtures, the same
check plan (bounds + dimensions + finite coordinates, derived from the
fixture's acceptance thresholds), the same cycle budget and the same
deterministic correction policy. The only difference is the live inspector in
the guided arm. The model's findings are **advisory** (DESIGN.md 10.2): the
promotion gate is numerical alone, so the model can never override a required
check.

Every trial starts from the same documented initial discrepancy: a
`mesh.create_cube` action whose `size_m` overshoots the fixture's block size
by 10%. The numerical evidence (measured vs expected extents) drives the
correction in exactly one cycle via `DimensionPolicy` (LM-014 D2), and the
achieved dimensions meet the acceptance thresholds.

## 3. Evidence tiers (DESIGN.md 14.1)

The three tiers are kept separate; deterministic geometry checks never depend
on the model, and the model never decides promotion.

### 3.1 Deterministic suite (always runs, CI-inclusive)

`crates/core/tests/benchmark_spec.rs` — pure core logic, no Blender, no
model:

- loads and validates the versioned spec;
- proves the generalization property (section 1);
- proves the held-out variations reuse the original's operations and differ
  in data;
- exercises the acceptance evaluator with known-good (pass) and perturbed
  known-bad (fail) controls;
- generates the deterministic-suite report with failures and limitations.

Run: `cargo test -p libremodeler-core benchmark` and
`cargo test -p libremodeler-core --test benchmark_spec`.

### 3.2 Real-geometry suite (real Blender)

`crates/backends/tests/benchmark_hard_surface_real.rs` — builds **every**
fixture of the family from the spec with the generic builder, verifies the
real `GeometryMeasurements` against each fixture's acceptance thresholds,
records a trial per fixture, and saves the native `.blend` files and the
report (with failures and limitations) to `LIBREMODELOR_LIVE_EVIDENCE_DIR`
when that variable is set. Like the LM-016 real tests, it skips loudly when
Blender is absent (a skip counts as *not run*, never as a pass).

Run (with Blender available):

```sh
LIBREMODELOR_LIVE_EVIDENCE_DIR=/abs/evidence/dir \
cargo test -p libremodeler-backends --test benchmark_hard_surface_real
```

### 3.3 Live evaluation (opt-in, env-gated)

`crates/providers/tests/benchmark_live.rs` — inert unless
`LIBREMODELOR_PROVIDER_LIVE=1`. It reads the endpoint configuration from the
standard environment variables (`ProviderConfig::from_env`), probes the
endpoint (image input and structured output must verify), then runs the
spec's protocol over the family: per fixture, `min_trials_per_fixture`
trials of **both** arms under the comparable settings of section 2. Each
trial records completion, achieved dimensions, visual findings (guided arm),
corrections, elapsed time and human interventions; the assembled report
publishes failures and limitations alongside the results.

Each trial's visual evidence is a synthetic 256×256 front render: a **fixed**
dark boundary frame marks the expected extent, and the part is rendered in
one of two states selected by the current scale — nominal (scale 1.0, part
inside the frame) or oversized (scale 1.1, part visibly **crossing** the
fixed frame) — with a tick ruler in the bottom-left margin providing a scale
reference. The schematic carries no metric scale (the ruler marks equal
reference intervals only); absolute dimensions are gated numerically, never
visually. Three deterministic, CI-inclusive guards in the same file prove
that the oversized render depicts part pixels outside the frame, the correct
render does not, and the frame occupies identical pixels in both states.

Run:

```sh
LIBREMODELOR_PROVIDER_LIVE=1 \
LIBREMODELOR_PROVIDER_BASE_URL=http://127.0.0.1:1234/v1 \
LIBREMODELOR_PROVIDER_MODEL=local-model \
LIBREMODELOR_PROVIDER_TOTAL_TIMEOUT_SECS=480 \
LIBREMODELOR_LIVE_EVIDENCE_DIR=/abs/evidence/dir \
cargo test -p libremodeler-providers --test benchmark_live -- --nocapture
```

## 4. Published results (local run, 2026-12-29)

Honest summary of what was actually run on the development machine; the
evidence logs live in `assignments/LM-018/evidence/` (git-ignored).

- **Deterministic suite**: green (15 unit + 5 integration tests, exit=0).
- **Real-geometry suite** (Blender 5.3.0): all 3 fixtures pass acceptance
  (original [0.24, 0.24, 0.35] m, heldout_a [0.20, 0.20, 0.29] m, heldout_b
  [0.28, 0.28, 0.40] m), 0 failures, 2 published limitations; native
  `original.blend` / `heldout_a.blend` / `heldout_b.blend` and
  `benchmark_real_geometry_report.json` published.
- **Live evaluation** (endpoint configured, model `qwen4-35b-strata`):
  18/18 trials completed and passed across the 3-fixture family (9 baseline
  + 9 guided), completion rate 1.000, 18 corrections, 0 interventions; the
  baseline arm made zero endpoint calls and the guided arm used 2 inferences
  per trial within the declared budget. `benchmark_live_report.json`
  (0 failures, 3 limitations), 18 per-trial record JSONs and 6 synthetic
  256×256 render PNGs published. The most recent run (post-close
  render-fidelity follow-up: fixed expected-extent frame, 256 px, tick scale
  reference) recorded 24 advisory guided findings; in every oversized round
  the model explicitly described the part crossing the frame. The original
  close-out run (64×64 renders, 27 findings, 367.7 s) is preserved under
  `evidence/pre-render-fix/`.

A missing live evaluation (no endpoint configured) remains **unverified**:
the test skips with an explicit message and the assignment register records
the blocker; it is never counted as a pass.

## 5. Limitations (published with the reports)

1. **The live tier drives the feedback loop over the family with a
   deterministic staged backend** standing in for the Blender build and
   synthetic renders standing in for the aligned views. The synthetic renders
   are schematic stand-ins without a metric scale (the tick ruler marks equal
   reference intervals only), so the visual channel evidences fit and shape,
   not absolute dimensions. Real-geometry reconstruction is evidenced by the
   real-Blender tier (native `.blend` files + report); the live tier
   evidences the model-in-the-loop protocol, not autonomous reconstruction.
2. **Findings are advisory**: promotion is decided by the numerical gate
   alone, so under comparable settings both arms share the same numerical
   trajectory and only the guided arm records live visual findings.
3. **Scope boundary**: "No claim of universal reconstruction based on a
   single fixture." The evidence covers one stepped-housing fixture family
   (one original plus held-out variations) and does not establish universal
   reconstruction.