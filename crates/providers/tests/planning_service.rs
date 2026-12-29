//! LM-013 acceptance criteria over the wire: full-stack planning tests
//! with the real [`OpenAiCompatibleAdapter`] and the real
//! [`PlanningService`] against the std-library mock HTTP server.
//!
//! Covers: a mock planner produces a valid plan (A3 happy path), malformed
//! responses fail safely (A3), unknown operations, invalid arguments and
//! cyclic plans are rejected with structured reasons before anything could
//! execute (A1), and the text-only-provider guarantee: declared images are
//! refused without any exchange.

mod common;

use base64::Engine;
use common::{MockReply, MockServer, completion_json, wait_for_requests};
use libremodeler_core::backend::{CancellationToken, RenderView};
use libremodeler_core::plan::{
    ContextBudget, PlanOutcome, PlanningError, PlanningRequest, PlanningService, RejectionKind,
    UserConstraint,
};
use libremodeler_core::vision::{ObservationImage, ObservationImageRole};
use libremodeler_core::{
    ConstraintId, ImageId, OperationRegistry, PlanId, ProjectId, RevisionId, RunId,
};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Deterministic image bytes for the tests (the planning path never decodes
/// images; the mock endpoint accepts anything).
const IMAGE_BYTES: &[u8] = b"lm013-integration-fake-image-bytes";

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A unique temporary directory with the fixture image, removed on drop.
struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("lm013-providers-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("fixture dir must be created");
        fs::write(path.join("reference.png"), IMAGE_BYTES).expect("reference fixture");
        Self { dir: path }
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

fn image_spec() -> ObservationImage {
    ObservationImage::try_new(
        ImageId::new("ref-plate").expect("valid image id"),
        ObservationImageRole::Reference,
        Some(RenderView::Front),
        "reference.png",
        sha256_hex(IMAGE_BYTES),
        "image/png",
        Some(64),
        Some(32),
    )
    .expect("valid image spec")
}

fn request() -> PlanningRequest {
    request_with_images(Vec::new())
}

fn request_with_images(images: Vec<ObservationImage>) -> PlanningRequest {
    PlanningRequest::try_new(
        PlanId::new("plan-000001").expect("valid plan id"),
        ProjectId::new("demo-project").expect("valid project id"),
        RunId::new("run-000001").expect("valid run id"),
        "Model a wall-mounted bracket with two M4 clearance holes",
        RevisionId::new("rev-000001").expect("valid revision id"),
        vec![
            UserConstraint::try_new(
                ConstraintId::new("constraint-000001").expect("valid constraint id"),
                "The bracket must fit the customer frame's 40 mm hole pattern",
            )
            .expect("valid constraint"),
        ],
        Vec::new(),
        Vec::new(),
        images,
        ContextBudget::try_new(4096, 2, 4).expect("valid budget"),
        256,
    )
    .expect("valid request")
}

/// A proposal the standard registry accepts: a dependency-free read step
/// plus one dependent mutation step.
fn valid_proposal() -> String {
    json!({
        "steps": [
            {"step_id": "step-000001", "operation": "scene.describe",
             "arguments": {}, "depends_on": []},
            {"step_id": "step-000002", "operation": "mesh.create_cylinder",
             "arguments": {"radius_m": 0.0022, "height_m": 0.008, "segments": 32,
                           "object_id": "obj-hole-1"},
             "depends_on": ["step-000001"]}
        ]
    })
    .to_string()
}

/// A chat-completions success body with the given text and finish reason.
fn completion_body_with_finish(text: &str, finish_reason: &str) -> String {
    json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion",
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": finish_reason
        }],
        "usage": {"prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12}
    })
    .to_string()
}

fn plan_with(
    service: &PlanningService,
    request: &PlanningRequest,
    dir: &std::path::Path,
) -> PlanOutcome {
    service
        .plan(
            request,
            &OperationRegistry::standard(),
            dir,
            &CancellationToken::new(),
        )
        .expect("the exchange must succeed")
}

fn one_request(server: &MockServer) -> Value {
    let requests = wait_for_requests(server, Duration::from_secs(5), |requests| {
        !requests.is_empty()
    })
    .expect("the planning request must reach the mock server");
    assert_eq!(requests.len(), 1, "exactly one exchange may happen");
    serde_json::from_str(&requests[0].body).expect("valid JSON body")
}

#[test]
fn mock_planner_produces_a_valid_plan_over_the_wire() {
    let server = MockServer::start(|_request| MockReply::json(completion_json(&valid_proposal())));
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-happy");

    let outcome = plan_with(&service, &request(), &fixture.dir);

    // A3 happy path: a validated plan with constraints carried through.
    let plan = outcome.plan().expect("a valid proposal must yield a plan");
    assert_eq!(plan.plan_id.as_str(), "plan-000001");
    assert_eq!(plan.project_id.as_str(), "demo-project");
    assert_eq!(plan.run_id.as_str(), "run-000001");
    assert_eq!(plan.base_revision.as_str(), "rev-000001");
    assert_eq!(plan.steps.len(), 2);
    // The service assigns expected revisions: dependency-free steps pin
    // the base revision, dependent steps never pin.
    assert_eq!(
        plan.steps[0]
            .expected_revision
            .as_ref()
            .map(RevisionId::as_str),
        Some("rev-000001")
    );
    assert!(plan.steps[1].expected_revision.is_none());
    // A2 at the service level: the authoritative constraint is recorded as
    // supplied and carried through unchanged.
    assert_eq!(plan.constraints.len(), 1);
    assert_eq!(
        plan.constraints[0].constraint_id.as_str(),
        "constraint-000001"
    );
    assert_eq!(plan.context.constraints_supplied.len(), 1);
    // Provenance of the exchange.
    assert_eq!(plan.provider.provider_id, "openai-compatible");
    assert_eq!(plan.provider.model_echo.as_deref(), Some("mock-model"));
    assert!(
        !plan.provider.structured_output_requested,
        "planning never requests structured output (prompt-based JSON)"
    );
    assert_eq!(plan.provider.image_input, "unavailable");
    // The plan is executable: deterministic dependency order.
    let order = plan.execution_order().expect("validated plans never fail");
    assert_eq!(order[0].step_id.as_str(), "step-000001");
    assert_eq!(order[1].step_id.as_str(), "step-000002");

    // Wire: one request, no response schema, system instructions plus the
    // assembled context as a plain-string user message.
    let body = one_request(&server);
    assert_eq!(body["model"], json!("mock-model"));
    assert!(
        body.get("response_format").is_none(),
        "planning never attaches a response schema: {body}"
    );
    assert_eq!(body["messages"][0]["role"], json!("system"));
    let system_text = body["messages"][0]["content"]
        .as_str()
        .expect("system content is a plain string");
    assert!(
        system_text.contains("JSON"),
        "the system instructions must state the JSON contract: {system_text}"
    );
    let user_text = body["messages"][1]["content"]
        .as_str()
        .expect("user content is a plain string");
    assert!(user_text.contains("Model a wall-mounted bracket"));
    assert!(user_text.contains("40 mm hole pattern"));
}

#[test]
fn image_bytes_reach_the_wire_with_labels() {
    let server = MockServer::start(|_request| MockReply::json(completion_json(&valid_proposal())));
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server).with_image_input(true)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-image");

    let outcome = plan_with(
        &service,
        &request_with_images(vec![image_spec()]),
        &fixture.dir,
    );
    let plan = outcome.plan().expect("a valid proposal must yield a plan");
    assert_eq!(plan.provider.image_input, "configured");
    assert_eq!(plan.context.images_supplied.len(), 1);

    // Wire: the exact declared bytes as a data URL, introduced by the
    // image label (id, role, view, checksum, declared size).
    let body = one_request(&server);
    let content = body["messages"][1]["content"]
        .as_array()
        .expect("user message uses the parts array");
    let mut image_urls: Vec<&str> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    for part in content {
        match part["type"].as_str() {
            Some("image_url") => {
                image_urls.push(part["image_url"]["url"].as_str().expect("url"));
            }
            Some("text") => texts.push(part["text"].as_str().expect("text").to_owned()),
            other => panic!("unexpected part type: {other:?}"),
        }
    }
    assert_eq!(
        image_urls.len(),
        1,
        "the declared image must be sent: {content:?}"
    );
    let url = image_urls[0];
    assert!(url.starts_with("data:image/png;base64,"), "got {url}");
    let payload = url.split_once(";base64,").expect("data URL").1;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .expect("valid base64 payload");
    assert_eq!(
        decoded, IMAGE_BYTES,
        "the exact declared bytes must be sent"
    );
    let joined = texts.join("\n");
    assert!(
        joined.contains("id=\"ref-plate\""),
        "missing image label: {joined}"
    );
    assert!(joined.contains("role=reference"));
    assert!(joined.contains("view=front"));
    assert!(joined.contains(&sha256_hex(IMAGE_BYTES)));
    assert!(joined.contains("declared_size=64x32"));
}

#[test]
fn text_only_adapter_refuses_declared_images_without_exchange() {
    // The provider has no image input: declared images are never silently
    // dropped — planning fails before any exchange (and before any
    // filesystem access).
    let server = MockServer::start(|_request| MockReply::json(completion_json(&valid_proposal())));
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-text-only");

    let error = service
        .plan(
            &request_with_images(vec![image_spec()]),
            &OperationRegistry::standard(),
            &fixture.dir,
            &CancellationToken::new(),
        )
        .expect_err("declared images the provider cannot see must be refused");
    assert!(matches!(error, PlanningError::ImagesWithoutImageInput));
    assert_eq!(server.request_count(), 0, "no request may be sent");
}

#[test]
fn malformed_response_fails_safely() {
    // A3: free text instead of the JSON contract is rejected with a
    // structured reason; nothing can be executed from it.
    let server = MockServer::start(|_request| {
        MockReply::json(completion_json("Sure! I will build your bracket now."))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-malformed");

    let outcome = plan_with(&service, &request(), &fixture.dir);
    let rejection = outcome
        .rejection()
        .expect("a free-text answer must never yield a plan");
    assert_eq!(rejection.reasons[0].kind, RejectionKind::MalformedResponse);
    assert!(rejection.reasons[0].detail.contains("not valid JSON"));
}

#[test]
fn unknown_top_level_key_is_rejected() {
    let server = MockServer::start(|_request| {
        MockReply::json(completion_json(r#"{"steps": [], "execute_now": true}"#))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-extra-key");

    let outcome = plan_with(&service, &request(), &fixture.dir);
    let rejection = outcome.rejection().expect("an unknown key must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::MalformedResponse
                && reason.detail.contains("execute_now")),
        "unexpected reasons: {:?}",
        rejection.reasons
    );
}

#[test]
fn unknown_operation_is_rejected() {
    // A1: an operation the registry does not know is rejected before any
    // execution could happen.
    let server = MockServer::start(|_request| {
        MockReply::json(completion_json(
            &json!({
                "steps": [
                    {"step_id": "step-000001", "operation": "mesh.create_cube",
                     "arguments": {"edge_m": 0.01}, "depends_on": []}
                ]
            })
            .to_string(),
        ))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-unknown-op");

    let outcome = plan_with(&service, &request(), &fixture.dir);
    let rejection = outcome
        .rejection()
        .expect("an unknown operation must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::UnknownOperation),
        "unexpected reasons: {:?}",
        rejection.reasons
    );
}

#[test]
fn invalid_arguments_are_rejected() {
    // A1: arguments failing the registry schema are rejected with a
    // structured reason.
    let server = MockServer::start(|_request| {
        MockReply::json(completion_json(
            &json!({
                "steps": [
                    {"step_id": "step-000001", "operation": "mesh.create_cylinder",
                     "arguments": {"radius_m": "five", "height_m": 0.008,
                                   "segments": 32, "object_id": "obj-1"},
                     "depends_on": []}
                ]
            })
            .to_string(),
        ))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-bad-args");

    let outcome = plan_with(&service, &request(), &fixture.dir);
    let rejection = outcome
        .rejection()
        .expect("invalid arguments must reject the proposal");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::InvalidArguments),
        "unexpected reasons: {:?}",
        rejection.reasons
    );
}

#[test]
fn cyclic_plan_is_rejected() {
    // A1: a dependency cycle is rejected with a structured reason.
    let server = MockServer::start(|_request| {
        MockReply::json(completion_json(
            &json!({
                "steps": [
                    {"step_id": "step-000001", "operation": "scene.describe",
                     "arguments": {}, "depends_on": ["step-000002"]},
                    {"step_id": "step-000002", "operation": "scene.describe",
                     "arguments": {}, "depends_on": ["step-000001"]}
                ]
            })
            .to_string(),
        ))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-cycle");

    let outcome = plan_with(&service, &request(), &fixture.dir);
    let rejection = outcome.rejection().expect("a cyclic plan must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::CyclicDependency),
        "unexpected reasons: {:?}",
        rejection.reasons
    );
}

#[test]
fn clarification_request_is_returned_for_ambiguous_goals() {
    let server = MockServer::start(|_request| {
        MockReply::json(completion_json(
            &json!({
                "clarification": {
                    "question": "Which hole pattern does the customer frame use?",
                    "reason": "The 40 mm constraint cannot be honoured without \
                               knowing the frame's hole spacing."
                }
            })
            .to_string(),
        ))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-clarify");

    let outcome = plan_with(&service, &request(), &fixture.dir);
    let clarification = outcome
        .clarification()
        .expect("a clarification request must not yield a plan");
    assert_eq!(
        clarification.question,
        "Which hole pattern does the customer frame use?"
    );
    assert!(clarification.reason.contains("hole spacing"));
    assert_eq!(clarification.provider.provider_id, "openai-compatible");
}

#[test]
fn provider_failure_propagates_as_planning_error() {
    let server = MockServer::start(|_request| {
        MockReply::status(
            500,
            json!({"error": {"message": "internal error"}}).to_string(),
        )
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-server-error");

    let error = service
        .plan(
            &request(),
            &OperationRegistry::standard(),
            &fixture.dir,
            &CancellationToken::new(),
        )
        .expect_err("a server failure must surface as a planning error");
    match &error {
        PlanningError::Provider(failure) => {
            assert_eq!(
                failure.kind,
                libremodeler_core::provider::ProviderFailureKind::Server
            );
            assert_eq!(failure.status, Some(500));
        }
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn length_finish_is_never_a_plan() {
    // A truncated proposal is not a proposal: an unreliable finish rejects
    // whatever the text contains.
    let server = MockServer::start(|_request| {
        MockReply::json(completion_body_with_finish(&valid_proposal(), "length"))
    });
    let adapter = OpenAiCompatibleAdapter::new(config_for(&server)).unwrap();
    let service = PlanningService::new(Arc::new(adapter));
    let fixture = Fixture::new("plan-length");

    let outcome = plan_with(&service, &request(), &fixture.dir);
    let rejection = outcome
        .rejection()
        .expect("a truncated response must never yield a plan");
    assert_eq!(rejection.reasons[0].kind, RejectionKind::UnreliableResponse);
    assert!(rejection.reasons[0].detail.contains("truncated"));
}
