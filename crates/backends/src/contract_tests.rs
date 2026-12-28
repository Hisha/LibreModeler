//! Shared backend contract test suite (LM-004; DESIGN.md 8.1).
//!
//! [`run_backend_contract_suite`] exercises the [`BackendAdapter`] contract
//! against any adapter implementation, so every backend proves the same
//! acceptance criteria. It is backend-agnostic: it only uses contract types
//! from `libremodeler-core` and never assumes engine-specific behaviour.
//!
//! # Harness preconditions
//!
//! An adapter under test must satisfy these documented preconditions; the
//! mock adapter meets all of them:
//!
//! 1. its registry knows the standard LM-004 operation set with the standard
//!    input schemas (`OperationRegistry::standard()`);
//! 2. mutating operations bump the scene revision, and [`inspect`] reflects
//!    the current revision and object set deterministically;
//! 3. `inspect` reports are comparable across calls for unchanged state;
//! 4. the adapter supports exporting the `stl` format;
//! 5. requests rejected before execution return a structured
//!    [`ContractError`] and leave the scene unchanged.
//!
//! # Factory
//!
//! The suite builds fresh adapters through the supplied factory. The factory
//! argument lists operations the adapter must **not advertise** (empty for
//! the full adapter); such adapters still know the operation in their
//! registry, which is what makes the missing-capability case observable.

use libremodeler_core::backend::{
    BackendAdapter, CancellationToken, ExecutionContext, ExportRequest, LifecycleState,
    RenderRequest, RenderView, execute_operation,
};
use libremodeler_core::error::{ContractError, ErrorCategory};
use libremodeler_core::operations::{OperationName, OperationRequest, OperationStatus};
use libremodeler_core::registry::OperationRegistry;
use serde_json::json;
use std::time::{Duration, Instant};

/// Builds adapters for the suite; the argument lists operations that must
/// not be advertised by the returned adapter.
pub type AdapterFactory<'a> = &'a dyn Fn(&[&str]) -> Box<dyn BackendAdapter>;

/// Runs the full backend contract suite. Panics on the first violation.
pub fn run_backend_contract_suite(make: AdapterFactory<'_>) {
    case_lifecycle_and_health(make);
    case_describe_reports_a_revision(make);
    case_unknown_operation_is_rejected_without_state_change(make);
    case_invalid_arguments_are_rejected_without_state_change(make);
    case_stale_revision_is_rejected_without_state_change(make);
    case_missing_capability_is_enforced(make);
    case_cancellation_and_deadline_are_honoured(make);
    case_inspect_render_export_produce_contract_types(make);
}

/// Creates and initializes a fresh adapter.
fn setup(make: AdapterFactory<'_>) -> Box<dyn BackendAdapter> {
    let mut adapter = make(&[]);
    adapter.initialize().expect("adapter initializes");
    assert_eq!(adapter.state(), LifecycleState::Ready);
    adapter
}

fn default_context() -> ExecutionContext {
    ExecutionContext::new(None)
}

fn describe_request() -> OperationRequest {
    OperationRequest {
        contract_version: libremodeler_core::CONTRACT_VERSION,
        operation: OperationName::new("scene.describe").expect("static operation name"),
        version: None,
        arguments: json!({}),
    }
}

fn cylinder_request(object_id: &str, radius_m: serde_json::Value) -> OperationRequest {
    OperationRequest {
        contract_version: libremodeler_core::CONTRACT_VERSION,
        operation: OperationName::new("mesh.create_cylinder").expect("static operation name"),
        version: None,
        arguments: json!({
            "radius_m": radius_m,
            "height_m": 0.01,
            "segments": 8,
            "object_id": object_id,
        }),
    }
}

fn assert_invalid_field(err: &ContractError, field_name: &str) {
    assert_eq!(
        err.category(),
        ErrorCategory::InvalidInput,
        "unexpected category for {err}"
    );
    assert!(
        matches!(err, ContractError::InvalidField { field, .. } if field == field_name),
        "unexpected error: {err:?}"
    );
}

fn case_lifecycle_and_health(make: AdapterFactory<'_>) {
    let mut adapter = make(&[]);
    assert_eq!(adapter.state(), LifecycleState::Created);
    assert!(
        !adapter.health().healthy,
        "a created adapter is not healthy"
    );

    // Requests are rejected before initialization.
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &describe_request(),
        &default_context(),
    )
    .expect_err("requests before initialize must be rejected");
    let _ = err; // any structured rejection is fine here

    adapter.initialize().expect("initialize");
    assert_eq!(adapter.state(), LifecycleState::Ready);
    assert!(adapter.health().healthy);

    // Lifecycle transitions are exclusive.
    assert!(adapter.initialize().is_err(), "double initialize");
    adapter.shutdown().expect("shutdown");
    assert_eq!(adapter.state(), LifecycleState::Closed);
    assert!(!adapter.health().healthy);
    assert!(adapter.shutdown().is_err(), "double shutdown");

    // Requests are rejected after close.
    assert!(
        execute_operation(
            &OperationRegistry::standard(),
            &mut *adapter,
            &describe_request(),
            &default_context(),
        )
        .is_err(),
        "requests after shutdown must be rejected"
    );
}

fn case_describe_reports_a_revision(make: AdapterFactory<'_>) {
    let mut adapter = setup(make);
    let result = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &describe_request(),
        &default_context(),
    )
    .expect("describe succeeds");
    assert_eq!(result.status, OperationStatus::Succeeded);
    assert!(result.output.is_some());
    assert!(
        result.revision.is_some(),
        "results carry the resulting revision"
    );
    result.validate().expect("result validates");
}

fn case_unknown_operation_is_rejected_without_state_change(make: AdapterFactory<'_>) {
    let mut adapter = setup(make);
    let before = adapter.inspect(&default_context()).expect("inspect");

    let request = OperationRequest {
        contract_version: libremodeler_core::CONTRACT_VERSION,
        operation: OperationName::new("no.such_operation").expect("static operation name"),
        version: None,
        arguments: json!({}),
    };
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &request,
        &default_context(),
    )
    .expect_err("unknown operation must be rejected");
    assert_invalid_field(&err, "operation");

    let after = adapter.inspect(&default_context()).expect("inspect");
    assert_eq!(before, after, "rejected operation changed state");
}

fn case_invalid_arguments_are_rejected_without_state_change(make: AdapterFactory<'_>) {
    let mut adapter = setup(make);
    let before = adapter.inspect(&default_context()).expect("inspect");

    // Negative radius violates the schema minimum.
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &cylinder_request("hub", json!(-1.0)),
        &default_context(),
    )
    .expect_err("negative radius must be rejected");
    assert_invalid_field(&err, "arguments.radius_m");

    // Unknown fields are rejected.
    let mut unknown = cylinder_request("hub", json!(0.03));
    unknown.arguments["bogus"] = json!(true);
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &unknown,
        &default_context(),
    )
    .expect_err("unknown field must be rejected");
    assert_invalid_field(&err, "arguments.bogus");

    // Missing required fields are rejected.
    let missing = OperationRequest {
        contract_version: libremodeler_core::CONTRACT_VERSION,
        operation: OperationName::new("mesh.create_cylinder").expect("static operation name"),
        version: None,
        arguments: json!({}),
    };
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &missing,
        &default_context(),
    )
    .expect_err("missing required field must be rejected");
    assert_invalid_field(&err, "arguments.radius_m");

    // Wrong value kinds are rejected.
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &cylinder_request("hub", json!("wide")),
        &default_context(),
    )
    .expect_err("string radius must be rejected");
    assert_invalid_field(&err, "arguments.radius_m");

    let after = adapter.inspect(&default_context()).expect("inspect");
    assert_eq!(before, after, "rejected operations changed state");
}

fn case_stale_revision_is_rejected_without_state_change(make: AdapterFactory<'_>) {
    let mut adapter = setup(make);

    // Observe the current revision, then mutate once.
    let before = adapter.inspect(&default_context()).expect("inspect");
    let stale_revision = before.revision_id;
    execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &cylinder_request("fresh", json!(0.03)),
        &default_context(),
    )
    .expect("first create succeeds");

    // A second create pinned to the stale revision must be rejected.
    let context = ExecutionContext::new(Some(stale_revision.clone()));
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &cylinder_request("stale", json!(0.03)),
        &context,
    )
    .expect_err("stale revision must be rejected");
    assert_invalid_field(&err, "expected_revision");

    // The stale request changed nothing: the object set is still just
    // `fresh` and the revision is the one the first create produced.
    let after = adapter.inspect(&default_context()).expect("inspect");
    assert_eq!(after.objects.len(), 1, "stale request must not add objects");
    assert_ne!(after.revision_id, stale_revision);
    assert!(
        after
            .objects
            .iter()
            .any(|object| object.object_id.as_str() == "fresh")
    );
    assert!(
        !after
            .objects
            .iter()
            .any(|object| object.object_id.as_str() == "stale")
    );
}

fn case_missing_capability_is_enforced(make: AdapterFactory<'_>) {
    // The adapter knows mesh.create_cylinder in its registry but does not
    // advertise it, so dispatch must reject with MissingCapability.
    let mut adapter = make(&["mesh.create_cylinder"]);
    adapter.initialize().expect("initialize");
    assert!(
        !adapter
            .descriptor()
            .supports(&OperationName::new("mesh.create_cylinder").unwrap()),
        "factory must not advertise the restricted operation"
    );

    let before = adapter.inspect(&default_context()).expect("inspect");
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &cylinder_request("hub", json!(0.03)),
        &default_context(),
    )
    .expect_err("unadvertised operation must be rejected");
    assert_eq!(err.category(), ErrorCategory::MissingCapability);
    match err {
        ContractError::MissingCapability { capability } => {
            assert_eq!(capability, "mesh.create_cylinder");
        }
        other => panic!("unexpected variant: {other:?}"),
    }

    let after = adapter.inspect(&default_context()).expect("inspect");
    assert_eq!(before, after, "capability rejection changed state");
}

fn case_cancellation_and_deadline_are_honoured(make: AdapterFactory<'_>) {
    let mut adapter = setup(make);
    let before = adapter.inspect(&default_context()).expect("inspect");

    // A pre-cancelled token rejects before execution.
    let token = CancellationToken::new();
    token.cancel();
    let context = ExecutionContext {
        expected_revision: None,
        cancellation: token,
        deadline: None,
    };
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &describe_request(),
        &context,
    )
    .expect_err("cancelled operation must be rejected");
    assert_eq!(err.category(), ErrorCategory::Cancelled);

    // A past deadline rejects as resource exhaustion.
    let past = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap_or_else(Instant::now);
    let context = ExecutionContext::new(None).with_deadline(past);
    let err = execute_operation(
        &OperationRegistry::standard(),
        &mut *adapter,
        &describe_request(),
        &context,
    )
    .expect_err("expired deadline must be rejected");
    assert_eq!(err.category(), ErrorCategory::ResourceExhausted);

    // Render and export honour the same context rules.
    let render = RenderRequest::try_new(RenderView::Front, 32, 32).expect("valid render");
    let context = ExecutionContext::new(None);
    context.cancellation.cancel();
    let err = adapter
        .render(&render, &context)
        .expect_err("cancelled render must be rejected");
    assert_eq!(err.category(), ErrorCategory::Cancelled);
    let export = ExportRequest::try_new("stl").expect("valid export");
    assert_eq!(
        adapter.export(&export, &context).unwrap_err().category(),
        ErrorCategory::Cancelled
    );

    let after = adapter.inspect(&default_context()).expect("inspect");
    assert_eq!(before, after, "cancelled requests changed state");
}

fn case_inspect_render_export_produce_contract_types(make: AdapterFactory<'_>) {
    let mut adapter = setup(make);
    let context = default_context();

    let report = adapter.inspect(&context).expect("inspect");
    report.validate().expect("inspection report validates");

    let artifact = adapter
        .render(
            &RenderRequest::try_new(RenderView::Perspective, 64, 48).expect("valid render"),
            &context,
        )
        .expect("render succeeds");
    artifact.validate().expect("render artifact validates");
    assert_eq!(artifact.view, RenderView::Perspective);
    assert_eq!(artifact.width_px, 64);
    assert_eq!(artifact.height_px, 48);
    assert!(!artifact.renderer.is_empty());

    // Zero dimensions are rejected.
    let broken = RenderRequest {
        view: RenderView::Top,
        width_px: 0,
        height_px: 10,
    };
    assert!(adapter.render(&broken, &context).is_err());

    // Export (precondition: the backend supports `stl`).
    let export = adapter
        .export(
            &ExportRequest::try_new("stl").expect("valid format"),
            &context,
        )
        .expect("export succeeds");
    export.validate().expect("export result validates");
    assert_eq!(export.format, "stl");
    assert!(!export.path.is_empty());
}
