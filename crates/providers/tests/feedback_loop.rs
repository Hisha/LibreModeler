//! LM-014 integration tests: the feedback loop over the real wire — the
//! real [`OpenAiCompatibleAdapter`] and the real core [`VisualInspector`]
//! against the std-library mock HTTP server (LM-012 pattern).
//!
//! Covers: advisory inspection findings recorded end to end, image bytes
//! actually reaching the wire, unreliable observations recorded as
//! explicit inconclusive verdicts (never a pass), the inference budget
//! capping exchanges over the wire, and the text-only-provider guarantee.

mod common;

use base64::Engine;
use common::{MockReply, MockServer, completion_json};
use libremodeler_core::backend::{CancellationToken, RenderView};
use libremodeler_core::checks::{CheckKind, CheckPlan, CheckSpec, GeometryMeasurements};
use libremodeler_core::feedback::{
    DimensionPolicy, FeedbackConfig, FeedbackError, FeedbackLoop, FeedbackOutcome,
    IncompleteReason, StagedExecution, StagedExecutor, SystemClock, VisualInspector,
};
use libremodeler_core::id::{ActionId, ImageId, ObjectId, RevisionId, RunId};
use libremodeler_core::operations::OperationName;
use libremodeler_core::provider::ProviderAdapter;
use libremodeler_core::run::PlannedAction;
use libremodeler_core::vision::{ObservationImage, ObservationImageRole};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

/// Deterministic image bytes for the tests (the observation path never
/// decodes images; the mock endpoint accepts anything).
const IMAGE_BYTES: &[u8] = b"lm014-feedback-integration-fake-image-bytes";

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A unique temporary directory with the render fixture, removed on drop.
struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "lm014-providers-{tag}-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("fixture dir must be created");
        fs::write(path.join("render-1.png"), IMAGE_BYTES).expect("render fixture");
        Self { dir: path }
    }

    fn path(&self) -> &PathBuf {
        &self.dir
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn config_for(server: &MockServer) -> ProviderConfig {
    ProviderConfig::new(server.base_url(), "mock-model").unwrap()
}

/// The render image declaration the scripted executor reports; the vision
/// service verifies the file and checksum against the fixture directory.
fn render_spec() -> ObservationImage {
    ObservationImage::try_new(
        ImageId::new("render-1").expect("valid image id"),
        ObservationImageRole::Render,
        Some(RenderView::Perspective),
        "render-1.png".to_owned(),
        sha256_hex(IMAGE_BYTES),
        "image/png",
        Some(64),
        Some(32),
    )
    .expect("valid image spec")
}

/// The mock observation body: one structured observation referencing the
/// image the executor supplied (LM-012 wire format).
fn observation_body(image_id: &str) -> String {
    completion_json(
        &serde_json::json!({
            "observations": [{
                "image_id": image_id,
                "region": "lower-right quadrant",
                "discrepancy": "the red block sits noticeably lower than expected",
                "uncertainty": "the exact pixel offset cannot be measured from these images",
                "confidence": "high",
                "suggested_action": "re-render with the documented perspective framing"
            }]
        })
        .to_string(),
    )
}

/// A closed cube of the given extents (all axes equal), fully finite and
/// manifold — the same shape the core loop tests use.
fn cube_measurements(extents: [f64; 3]) -> GeometryMeasurements {
    GeometryMeasurements {
        bounds_min_m: Some([0.0, 0.0, 0.0]),
        bounds_max_m: Some(extents),
        vertex_count: 8,
        edge_count: 12,
        face_count: 6,
        nonfinite_coordinate_count: 0,
        boundary_edge_count: 0,
        nonmanifold_edge_count: 0,
        loose_edge_count: 0,
        loose_vertex_count: 0,
        connected_component_count: 1,
    }
}

fn execution(revision: &str, measurements: GeometryMeasurements) -> StagedExecution {
    StagedExecution {
        object_id: ObjectId::new("fixture").expect("valid object id"),
        revision: RevisionId::new(revision).expect("valid revision id"),
        measurements,
        images: vec![render_spec()],
    }
}

/// Bounds + dimensions (expected 1 m cube, 1e-6 tolerance) + finite
/// coordinates, all required — the LM-010 workflow plan shape.
fn cube_plan() -> CheckPlan {
    CheckPlan::try_new(vec![
        CheckSpec::simple(CheckKind::Bounds, true),
        CheckSpec::try_new(CheckKind::Dimensions, true, Some([1.0; 3]), Some(1e-6))
            .expect("valid dimensions spec"),
        CheckSpec::simple(CheckKind::FiniteCoordinates, true),
    ])
    .expect("valid check plan")
}

fn action(size_m: f64) -> PlannedAction {
    PlannedAction::try_new(
        ActionId::new("act-1").expect("valid action id"),
        OperationName::new("mesh.create_cube").expect("valid operation name"),
        None,
        json!({ "size_m": size_m }),
        None,
    )
    .expect("valid action")
}

/// A scripted executor: each `execute` pops the next scripted result.
struct ScriptedExecutor {
    responses: VecDeque<Result<StagedExecution, FeedbackError>>,
    executed: Vec<PlannedAction>,
}

impl ScriptedExecutor {
    fn new(responses: Vec<Result<StagedExecution, FeedbackError>>) -> Self {
        Self {
            responses: VecDeque::from(responses),
            executed: Vec::new(),
        }
    }
}

impl StagedExecutor for ScriptedExecutor {
    fn execute(
        &mut self,
        action: &PlannedAction,
        _cancellation: &CancellationToken,
    ) -> Result<StagedExecution, FeedbackError> {
        self.executed.push(action.clone());
        match self.responses.pop_front() {
            Some(result) => result,
            None => Err(FeedbackError::StageFailure {
                stage: "execution".to_owned(),
                detail: "script exhausted".to_owned(),
            }),
        }
    }
}

fn inspector_for(server: &MockServer, fixture: &Fixture, image_input: bool) -> VisualInspector {
    let adapter = OpenAiCompatibleAdapter::new(
        config_for(server)
            .with_image_input(image_input)
            .with_structured_output(true),
    )
    .unwrap();
    VisualInspector::new(
        Arc::new(adapter) as Arc<dyn ProviderAdapter>,
        fixture.path(),
        "compare the render with the expected cube shape",
        512,
    )
    .expect("valid inspector")
}

#[test]
fn loop_completes_with_advisory_findings_and_images_on_the_wire() {
    let server = MockServer::start(|_request| MockReply::json(observation_body("render-1")));
    let fixture = Fixture::new("happy");
    let mut inspector = inspector_for(&server, &fixture, true);

    let mut executor = ScriptedExecutor::new(vec![
        Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
        Ok(execution("rev-2", cube_measurements([1.0, 1.0, 1.0]))),
    ]);
    let record = FeedbackLoop::run(
        RunId::new("run-wire-1").expect("valid run id"),
        &FeedbackConfig::try_new(3)
            .expect("valid config")
            .with_max_inferences(2),
        &cube_plan(),
        &action(1.2),
        &mut executor,
        Some(&mut inspector),
        &DimensionPolicy::new("size_m"),
        &CancellationToken::new(),
        &SystemClock::new(),
    )
    .expect("loop must run");

    // The numerical gate alone promotes: cycle 2 passes.
    assert!(matches!(record.outcome, FeedbackOutcome::Completed { .. }));
    assert_eq!(record.inferences_used, 2);

    // One inspection exchange per cycle actually reached the wire...
    assert_eq!(server.request_count(), 2);
    // ...carrying the image bytes (the data-url media type and the
    // base64 payload of the fixture).
    let requests = server.requests();
    let expected_b64 = base64::engine::general_purpose::STANDARD.encode(IMAGE_BYTES);
    for request in &requests {
        assert!(
            request.body.contains("image/png"),
            "the observation request must carry the media type"
        );
        assert!(
            request.body.contains(&expected_b64),
            "the observation request must carry the image bytes"
        );
    }

    // The mock's advisory finding is recorded verbatim; promotion was
    // unaffected (the gate is numerical-only).
    assert!(
        record
            .findings
            .iter()
            .any(|finding| finding.contains("the red block sits noticeably lower"))
    );
    assert!(
        record
            .cycles
            .iter()
            .all(|cycle| cycle.inspection.as_ref().is_some_and(|inspection| {
                !inspection.findings.is_empty() && inspection.inconclusive.is_none()
            }))
    );
}

#[test]
fn unreliable_observation_is_inconclusive_and_never_blocks_promotion() {
    // The provider answers with unparseable content: an explicit
    // inconclusive verdict, recorded as a finding — never a pass and never
    // a promotion blocker (DESIGN.md 10.2).
    let server = MockServer::start(|_request| MockReply::json(completion_json("this is not json")));
    let fixture = Fixture::new("unreliable");
    let mut inspector = inspector_for(&server, &fixture, true);

    let mut executor = ScriptedExecutor::new(vec![
        Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
        Ok(execution("rev-2", cube_measurements([1.0, 1.0, 1.0]))),
    ]);
    let record = FeedbackLoop::run(
        RunId::new("run-unreliable-1").expect("valid run id"),
        &FeedbackConfig::try_new(3)
            .expect("valid config")
            .with_max_inferences(2),
        &cube_plan(),
        &action(1.2),
        &mut executor,
        Some(&mut inspector),
        &DimensionPolicy::new("size_m"),
        &CancellationToken::new(),
        &SystemClock::new(),
    )
    .expect("loop must run");

    // Numerical promotion still completes.
    assert!(matches!(record.outcome, FeedbackOutcome::Completed { .. }));
    assert_eq!(record.inferences_used, 2);
    assert_eq!(server.request_count(), 2);
    for cycle in &record.cycles {
        let inspection = cycle.inspection.as_ref().expect("inspection ran");
        assert!(inspection.findings.is_empty());
        let reason = inspection
            .inconclusive
            .as_deref()
            .expect("inconclusive verdict recorded");
        assert!(
            reason.contains("unreliable_response"),
            "reason must name the inconclusive cause: {reason}"
        );
    }
    assert!(
        record
            .findings
            .iter()
            .any(|finding| finding.contains("image inspection inconclusive"))
    );
}

#[test]
fn inference_budget_caps_exchanges_over_the_wire() {
    let server = MockServer::start(|_request| MockReply::json(observation_body("render-1")));
    let fixture = Fixture::new("budget");
    let mut inspector = inspector_for(&server, &fixture, true);

    // Three failing cycles, but only one inspection exchange is allowed.
    let mut executor = ScriptedExecutor::new(vec![
        Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
        Ok(execution("rev-2", cube_measurements([1.1, 1.1, 1.1]))),
        Ok(execution("rev-3", cube_measurements([1.05, 1.05, 1.05]))),
    ]);
    let record = FeedbackLoop::run(
        RunId::new("run-budget-1").expect("valid run id"),
        &FeedbackConfig::try_new(3)
            .expect("valid config")
            .with_max_inferences(1),
        &cube_plan(),
        &action(1.2),
        &mut executor,
        Some(&mut inspector),
        &DimensionPolicy::new("size_m"),
        &CancellationToken::new(),
        &SystemClock::new(),
    )
    .expect("loop must run");

    assert_eq!(
        record.inferences_used, 1,
        "the inference budget must cap inspection exchanges"
    );
    assert_eq!(
        server.request_count(),
        1,
        "no inspection exchange may exceed the inference budget"
    );
    assert!(
        record
            .findings
            .iter()
            .any(|finding| finding.contains("inference budget exhausted"))
    );
    assert!(matches!(
        record.outcome,
        FeedbackOutcome::Incomplete {
            reason: IncompleteReason::IterationsExhausted { .. }
        }
    ));
}

#[test]
fn text_only_provider_never_yields_visual_evidence() {
    // A provider without image input must never be asked to observe: the
    // loop records an explicit inconclusive verdict and continues on the
    // numerical checks alone (DESIGN.md 10.2; LM-012 A3 guarantee).
    let server = MockServer::start(|_request| MockReply::json(observation_body("render-1")));
    let fixture = Fixture::new("text-only");
    let mut inspector = inspector_for(&server, &fixture, false);

    let mut executor = ScriptedExecutor::new(vec![
        Ok(execution("rev-1", cube_measurements([1.2, 1.2, 1.2]))),
        Ok(execution("rev-2", cube_measurements([1.0, 1.0, 1.0]))),
    ]);
    let record = FeedbackLoop::run(
        RunId::new("run-text-only-1").expect("valid run id"),
        &FeedbackConfig::try_new(3)
            .expect("valid config")
            .with_max_inferences(2),
        &cube_plan(),
        &action(1.2),
        &mut executor,
        Some(&mut inspector),
        &DimensionPolicy::new("size_m"),
        &CancellationToken::new(),
        &SystemClock::new(),
    )
    .expect("loop must run");

    // The numerical gate still completes the loop.
    assert!(matches!(record.outcome, FeedbackOutcome::Completed { .. }));
    assert_eq!(
        server.request_count(),
        0,
        "a text-only provider must never receive an observation request"
    );
    for cycle in &record.cycles {
        let inspection = cycle.inspection.as_ref().expect("inspection attempted");
        let reason = inspection
            .inconclusive
            .as_deref()
            .expect("explicit inconclusive verdict");
        assert!(
            reason.contains("provider_without_image_input"),
            "reason must name the capability gap: {reason}"
        );
    }
}
