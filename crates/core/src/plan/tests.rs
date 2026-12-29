//! Unit tests for the planning module: contract validation, strict local
//! proposal parsing, registry validation, context budgeting and the
//! planning service against an in-process mock adapter (acceptance
//! criteria A001–A003).

use super::*;
use crate::backend::CancellationToken;
use crate::evidence::{EvidenceKind, EvidenceRef};
use crate::id::{
    AssumptionId, ConstraintId, ImageId, PlanId, PlanStepId, ProjectId, RevisionId, RunId,
};
use crate::provider::{
    ProviderCapabilities, ProviderDescriptor, ProviderFailure, ProviderProbeReport,
};
use crate::registry::OperationRegistry;
use crate::storage::sha256_hex;
use crate::vision::{ObservationImage, ObservationImageRole};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

// ---------------------------------------------------------------------------
// Mock adapter (mirrors the vision test adapter)
// ---------------------------------------------------------------------------

/// What a [`MockAdapter`] does on `complete`.
enum MockReply {
    /// Returns the given assistant text with a normal finish.
    Text(String),
    /// Returns the given assistant text with a specific finish reason.
    TextFinished(String, FinishReason),
    /// Returns no content at all.
    NoContent,
    /// Fails with the given provider failure.
    Fail(ProviderFailure),
}

/// A minimal in-process adapter: captures requests, returns canned
/// replies. Used to exercise the planning contract without any transport
/// (the real adapter + wire format are covered by the providers crate
/// integration tests).
struct MockAdapter {
    caps: ProviderCapabilities,
    reply: MockReply,
    captured: Mutex<Option<ProviderRequest>>,
    calls: AtomicUsize,
}

impl MockAdapter {
    fn new(caps: ProviderCapabilities, reply: MockReply) -> Self {
        Self {
            caps,
            reply,
            captured: Mutex::new(None),
            calls: AtomicUsize::new(0),
        }
    }

    fn captured(&self) -> Option<ProviderRequest> {
        self.captured.lock().expect("capture lock").clone()
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ProviderAdapter for MockAdapter {
    fn descriptor(&self) -> ProviderDescriptor {
        ProviderDescriptor::try_new("mock-planner", "Mock Planning Provider", "mock")
            .expect("valid descriptor")
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.caps.clone()
    }

    fn probe(&self) -> Result<ProviderProbeReport, ProviderFailure> {
        // The service never probes; the LM-011 adapter owns probing.
        Err(ProviderFailure::internal(
            "probe is not used in planning tests",
        ))
    }

    fn complete(
        &self,
        request: &ProviderRequest,
        _cancellation: &CancellationToken,
    ) -> Result<ProviderResponse, ProviderFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.captured.lock().expect("capture lock") = Some(request.clone());
        match &self.reply {
            MockReply::Text(text) => Ok(ProviderResponse {
                text: Some(text.clone()),
                tool_calls: Vec::new(),
                finish_reason: FinishReason::Stop,
                usage: None,
                model: Some("mock-model-echo".to_owned()),
            }),
            MockReply::TextFinished(text, finish) => Ok(ProviderResponse {
                text: Some(text.clone()),
                tool_calls: Vec::new(),
                finish_reason: finish.clone(),
                usage: None,
                model: Some("mock-model-echo".to_owned()),
            }),
            MockReply::NoContent => Ok(ProviderResponse {
                text: None,
                tool_calls: Vec::new(),
                finish_reason: FinishReason::Stop,
                usage: None,
                model: None,
            }),
            MockReply::Fail(failure) => Err(failure.clone()),
        }
    }
}

fn caps(image_input: bool) -> ProviderCapabilities {
    ProviderCapabilities::from_declared(
        image_input,
        false,
        false,
        None,
        vec!["image/png".to_owned()],
    )
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let count = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("lm013-plan-{count}-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temp dir must be created");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("parent dir must exist");
        }
        fs::write(&path, bytes).expect("temp file must be written");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn plan_id() -> PlanId {
    PlanId::new("plan-001").expect("valid plan id")
}

fn project_id() -> ProjectId {
    ProjectId::new("project-001").expect("valid project id")
}

fn run_id() -> RunId {
    RunId::new("run-001").expect("valid run id")
}

fn revision(id: &str) -> RevisionId {
    RevisionId::new(id).expect("valid revision id")
}

fn step_id(id: &str) -> PlanStepId {
    PlanStepId::new(id).expect("valid step id")
}

fn constraint(id: &str, statement: &str) -> UserConstraint {
    UserConstraint::try_new(
        ConstraintId::new(id).expect("valid constraint id"),
        statement,
    )
    .expect("valid constraint")
}

fn assumption(id: &str, statement: &str) -> Assumption {
    Assumption::try_new(
        AssumptionId::new(id).expect("valid assumption id"),
        statement,
    )
    .expect("valid assumption")
}

fn evidence(path: &str) -> EvidenceRef {
    EvidenceRef::try_new(EvidenceKind::Log, path, None, None).expect("valid evidence ref")
}

fn budget(max_tokens: u32, max_images: usize, max_evidence: usize) -> ContextBudget {
    ContextBudget::try_new(max_tokens, max_images, max_evidence).expect("valid budget")
}

fn provider_info() -> PlanProviderInfo {
    PlanProviderInfo {
        provider_id: "mock-planner".to_owned(),
        display_name: "Mock Planning Provider".to_owned(),
        protocol: "mock".to_owned(),
        model_echo: Some("mock-model-echo".to_owned()),
        image_input: "configured".to_owned(),
        structured_output_requested: false,
    }
}

fn context_record() -> ContextRecord {
    ContextRecord {
        budget: budget(4096, 2, 4),
        estimated_tokens: 100,
        constraints_supplied: vec![ConstraintId::new("c1").expect("valid id")],
        assumptions_supplied: Vec::new(),
        capabilities_included: vec![
            OperationName::new("scene.describe").expect("valid operation name"),
        ],
        capabilities_omitted: 0,
        evidence_included: vec![evidence("evidence/a.log")],
        evidence_omitted: Vec::new(),
        images_supplied: Vec::new(),
        images_omitted: Vec::new(),
    }
}

fn cylinder_step(id: &str, depends_on: Vec<&str>, expected: Option<&str>) -> PlannedStep {
    PlannedStep::try_new(
        step_id(id),
        OperationName::new("mesh.create_cylinder").expect("valid operation name"),
        None,
        json!({"radius_m": 0.05, "height_m": 0.1, "segments": 32, "object_id": "obj-1"}),
        depends_on.into_iter().map(step_id).collect(),
        expected.map(revision),
    )
    .expect("valid step")
}

/// A plain request fixture: one constraint, no assumptions, no evidence,
/// no images, a generous budget.
fn request() -> PlanningRequest {
    PlanningRequest {
        plan_id: plan_id(),
        project_id: project_id(),
        run_id: run_id(),
        goal: "Create a simple cylinder".to_owned(),
        base_revision: revision("rev-001"),
        constraints: vec![constraint("c1", "must not exceed 100 mm in diameter")],
        assumptions: Vec::new(),
        evidence: Vec::new(),
        images: Vec::new(),
        budget: budget(8192, 2, 4),
        max_output_tokens: 1024,
    }
}

fn plan_from(steps: Vec<PlannedStep>) -> Plan {
    Plan::new(
        plan_id(),
        project_id(),
        run_id(),
        "Create a simple cylinder",
        revision("rev-001"),
        vec![constraint("c1", "must not exceed 100 mm in diameter")],
        Vec::new(),
        steps,
        context_record(),
        provider_info(),
    )
}

fn one_step_proposal() -> Value {
    json!({"steps": [
        {"step_id": "s1", "operation": "mesh.create_cylinder",
         "arguments": {"radius_m": 0.05, "height_m": 0.1, "segments": 32, "object_id": "obj-1"},
         "depends_on": []}
    ]})
}

fn plan_with_adapter(reply: MockReply, image_input: bool) -> (PlanningService, Arc<MockAdapter>) {
    let adapter = Arc::new(MockAdapter::new(caps(image_input), reply));
    (PlanningService::new(adapter.clone()), adapter)
}

fn run_plan(
    service: &PlanningService,
    request: &PlanningRequest,
    registry: &OperationRegistry,
    image_dir: &Path,
) -> Result<PlanOutcome, PlanningError> {
    service.plan(request, registry, image_dir, &CancellationToken::new())
}

/// Joins the text parts of a message (test helper).
fn message_text(message: &ProviderMessage) -> String {
    message
        .parts
        .iter()
        .map(|part| match part {
            ContentPart::Text(text) => text.as_str(),
            ContentPart::Image(_) => "",
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Contract validation
// ---------------------------------------------------------------------------

#[test]
fn plan_validate_accepts_a_built_plan() {
    let plan = plan_from(vec![cylinder_step("s1", vec![], Some("rev-001"))]);
    assert!(plan.validate().is_ok());
}

#[test]
fn plan_validate_rejects_empty_goal() {
    let mut plan = plan_from(vec![cylinder_step("s1", vec![], Some("rev-001"))]);
    plan.goal = "   ".to_owned();
    let error = plan.validate().expect_err("empty goal must be rejected");
    assert!(error.to_string().contains("goal"));
}

#[test]
fn plan_validate_rejects_duplicate_constraint_ids() {
    let mut plan = plan_from(vec![cylinder_step("s1", vec![], Some("rev-001"))]);
    plan.constraints
        .push(constraint("c1", "a different statement"));
    let error = plan
        .validate()
        .expect_err("duplicate constraint id must be rejected");
    assert!(error.to_string().contains("duplicate constraint id"));
}

#[test]
fn plan_validate_rejects_empty_steps() {
    let plan = plan_from(Vec::new());
    let error = plan.validate().expect_err("empty steps must be rejected");
    assert!(error.to_string().contains("at least one step"));
}

#[test]
fn plan_validate_rejects_too_many_steps() {
    let steps: Vec<PlannedStep> = (0..=MAX_PLAN_STEPS)
        .map(|index| cylinder_step(&format!("s{index:02}"), vec![], Some("rev-001")))
        .collect();
    let plan = plan_from(steps);
    let error = plan
        .validate()
        .expect_err("over-budget steps must be rejected");
    assert!(error.to_string().contains("the limit is"));
}

#[test]
fn plan_validate_rejects_duplicate_step_ids() {
    let plan = plan_from(vec![
        cylinder_step("s1", vec![], Some("rev-001")),
        cylinder_step("s1", vec![], Some("rev-001")),
    ]);
    let error = plan
        .validate()
        .expect_err("duplicate step id must be rejected");
    assert!(error.to_string().contains("duplicate step id"));
}

#[test]
fn plan_validate_rejects_cycle() {
    let plan = plan_from(vec![
        PlannedStep::try_new(
            step_id("s1"),
            OperationName::new("mesh.create_cylinder").expect("valid name"),
            None,
            json!({"radius_m": 0.05, "height_m": 0.1}),
            vec![step_id("s2")],
            None,
        )
        .expect("valid step"),
        PlannedStep::try_new(
            step_id("s2"),
            OperationName::new("mesh.create_cylinder").expect("valid name"),
            None,
            json!({"radius_m": 0.05, "height_m": 0.1}),
            vec![step_id("s1")],
            None,
        )
        .expect("valid step"),
    ]);
    let error = plan.validate().expect_err("cycle must be rejected");
    assert!(error.to_string().contains("cyclic dependency"));
}

#[test]
fn plan_validate_rejects_self_dependency_as_cycle() {
    let plan = plan_from(vec![
        PlannedStep::try_new(
            step_id("s1"),
            OperationName::new("mesh.create_cylinder").expect("valid name"),
            None,
            json!({"radius_m": 0.05, "height_m": 0.1}),
            vec![step_id("s1")],
            None,
        )
        .expect("self-dependency is accepted at step level"),
    ]);
    let error = plan
        .validate()
        .expect_err("self-dependency must be rejected");
    assert!(error.to_string().contains("cyclic dependency"));
}

#[test]
fn plan_validate_rejects_unknown_dependency() {
    let plan = plan_from(vec![
        PlannedStep::try_new(
            step_id("s1"),
            OperationName::new("mesh.create_cylinder").expect("valid name"),
            None,
            json!({"radius_m": 0.05, "height_m": 0.1}),
            vec![step_id("ghost")],
            None,
        )
        .expect("valid step"),
    ]);
    let error = plan
        .validate()
        .expect_err("unknown dependency must be rejected");
    assert!(error.to_string().contains("unknown step"));
}

#[test]
fn plan_validate_rejects_stale_expected_revision_pin() {
    // A step pinned to a revision that is not the plan base revision.
    let plan = plan_from(vec![cylinder_step("s1", vec![], Some("rev-999"))]);
    let error = plan.validate().expect_err("stale pin must be rejected");
    assert!(error.to_string().contains("stale plan"));
}

#[test]
fn plan_validate_rejects_pin_on_dependent_step() {
    let plan = plan_from(vec![
        cylinder_step("s0", vec![], Some("rev-001")),
        PlannedStep::try_new(
            step_id("s1"),
            OperationName::new("mesh.create_cylinder").expect("valid name"),
            None,
            json!({"radius_m": 0.05, "height_m": 0.1}),
            vec![step_id("s0")],
            Some(revision("rev-001")),
        )
        .expect("valid step"),
    ]);
    let error = plan.validate().expect_err("dependent pin must be rejected");
    assert!(error.to_string().contains("only dependency-free steps"));
}

#[test]
fn check_revision_consistency_rejects_stale_plan() {
    let plan = plan_from(vec![cylinder_step("s1", vec![], Some("rev-001"))]);
    let error = plan
        .check_revision_consistency(&revision("rev-002"))
        .expect_err("stale plan must be rejected");
    assert!(error.to_string().contains("stale"));
    assert!(
        plan.check_revision_consistency(&revision("rev-001"))
            .is_ok()
    );
}

#[test]
fn execution_order_is_topological_with_proposal_ties() {
    // Proposal order s2, s1, s3 with s2 -> s1 and s3 -> s2 must yield
    // s1, s2, s3 (dependencies first, ties by proposal order).
    let plan = plan_from(vec![
        PlannedStep::try_new(
            step_id("s2"),
            OperationName::new("scene.describe").expect("valid name"),
            None,
            json!({}),
            vec![step_id("s1")],
            None,
        )
        .expect("valid step"),
        PlannedStep::try_new(
            step_id("s1"),
            OperationName::new("scene.describe").expect("valid name"),
            None,
            json!({}),
            vec![],
            Some(revision("rev-001")),
        )
        .expect("valid step"),
        PlannedStep::try_new(
            step_id("s3"),
            OperationName::new("scene.describe").expect("valid name"),
            None,
            json!({}),
            vec![step_id("s2")],
            None,
        )
        .expect("valid step"),
    ]);
    assert!(plan.validate().is_ok());
    let order = plan.execution_order().expect("valid order");
    let ids: Vec<&str> = order.iter().map(|step| step.step_id.as_str()).collect();
    assert_eq!(ids, vec!["s1", "s2", "s3"]);
}

#[test]
fn request_validate_rejects_bad_inputs() {
    let mut req = request();
    req.goal = String::new();
    assert!(req.validate().is_err());

    let mut req = request();
    req.max_output_tokens = 0;
    assert!(req.validate().is_err());

    let mut req = request();
    req.constraints.push(constraint("c1", "duplicate id"));
    assert!(req.validate().is_err());

    let mut req = request();
    req.images.push(
        ObservationImage::try_new(
            ImageId::new("img-1").expect("valid id"),
            ObservationImageRole::Reference,
            None,
            "images/a.png",
            "0".repeat(64),
            "image/png",
            None,
            None,
        )
        .expect("valid image"),
    );
    req.images.push(
        ObservationImage::try_new(
            ImageId::new("img-1").expect("valid id"),
            ObservationImageRole::Render,
            None,
            "images/b.png",
            "0".repeat(64),
            "image/png",
            None,
            None,
        )
        .expect("valid image"),
    );
    assert!(req.validate().is_err());
}

// ---------------------------------------------------------------------------
// Proposal parsing (strict, local)
// ---------------------------------------------------------------------------

#[test]
fn parse_rejects_invalid_json() {
    let error = parse_proposal("not json at all").expect_err("must reject");
    assert_eq!(error[0].kind, RejectionKind::MalformedResponse);
    assert!(error[0].detail.contains("not valid JSON"));
}

#[test]
fn parse_rejects_non_object() {
    let error = parse_proposal("[1, 2, 3]").expect_err("must reject");
    assert!(error[0].detail.contains("not a JSON object"));
}

#[test]
fn parse_rejects_unknown_top_level_key() {
    let error = parse_proposal(&json!({"steps": [], "executed": true}).to_string())
        .expect_err("must reject");
    assert!(error.iter().any(|reason| {
        reason.kind == RejectionKind::MalformedResponse
            && reason
                .detail
                .contains("unexpected top-level key 'executed'")
    }));
}

#[test]
fn parse_accepts_clarification() {
    let proposal = parse_proposal(
        &json!({"clarification": {"question": "Which material?", "reason": "It changes the model."}})
            .to_string(),
    )
    .expect("clarification must parse");
    match proposal {
        Proposal::Clarify { question, reason } => {
            assert_eq!(question, "Which material?");
            assert_eq!(reason, "It changes the model.");
        }
        other => panic!("expected clarification, got {other:?}"),
    }
}

#[test]
fn parse_clarification_takes_precedence_over_steps() {
    let proposal = parse_proposal(
        &json!({
            "clarification": {"question": "Q?", "reason": "R"},
            "steps": [{"step_id": "s1", "operation": "scene.describe", "arguments": {}, "depends_on": []}]
        })
        .to_string(),
    )
    .expect("clarification must parse even with steps present");
    assert!(matches!(proposal, Proposal::Clarify { .. }));
}

#[test]
fn parse_rejects_broken_clarification() {
    let error = parse_proposal(&json!({"clarification": {"question": ""}}).to_string())
        .expect_err("must reject");
    assert!(
        error
            .iter()
            .any(|reason| reason.detail.contains("'question'"))
    );
    assert!(
        error
            .iter()
            .any(|reason| reason.detail.contains("missing 'reason'"))
    );
}

#[test]
fn parse_rejects_missing_steps() {
    let error = parse_proposal(&json!({"assumptions": []}).to_string()).expect_err("must reject");
    assert!(error[0].kind == RejectionKind::NoSteps);
}

#[test]
fn parse_rejects_empty_steps() {
    let error = parse_proposal(&json!({"steps": []}).to_string()).expect_err("must reject");
    assert_eq!(error[0].kind, RejectionKind::NoSteps);
}

#[test]
fn parse_rejects_too_many_steps() {
    let steps: Vec<Value> = (0..=MAX_PLAN_STEPS)
        .map(|index| {
            json!({"step_id": format!("s{index:02}"), "operation": "scene.describe",
                   "arguments": {}, "depends_on": []})
        })
        .collect();
    let error = parse_proposal(&json!({"steps": steps}).to_string()).expect_err("must reject");
    assert!(
        error
            .iter()
            .any(|reason| reason.kind == RejectionKind::TooManySteps)
    );
}

#[test]
fn parse_rejects_model_assigned_expected_revision() {
    let error = parse_proposal(
        &json!({"steps": [{
            "step_id": "s1", "operation": "scene.describe", "arguments": {},
            "depends_on": [], "expected_revision": "rev-001"
        }]})
        .to_string(),
    )
    .expect_err("must reject");
    assert!(
        error
            .iter()
            .any(|reason| reason.detail.contains("expected_revision"))
    );
}

#[test]
fn parse_rejects_non_object_arguments() {
    let error = parse_proposal(
        &json!({"steps": [{
            "step_id": "s1", "operation": "scene.describe", "arguments": [],
            "depends_on": []
        }]})
        .to_string(),
    )
    .expect_err("must reject");
    assert!(
        error
            .iter()
            .any(|reason| reason.detail.contains("'arguments' must be a JSON object"))
    );
}

#[test]
fn parse_collects_all_reasons() {
    let error = parse_proposal(
        &json!({"steps": [
            {"step_id": "s1", "operation": "scene.describe", "arguments": {}, "depends_on": []},
            {"step_id": "s1", "operation": "scene.describe", "arguments": {}, "depends_on": []}
        ]})
        .to_string(),
    )
    .expect_err("duplicate must reject");
    assert!(
        error
            .iter()
            .any(|reason| reason.kind == RejectionKind::DuplicateStepId)
    );
}

#[test]
fn parse_rejects_step_with_unknown_key() {
    let error = parse_proposal(
        &json!({"steps": [{
            "step_id": "s1", "operation": "scene.describe", "arguments": {},
            "depends_on": [], "version": 1, "note": "extra"
        }]})
        .to_string(),
    )
    .expect_err("must reject");
    assert!(
        error
            .iter()
            .any(|reason| reason.detail.contains("unexpected step key 'note'"))
    );
}

#[test]
fn parse_rejects_too_many_assumptions() {
    let assumptions: Vec<Value> = (0..=MAX_PROPOSED_ASSUMPTIONS)
        .map(|index| json!({"statement": format!("inference {index}")}))
        .collect();
    let error = parse_proposal(
        &json!({"steps": [{"step_id": "s1", "operation": "scene.describe",
                            "arguments": {}, "depends_on": []}],
                "assumptions": assumptions})
        .to_string(),
    )
    .expect_err("must reject");
    assert!(
        error
            .iter()
            .any(|reason| reason.detail.contains("the limit is"))
    );
}

// ---------------------------------------------------------------------------
// Registry validation (A001) through the service
// ---------------------------------------------------------------------------

#[test]
fn service_produces_a_valid_plan() {
    let (service, adapter) =
        plan_with_adapter(MockReply::Text(one_step_proposal().to_string()), true);
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let plan = outcome.plan().expect("must produce a plan");
    assert!(plan.validate().is_ok());
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].step_id.as_str(), "s1");
    // Dependency-free step pins the base revision; the model never sets it.
    assert_eq!(
        plan.steps[0]
            .expected_revision
            .as_ref()
            .map(RevisionId::as_str),
        Some("rev-001")
    );
    // Authoritative constraints are carried through unchanged.
    assert_eq!(plan.constraints, request().constraints);
    // Context record reflects what was supplied.
    assert_eq!(plan.context.constraints_supplied.len(), 1);
    assert!(!plan.context.capabilities_included.is_empty());
    // Provenance.
    assert_eq!(plan.provider.provider_id, "mock-planner");
    assert_eq!(plan.provider.model_echo.as_deref(), Some("mock-model-echo"));
    assert!(!plan.provider.structured_output_requested);
    assert_eq!(adapter.call_count(), 1);
    // The prompt carries the system instructions and the assembled context.
    let captured = adapter.captured().expect("request captured");
    assert_eq!(captured.messages.len(), 2);
    let system_text = message_text(&captured.messages[0]);
    assert!(system_text.contains("planning agent"));
    let user_text = message_text(&captured.messages[1]);
    assert!(user_text.contains("must not exceed 100 mm in diameter"));
    assert!(user_text.contains("mesh.create_cylinder"));
}

#[test]
fn service_rejects_unknown_operation() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [{
                "step_id": "s1", "operation": "mesh.teleport",
                "arguments": {}, "depends_on": []
            }]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::UnknownOperation)
    );
}

#[test]
fn service_rejects_invalid_version() {
    // scene.describe has a single registered version; pinning an unknown
    // one is a registry resolution failure.
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [{
                "step_id": "s1", "operation": "scene.describe",
                "arguments": {}, "depends_on": [], "version": 99
            }]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    assert!(outcome.rejection().is_some());
}

#[test]
fn service_rejects_missing_required_argument() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [{
                "step_id": "s1", "operation": "mesh.create_cylinder",
                "arguments": {"height_m": 0.1}, "depends_on": []
            }]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::InvalidArguments)
    );
}

#[test]
fn service_rejects_wrong_argument_type() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [{
                "step_id": "s1", "operation": "mesh.create_cylinder",
                "arguments": {"radius_m": "five centimetres", "height_m": 0.1},
                "depends_on": []
            }]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::InvalidArguments)
    );
}

#[test]
fn service_rejects_unknown_argument_field() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [{
                "step_id": "s1", "operation": "scene.describe",
                "arguments": {"unexpected": true}, "depends_on": []
            }]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::InvalidArguments)
    );
}

#[test]
fn service_rejects_invalid_enum_value() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [{
                "step_id": "s1", "operation": "view.render",
                "arguments": {"view": "isometric"}, "depends_on": []
            }]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::InvalidArguments)
    );
}

#[test]
fn service_rejects_cyclic_plan() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [
                {"step_id": "s1", "operation": "scene.describe", "arguments": {},
                 "depends_on": ["s2"]},
                {"step_id": "s2", "operation": "scene.describe", "arguments": {},
                 "depends_on": ["s1"]}
            ]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::CyclicDependency)
    );
}

#[test]
fn service_rejects_unknown_dependency() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [{
                "step_id": "s1", "operation": "scene.describe", "arguments": {},
                "depends_on": ["ghost"]
            }]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::UnknownDependency)
    );
}

#[test]
fn service_rejects_duplicate_step_ids() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"steps": [
                {"step_id": "s1", "operation": "scene.describe", "arguments": {},
                 "depends_on": []},
                {"step_id": "s1", "operation": "scene.describe", "arguments": {},
                 "depends_on": []}
            ]})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::DuplicateStepId)
    );
}

#[test]
fn service_rejects_malformed_json_response() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text("I propose the following plan: ...".to_owned()),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::MalformedResponse)
    );
}

#[test]
fn service_rejects_length_finish() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::TextFinished(one_step_proposal().to_string(), FinishReason::Length),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::UnreliableResponse)
    );
}

#[test]
fn service_rejects_content_filter_finish() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::TextFinished(one_step_proposal().to_string(), FinishReason::ContentFilter),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    assert!(outcome.rejection().is_some());
}

#[test]
fn service_rejects_no_content() {
    let (service, _adapter) = plan_with_adapter(MockReply::NoContent, true);
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.detail.contains("no content"))
    );
}

#[test]
fn service_returns_clarification() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({"clarification": {
                "question": "Should the cylinder be hollow?",
                "reason": "Hollowing changes the geometry and the mass."
            }})
            .to_string(),
        ),
        true,
    );
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request(), &registry, Path::new(".")).expect("exchange");
    let clarification = outcome.clarification().expect("must clarify");
    assert_eq!(clarification.question, "Should the cylinder be hollow?");
    assert!(!clarification.reason.is_empty());
    assert_eq!(clarification.provider.provider_id, "mock-planner");
}

#[test]
fn service_propagates_provider_failure() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Fail(ProviderFailure::timeout("mock timeout")),
        true,
    );
    let registry = OperationRegistry::standard();
    let error = run_plan(&service, &request(), &registry, Path::new(".")).expect_err("must fail");
    assert!(matches!(error, PlanningError::Provider(_)));
}

#[test]
fn service_merges_proposed_assumptions() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({
                "assumptions": [
                    {"statement": "the cylinder stands on its base"},
                    {"statement": "the cylinder stands on its base"}
                ],
                "steps": [{
                    "step_id": "s1", "operation": "scene.describe",
                    "arguments": {}, "depends_on": []
                }]
            })
            .to_string(),
        ),
        true,
    );
    let mut request = request();
    request
        .assumptions
        .push(assumption("a1", "seeded inference"));
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request, &registry, Path::new(".")).expect("exchange");
    let plan = outcome.plan().expect("must produce a plan");
    // The duplicate statement is skipped; the seeded assumption is kept.
    assert_eq!(plan.assumptions.len(), 2);
    assert_eq!(plan.assumptions[0].assumption_id.as_str(), "a1");
    assert_eq!(
        plan.assumptions[1].statement,
        "the cylinder stands on its base"
    );
    assert!(
        plan.assumptions[1]
            .assumption_id
            .as_str()
            .starts_with("assumption-")
    );
}

#[test]
fn service_rejects_assumptions_beyond_capacity() {
    let (service, _adapter) = plan_with_adapter(
        MockReply::Text(
            json!({
                "assumptions": [
                    {"statement": "one"}, {"statement": "two"}, {"statement": "three"},
                    {"statement": "four"}, {"statement": "five"}, {"statement": "six"},
                    {"statement": "seven"}, {"statement": "eight"}
                ],
                "steps": [{
                    "step_id": "s1", "operation": "scene.describe",
                    "arguments": {}, "depends_on": []
                }]
            })
            .to_string(),
        ),
        true,
    );
    let mut request = request();
    for index in 0..25 {
        request.assumptions.push(assumption(
            &format!("seeded-{index}"),
            &format!("seeded {index}"),
        ));
    }
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request, &registry, Path::new(".")).expect("exchange");
    let rejection = outcome.rejection().expect("must reject");
    assert!(
        rejection
            .reasons
            .iter()
            .any(|reason| reason.kind == RejectionKind::TooManyAssumptions)
    );
}

// ---------------------------------------------------------------------------
// Images (A003 setup gates)
// ---------------------------------------------------------------------------

fn image_spec(id: &str, path: &str, bytes: &[u8]) -> ObservationImage {
    ObservationImage::try_new(
        ImageId::new(id).expect("valid image id"),
        ObservationImageRole::Reference,
        None,
        path,
        sha256_hex(bytes),
        "image/png",
        None,
        None,
    )
    .expect("valid image spec")
}

const IMAGE_BYTES: &[u8] = b"lm013-fake-image-bytes-for-planning-tests";

#[test]
fn service_rejects_images_without_image_input() {
    let (service, adapter) =
        plan_with_adapter(MockReply::Text(one_step_proposal().to_string()), false);
    let mut request = request();
    request
        .images
        .push(image_spec("img-1", "images/a.png", IMAGE_BYTES));
    let registry = OperationRegistry::standard();
    let temp = TempDir::new("no-image-input");
    let error = run_plan(&service, &request, &registry, temp.path()).expect_err("must fail");
    assert!(matches!(error, PlanningError::ImagesWithoutImageInput));
    // The gate precedes any exchange.
    assert_eq!(adapter.call_count(), 0);
}

#[test]
fn service_sends_loaded_images() {
    let temp = TempDir::new("send-images");
    temp.write("images/a.png", IMAGE_BYTES);
    let (service, adapter) =
        plan_with_adapter(MockReply::Text(one_step_proposal().to_string()), true);
    let mut request = request();
    request
        .images
        .push(image_spec("img-1", "images/a.png", IMAGE_BYTES));
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request, &registry, temp.path()).expect("exchange");
    assert!(outcome.plan().is_some());
    let captured = adapter.captured().expect("request captured");
    let image_parts = captured.messages[1]
        .parts
        .iter()
        .filter(|part| matches!(part, ContentPart::Image(_)))
        .count();
    assert_eq!(image_parts, 1);
}

#[test]
fn service_fails_on_missing_image_file() {
    let (service, _adapter) =
        plan_with_adapter(MockReply::Text(one_step_proposal().to_string()), true);
    let mut request = request();
    request
        .images
        .push(image_spec("img-1", "images/missing.png", IMAGE_BYTES));
    let registry = OperationRegistry::standard();
    let temp = TempDir::new("missing-image");
    let error = run_plan(&service, &request, &registry, temp.path()).expect_err("must fail");
    assert!(matches!(error, PlanningError::Setup(_)));
}

#[test]
fn service_fails_on_checksum_mismatch() {
    let temp = TempDir::new("bad-checksum");
    temp.write("images/a.png", b"different-bytes-than-declared");
    let (service, _adapter) =
        plan_with_adapter(MockReply::Text(one_step_proposal().to_string()), true);
    let mut request = request();
    request
        .images
        .push(image_spec("img-1", "images/a.png", IMAGE_BYTES));
    let registry = OperationRegistry::standard();
    let error = run_plan(&service, &request, &registry, temp.path()).expect_err("must fail");
    assert!(matches!(error, PlanningError::Setup(_)));
}

#[test]
fn service_caps_images_by_budget() {
    let temp = TempDir::new("cap-images");
    temp.write("images/a.png", IMAGE_BYTES);
    temp.write("images/b.png", IMAGE_BYTES);
    let (service, adapter) =
        plan_with_adapter(MockReply::Text(one_step_proposal().to_string()), true);
    let mut request = request();
    request.budget = budget(8192, 1, 4);
    request
        .images
        .push(image_spec("img-1", "images/a.png", IMAGE_BYTES));
    request
        .images
        .push(image_spec("img-2", "images/b.png", IMAGE_BYTES));
    let registry = OperationRegistry::standard();
    let outcome = run_plan(&service, &request, &registry, temp.path()).expect("exchange");
    let plan = outcome.plan().expect("must produce a plan");
    assert_eq!(plan.context.images_supplied.len(), 1);
    assert_eq!(plan.context.images_omitted.len(), 1);
    let captured = adapter.captured().expect("request captured");
    let image_parts = captured.messages[1]
        .parts
        .iter()
        .filter(|part| matches!(part, ContentPart::Image(_)))
        .count();
    assert_eq!(image_parts, 1);
}

// ---------------------------------------------------------------------------
// Context budgeting (A002)
// ---------------------------------------------------------------------------

#[test]
fn assemble_context_keeps_mandatory_material_under_tiny_budget() {
    let constraints = vec![constraint("c1", "keep the wall thick")];
    let assumptions = vec![assumption("a1", "the part is symmetric")];
    let registry = OperationRegistry::standard();
    let capabilities: Vec<&OperationDefinition> = registry.definitions().collect();
    let assembly = assemble_context(
        "goal",
        &constraints,
        &assumptions,
        &[],
        &capabilities,
        &[],
        &budget(1, 0, 0),
    );
    // Constraints and assumptions are never trimmed (A002).
    assert_eq!(assembly.record.constraints_supplied.len(), 1);
    assert_eq!(assembly.record.assumptions_supplied.len(), 1);
    assert!(assembly.sections.join("\n").contains("keep the wall thick"));
    // The optional material yields to the budget.
    assert!(assembly.record.capabilities_included.is_empty());
    assert_eq!(assembly.record.capabilities_omitted, capabilities.len());
}

#[test]
fn assemble_context_records_omitted_evidence_in_full() {
    let evidence = vec![
        evidence("evidence/a.log"),
        evidence("evidence/b.log"),
        evidence("evidence/c.log"),
    ];
    let assembly = assemble_context("goal", &[], &[], &evidence, &[], &[], &budget(65536, 0, 2));
    assert_eq!(assembly.record.evidence_included.len(), 2);
    assert_eq!(assembly.record.evidence_omitted.len(), 1);
    // Never silently dropped (A002): the omitted reference is recorded in full.
    assert_eq!(assembly.record.evidence_omitted[0].path, "evidence/c.log");
    assert!(assembly.record.validate().is_ok());
}

#[test]
fn assemble_context_fits_capabilities_within_budget() {
    let registry = OperationRegistry::standard();
    let capabilities: Vec<&OperationDefinition> = registry.definitions().collect();
    // Mandatory sections cost a fixed amount; measure them with a budget
    // too small for any capability, then size the budget so exactly the
    // first entry fits (greedy inclusion stops at the first non-fit).
    let base = assemble_context("goal", &[], &[], &[], &capabilities, &[], &budget(1, 0, 0));
    let mandatory = base.record.estimated_tokens;
    let first_cost = estimate_tokens(&render_capability(capabilities[0]));
    let budget_tokens = u32::try_from(mandatory + first_cost).expect("small budget");
    let assembly = assemble_context(
        "goal",
        &[],
        &[],
        &[],
        &capabilities,
        &[],
        &budget(budget_tokens, 0, 0),
    );
    assert_eq!(assembly.record.capabilities_included.len(), 1);
    assert_eq!(
        assembly.record.capabilities_included[0],
        capabilities[0].name
    );
    assert_eq!(assembly.record.capabilities_omitted, capabilities.len() - 1);
    assert_eq!(
        assembly.record.capabilities_included.len() + assembly.record.capabilities_omitted,
        capabilities.len()
    );
}

#[test]
fn context_record_validate_rejects_double_listed_image() {
    let mut record = context_record();
    record
        .images_supplied
        .push(ImageId::new("img-1").expect("valid id"));
    record
        .images_omitted
        .push(ImageId::new("img-1").expect("valid id"));
    assert!(record.validate().is_err());
}

// ---------------------------------------------------------------------------
// Plan summaries
// ---------------------------------------------------------------------------

#[test]
fn summary_from_plan_records_state_and_references() {
    let plan = plan_from(vec![
        cylinder_step("s0", vec![], Some("rev-001")),
        cylinder_step("s1", vec!["s0"], None),
    ]);
    assert!(plan.validate().is_ok());
    let summary = PlanSummary::from_plan(&plan);
    assert!(summary.validate().is_ok());
    assert_eq!(summary.plan_id, plan.plan_id);
    assert_eq!(summary.current_revision, plan.base_revision);
    assert_eq!(summary.constraints.len(), 1);
    assert_eq!(summary.pending_steps.len(), 2);
    // No arguments in the summary (the plan is the execution source).
    assert!(summary.pending_steps[0].depends_on.is_empty());
    assert_eq!(summary.pending_steps[1].depends_on, vec![step_id("s0")]);
    // Evidence comes from the recorded context.
    assert_eq!(summary.evidence, plan.context.evidence_included);
    assert!(summary.findings.is_empty());
}

#[test]
fn summary_validate_rejects_bad_inputs() {
    let mut summary = PlanSummary::from_plan(&plan_from(vec![cylinder_step(
        "s1",
        vec![],
        Some("rev-001"),
    )]));
    summary
        .constraints
        .push(ConstraintId::new("c1").expect("valid id"));
    assert!(summary.validate().is_err());

    let mut summary = PlanSummary::from_plan(&plan_from(vec![cylinder_step(
        "s1",
        vec![],
        Some("rev-001"),
    )]));
    summary.findings.push("   ".to_owned());
    assert!(summary.validate().is_err());

    let mut summary = PlanSummary::from_plan(&plan_from(vec![cylinder_step(
        "s1",
        vec![],
        Some("rev-001"),
    )]));
    summary.findings = (0..=MAX_SUMMARY_FINDINGS)
        .map(|index| format!("finding {index}"))
        .collect();
    assert!(summary.validate().is_err());

    let mut summary = PlanSummary::from_plan(&plan_from(vec![cylinder_step(
        "s1",
        vec![],
        Some("rev-001"),
    )]));
    summary.pending_steps.push(PendingStep {
        step_id: step_id("s2"),
        operation: OperationName::new("scene.describe").expect("valid name"),
        version: None,
        depends_on: vec![step_id("s2")],
        expected_revision: None,
    });
    assert!(summary.validate().is_err());
}

#[test]
fn summary_validate_rejects_unsupported_contract_version() {
    let mut summary = PlanSummary::from_plan(&plan_from(vec![cylinder_step(
        "s1",
        vec![],
        Some("rev-001"),
    )]));
    summary.contract_version = CONTRACT_VERSION + 1;
    assert!(summary.validate().is_err());
}

// ---------------------------------------------------------------------------
// Rejection rendering
// ---------------------------------------------------------------------------

#[test]
fn rejection_display_includes_kind_and_detail() {
    let rejection = PlanRejection {
        reasons: vec![
            rejection(
                RejectionKind::UnknownOperation,
                "step 's1': unknown operation",
            ),
            rejection(
                RejectionKind::CyclicDependency,
                "cyclic dependency: s1 -> s2 -> s1",
            ),
        ],
    };
    assert!(rejection.validate().is_ok());
    let text = rejection.to_string();
    assert!(text.contains("unknown operation"));
    assert!(text.contains("cyclic dependency"));
    assert!(
        rejection
            .reasons
            .iter()
            .all(|reason| !reason.detail.is_empty())
    );
}

#[test]
fn plan_rejection_validate_rejects_empty() {
    let rejection = PlanRejection {
        reasons: Vec::new(),
    };
    assert!(rejection.validate().is_err());
}
