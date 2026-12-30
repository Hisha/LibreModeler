//! LM-018 deterministic benchmark suite (acceptance criteria A1, A2; R1–R4).
//!
//! This is the always-runs, CI-inclusive tier of the LM-018 evaluation
//! (DESIGN.md 14.1: deterministic checks kept separate from subjective
//! review). It exercises the [`libremodeler_core::benchmark`] harness against
//! the **real versioned specification** at `fixtures/benchmark/v1/`:
//!
//! - **R1**: the spec loads and validates; the family carries an original plus
//!   held-out variations, each with dimensions, view alignment and acceptance
//!   thresholds.
//! - **A2 (generalization)**: [`check_generalization`] proves every fixture —
//!   original *and* held-out — composes only from the general operation
//!   registry, and that held-out variations introduce no operation the
//!   original does not already use. A special-purpose operation would fail
//!   this check, so the benchmark cannot silently encode one.
//! - **R3/R4 (reporting)**: [`run_deterministic_suite`] assembles per-trial
//!   records (completion, dimensions, findings, corrections, time,
//!   interventions) and publishes failures and limitations. The suite also
//!   demonstrates the acceptance evaluator *discriminates* (a known-good
//!   control passes; a perturbed known-bad control fails).
//!
//! The measurements here are **controlled**, not real Blender geometry: this
//! tier verifies the harness logic. Real-geometry verification is the
//! real-Blender tier (`crates/backends/tests/benchmark_hard_surface_real.rs`);
//! model-in-the-loop behaviour is the env-gated live tier
//! (`crates/providers/tests/benchmark_live.rs`).
//!
//! When `LIBREMODELOR_LIVE_EVIDENCE_DIR` is set, the generated report is also
//! written there as `benchmark_deterministic_report.json` (the same evidence
//! convention the live tiers use). The assertions run regardless.

use std::path::PathBuf;

use libremodeler_core::benchmark::{
    BenchmarkReport, FixtureRole, check_generalization, load_spec, run_deterministic_suite,
};

/// Locates the versioned benchmark spec at the workspace root, mirroring the
/// `fixtures/contracts/v1` precedent in `crates/core/tests/fixtures.rs`.
fn spec_path() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .join("fixtures")
        .join("benchmark")
        .join("v1")
        .join("fixture_spec.json")
}

/// Loads the real spec and fails the test loudly if it is invalid. The spec is
/// versioned *before* any evaluation runs (DESIGN.md 16), so a failure here is
/// a specification defect, not an evaluation outcome.
fn load_real_spec() -> libremodeler_core::benchmark::BenchmarkSpec {
    let path = spec_path();
    load_spec(&path).unwrap_or_else(|err| {
        panic!(
            "benchmark spec {} must load and validate: {err}",
            path.display()
        )
    })
}

#[test]
fn spec_loads_and_carries_family_with_original_and_heldout() {
    let spec = load_real_spec();

    // R1: the family has exactly one original and at least one held-out
    // variation, each with dimensions, view alignment and acceptance
    // thresholds.
    let originals: Vec<_> = spec
        .fixtures
        .iter()
        .filter(|f| f.role == FixtureRole::Original)
        .collect();
    let heldout: Vec<_> = spec
        .fixtures
        .iter()
        .filter(|f| f.role == FixtureRole::Heldout)
        .collect();
    assert_eq!(originals.len(), 1, "family must have exactly one original");
    assert!(
        !heldout.is_empty(),
        "family must have at least one held-out variation"
    );

    for fixture in &spec.fixtures {
        assert!(
            !fixture.dimensions.is_empty(),
            "fixture {} must declare dimensions",
            fixture.id
        );
        assert!(
            fixture.dimensions.contains_key("overall_dimensions_m"),
            "fixture {} must declare overall_dimensions_m",
            fixture.id
        );
        // Acceptance thresholds are present and self-consistent (validate()
        // already checked the arithmetic; re-assert the key fields exist).
        assert!(fixture.acceptance.tolerance_m > 0.0);
        assert!(!fixture.operations.is_empty());
    }

    // View alignment is defined for the whole family (DESIGN.md 6.3).
    assert!(!spec.view_alignment.views.is_empty());
    assert!(spec.view_alignment.render_width_px > 0);
    assert!(spec.view_alignment.render_height_px > 0);
}

#[test]
fn generalization_holds_no_special_purpose_operations() {
    let spec = load_real_spec();
    let report = check_generalization(&spec);

    // A2: every operation of every fixture is in the general registry, and no
    // held-out variation introduces an operation the original does not use.
    assert!(
        report.all_operations_general,
        "unknown operations: {:?}",
        report.unknown_operations
    );
    assert!(
        !report.heldout_introduces_new_operations,
        "held-out fixtures introduce special-purpose operations: {:?}",
        report.new_heldout_operations
    );
    assert!(
        report.generalization_holds,
        "generalization must hold: {}",
        report.summary()
    );
}

#[test]
fn heldout_variations_differ_in_data_but_reuse_original_operations() {
    let spec = load_real_spec();
    let original = spec
        .fixtures
        .iter()
        .find(|f| f.role == FixtureRole::Original)
        .expect("original fixture");
    let original_ops: std::collections::BTreeSet<&str> =
        original.operations.iter().map(|s| s.op.as_str()).collect();

    for heldout in spec
        .fixtures
        .iter()
        .filter(|f| f.role == FixtureRole::Heldout)
    {
        // Every held-out operation is one the original already uses: the
        // variation is expressed purely as data (dimensions/arrangement), not
        // as a new special-purpose operation.
        for step in &heldout.operations {
            assert!(
                original_ops.contains(step.op.as_str()),
                "held-out fixture {} uses operation '{}' not present in the original",
                heldout.id,
                step.op
            );
        }
        // The variation is genuinely different data (not a copy of the
        // original), proving the benchmark is not trivially self-referential.
        assert_ne!(
            heldout.dimensions, original.dimensions,
            "held-out fixture {} must differ from the original in data",
            heldout.id
        );
    }
}

#[test]
fn deterministic_suite_discriminates_and_reports() {
    let spec = load_real_spec();
    let report = run_deterministic_suite(&spec);

    // Two controlled trials per fixture (known-good + known-bad).
    assert_eq!(
        report.trials.len(),
        spec.fixtures.len() * 2,
        "expected two controlled trials per fixture"
    );

    let good: Vec<_> = report.trials.iter().filter(|t| t.trial == 1).collect();
    let bad: Vec<_> = report.trials.iter().filter(|t| t.trial == 2).collect();
    assert!(
        good.iter().all(|t| t.passed),
        "known-good controls must pass: {:?}",
        good.iter().filter(|t| !t.passed).collect::<Vec<_>>()
    );
    assert!(
        bad.iter().all(|t| !t.passed),
        "known-bad controls must fail (the evaluator must discriminate)"
    );

    // No unexpected failures: the only recorded failures would be harness
    // defects (a spec defect, a generalization breach, or a control that
    // behaved wrongly). For a valid spec there must be none.
    assert!(
        report.failures.is_empty(),
        "unexpected benchmark failures: {:?}",
        report.failures
    );

    // R4: limitations are published alongside the results, never hidden.
    assert!(
        !report.limitations.is_empty(),
        "the deterministic tier must publish its limitations"
    );

    // R3: every trial record carries the required fields.
    for trial in &report.trials {
        assert!(!trial.fixture_id.is_empty());
        assert!(!trial.arm.is_empty());
        assert!(trial.elapsed_ms < u64::MAX);
        // Controlled evaluation: no visual findings, no corrections, no
        // interventions (these are populated by the real/live tiers).
        assert!(trial.visual_findings.is_empty());
        assert_eq!(trial.corrections, 0);
        assert_eq!(trial.interventions, 0);
    }

    // The summary is consistent with the trials.
    let summary = BenchmarkReport::summarize(&report.trials);
    assert_eq!(summary.total_trials, report.trials.len());
    assert_eq!(summary.completed, report.trials.len());
    assert_eq!(summary.passed + summary.failed, summary.total_trials);
}

#[test]
fn deterministic_report_serializes_and_writes_when_evidence_dir_set() {
    let spec = load_real_spec();
    let report = run_deterministic_suite(&spec);

    // R4: the report (with failures and limitations) is serializable and
    // round-trips, so it can be published next to the native files.
    let json_text = report.to_json().expect("report must serialize");
    let parsed: BenchmarkReport = serde_json::from_str(&json_text).expect("report must re-parse");
    assert_eq!(parsed.spec_id, report.spec_id);
    assert_eq!(parsed.trials.len(), report.trials.len());
    assert_eq!(parsed.limitations.len(), report.limitations.len());

    // Write the report to the evidence directory when configured (the same
    // convention the live tiers use). Assertions above run regardless.
    if let Ok(dir) = std::env::var("LIBREMODELOR_LIVE_EVIDENCE_DIR")
        && !dir.is_empty()
    {
        let path = PathBuf::from(&dir).join("benchmark_deterministic_report.json");
        std::fs::create_dir_all(&dir).expect("evidence dir");
        std::fs::write(&path, &json_text)
            .unwrap_or_else(|err| panic!("cannot write {}: {err}", path.display()));
    }
}
