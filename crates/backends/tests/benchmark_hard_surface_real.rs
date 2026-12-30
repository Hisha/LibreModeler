//! LM-018 real-Blender benchmark suite (acceptance criteria A1, A3; R3, R4).
//!
//! This is the real-geometry tier of the LM-018 evaluation (DESIGN.md 14.1):
//! it builds **every** fixture of the versioned family — the original and the
//! held-out variations — from its spec plan using the spec-driven
//! [`FixtureBuilder`], verifies the real measurements against each fixture's
//! acceptance thresholds, and records a trial per fixture.
//!
//! It demonstrates the generalization property *on real geometry*: the held-out
//! variations are built by exactly the same generic dispatch as the original
//! (no per-fixture branching — see `crates/backends/src/benchmark.rs`), and
//! they meet their independently declared acceptance thresholds.
//!
//! The native `.blend` files produced by the successful builds and the
//! benchmark report (with failures and limitations) are published to
//! `LIBREMODELOR_LIVE_EVIDENCE_DIR` when that variable is set, alongside the
//! deterministic and live tiers' artifacts.
//!
//! Like the LM-016 real tests, this skips loudly when no Blender executable is
//! available; a skip counts as *not run* for assignment evidence purposes (and
//! CI, which has no Blender, skips here by design).

use std::path::PathBuf;
use std::time::Instant;

use libremodeler_backends::{BlenderConfig, FixtureBuilder, StagedScene};
use libremodeler_core::benchmark::{
    AcceptanceOutcome, BenchmarkReport, FailureRecord, LimitationRecord, MeasuredGeometry,
    TrialRecord, evaluate_acceptance, load_spec,
};

/// A uniquely named temporary directory removed on drop.
struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm018-real-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create test directory");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Resolves the real Blender executable or skips the test loudly.
fn resolve_or_skip() -> Option<std::path::PathBuf> {
    match BlenderConfig::new().resolve_executable() {
        Ok(executable) => Some(executable),
        Err(error) => {
            eprintln!(
                "LM-018 SKIP: no Blender executable available on this machine \
                 ({error}); the real-geometry benchmark tier did NOT run."
            );
            None
        }
    }
}

/// Locates the versioned benchmark spec at the workspace root.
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

#[test]
fn real_blender_benchmark_builds_every_fixture_to_acceptance() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let path = spec_path();
    let spec = load_spec(&path)
        .unwrap_or_else(|err| panic!("benchmark spec {} must load: {err}", path.display()));
    let config = BlenderConfig::new().with_executable(&executable);

    let mut trials: Vec<TrialRecord> = Vec::new();
    let mut failures: Vec<FailureRecord> = Vec::new();

    for fixture in &spec.fixtures {
        let test = TestDir::new(&fixture.id);
        let staged = StagedScene::new(test.path(), "scene", config.clone());
        let builder = FixtureBuilder::new(&staged);

        let started = Instant::now();
        let built = match builder.build(fixture) {
            Ok(built) => built,
            Err(error) => {
                // A build failure is a recorded failure (R4), not a silent skip.
                failures.push(FailureRecord {
                    fixture_id: fixture.id.clone(),
                    stage: "build".to_owned(),
                    detail: error.to_string(),
                });
                trials.push(TrialRecord {
                    fixture_id: fixture.id.clone(),
                    role: fixture.role,
                    arm: "real-geometry".to_owned(),
                    trial: 1,
                    completed: false,
                    achieved_dimensions_m: None,
                    achieved_bounds_m: None,
                    visual_findings: Vec::new(),
                    corrections: 0,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    interventions: 0,
                    passed: false,
                    failures: vec![format!("build failed: {error}")],
                });
                continue;
            }
        };
        let elapsed_ms = started.elapsed().as_millis() as u64;

        // Evaluate the real measurements against the acceptance thresholds.
        let measured = built
            .measurements
            .as_ref()
            .and_then(MeasuredGeometry::from_measurements);
        let outcome: AcceptanceOutcome = match &measured {
            Some(measured) => evaluate_acceptance(measured, &fixture.acceptance),
            None => AcceptanceOutcome {
                passed: false,
                checks: Vec::new(),
                failures: vec!["the fixture plan produced no finite measurements".to_owned()],
            },
        };

        if !outcome.passed {
            for detail in &outcome.failures {
                failures.push(FailureRecord {
                    fixture_id: fixture.id.clone(),
                    stage: "acceptance".to_owned(),
                    detail: detail.clone(),
                });
            }
        }

        // Publish the successful native file alongside the report (R4) when an
        // evidence directory is configured. Copied before the TestDir drops.
        if outcome.passed
            && let Ok(dir) = std::env::var("LIBREMODELOR_LIVE_EVIDENCE_DIR")
            && !dir.is_empty()
        {
            std::fs::create_dir_all(&dir).expect("evidence dir");
            let destination = PathBuf::from(&dir).join(format!("{}.blend", fixture.id));
            std::fs::copy(&built.scene_path, &destination).unwrap_or_else(|err| {
                panic!(
                    "cannot copy native file {} to {}: {err}",
                    built.scene_path.display(),
                    destination.display()
                )
            });
        }

        trials.push(TrialRecord {
            fixture_id: fixture.id.clone(),
            role: fixture.role,
            arm: "real-geometry".to_owned(),
            trial: 1,
            completed: true,
            achieved_dimensions_m: measured.as_ref().map(MeasuredGeometry::dimensions_m),
            achieved_bounds_m: measured.as_ref().map(|m| (m.bounds_min_m, m.bounds_max_m)),
            visual_findings: Vec::new(),
            corrections: 0,
            elapsed_ms,
            interventions: 0,
            passed: outcome.passed,
            failures: outcome.failures.clone(),
        });

        eprintln!(
            "LM-018 fixture '{}' built in {:.1}s: passed={} {:?}",
            fixture.id,
            elapsed_ms as f64 / 1000.0,
            outcome.passed,
            outcome.failures
        );
    }

    // Standing limitations of this tier (published, R4).
    let limitations = vec![
        LimitationRecord {
            id: "real-tier-covers-spec-family-only".to_owned(),
            detail: "The real-geometry tier builds the fixtures declared in the versioned \
                     spec (the stepped-housing family). No claim of universal reconstruction \
                     is made (scope boundary)."
                .to_owned(),
        },
        LimitationRecord {
            id: "builder-dispatches-spec-operation-set".to_owned(),
            detail: "The fixture builder dispatches the general operations the family \
                     composes from (cube/cylinder creation, transform, boolean, array, \
                     inspect); other general operations are not used by this family."
                .to_owned(),
        },
    ];

    let report = BenchmarkReport {
        spec_id: spec.spec_id.clone(),
        spec_version: spec.spec_version.clone(),
        generated_by: "real-geometry-suite".to_owned(),
        trials: trials.clone(),
        failures: failures.clone(),
        limitations,
        summary: BenchmarkReport::summarize(&trials),
    };

    // Publish the report (with failures and limitations) next to the native
    // files when an evidence directory is configured.
    if let Ok(dir) = std::env::var("LIBREMODELOR_LIVE_EVIDENCE_DIR")
        && !dir.is_empty()
    {
        std::fs::create_dir_all(&dir).expect("evidence dir");
        let destination = PathBuf::from(&dir).join("benchmark_real_geometry_report.json");
        std::fs::write(&destination, report.to_json().expect("report serializes"))
            .unwrap_or_else(|err| panic!("cannot write {}: {err}", destination.display()));
    }

    // Every fixture in the family must build to its acceptance thresholds. A
    // failure here means the spec's geometry or thresholds are wrong (or a
    // held-out variation is genuinely unbuildable) — reported, not hidden.
    assert!(
        failures.is_empty(),
        "benchmark fixtures did not meet acceptance: {:?}",
        failures
    );
    assert!(
        trials.iter().all(|trial| trial.passed),
        "every fixture trial must pass: {:?}",
        trials.iter().filter(|t| !t.passed).collect::<Vec<_>>()
    );
    assert_eq!(trials.len(), spec.fixtures.len(), "one trial per fixture");
}
