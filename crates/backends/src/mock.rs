//! Deterministic mock backend adapter (LM-004; DESIGN.md 8.1, 8.3).
//!
//! [`MockAdapter`] implements the [`BackendAdapter`] contract entirely
//! in memory with no filesystem access and no engine behind it. It exists
//! to exercise the adapter contract, the operation registry and the
//! orchestration layers under test:
//!
//! - controlled success (standard operations + registered extensions);
//! - controlled failure via [`MockAdapter::fail_next_operation`];
//! - controlled cancellation and timeouts through [`ExecutionContext`];
//! - unsupported capabilities via [`MockAdapter::without_operation`];
//! - deterministic revision ids (`rev-000000`, `rev-000001`, ...).
//!
//! # Scope boundary
//!
//! Every render, measurement and export the mock produces is labeled
//! **synthetic** (`synthetic: true` / [`Measurement::synthetic`] =
//! `Some(true)`). The mock proves the adapter *abstraction*; it does not
//! establish compatibility with any real modeling engine (DESIGN.md 8.3).
//!
//! # Rejection semantics
//!
//! Rejections happen before any state change: lifecycle violations,
//! registry validation, capability checks, cancellation/deadline and
//! stale-revision mismatches all return [`ContractError`] without touching
//! the scene, and the scheduled-failure script fails an operation without
//! applying it. Accepted [`OperationEffect::MutatesScene`] operations bump
//! the revision; everything else leaves it untouched.

use libremodeler_core::backend::{
    BackendAdapter, ExecutionContext, ExportRequest, ExportResult, HealthStatus, InspectedObject,
    InspectionReport, LifecycleState, RenderArtifact, RenderRequest, RenderView,
};
use libremodeler_core::capability::{BackendDescriptor, OperationCapability};
use libremodeler_core::error::ContractError;
use libremodeler_core::id::ObjectId;
use libremodeler_core::operations::{
    Measurement, OperationName, OperationRequest, OperationResult, OperationStatus,
};
use libremodeler_core::registry::{OperationDefinition, OperationRegistry};
use libremodeler_core::units::Transform;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Renderer provenance string reported by mock artifacts.
const RENDERER: &str = "mock 0.1.0";

/// One object tracked by the mock scene.
#[derive(Debug, Clone, PartialEq)]
struct SceneEntry {
    name: String,
    transform: Transform,
}

/// The in-memory scene state.
#[derive(Debug, Clone, Default)]
struct MockScene {
    revision: u32,
    objects: BTreeMap<ObjectId, SceneEntry>,
}

impl MockScene {
    /// Deterministic revision id for the current revision number.
    fn revision_id(&self) -> libremodeler_core::id::RevisionId {
        libremodeler_core::id::RevisionId::new(format!("rev-{:06}", self.revision))
            .expect("revision ids are generated from a fixed format")
    }

    fn measurement(&self, name: &str, value: f64, unit: &str) -> Measurement {
        Measurement {
            name: name.to_owned(),
            value,
            unit: unit.to_owned(),
            synthetic: Some(true),
        }
    }
}

/// A deterministic, in-memory [`BackendAdapter`] for contract testing.
///
/// See the [module documentation](self) for the scope boundary: all outputs
/// are synthetic and prove the abstraction only, not engine compatibility.
#[derive(Debug, Clone)]
pub struct MockAdapter {
    descriptor: BackendDescriptor,
    registry: OperationRegistry,
    state: LifecycleState,
    scene: MockScene,
    scheduled_failure: Option<String>,
}

impl MockAdapter {
    /// Creates a mock adapter advertising the standard LM-004 operations
    /// (`scene.describe`, `mesh.create_cylinder`, `view.render`,
    /// `project.export`) in the `Created` lifecycle state.
    #[must_use]
    pub fn new() -> Self {
        let registry = OperationRegistry::standard();
        let capabilities = registry
            .definitions()
            .map(|definition| {
                OperationCapability::try_new(
                    definition.name.clone(),
                    definition.description.clone(),
                    definition.idempotent,
                )
                .expect("standard definitions are valid")
            })
            .collect::<Vec<_>>();
        Self {
            descriptor: BackendDescriptor::try_new("mock", "Mock backend", "0.1.0", capabilities)
                .expect("mock descriptor is valid"),
            registry,
            state: LifecycleState::Created,
            scene: MockScene::default(),
            scheduled_failure: None,
        }
    }

    /// Removes one advertised capability (consuming builder).
    ///
    /// The operation stays registered in the mock's registry, so dispatch
    /// reaches the capability check and rejects with
    /// [`ContractError::MissingCapability`] — the "unsupported capability"
    /// control of the mock.
    #[must_use]
    pub fn without_operation(mut self, operation: &str) -> Self {
        let name = OperationName::new(operation).expect("valid operation name");
        self.descriptor
            .capabilities
            .retain(|capability| capability.operation != name);
        self
    }

    /// Registers a namespaced extension definition (consuming builder).
    ///
    /// The definition is plain data owned outside core; the mock advertises
    /// the operation and executes it when it knows a handler (see
    /// [`widget_probe`](crate::extensions::widget_probe_definition) for the
    /// one handler shipped with this crate). Extensions without a handler
    /// fail as structured [`OperationStatus::Failed`] results.
    pub fn with_extension(mut self, definition: OperationDefinition) -> Self {
        self.registry
            .register(definition.clone())
            .expect("extension definitions are valid");
        let capability = OperationCapability::try_new(
            definition.name.clone(),
            definition.description.clone(),
            definition.idempotent,
        )
        .expect("extension capability is valid");
        self.descriptor.capabilities.push(capability);
        self
    }

    /// Schedules a failure for the next executed operation.
    ///
    /// The scheduled operation is reported as an `Ok` result with
    /// [`OperationStatus::Failed`] and a [`ContractError::BackendFailure`]
    /// carrying `detail`; the operation is **not** applied (no scene change,
    /// no revision bump) and the script entry is consumed.
    pub fn fail_next_operation(&mut self, detail: impl Into<String>) {
        self.scheduled_failure = Some(detail.into());
    }

    /// Returns the registry backing this adapter (standard + extensions).
    #[must_use]
    pub fn registry(&self) -> &OperationRegistry {
        &self.registry
    }

    /// Current scene revision id (deterministic, e.g. `rev-000000`).
    #[must_use]
    pub fn revision_id(&self) -> libremodeler_core::id::RevisionId {
        self.scene.revision_id()
    }

    fn require_ready(&self) -> Result<(), ContractError> {
        match self.state {
            LifecycleState::Ready => Ok(()),
            other => Err(ContractError::invalid_field(
                "state",
                format!("adapter is {other:?}, expected Ready"),
            )),
        }
    }

    fn check_revision(&self, context: &ExecutionContext) -> Result<(), ContractError> {
        if let Some(expected) = &context.expected_revision
            && expected != &self.scene.revision_id()
        {
            return Err(ContractError::invalid_field(
                "expected_revision",
                format!(
                    "stale revision: expected {}, current is {}",
                    expected,
                    self.scene.revision_id()
                ),
            ));
        }
        Ok(())
    }

    fn succeed(
        &self,
        request: &OperationRequest,
        output: Value,
        revision: libremodeler_core::id::RevisionId,
        measurements: Vec<Measurement>,
    ) -> OperationResult {
        OperationResult {
            operation: request.operation.clone(),
            status: OperationStatus::Succeeded,
            output: Some(output),
            revision: Some(revision),
            error: None,
            evidence: Vec::new(),
            measurements,
        }
    }

    fn render_artifact(
        &self,
        view: RenderView,
        width_px: u32,
        height_px: u32,
    ) -> Result<RenderArtifact, ContractError> {
        let view_token = render_view_token(view);
        RenderArtifact::try_new(
            format!(
                "evidence/mock-render-{:06}-{view_token}.png",
                self.scene.revision
            ),
            view,
            width_px,
            height_px,
            self.scene.revision_id(),
            RENDERER,
            true,
        )
    }

    fn export_result(&self, format: &str) -> Result<ExportResult, ContractError> {
        let conversion_warnings = match format {
            "stl" => vec!["STL is tessellated; smooth shading is not preserved.".to_owned()],
            "obj" => Vec::new(),
            other => {
                return Err(ContractError::missing_capability(format!(
                    "project.export:{other}"
                )));
            }
        };
        ExportResult::try_new(
            format!("exports/scene.{format}"),
            format,
            conversion_warnings,
            true,
        )
    }

    /// Runs one validated, capability-checked operation.
    fn run_operation(
        &mut self,
        request: &OperationRequest,
    ) -> Result<OperationResult, ContractError> {
        let definition = self.registry.resolve(&request.operation, request.version)?;

        if let Some(detail) = self.scheduled_failure.take() {
            return Ok(OperationResult {
                operation: request.operation.clone(),
                status: OperationStatus::Failed,
                output: None,
                revision: None,
                error: Some(ContractError::backend_failure("mock", detail)),
                evidence: Vec::new(),
                measurements: Vec::new(),
            });
        }

        match definition.name.as_str() {
            "scene.describe" => {
                let output = json!({
                    "object_count": self.scene.objects.len(),
                    "objects": self
                        .scene
                        .objects
                        .iter()
                        .map(|(id, entry)| json!({
                            "object_id": id.as_str(),
                            "name": entry.name,
                        }))
                        .collect::<Vec<_>>(),
                    "revision": self.scene.revision_id().as_str(),
                    "synthetic": true,
                });
                Ok(self.succeed(
                    request,
                    output,
                    self.scene.revision_id(),
                    vec![self.scene.measurement(
                        "object_count",
                        f64::from(self.scene.objects.len() as u32),
                        "count",
                    )],
                ))
            }
            "mesh.create_cylinder" => {
                let radius_m = request.arguments["radius_m"]
                    .as_f64()
                    .expect("registry validation guarantees radius_m is a number");
                let height_m = request.arguments["height_m"]
                    .as_f64()
                    .expect("registry validation guarantees height_m is a number");
                let segments = request.arguments["segments"]
                    .as_i64()
                    .expect("registry validation guarantees segments is an integer");
                let object_id = ObjectId::new(
                    request.arguments["object_id"]
                        .as_str()
                        .expect("registry validation guarantees object_id is a string"),
                )
                .map_err(|err| {
                    ContractError::invalid_field("arguments.object_id", err.to_string())
                })?;

                if self.scene.objects.contains_key(&object_id) {
                    return Err(ContractError::invalid_field(
                        "arguments.object_id",
                        format!("object '{}' already exists", object_id),
                    ));
                }

                self.scene.objects.insert(
                    object_id.clone(),
                    SceneEntry {
                        name: object_id.as_str().to_owned(),
                        transform: Transform::IDENTITY,
                    },
                );
                self.scene.revision += 1;

                let volume = std::f64::consts::PI * radius_m * radius_m * height_m;
                let output = json!({
                    "object_id": object_id.as_str(),
                    "radius_m": radius_m,
                    "height_m": height_m,
                    "segments": segments,
                    "synthetic": true,
                });
                Ok(self.succeed(
                    request,
                    output,
                    self.scene.revision_id(),
                    vec![self.scene.measurement("volume", volume, "m^3")],
                ))
            }
            "view.render" => {
                let view = parse_render_view(&request.arguments["view"]).ok_or_else(|| {
                    ContractError::internal_fault("registry guarantees a known view")
                })?;
                let width_px = parse_dimension(&request.arguments["width_px"], "width_px")?;
                let height_px = parse_dimension(&request.arguments["height_px"], "height_px")?;
                let artifact = self.render_artifact(view, width_px, height_px)?;
                let output = json!({
                    "path": artifact.path,
                    "view": render_view_token(view),
                    "width_px": width_px,
                    "height_px": height_px,
                    "revision": artifact.revision_id.as_str(),
                    "synthetic": true,
                });
                Ok(self.succeed(request, output, self.scene.revision_id(), Vec::new()))
            }
            "project.export" => {
                let format = request.arguments["format"]
                    .as_str()
                    .expect("registry validation guarantees format is a string");
                let export = self.export_result(format)?;
                let output = json!({
                    "path": export.path,
                    "format": export.format,
                    "conversion_warnings": export.conversion_warnings,
                    "synthetic": true,
                });
                Ok(self.succeed(request, output, self.scene.revision_id(), Vec::new()))
            }
            "mock.widget_probe" => {
                let widget = request.arguments["widget"]
                    .as_str()
                    .expect("registry validation guarantees widget is a string");
                let output = json!({
                    "widget": widget,
                    "probe": "ok",
                    "synthetic": true,
                });
                Ok(self.succeed(
                    request,
                    output,
                    self.scene.revision_id(),
                    vec![self.scene.measurement("probe_value", 1.0, "count")],
                ))
            }
            other => Ok(OperationResult {
                operation: request.operation.clone(),
                status: OperationStatus::Failed,
                output: None,
                revision: None,
                error: Some(ContractError::internal_fault(format!(
                    "mock adapter has no execution handler for operation '{other}'"
                ))),
                evidence: Vec::new(),
                measurements: Vec::new(),
            }),
        }
    }
}

impl Default for MockAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl BackendAdapter for MockAdapter {
    fn descriptor(&self) -> &BackendDescriptor {
        &self.descriptor
    }

    fn state(&self) -> LifecycleState {
        self.state
    }

    fn initialize(&mut self) -> Result<(), ContractError> {
        match self.state {
            LifecycleState::Created => {
                self.state = LifecycleState::Ready;
                Ok(())
            }
            other => Err(ContractError::invalid_field(
                "state",
                format!("cannot initialize from {other:?}"),
            )),
        }
    }

    fn shutdown(&mut self) -> Result<(), ContractError> {
        match self.state {
            LifecycleState::Ready => {
                self.state = LifecycleState::Closed;
                self.scene = MockScene::default();
                Ok(())
            }
            other => Err(ContractError::invalid_field(
                "state",
                format!("cannot shut down from {other:?}"),
            )),
        }
    }

    fn health(&self) -> HealthStatus {
        match self.state {
            LifecycleState::Ready => HealthStatus::healthy(),
            other => HealthStatus::unhealthy(format!("adapter is {other:?}")),
        }
    }

    fn execute(
        &mut self,
        request: &OperationRequest,
        context: &ExecutionContext,
    ) -> Result<OperationResult, ContractError> {
        self.require_ready()?;
        self.registry.validate_request(request)?;
        if !self.descriptor.supports(&request.operation) {
            return Err(ContractError::missing_capability(
                request.operation.to_string(),
            ));
        }
        context.check()?;
        self.check_revision(context)?;
        self.run_operation(request)
    }

    fn inspect(&mut self, context: &ExecutionContext) -> Result<InspectionReport, ContractError> {
        self.require_ready()?;
        context.check()?;
        let objects = self
            .scene
            .objects
            .iter()
            .map(|(id, entry)| {
                InspectedObject::try_new(id.clone(), entry.name.clone(), entry.transform)
                    .expect("scene entries are valid")
            })
            .collect::<Vec<_>>();
        InspectionReport::try_new(
            self.scene.revision_id(),
            objects,
            vec![self.scene.measurement(
                "object_count",
                f64::from(self.scene.objects.len() as u32),
                "count",
            )],
            true,
        )
    }

    fn render(
        &mut self,
        request: &RenderRequest,
        context: &ExecutionContext,
    ) -> Result<RenderArtifact, ContractError> {
        self.require_ready()?;
        request.validate()?;
        context.check()?;
        self.render_artifact(request.view, request.width_px, request.height_px)
    }

    fn export(
        &mut self,
        request: &ExportRequest,
        context: &ExecutionContext,
    ) -> Result<ExportResult, ContractError> {
        self.require_ready()?;
        context.check()?;
        self.export_result(&request.format)
    }
}

/// Lower-case token for a [`RenderView`], used in artifact paths.
fn render_view_token(view: RenderView) -> &'static str {
    match view {
        RenderView::Front => "front",
        RenderView::Back => "back",
        RenderView::Left => "left",
        RenderView::Right => "right",
        RenderView::Top => "top",
        RenderView::Bottom => "bottom",
        RenderView::Perspective => "perspective",
    }
}

/// Maps a validated view token back to a [`RenderView`].
fn parse_render_view(value: &Value) -> Option<RenderView> {
    match value.as_str()? {
        "front" => Some(RenderView::Front),
        "back" => Some(RenderView::Back),
        "left" => Some(RenderView::Left),
        "right" => Some(RenderView::Right),
        "top" => Some(RenderView::Top),
        "bottom" => Some(RenderView::Bottom),
        "perspective" => Some(RenderView::Perspective),
        _ => None,
    }
}

/// Parses a registry-validated positive integer into a `u32` dimension.
fn parse_dimension(value: &Value, field: &str) -> Result<u32, ContractError> {
    match value.as_u64() {
        Some(number) if number <= u64::from(u32::MAX) => Ok(number as u32),
        _ => Err(ContractError::invalid_field(field, "must fit in u32")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_view_tokens_round_trip() {
        for view in [
            RenderView::Front,
            RenderView::Back,
            RenderView::Left,
            RenderView::Right,
            RenderView::Top,
            RenderView::Bottom,
            RenderView::Perspective,
        ] {
            let token = render_view_token(view);
            assert_eq!(parse_render_view(&json!(token)), Some(view));
        }
        assert_eq!(parse_render_view(&json!("sideways")), None);
    }

    #[test]
    fn dimensions_fit_u32() {
        assert_eq!(parse_dimension(&json!(640), "width_px"), Ok(640));
        assert!(parse_dimension(&json!(u64::from(u32::MAX) + 1), "width_px").is_err());
    }
}
