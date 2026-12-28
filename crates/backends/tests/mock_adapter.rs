//! Mock-adapter-specific behaviour (LM-004 requirements R003, R005 and
//! acceptance criterion A003). The shared contract suite lives in
//! `backend_contract.rs`; this file covers the mock's controlled
//! success/failure/cancellation/unsupported-capability behaviour, the
//! synthetic scope boundary and the namespaced extension mechanism.

use libremodeler_backends::{MockAdapter, extensions::widget_probe_definition};
use libremodeler_core::backend::{
    BackendAdapter, CancellationToken, ExecutionContext, ExportRequest, RenderRequest, RenderView,
    execute_operation,
};
use libremodeler_core::error::{ContractError, ErrorCategory};
use libremodeler_core::operations::{OperationName, OperationRequest, OperationStatus};
use libremodeler_core::registry::OperationRegistry;
use serde_json::json;

fn ready_adapter() -> MockAdapter {
    let mut adapter = MockAdapter::new();
    adapter.initialize().expect("initialize");
    adapter
}

fn describe_request() -> OperationRequest {
    OperationRequest::try_new(OperationName::new("scene.describe").unwrap(), json!({}))
        .expect("valid request")
}

fn cylinder_request(object_id: &str) -> OperationRequest {
    OperationRequest::try_new(
        OperationName::new("mesh.create_cylinder").unwrap(),
        json!({
            "radius_m": 0.03,
            "height_m": 0.01,
            "segments": 8,
            "object_id": object_id,
        }),
    )
    .expect("valid request")
}

#[test]
fn every_mock_output_is_labeled_synthetic() {
    // Scope boundary (R005): mock renders and measurements carry the
    // synthetic label so synthetic output can never be mistaken for
    // evidence of real geometry.
    let mut adapter = ready_adapter();
    let context = ExecutionContext::new(None);

    let registry = adapter.registry().clone();
    let result = execute_operation(&registry, &mut adapter, &cylinder_request("hub"), &context)
        .expect("create succeeds");
    for measurement in &result.measurements {
        assert_eq!(
            measurement.synthetic,
            Some(true),
            "measurement {} lacks the synthetic label",
            measurement.name
        );
    }

    let report = adapter.inspect(&context).expect("inspect");
    assert!(report.synthetic);
    for measurement in &report.measurements {
        assert_eq!(measurement.synthetic, Some(true));
    }

    let artifact = adapter
        .render(
            &RenderRequest::try_new(RenderView::Top, 32, 32).unwrap(),
            &context,
        )
        .expect("render");
    assert!(artifact.synthetic, "mock renders are synthetic");
    assert_eq!(artifact.renderer, "mock 0.1.0");

    let export = adapter
        .export(&ExportRequest::try_new("stl").unwrap(), &context)
        .expect("export");
    assert!(export.synthetic, "mock exports are synthetic");

    let described = execute_operation(&registry, &mut adapter, &describe_request(), &context)
        .expect("describe");
    assert_eq!(described.output.as_ref().unwrap()["synthetic"], json!(true));
}

#[test]
fn scheduled_failure_reports_failed_result_without_mutating() {
    // Controlled failure (R003): the operation runs through the failure
    // channel — an Ok result with status Failed and a structured
    // BackendFailure — and the scene is untouched.
    let mut adapter = ready_adapter();
    let context = ExecutionContext::new(None);

    let before = adapter.inspect(&context).expect("inspect");
    adapter.fail_next_operation("injected engine failure");

    let registry = adapter.registry().clone();
    let result = execute_operation(&registry, &mut adapter, &cylinder_request("hub"), &context)
        .expect("failure is reported as a result, not a rejection");
    assert_eq!(result.status, OperationStatus::Failed);
    match result.error {
        Some(ContractError::BackendFailure {
            ref backend,
            ref detail,
        }) => {
            assert_eq!(backend, "mock");
            assert_eq!(detail, "injected engine failure");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(result.revision.is_none());

    let after = adapter.inspect(&context).expect("inspect");
    assert_eq!(before, after, "failed operation changed state");

    // The script entry is consumed: the next operation succeeds.
    let result = execute_operation(&registry, &mut adapter, &cylinder_request("hub"), &context)
        .expect("next operation succeeds");
    assert_eq!(result.status, OperationStatus::Succeeded);
}

#[test]
fn unadvertised_operations_are_rejected_with_missing_capability() {
    // Unsupported capabilities (R003): the operation stays registered but
    // is not advertised, so dispatch rejects it before execution.
    let mut adapter = ready_adapter().without_operation("view.render");
    let context = ExecutionContext::new(None);

    let request = OperationRequest::try_new(
        OperationName::new("view.render").unwrap(),
        json!({ "view": "front", "width_px": 8, "height_px": 8 }),
    )
    .expect("valid request");
    let registry = adapter.registry().clone();
    let err = execute_operation(&registry, &mut adapter, &request, &context)
        .expect_err("unadvertised operation must be rejected");
    assert_eq!(err.category(), ErrorCategory::MissingCapability);
    match err {
        ContractError::MissingCapability { capability } => {
            assert_eq!(capability, "view.render");
        }
        other => panic!("unexpected variant: {other:?}"),
    }

    // Other capabilities keep working.
    let result = execute_operation(&registry, &mut adapter, &describe_request(), &context)
        .expect("describe still works");
    assert_eq!(result.status, OperationStatus::Succeeded);
}

#[test]
fn namespaced_extension_runs_through_core_types_only() {
    // A003: the extension is described as data outside core
    // (`widget_probe_definition`), registered into the mock, executed via
    // the core dispatch helper, and its result flows through core contract
    // types (serde round-trip) — no core code imports the adapter.
    let mut adapter = ready_adapter().with_extension(widget_probe_definition());
    let context = ExecutionContext::new(None);

    // Without the extension registered, the operation is unknown.
    let request = OperationRequest::try_new(
        OperationName::new("mock.widget_probe").unwrap(),
        json!({ "widget": "flange" }),
    )
    .expect("valid request");
    let plain_registry = OperationRegistry::standard();
    let err = execute_operation(&plain_registry, &mut adapter, &request, &context)
        .expect_err("unregistered extension must be rejected");
    assert_eq!(err.category(), ErrorCategory::InvalidInput);

    // With the extension registered in the adapter's own registry, the same
    // request executes.
    let registry = adapter.registry().clone();
    let result =
        execute_operation(&registry, &mut adapter, &request, &context).expect("extension executes");
    assert_eq!(result.status, OperationStatus::Succeeded);
    assert_eq!(result.output.as_ref().unwrap()["widget"], json!("flange"));
    assert_eq!(result.output.as_ref().unwrap()["synthetic"], json!(true));
    assert!(
        result
            .measurements
            .iter()
            .all(|m| m.synthetic == Some(true))
    );

    // The result round-trips through core contract types without any
    // adapter-side data: core can store and display it.
    let wire = serde_json::to_value(&result).expect("serialize via core types");
    let back: libremodeler_core::operations::OperationResult =
        serde_json::from_value(wire).expect("deserialize via core types");
    assert_eq!(back, result);
    back.validate().expect("round-tripped result validates");
}

#[test]
fn revision_ids_are_deterministic_and_only_bump_on_mutation() {
    let mut adapter = ready_adapter();
    let context = ExecutionContext::new(None);

    assert_eq!(adapter.revision_id().as_str(), "rev-000000");
    let report = adapter.inspect(&context).expect("inspect");
    assert_eq!(report.revision_id.as_str(), "rev-000000");

    // Read and artifact operations do not bump the revision.
    let registry = adapter.registry().clone();
    execute_operation(&registry, &mut adapter, &describe_request(), &context).expect("describe");
    adapter
        .render(
            &RenderRequest::try_new(RenderView::Front, 8, 8).unwrap(),
            &context,
        )
        .expect("render");
    adapter
        .export(&ExportRequest::try_new("obj").unwrap(), &context)
        .expect("export");
    assert_eq!(adapter.revision_id().as_str(), "rev-000000");

    // Mutating operations bump it deterministically.
    execute_operation(&registry, &mut adapter, &cylinder_request("hub"), &context).expect("create");
    assert_eq!(adapter.revision_id().as_str(), "rev-000001");
    execute_operation(&registry, &mut adapter, &cylinder_request("rim"), &context).expect("create");
    assert_eq!(adapter.revision_id().as_str(), "rev-000002");

    // The create result carries the resulting revision (DESIGN.md 7.2).
    let report = adapter.inspect(&context).expect("inspect");
    assert_eq!(report.revision_id.as_str(), "rev-000002");
    assert_eq!(report.objects.len(), 2);
}

#[test]
fn duplicate_object_ids_and_bad_views_are_rejected() {
    let mut adapter = ready_adapter();
    let context = ExecutionContext::new(None);

    let registry = adapter.registry().clone();
    execute_operation(&registry, &mut adapter, &cylinder_request("hub"), &context)
        .expect("first create");

    let err = execute_operation(&registry, &mut adapter, &cylinder_request("hub"), &context)
        .expect_err("duplicate object id must be rejected");
    assert!(
        matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments.object_id"),
        "unexpected error: {err:?}"
    );

    // The view enum is enforced by the registry schema.
    let bad_view = OperationRequest::try_new(
        OperationName::new("view.render").unwrap(),
        json!({ "view": "sideways", "width_px": 8, "height_px": 8 }),
    )
    .expect("request shape is valid");
    let err = execute_operation(&registry, &mut adapter, &bad_view, &context)
        .expect_err("unknown view must be rejected");
    assert!(
        matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments.view"),
        "unexpected error: {err:?}"
    );

    // Unsupported export formats are missing capabilities of the mock.
    let err = adapter
        .export(&ExportRequest::try_new("laser").unwrap(), &context)
        .expect_err("unsupported format");
    assert_eq!(err.category(), ErrorCategory::MissingCapability);
}

#[test]
fn cancellation_and_deadlines_are_enforced_by_the_mock() {
    let mut adapter = ready_adapter();

    // Cancellation observed before execution; state unchanged.
    let before = adapter
        .inspect(&ExecutionContext::new(None))
        .expect("inspect");
    let token = CancellationToken::new();
    token.cancel();
    let context = ExecutionContext {
        expected_revision: None,
        cancellation: token,
        deadline: None,
    };
    let registry = adapter.registry().clone();
    let err = execute_operation(&registry, &mut adapter, &cylinder_request("hub"), &context)
        .expect_err("cancelled operation must be rejected");
    assert_eq!(err.category(), ErrorCategory::Cancelled);
    let after = adapter
        .inspect(&ExecutionContext::new(None))
        .expect("inspect");
    assert_eq!(before, after);

    // Expired deadline.
    let past = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(60))
        .unwrap_or_else(std::time::Instant::now);
    let context = ExecutionContext::new(None).with_deadline(past);
    let err = execute_operation(&registry, &mut adapter, &describe_request(), &context)
        .expect_err("expired deadline must be rejected");
    assert_eq!(err.category(), ErrorCategory::ResourceExhausted);
}
