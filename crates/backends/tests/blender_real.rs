//! LM-006 real-Blender integration tests (DESIGN.md 8.2: bridge tests must
//! exercise the actual Blender runtime, not a simulation).
//!
//! These tests run against the Blender executable resolved through the
//! normal configuration chain (`BlenderConfig::executable` →
//! `LIBREMODELOR_BLENDER` → `PATH`). When no Blender is available the
//! tests skip with a loud message so the rest of the suite stays green on
//! machines without Blender; the skip is recorded in the test output and
//! counts as *not run* for assignment evidence purposes.

use std::time::Instant;

use libremodeler_backends::{
    BRIDGE_PROTOCOL_VERSION, BlenderConfig, BridgeRequest, discover, run_job,
};
use libremodeler_core::ErrorCategory;

/// A uniquely named temporary directory removed on drop.
struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lm006-real-{}-{tag}", std::process::id()));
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
                "LM-006 SKIP: no Blender executable available on this machine \
                 ({error}); the real-Blender integration checks did NOT run."
            );
            None
        }
    }
}

#[test]
fn real_blender_discovery_and_health_probe() {
    let Some(executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("discover");
    let work = test.path().join("health-job");
    let config = BlenderConfig::new();

    let started = Instant::now();
    let report = discover(&config, &work)
        .unwrap_or_else(|error| panic!("discovery failed against real Blender: {error}"));
    eprintln!(
        "LM-006 REAL: discovered {} (version {}.{}.{}, autoexec-disable supported: {}, \
         bridge protocol v{}, python {}, capabilities {:?}) in {:.1}s",
        executable.display(),
        report.version.major,
        report.version.minor,
        report.version.patch,
        report.autoexec_disable_supported,
        report.bridge_protocol_version,
        report.health.python_version,
        report.health.capabilities,
        started.elapsed().as_secs_f64(),
    );

    // The version probe parsed a real triple from `blender --version`.
    assert!(!report.version.raw.is_empty());
    assert!(report.version.major >= 1);

    // The health probe ran a real bounded job and echoed protocol v1.
    assert_eq!(report.bridge_protocol_version, BRIDGE_PROTOCOL_VERSION);
    assert!(
        report
            .health
            .capabilities
            .iter()
            .any(|capability| capability == "health")
    );
    assert!(!report.health.blender_version.is_empty());
    assert_eq!(report.health.blender_version_tuple.len(), 3);

    // Blender 5.3.0 (the version tested for LM-006) supports
    // `--disable-autoexec`; older or exotic builds report the flag via
    // discovery instead of failing.
    assert!(
        report.autoexec_disable_supported,
        "expected --disable-autoexec support on the tested Blender versions"
    );

    // The structured result channel stayed separate from the logs: the
    // health result came from response.json, while Blender's own output is
    // in blender.log.
    assert!(work.join("response.json").is_file());
    let log = std::fs::read_to_string(work.join("blender.log")).expect("blender.log");
    assert!(
        !log.trim().is_empty(),
        "Blender diagnostics must be captured in blender.log"
    );
}

#[test]
fn real_blender_unsupported_operation_round_trips_structured_error() {
    let Some(_executable) = resolve_or_skip() else {
        return;
    };
    let test = TestDir::new("badop");
    let work = test.path().join("bad-operation");
    let config = BlenderConfig::new();

    // The bridge is the authority on supported operations: an unknown
    // operation must come back as a structured invalid-input error rather
    // than a crash or a hang.
    let request = BridgeRequest::new("definitely_not_a_supported_operation", None);
    let error = run_job(&config, &work, &request)
        .expect_err("the bridge must reject an unsupported operation");
    assert_eq!(error.category(), ErrorCategory::InvalidInput);
    eprintln!("LM-006 REAL: unsupported operation rejected: {error}");
}
