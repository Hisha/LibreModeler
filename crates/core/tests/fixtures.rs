//! Integration tests for the LM-002 contracts (acceptance criteria A001–A003).
//!
//! - **A001**: every representative v1 fixture under `fixtures/contracts/v1/`
//!   deserializes into its contract type, passes `validate`, and
//!   re-serializes to a JSON value identical to the fixture (canonical form).
//! - **A002**: invalid IDs, non-finite numbers, unsupported contract versions
//!   and invalid operation arguments are rejected with structured errors.
//! - **A003**: unit conversion and coordinate conventions are covered by unit
//!   tests in `crates/core/src/units.rs`; this file re-checks the exported
//!   canonical conventions and conversions at the integration boundary.

use libremodeler_core::{
    ActionRecord, ArtifactRecord, BackendDescriptor, ContractError, DeclaredDimension,
    DimensionProvenance, ErrorCategory, EvidenceKind, EvidenceRef, ExportResult, InspectionReport,
    ObjectId, OperationDefinition, OperationName, OperationRequest, OperationResult, Plan,
    PlanSummary, ProjectId, ProjectManifest, Reference, ReferenceScale, RenderArtifact, RenderView,
    Revision, RunEvent, RunRecord, RunState, RunStateRecord, SceneObject, Transform, Vector3,
};
use serde_json::{Value, json};

fn fixture_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .join("fixtures")
        .join("contracts")
        .join("v1")
}

fn read_fixture(name: &str) -> String {
    let path = fixture_dir().join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("cannot read fixture {}: {err}", path.display()))
}

/// Round-trips one fixture: parse, validate, re-serialize, and require the
/// serialized form to equal the fixture exactly. Returns the parsed value.
fn round_trip<T>(name: &str, validate: impl Fn(&T) -> Result<(), ContractError>) -> T
where
    T: PartialEq + std::fmt::Debug + serde::Serialize,
    for<'de> T: serde::Deserialize<'de>,
{
    let text = read_fixture(name);
    let value: T = serde_json::from_str(&text)
        .unwrap_or_else(|err| panic!("fixture {name} does not deserialize: {err}"));
    validate(&value).unwrap_or_else(|err| panic!("fixture {name} fails validation: {err}"));

    let serialized =
        serde_json::to_value(&value).unwrap_or_else(|err| panic!("fixture {name}: {err}"));
    let original: Value = serde_json::from_str(&text).expect("fixture is valid JSON");
    assert_eq!(
        serialized, original,
        "fixture {name} is not in canonical serialized form"
    );

    let back: T = serde_json::from_value(serialized).expect("re-deserialize own output");
    assert_eq!(back, value, "fixture {name} round-trip mismatch");
    value
}

#[test]
fn project_record_fixtures_round_trip() {
    let manifest = round_trip("project_manifest.json", |v: &ProjectManifest| v.validate());
    assert_eq!(manifest.project_id.as_str(), "demo-project");
    assert_eq!(manifest.name, "Demo bracket project");

    let revision = round_trip("revision.json", |v: &Revision| v.validate());
    assert_eq!(revision.revision_id.as_str(), "rev-000002");
    assert_eq!(
        revision
            .parent_revision
            .expect("fixture has a parent")
            .as_str(),
        "rev-000001"
    );
    assert!(revision.backend_version.is_none());
    assert!(revision.artifacts.is_empty());

    // Additive v1 fixture: backend version and owned artifacts round-trip.
    let rich = round_trip("revision_with_artifacts.json", |v: &Revision| v.validate());
    assert_eq!(rich.revision_id.as_str(), "rev-000003");
    assert_eq!(
        rich.parent_revision.expect("fixture has a parent").as_str(),
        "rev-000002"
    );
    assert_eq!(rich.backend_version.as_deref(), Some("blender-4.2"));
    assert_eq!(rich.artifacts.len(), 2);
    assert_eq!(
        rich.artifacts[0].sha256.as_deref(),
        Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
    );
    assert_eq!(rich.artifacts[1].sha256, None);
    for artifact in &rich.artifacts {
        assert_eq!(artifact.revision_id, rich.revision_id);
    }

    let run = round_trip("run_record.json", |v: &RunRecord| v.validate());
    assert_eq!(run.run_id.as_str(), "run-000001");
    assert_eq!(run.revision_id.as_str(), "rev-000001");

    let object = round_trip("scene_object.json", |v: &SceneObject| v.validate());
    assert_eq!(object.object_id.as_str(), "obj-bracket-body");
    assert_eq!(object.transform.translation.z, 0.015);

    let reference = round_trip("reference.json", |v: &Reference| v.validate());
    assert_eq!(reference.uri, "references/spec-sheet.pdf");
    assert_eq!(reference.label.as_deref(), Some("Customer spec sheet"));

    let action = round_trip("action_record.json", |v: &ActionRecord| v.validate());
    assert_eq!(action.operation.as_str(), "mesh.extrude_face");
    assert_eq!(action.run_id.as_str(), "run-000001");

    let artifact = round_trip("artifact_record.json", |v: &ArtifactRecord| v.validate());
    assert_eq!(artifact.kind, "mesh");
    assert_eq!(artifact.path, "revisions/rev-000001/bracket.obj");
}

#[test]
fn operation_and_supporting_fixtures_round_trip() {
    let request = round_trip("operation_request.json", |v: &OperationRequest| {
        v.validate()
    });
    assert_eq!(request.operation.as_str(), "mesh.extrude_face");
    assert!(request.arguments.is_object());
    assert_eq!(
        request.contract_version,
        libremodeler_core::CONTRACT_VERSION
    );

    let succeeded = round_trip("operation_result_succeeded.json", |v: &OperationResult| {
        v.validate()
    });
    assert!(succeeded.error.is_none());
    assert_eq!(succeeded.evidence.len(), 1);
    assert_eq!(succeeded.measurements.len(), 1);

    let failed = round_trip("operation_result_failed.json", |v: &OperationResult| {
        v.validate()
    });
    assert!(failed.error.is_some());
    assert!(failed.output.is_none());

    let evidence = round_trip("evidence_ref.json", |v: &EvidenceRef| v.validate());
    assert_eq!(evidence.kind, EvidenceKind::Report);
    assert!(
        evidence.sha256.is_none(),
        "optional field is omitted, not null"
    );

    let descriptor = round_trip("backend_descriptor.json", |v: &BackendDescriptor| {
        v.validate()
    });
    assert_eq!(descriptor.backend_id, "blender");
    assert_eq!(descriptor.capabilities.len(), 2);

    let error: ContractError = round_trip("contract_error.json", |_| Ok(()));
    assert_eq!(error.category(), ErrorCategory::UnsupportedVersion);
}

#[test]
fn lm004_backend_contract_fixtures_round_trip() {
    // LM-004 adds the registry and backend contract shapes; each needs a
    // normative fixture (docs/contract-compatibility.md section 3).
    let definition = round_trip("operation_definition.json", |v: &OperationDefinition| {
        v.validate()
    });
    assert_eq!(definition.name.as_str(), "mesh.create_cylinder");
    assert_eq!(definition.version, 1);
    assert_eq!(definition.input.fields.len(), 4);

    let artifact = round_trip("render_artifact.json", |v: &RenderArtifact| v.validate());
    assert_eq!(artifact.view, libremodeler_core::RenderView::Perspective);
    assert_eq!(artifact.revision_id.as_str(), "rev-000002");
    assert!(artifact.synthetic, "mock renders are labeled synthetic");

    let report = round_trip("inspection_report.json", |v: &InspectionReport| {
        v.validate()
    });
    assert_eq!(report.objects.len(), 1);
    assert_eq!(report.objects[0].object_id.as_str(), "obj-cylinder-hub");
    assert!(report.synthetic);
    assert_eq!(
        report.measurements[0].synthetic,
        Some(true),
        "mock measurements carry the synthetic label"
    );

    let export = round_trip("export_result.json", |v: &ExportResult| v.validate());
    assert_eq!(export.format, "stl");
    assert_eq!(export.conversion_warnings.len(), 1);
    assert!(export.synthetic);

    // Additive LM-004 fields on the existing result shape: the resulting
    // revision and the synthetic measurement label round-trip, and unset
    // optional fields stay omitted (earlier fixtures remain canonical).
    let result = round_trip(
        "operation_result_with_revision.json",
        |v: &OperationResult| v.validate(),
    );
    assert_eq!(
        result
            .revision
            .expect("fixture carries a revision")
            .as_str(),
        "rev-000002"
    );
    assert_eq!(result.measurements[0].synthetic, Some(true));
    let succeeded = round_trip("operation_result_succeeded.json", |v: &OperationResult| {
        v.validate()
    });
    assert!(succeeded.revision.is_none());
    assert!(succeeded.measurements[0].synthetic.is_none());
}

#[test]
fn lm005_run_fixtures_round_trip() {
    // LM-005 adds the run event and run state shapes; each needs a normative
    // fixture (docs/contract-compatibility.md section 3).
    let event = round_trip("run_event.json", |v: &RunEvent| v.validate());
    assert_eq!(event.run_id.as_str(), "run-000001");
    assert_eq!(event.seq, 1);
    assert!(
        event.at.is_none(),
        "the deterministic engine leaves 'at' unset"
    );
    assert_eq!(
        event.kind,
        libremodeler_core::RunEventKind::StateChanged {
            from: RunState::Prepared,
            to: RunState::Planning,
        }
    );

    let failed = round_trip("run_event_action_finished.json", |v: &RunEvent| {
        v.validate()
    });
    assert_eq!(failed.seq, 4);
    match &failed.kind {
        libremodeler_core::RunEventKind::ActionFinished {
            action_id,
            status,
            error,
        } => {
            assert_eq!(action_id.as_str(), "act-000001");
            assert_eq!(*status, libremodeler_core::OperationStatus::Failed);
            assert!(
                matches!(
                    error,
                    Some(ContractError::BackendFailure { backend, .. }) if backend == "mock"
                ),
                "unexpected error: {error:?}"
            );
        }
        other => panic!("unexpected kind: {other:?}"),
    }

    let state = round_trip("run_state.json", |v: &RunStateRecord| v.validate());
    assert_eq!(state.state, RunState::Evaluating);
    assert_eq!(state.actions_executed, 3);
    assert_eq!(
        state
            .current_revision
            .expect("fixture carries a revision")
            .as_str(),
        "rev-000002"
    );
    assert_eq!(state.last_event_seq, 9);
    assert_eq!(state.budget.max_actions, Some(8));
    assert_eq!(state.budget.max_runtime_secs, Some(120));

    // A state cache without budgets or revision round-trips with the
    // optional fields omitted (not null).
    let prepared = RunStateRecord::try_new(
        libremodeler_core::RunId::new("run-000002").unwrap(),
        libremodeler_core::RunBudget::new(),
    )
    .unwrap();
    let value = serde_json::to_value(&prepared).unwrap();
    assert!(value.get("budget").is_some());
    assert!(
        value["budget"]
            .as_object()
            .expect("budget object")
            .is_empty()
    );
    assert!(value.get("current_revision").is_none());
}

#[test]
fn lm013_plan_fixtures_round_trip() {
    // LM-013 adds the plan and plan summary shapes; each needs a normative
    // fixture (docs/contract-compatibility.md section 3).
    let plan = round_trip("plan.json", |v: &Plan| v.validate());
    assert_eq!(plan.plan_id.as_str(), "plan-000001");
    assert_eq!(plan.base_revision.as_str(), "rev-000001");
    assert_eq!(plan.steps.len(), 2);
    assert!(
        plan.steps[1].expected_revision.is_none(),
        "a dependent step never pins a revision"
    );
    assert!(!plan.provider.structured_output_requested);

    let summary = round_trip("plan_summary.json", |v: &PlanSummary| v.validate());
    assert_eq!(summary.plan_id.as_str(), "plan-000001");
    assert_eq!(summary.pending_steps.len(), 1);
    assert_eq!(
        summary.pending_steps[0].depends_on,
        vec![libremodeler_core::PlanStepId::new("step-000001").unwrap()],
        "a pending step may reference a completed step"
    );
}

#[test]
fn lm017_reference_import_fixture_round_trip() {
    // LM-017 enriches the Reference contract additively within v1; the
    // imported-reference fixture is normative (docs/contract-compatibility.md
    // section 3).
    let reference = round_trip("reference_imported.json", |v: &Reference| v.validate());
    assert_eq!(reference.reference_id.as_str(), "ref-front-view");
    assert_eq!(reference.uri, "references/ref-front-view/front-view.png");
    assert_eq!(
        reference.sha256.as_deref(),
        Some("c7f28afc24a9a0de94dd5ed509e89d842beda4f9a7fe4f039b23f5c75f8cfcdf")
    );
    assert_eq!(reference.media_type.as_deref(), Some("image/png"));
    assert_eq!(reference.width_px, Some(1200));
    assert_eq!(reference.height_px, Some(900));
    assert_eq!(reference.view, Some(RenderView::Front));
    assert_eq!(
        reference.scale,
        Some(ReferenceScale {
            meters_per_px: 0.002,
            provenance: DimensionProvenance::Explicit,
        })
    );
    assert_eq!(reference.dimensions.len(), 2);
    assert_eq!(
        reference.dimensions[0],
        DeclaredDimension {
            feature: "outer_width".to_owned(),
            value_m: Some(0.42),
            tolerance_m: Some(0.005),
            provenance: DimensionProvenance::Explicit,
        }
    );
    // An unknown dimension carries no value (no invented precision).
    assert_eq!(reference.dimensions[1].value_m, None);
    assert_eq!(
        reference.dimensions[1].provenance,
        DimensionProvenance::Unknown
    );
    assert_eq!(reference.notes.len(), 1);
}

#[test]
fn invalid_ids_are_rejected_with_structured_errors() {
    // Direct construction is rejected with the structured variant.
    for err in [
        ProjectId::new("").unwrap_err(),
        ProjectId::new("has space").unwrap_err(),
        ObjectId::new("tab\tchar").unwrap_err(),
    ] {
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(
            matches!(err, ContractError::InvalidId { .. }),
            "unexpected error: {err:?}"
        );
    }

    // Deserialization validates identifiers too (the structured reason is
    // carried in the serde error message). The tab case uses a JSON escape
    // so the parser accepts the string and validation rejects the control
    // character afterwards.
    for bad in ["\"\"", "\"has space\"", "\"tab\\u0009char\""] {
        let err = serde_json::from_str::<ProjectId>(bad).expect_err("invalid id");
        assert!(
            err.to_string().contains("must"),
            "unexpected message: {err}"
        );
    }

    // A record carrying an invalid object id fails to deserialize entirely.
    let bad_record = json!({
        "contract_version": 1,
        "object_id": "not a valid id",
        "project_id": "demo-project",
        "name": "Bad",
        "transform": {
            "translation": { "x": 0.0, "y": 0.0, "z": 0.0 },
            "rotation_radians": [0.0, 0.0, 0.0],
            "scale": 1.0
        }
    });
    assert!(serde_json::from_value::<SceneObject>(bad_record).is_err());
}

#[test]
fn non_finite_numbers_are_rejected_with_structured_errors() {
    // Constructors reject non-finite values eagerly.
    let err = Vector3::try_new(f64::NAN, 0.0, 0.0).unwrap_err();
    assert_eq!(err.category(), ErrorCategory::InvalidInput);
    assert!(
        matches!(err, ContractError::NonFiniteNumber { ref field } if field == "x"),
        "unexpected error: {err:?}"
    );
    assert!(matches!(
        libremodeler_core::meters_to_millimeters(f64::INFINITY),
        Err(ContractError::NonFiniteNumber { .. })
    ));

    // Values bypassing constructors are caught by validate().
    let object = SceneObject::try_new(
        ObjectId::new("obj-1").unwrap(),
        ProjectId::new("demo-project").unwrap(),
        "Test object",
        Transform::IDENTITY,
    )
    .unwrap();
    let mut broken = object;
    broken.transform.translation.x = f64::NAN;
    assert!(matches!(
        broken.validate(),
        Err(ContractError::NonFiniteNumber { .. })
    ));

    // JSON cannot express non-finite numbers at all.
    assert!(serde_json::from_str::<Vector3>(r#"{"x":1e400,"y":0,"z":0}"#).is_err());
    assert!(serde_json::from_str::<Vector3>(r#"{"x":NaN,"y":0,"z":0}"#).is_err());
}

#[test]
fn unsupported_contract_versions_are_rejected() {
    // Bump the manifest fixture to a future version: it parses, but validate
    // rejects it with the structured UnsupportedVersion error.
    let mut value: Value = serde_json::from_str(&read_fixture("project_manifest.json")).unwrap();
    value["contract_version"] = json!(2);
    let manifest: ProjectManifest = serde_json::from_value(value).expect("version 2 parses");
    let err = manifest.validate().unwrap_err();
    assert_eq!(err.category(), ErrorCategory::UnsupportedVersion);
    match err {
        ContractError::UnsupportedVersion {
            found, supported, ..
        } => {
            assert_eq!(found, 2);
            assert_eq!(supported, libremodeler_core::CONTRACT_VERSION);
        }
        other => panic!("unexpected variant: {other:?}"),
    }

    // Operation requests enforce the version too.
    let mut request_value: Value =
        serde_json::from_str(&read_fixture("operation_request.json")).unwrap();
    request_value["contract_version"] = json!(0);
    let request: OperationRequest = serde_json::from_value(request_value).unwrap();
    assert!(matches!(
        request.validate(),
        Err(ContractError::UnsupportedVersion { .. })
    ));
}

#[test]
fn invalid_operation_arguments_are_rejected() {
    let name = OperationName::new("mesh.extrude_face").unwrap();
    for bad_args in [json!(42), json!([1, 2, 3]), Value::Null, json!("text")] {
        let err = OperationRequest::try_new(name.clone(), bad_args).unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments"),
            "unexpected error: {err:?}"
        );
    }

    // A fixture with arguments replaced by a non-object fails validation.
    let mut value: Value = serde_json::from_str(&read_fixture("operation_request.json")).unwrap();
    value["arguments"] = json!([1, 2, 3]);
    let request: OperationRequest = serde_json::from_value(value).unwrap();
    match request.validate() {
        Err(ContractError::InvalidField { field, .. }) if field == "arguments" => {}
        other => panic!("unexpected validation result: {other:?}"),
    }

    // Invalid operation names are rejected at construction and parse time.
    assert!(OperationName::new("").is_err());
    assert!(serde_json::from_str::<OperationName>("\"has space\"").is_err());
}

#[test]
fn result_status_error_consistency_is_enforced() {
    // Marking the failed fixture as succeeded while keeping its error must
    // fail validation.
    let mut value: Value = serde_json::from_str(&read_fixture("operation_result_failed.json"))
        .expect("fixture parses");
    value["status"] = json!("succeeded");
    let result: OperationResult = serde_json::from_value(value).expect("status parses");
    match result.validate() {
        Err(ContractError::InvalidField { field, .. }) if field == "error" => {}
        other => panic!("unexpected validation result: {other:?}"),
    }
}

#[test]
fn coordinate_conventions_and_conversions_are_canonical() {
    use libremodeler_core::{
        Axis, COORDINATE_HANDINESS, COORDINATE_UP_AXIS, Handedness, degrees_to_radians,
        meters_to_millimeters, millimeters_to_meters, radians_to_degrees,
    };

    // Canonical conventions: meters, right-handed, Z-up.
    assert_eq!(COORDINATE_UP_AXIS, Axis::Z);
    assert_eq!(COORDINATE_HANDINESS, Handedness::Right);
    assert_eq!(Vector3::X.cross(&Vector3::Y), Vector3::Z);

    // Length conversions.
    assert_eq!(millimeters_to_meters(2500.0).unwrap(), 2.5);
    assert_eq!(meters_to_millimeters(0.0025).unwrap(), 2.5);

    // Angle conversions.
    let quarter_turn = degrees_to_radians(90.0).unwrap();
    assert!((quarter_turn - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
    assert!((radians_to_degrees(quarter_turn).unwrap() - 90.0).abs() < 1e-12);

    // Axis conversion is length-preserving and invertible.
    let vector = Vector3::try_new(1.0, 2.0, 3.0).unwrap();
    assert!((vector.length() - vector.z_up_to_y_up().length()).abs() < 1e-12);
    assert_eq!(vector.z_up_to_y_up().y_up_to_z_up(), vector);
}
