//! Backend adapter contract (LM-004; DESIGN.md 8.1).
//!
//! The [`BackendAdapter`] trait is the shared contract every modeling
//! backend implements. It covers the DESIGN.md 8.1 checklist:
//!
//! - **Lifecycle and discovery**: [`BackendAdapter::initialize`],
//!   [`BackendAdapter::shutdown`] (cleanup), [`BackendAdapter::state`] and
//!   [`BackendAdapter::descriptor`] (identity, version, capabilities).
//! - **Health**: [`BackendAdapter::health`].
//! - **Capabilities**: [`BackendAdapter::capabilities`] (defaults to the
//!   descriptor's list).
//! - **Execution**: [`BackendAdapter::execute`] with structured results.
//!   Errors use a dual channel: `Err(ContractError)` means the request was
//!   rejected *before* execution (invalid input, missing capability,
//!   lifecycle violation, cancellation, timeout) and no result was
//!   produced; `Ok(OperationResult { status: Failed, .. })` means the
//!   operation ran and failed. Rejected requests never change project
//!   state.
//! - **Inspection**: [`BackendAdapter::inspect`] for geometry and scene
//!   state.
//! - **Rendering**: [`BackendAdapter::render`] returning artifacts with
//!   provenance ([`RenderArtifact`]).
//! - **Export**: [`BackendAdapter::export`] returning
//!   [`ExportResult`] with conversion warnings.
//! - **Cancellation and timeouts**: [`ExecutionContext`] carries a
//!   [`CancellationToken`] and an optional deadline; adapters must call
//!   [`ExecutionContext::check`] and return the structured error when it
//!   fails.
//!
//! The contract is engine-agnostic: it carries no engine names. Backend
//! specific operations arrive as namespaced extension definitions registered
//! in the [`crate::registry::OperationRegistry`];
//! [`execute_operation`] enforces registry validation and backend
//! capabilities before dispatching to the adapter.
//!
//! Adapter implementations live outside core (mock adapter:
//! `libremodeler-backends`; real adapters come later), so core never imports
//! adapter code.

use crate::capability::{BackendDescriptor, OperationCapability};
use crate::error::ContractError;
use crate::evidence::validate_relative_path;
use crate::id::{ObjectId, RevisionId, validate_token};
use crate::operations::{Measurement, OperationRequest, OperationResult};
use crate::registry::OperationRegistry;
use crate::units::Transform;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Lifecycle state of an adapter instance.
///
/// Adapters start [`LifecycleState::Created`], move to
/// [`LifecycleState::Ready`] on [`BackendAdapter::initialize`] and to
/// [`LifecycleState::Closed`] on [`BackendAdapter::shutdown`] (cleanup).
/// Requests against an adapter that is not `Ready` are rejected with a
/// structured error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleState {
    /// Constructed but not initialized.
    Created,
    /// Initialized and ready to serve requests.
    Ready,
    /// Shut down; resources released, no further requests.
    Closed,
}

/// Result of a health probe (DESIGN.md 8.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthStatus {
    /// Whether the backend is healthy.
    pub healthy: bool,
    /// Optional diagnostic detail; set especially when unhealthy.
    pub detail: Option<String>,
}

impl HealthStatus {
    /// Creates a healthy status without detail.
    #[must_use]
    pub fn healthy() -> Self {
        Self {
            healthy: true,
            detail: None,
        }
    }

    /// Creates an unhealthy status with a diagnostic detail.
    #[must_use]
    pub fn unhealthy(detail: impl Into<String>) -> Self {
        Self {
            healthy: false,
            detail: Some(detail.into()),
        }
    }
}

/// Shared cancellation flag handed to adapters through an
/// [`ExecutionContext`].
///
/// Clones share the same state: the caller cancels its clone, the adapter
/// observes the flag. Adapters must check it (via
/// [`ExecutionContext::check`]) and return [`ContractError::Cancelled`]
/// instead of performing work.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    /// Creates a token that is not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Signals cancellation to everyone holding a clone.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Returns whether this token (or any clone) was cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Per-request execution context: expected input revision, cancellation and
/// deadline (DESIGN.md 3.5, 8.1).
#[derive(Debug, Clone)]
pub struct ExecutionContext {
    /// Revision the caller expects as input. Adapters that track their own
    /// current revision must reject a mismatch with a structured
    /// `InvalidField("expected_revision")` error so stale requests cannot
    /// mutate accepted state.
    pub expected_revision: Option<RevisionId>,
    /// Cancellation flag owned by the caller.
    pub cancellation: CancellationToken,
    /// Optional hard deadline; exceeding it is a resource-exhaustion error.
    pub deadline: Option<Instant>,
}

impl ExecutionContext {
    /// Creates a context without cancellation or deadline.
    #[must_use]
    pub fn new(expected_revision: Option<RevisionId>) -> Self {
        Self {
            expected_revision,
            cancellation: CancellationToken::default(),
            deadline: None,
        }
    }

    /// Sets the deadline (consuming builder).
    #[must_use]
    pub fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Checks cancellation and deadline. Adapters call this before doing
    /// work.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::Cancelled`] when the token was cancelled, or
    /// [`ContractError::ResourceExhausted`] when the deadline has passed.
    pub fn check(&self) -> Result<(), ContractError> {
        if self.cancellation.is_cancelled() {
            return Err(ContractError::cancelled(
                "operation cancelled before execution",
            ));
        }
        if let Some(deadline) = self.deadline
            && Instant::now() >= deadline
        {
            return Err(ContractError::resource_exhausted("execution time budget"));
        }
        Ok(())
    }
}

/// Direction of a rendered view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderView {
    /// View from the front.
    Front,
    /// View from the back.
    Back,
    /// View from the left.
    Left,
    /// View from the right.
    Right,
    /// View from above.
    Top,
    /// View from below.
    Bottom,
    /// Perspective view.
    Perspective,
}

/// Request to render one view (in-memory contract input; not persisted).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderRequest {
    /// View direction.
    pub view: RenderView,
    /// Image width in pixels; must be at least 1.
    pub width_px: u32,
    /// Image height in pixels; must be at least 1.
    pub height_px: u32,
}

impl RenderRequest {
    /// Creates a render request, validating dimensions.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for zero dimensions.
    pub fn try_new(view: RenderView, width_px: u32, height_px: u32) -> Result<Self, ContractError> {
        let request = Self {
            view,
            width_px,
            height_px,
        };
        request.validate()?;
        Ok(request)
    }

    /// Re-validates the request.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for zero dimensions.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.width_px == 0 {
            return Err(ContractError::invalid_field(
                "width_px",
                "must be at least 1",
            ));
        }
        if self.height_px == 0 {
            return Err(ContractError::invalid_field(
                "height_px",
                "must be at least 1",
            ));
        }
        Ok(())
    }
}

/// A rendered artifact with provenance (DESIGN.md 8.1: "rendering views and
/// returning artifacts with provenance").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderArtifact {
    /// Contract version; must equal `CONTRACT_VERSION`.
    pub contract_version: u32,
    /// Project-relative path the artifact belongs at.
    pub path: String,
    /// View that was rendered.
    pub view: RenderView,
    /// Image width in pixels.
    pub width_px: u32,
    /// Image height in pixels.
    pub height_px: u32,
    /// Scene revision the render reflects.
    pub revision_id: RevisionId,
    /// Renderer provenance, e.g. `"<backend_id> <backend_version>"`.
    pub renderer: String,
    /// `true` when the artifact is synthetic (e.g. produced by a mock
    /// backend); such artifacts are not evidence of real geometry.
    pub synthetic: bool,
}

impl RenderArtifact {
    /// Creates a render artifact, validating all fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions, or
    /// [`ContractError::InvalidField`] for invalid paths, zero dimensions or
    /// an empty renderer string.
    #[allow(clippy::too_many_arguments)]
    pub fn try_new(
        path: impl Into<String>,
        view: RenderView,
        width_px: u32,
        height_px: u32,
        revision_id: RevisionId,
        renderer: impl Into<String>,
        synthetic: bool,
    ) -> Result<Self, ContractError> {
        let artifact = Self {
            contract_version: crate::contracts::CONTRACT_VERSION,
            path: path.into(),
            view,
            width_px,
            height_px,
            revision_id,
            renderer: renderer.into(),
            synthetic,
        };
        artifact.validate()?;
        Ok(artifact)
    }

    /// Re-validates the artifact.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions, or
    /// [`ContractError::InvalidField`] for invalid paths, zero dimensions or
    /// an empty renderer string.
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::contracts::check_contract_version("render artifact", self.contract_version)?;
        validate_relative_path(&self.path)?;
        if self.width_px == 0 {
            return Err(ContractError::invalid_field(
                "width_px",
                "must be at least 1",
            ));
        }
        if self.height_px == 0 {
            return Err(ContractError::invalid_field(
                "height_px",
                "must be at least 1",
            ));
        }
        if self.renderer.is_empty() {
            return Err(ContractError::invalid_field(
                "renderer",
                "must not be empty",
            ));
        }
        Ok(())
    }
}

/// Request to export the project or scene (in-memory contract input; not
/// persisted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    /// Export format token (e.g. `glb`, `obj`, `stl`); the selected backend
    /// decides which formats it supports.
    pub format: String,
}

impl ExportRequest {
    /// Creates an export request, validating the format token.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidId`] for an invalid format token.
    pub fn try_new(format: impl Into<String>) -> Result<Self, ContractError> {
        let request = Self {
            format: format.into(),
        };
        validate_token("export format", &request.format)?;
        Ok(request)
    }
}

/// Result of an export, with conversion warnings (DESIGN.md 8.1:
/// "exporting supported formats with conversion warnings"; 7.4: record
/// unsupported features and conversions).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportResult {
    /// Contract version; must equal `CONTRACT_VERSION`.
    pub contract_version: u32,
    /// Project-relative path the export belongs at.
    pub path: String,
    /// Format that was exported.
    pub format: String,
    /// Warnings about lossy or unsupported conversions; each entry must be
    /// non-empty.
    pub conversion_warnings: Vec<String>,
    /// `true` when the export is synthetic (e.g. produced by a mock
    /// backend); such artifacts carry no real geometry.
    pub synthetic: bool,
}

impl ExportResult {
    /// Creates an export result, validating all fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions, or
    /// [`ContractError::InvalidField`] for invalid paths, an empty format or
    /// empty warning entries.
    pub fn try_new(
        path: impl Into<String>,
        format: impl Into<String>,
        conversion_warnings: Vec<String>,
        synthetic: bool,
    ) -> Result<Self, ContractError> {
        let result = Self {
            contract_version: crate::contracts::CONTRACT_VERSION,
            path: path.into(),
            format: format.into(),
            conversion_warnings,
            synthetic,
        };
        result.validate()?;
        Ok(result)
    }

    /// Re-validates the result.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions, or
    /// [`ContractError::InvalidField`] for invalid paths, an empty format or
    /// empty warning entries.
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::contracts::check_contract_version("export result", self.contract_version)?;
        validate_relative_path(&self.path)?;
        if self.format.is_empty() {
            return Err(ContractError::invalid_field("format", "must not be empty"));
        }
        for warning in &self.conversion_warnings {
            if warning.is_empty() {
                return Err(ContractError::invalid_field(
                    "conversion_warnings",
                    "must not contain empty entries",
                ));
            }
        }
        Ok(())
    }
}

/// One object reported by [`BackendAdapter::inspect`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectedObject {
    /// Stable object identifier (DESIGN.md 7.2: use stable IDs, not display
    /// names).
    pub object_id: ObjectId,
    /// Object name; must be non-empty.
    pub name: String,
    /// Placement in the scene.
    pub transform: Transform,
}

impl InspectedObject {
    /// Creates an inspected object, validating its fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty name or an
    /// invalid transform.
    pub fn try_new(
        object_id: ObjectId,
        name: impl Into<String>,
        transform: Transform,
    ) -> Result<Self, ContractError> {
        let object = Self {
            object_id,
            name: name.into(),
            transform,
        };
        object.validate()?;
        Ok(object)
    }

    /// Re-validates the object.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty name or an
    /// invalid transform.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.name.is_empty() {
            return Err(ContractError::invalid_field("name", "must not be empty"));
        }
        self.transform.validate()
    }
}

/// Result of [`BackendAdapter::inspect`]: scene state with measurements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectionReport {
    /// Contract version; must equal `CONTRACT_VERSION`.
    pub contract_version: u32,
    /// Scene revision the report reflects.
    pub revision_id: RevisionId,
    /// Objects in the scene.
    pub objects: Vec<InspectedObject>,
    /// Measurements taken during inspection; mock backends label these
    /// synthetic via [`Measurement::synthetic`].
    pub measurements: Vec<Measurement>,
    /// `true` when the report is synthetic (e.g. produced by a mock
    /// backend).
    pub synthetic: bool,
}

impl InspectionReport {
    /// Creates an inspection report, validating all fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions or a
    /// structured error for invalid nested objects and measurements.
    pub fn try_new(
        revision_id: RevisionId,
        objects: Vec<InspectedObject>,
        measurements: Vec<Measurement>,
        synthetic: bool,
    ) -> Result<Self, ContractError> {
        let report = Self {
            contract_version: crate::contracts::CONTRACT_VERSION,
            revision_id,
            objects,
            measurements,
            synthetic,
        };
        report.validate()?;
        Ok(report)
    }

    /// Re-validates the report, including nested objects and measurements.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions or a
    /// structured error for invalid nested fields.
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::contracts::check_contract_version("inspection report", self.contract_version)?;
        for object in &self.objects {
            object.validate()?;
        }
        for measurement in &self.measurements {
            measurement.validate()?;
        }
        Ok(())
    }
}

/// The shared backend adapter contract (DESIGN.md 8.1).
///
/// Implementations live outside core. Adapters must:
///
/// - validate lifecycle transitions and reject requests when not
///   [`LifecycleState::Ready`];
/// - call [`ExecutionContext::check`] before doing work and honour
///   cancellation and deadlines;
/// - reject stale [`ExecutionContext::expected_revision`] requests when they
///   track their own current revision, leaving state unchanged;
/// - produce structured [`ContractError`] rejections for anything they
///   cannot run; only operations that actually ran may fail inside an
///   [`OperationResult`].
pub trait BackendAdapter {
    /// Identity, version and capability descriptor (DESIGN.md 8.1).
    fn descriptor(&self) -> &BackendDescriptor;

    /// Capability report; defaults to the descriptor's capability list.
    fn capabilities(&self) -> &[OperationCapability] {
        &self.descriptor().capabilities
    }

    /// Current lifecycle state.
    fn state(&self) -> LifecycleState;

    /// Transitions [`LifecycleState::Created`] to
    /// [`LifecycleState::Ready`], preparing any workspace resources.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when the adapter is not in
    /// the `Created` state, or a backend failure when preparation fails.
    fn initialize(&mut self) -> Result<(), ContractError>;

    /// Transitions [`LifecycleState::Ready`] to [`LifecycleState::Closed`],
    /// releasing resources (cleanup, DESIGN.md 8.1).
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when the adapter is not in
    /// the `Ready` state, or a backend failure when cleanup fails.
    fn shutdown(&mut self) -> Result<(), ContractError>;

    /// Health and version probe; never fails, reports its state instead.
    fn health(&self) -> HealthStatus;

    /// Executes one operation request.
    ///
    /// The request should already be validated against the
    /// [`crate::registry::OperationRegistry`] (see
    /// [`execute_operation`]); adapters still reject invalid or unsupported
    /// requests with structured errors.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the request is rejected before execution
    /// (invalid input, missing capability, wrong lifecycle state,
    /// cancellation, timeout, stale revision). Failures *of* the operation
    /// are reported as `Ok` results with
    /// [`OperationResult::status`] `Failed` and a structured
    /// [`OperationResult::error`].
    fn execute(
        &mut self,
        request: &OperationRequest,
        context: &ExecutionContext,
    ) -> Result<OperationResult, ContractError>;

    /// Inspects geometry and scene state (DESIGN.md 8.1).
    ///
    /// # Errors
    ///
    /// Returns `Err` when the request is rejected (wrong lifecycle state,
    /// cancellation, timeout) or the backend fails.
    fn inspect(&mut self, context: &ExecutionContext) -> Result<InspectionReport, ContractError>;

    /// Renders one view, returning an artifact with provenance
    /// (DESIGN.md 8.1).
    ///
    /// # Errors
    ///
    /// Returns `Err` when the request is rejected (invalid dimensions, wrong
    /// lifecycle state, cancellation, timeout) or the backend fails.
    fn render(
        &mut self,
        request: &RenderRequest,
        context: &ExecutionContext,
    ) -> Result<RenderArtifact, ContractError>;

    /// Exports the project or scene in a supported format, returning
    /// conversion warnings (DESIGN.md 8.1).
    ///
    /// # Errors
    ///
    /// Returns `Err` when the format is unsupported, the request is rejected
    /// (wrong lifecycle state, cancellation, timeout) or the backend fails.
    fn export(
        &mut self,
        request: &ExportRequest,
        context: &ExecutionContext,
    ) -> Result<ExportResult, ContractError>;
}

/// Dispatches a validated operation request to a backend.
///
/// Enforces, in order:
///
/// 1. registry validation (contract version, known operation, schema
///    version, argument schema — unknown fields and invalid values are
///    rejected here, before the adapter runs);
/// 2. the backend capability check: the selected backend's descriptor must
///    advertise the operation, otherwise
///    [`ContractError::MissingCapability`] is returned;
/// 3. [`BackendAdapter::execute`], which applies lifecycle, cancellation,
///    timeout, stale-revision and execution semantics.
///
/// # Errors
///
/// Propagates validation, capability and adapter errors as structured
/// [`ContractError`] values.
pub fn execute_operation(
    registry: &OperationRegistry,
    adapter: &mut dyn BackendAdapter,
    request: &OperationRequest,
    context: &ExecutionContext,
) -> Result<OperationResult, ContractError> {
    let definition = registry.validate_request(request)?;
    if !adapter.descriptor().supports(&definition.name) {
        return Err(ContractError::missing_capability(
            definition.name.to_string(),
        ));
    }
    adapter.execute(request, context)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::CONTRACT_VERSION;
    use crate::error::ErrorCategory;
    use crate::id::ProjectId;
    use crate::operations::{OperationName, OperationStatus};
    use crate::registry::{OperationDefinition, OperationRegistry};
    use serde_json::json;
    use std::time::Duration;

    /// Minimal adapter used to test the dispatch layer without a full
    /// backend implementation.
    struct StubAdapter {
        descriptor: BackendDescriptor,
        executed: Vec<OperationName>,
    }

    impl StubAdapter {
        fn new(supported: &[&str]) -> Self {
            let capabilities = supported
                .iter()
                .map(|name| {
                    OperationCapability::try_new(
                        OperationName::new(*name).unwrap(),
                        format!("Stub capability for {name}"),
                        true,
                    )
                    .unwrap()
                })
                .collect();
            Self {
                descriptor: BackendDescriptor::try_new(
                    "stub",
                    "Stub backend",
                    "0.1.0",
                    capabilities,
                )
                .unwrap(),
                executed: Vec::new(),
            }
        }
    }

    impl BackendAdapter for StubAdapter {
        fn descriptor(&self) -> &BackendDescriptor {
            &self.descriptor
        }

        fn state(&self) -> LifecycleState {
            LifecycleState::Ready
        }

        fn initialize(&mut self) -> Result<(), ContractError> {
            Ok(())
        }

        fn shutdown(&mut self) -> Result<(), ContractError> {
            Ok(())
        }

        fn health(&self) -> HealthStatus {
            HealthStatus::healthy()
        }

        fn execute(
            &mut self,
            request: &OperationRequest,
            _context: &ExecutionContext,
        ) -> Result<OperationResult, ContractError> {
            self.executed.push(request.operation.clone());
            Ok(OperationResult {
                operation: request.operation.clone(),
                status: OperationStatus::Succeeded,
                output: None,
                revision: None,
                error: None,
                evidence: Vec::new(),
                measurements: Vec::new(),
            })
        }

        fn inspect(
            &mut self,
            _context: &ExecutionContext,
        ) -> Result<InspectionReport, ContractError> {
            InspectionReport::try_new(
                RevisionId::new("rev-000000").unwrap(),
                Vec::new(),
                Vec::new(),
                false,
            )
        }

        fn render(
            &mut self,
            request: &RenderRequest,
            _context: &ExecutionContext,
        ) -> Result<RenderArtifact, ContractError> {
            RenderArtifact::try_new(
                "evidence/stub.png",
                request.view,
                request.width_px,
                request.height_px,
                RevisionId::new("rev-000000").unwrap(),
                "stub 0.1.0",
                false,
            )
        }

        fn export(
            &mut self,
            request: &ExportRequest,
            _context: &ExecutionContext,
        ) -> Result<ExportResult, ContractError> {
            ExportResult::try_new(
                format!("exports/stub.{}", request.format),
                request.format.clone(),
                Vec::new(),
                false,
            )
        }
    }

    fn cylinder_request(radius: serde_json::Value) -> OperationRequest {
        OperationRequest {
            contract_version: CONTRACT_VERSION,
            operation: OperationName::new("mesh.create_cylinder").unwrap(),
            version: None,
            arguments: json!({
                "radius_m": radius,
                "height_m": 0.01,
                "segments": 8,
                "object_id": "hub",
            }),
        }
    }

    #[test]
    fn cancellation_token_is_shared_between_clones() {
        let token = CancellationToken::new();
        assert!(!token.is_cancelled());
        let clone = token.clone();
        token.cancel();
        assert!(clone.is_cancelled());
    }

    #[test]
    fn context_check_reports_cancellation_and_deadline() {
        let context = ExecutionContext::new(None);
        context.check().unwrap();

        let context = ExecutionContext::new(None);
        context.cancellation.cancel();
        let err = context.check().unwrap_err();
        assert_eq!(err.category(), ErrorCategory::Cancelled);

        let past = Instant::now()
            .checked_sub(Duration::from_secs(60))
            .unwrap_or_else(Instant::now);
        let context = ExecutionContext::new(None).with_deadline(past);
        let err = context.check().unwrap_err();
        assert_eq!(err.category(), ErrorCategory::ResourceExhausted);
    }

    #[test]
    fn dispatch_rejects_unknown_operations_before_the_adapter() {
        let registry = OperationRegistry::standard();
        let mut adapter = StubAdapter::new(&["mesh.create_cylinder"]);
        let request =
            OperationRequest::try_new(OperationName::new("no.such_op").unwrap(), json!({}))
                .unwrap();
        let err = execute_operation(
            &registry,
            &mut adapter,
            &request,
            &ExecutionContext::new(None),
        )
        .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "operation"),
            "unexpected error: {err:?}"
        );
        assert!(adapter.executed.is_empty());
    }

    #[test]
    fn dispatch_rejects_invalid_arguments_before_the_adapter() {
        let registry = OperationRegistry::standard();
        let mut adapter = StubAdapter::new(&["mesh.create_cylinder"]);
        let err = execute_operation(
            &registry,
            &mut adapter,
            &cylinder_request(json!(-1.0)),
            &ExecutionContext::new(None),
        )
        .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments.radius_m"),
            "unexpected error: {err:?}"
        );
        assert!(adapter.executed.is_empty());
    }

    #[test]
    fn dispatch_enforces_backend_capabilities() {
        let registry = OperationRegistry::standard();
        // The registry knows mesh.create_cylinder, but this backend does not
        // advertise it.
        let mut adapter = StubAdapter::new(&["scene.describe"]);
        let err = execute_operation(
            &registry,
            &mut adapter,
            &cylinder_request(json!(0.03)),
            &ExecutionContext::new(None),
        )
        .unwrap_err();
        assert_eq!(err.category(), ErrorCategory::MissingCapability);
        match err {
            ContractError::MissingCapability { capability } => {
                assert_eq!(capability, "mesh.create_cylinder");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        assert!(adapter.executed.is_empty());
    }

    #[test]
    fn dispatch_passes_validated_requests_to_the_adapter() {
        let registry = OperationRegistry::standard();
        let mut adapter = StubAdapter::new(&["mesh.create_cylinder"]);
        let result = execute_operation(
            &registry,
            &mut adapter,
            &cylinder_request(json!(0.03)),
            &ExecutionContext::new(None),
        )
        .unwrap();
        assert_eq!(result.status, OperationStatus::Succeeded);
        assert_eq!(adapter.executed.len(), 1);
        assert_eq!(adapter.executed[0].as_str(), "mesh.create_cylinder");
    }

    #[test]
    fn contract_result_types_validate_their_fields() {
        let revision = RevisionId::new("rev-000001").unwrap();

        // Render artifacts: relative paths, positive dimensions, renderer.
        assert!(
            RenderArtifact::try_new(
                "/absolute/path.png",
                RenderView::Top,
                10,
                10,
                revision.clone(),
                "mock 0.1.0",
                true
            )
            .is_err()
        );
        assert!(
            RenderArtifact::try_new(
                "evidence/x.png",
                RenderView::Top,
                0,
                10,
                revision.clone(),
                "mock 0.1.0",
                true
            )
            .is_err()
        );
        assert!(
            RenderArtifact::try_new(
                "evidence/x.png",
                RenderView::Top,
                10,
                10,
                revision.clone(),
                "",
                true
            )
            .is_err()
        );
        let artifact = RenderArtifact::try_new(
            "evidence/x.png",
            RenderView::Perspective,
            10,
            10,
            revision.clone(),
            "mock 0.1.0",
            true,
        )
        .unwrap();
        artifact.validate().unwrap();
        assert!(artifact.synthetic);

        // Export results: relative paths, non-empty format and warnings.
        assert!(ExportResult::try_new("../escape.stl", "stl", vec!["w".into()], false).is_err());
        assert!(ExportResult::try_new("exports/x.stl", "", vec![], false).is_err());
        assert!(ExportResult::try_new("exports/x.stl", "stl", vec![String::new()], false).is_err());
        let export =
            ExportResult::try_new("exports/x.stl", "stl", vec!["lossy".into()], true).unwrap();
        export.validate().unwrap();

        // Inspection reports: nested validation.
        let report = InspectionReport::try_new(
            revision,
            vec![
                InspectedObject::try_new(ObjectId::new("hub").unwrap(), "hub", Transform::IDENTITY)
                    .unwrap(),
            ],
            vec![Measurement::try_new("object_count", 1.0, "count").unwrap()],
            true,
        )
        .unwrap();
        report.validate().unwrap();

        // Nested validation catches invalid nested objects that bypassed the
        // constructor (fields are public, so deserialization or mutation can
        // introduce them; validate() must reject them).
        let mut report = InspectionReport::try_new(
            RevisionId::new("rev-000002").unwrap(),
            vec![
                InspectedObject::try_new(ObjectId::new("hub").unwrap(), "hub", Transform::IDENTITY)
                    .unwrap(),
            ],
            Vec::new(),
            false,
        )
        .unwrap();
        report.objects[0].name = String::new();
        let err = report.validate().unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "name"),
            "unexpected error: {err:?}"
        );

        // Export requests validate their format token.
        assert!(ExportRequest::try_new("has space").is_err());
        ExportRequest::try_new("stl").unwrap();

        // Render requests validate dimensions.
        assert!(RenderRequest::try_new(RenderView::Top, 0, 10).is_err());
        RenderRequest::try_new(RenderView::Top, 10, 10).unwrap();

        // Health helpers.
        assert!(HealthStatus::healthy().healthy);
        assert!(!HealthStatus::unhealthy("down").healthy);
    }

    #[test]
    fn project_ids_and_definitions_are_consistent() {
        // Guard: the stub descriptor uses a plain backend id token.
        let project = ProjectId::new("contract-project").unwrap();
        assert_eq!(project.as_str(), "contract-project");

        let definition = OperationDefinition::try_new(
            OperationName::new("demo.op").unwrap(),
            1,
            "Demo",
            crate::registry::InputSchema::try_new(Vec::new()).unwrap(),
            vec![crate::registry::OperationEffect::Read],
            true,
        )
        .unwrap();
        definition.validate().unwrap();
    }
}
