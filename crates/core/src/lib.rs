//! Shared application core for LibreModeler.
//!
//! Per DESIGN.md section 3, the core owns workflow state and domain contracts
//! shared by every interface (CLI, TUI, GUI) and backend adapter. Core code
//! must not depend on UI or Blender implementation code.
//!
//! LM-002 introduces the shared domain types and versioned contracts used by
//! core, providers and backends: typed identifiers, units and coordinate
//! conventions, operation requests/results, capability descriptors, structured
//! errors, evidence references and ownership-bearing project records.
//! Compatibility rules live in `docs/contract-compatibility.md`.
//!
//! LM-003 adds portable project storage (manifest, immutable revisions,
//! atomic writes, locking, migration dispatch and path security) in the
//! [`storage`] module; see `docs/project-storage.md`.
//!
//! LM-004 adds the shared backend contract surface: the [`backend`] module
//! (adapter trait, lifecycle, health, cancellation and result types) and the
//! [`registry`] module (typed versioned operation registry). Adapter
//! implementations live outside core, so core never imports adapter code.
//!
//! LM-005 adds the run state machine, run events, budgets and the
//! deterministic run engine in the [`run`] module; see
//! `docs/run-state-machine.md`.
//!
//! LM-008 adds geometry inspection checks (bounds, dimensions,
//! finite coordinates, applicability-gated manifold) and the revision
//! promotion gate in the [`checks`] module (DESIGN.md 7.3, 10).
//!
//! LM-014 adds the plan → execute → inspect → correct feedback loop in
//! the [`feedback`] module (DESIGN.md 3.5, 6.4, 10.3): bounded cycles
//! under iteration, runtime and inference budgets, numerical-only
//! promotion, correction proposals and honest waiting/incomplete/
//! cancelled outcomes.
//!
//! LM-015 adds crash recovery and revision reconciliation in the
//! [`recovery`] module (DESIGN.md 7.3, 11, 13): the durable action journal
//! ([`run::ActionJournal`]), resume reconciliation with user decisions for
//! uncertain outcomes, hash-based external-edit detection with explicit
//! import, stale-lock recovery and safe temp-file cleanup. Nothing here
//! silently repairs or deletes user assets.
//!
//! LM-017 adds reference interpretation in the [`interpret`] module
//! (DESIGN.md 6.1, 6.2, 10; ADR 0008): decode-free raster reference import
//! with checksum, media type, pixel dimensions, view labels, scale and
//! dimension provenance; explicit/inferred/unknown constraint consensus
//! with conflict detection and clarification requests; and deterministic
//! aligned silhouette comparison where projection and scale are known
//! (uncalibrated comparisons are inconclusive and never establish absolute
//! dimensions). Reference records are persisted via
//! [`ProjectStore::save_reference`]/[`ProjectStore::load_reference`]/
//! [`ProjectStore::references`].
//!
//! LM-018 adds the benchmark specification and reporting in the
//! [`benchmark`] module (DESIGN.md 10.4, 14, 15 M3, 16): a versioned
//! stepped-housing fixture *family* (original plus held-out variations) with
//! explicit dimensions, view alignment and acceptance thresholds; a
//! structural generalization proof that every fixture composes only from the
//! general operation registry (no special-purpose operations); acceptance
//! evaluation of measured geometry; and per-trial records plus a report that
//! publishes failures and limitations. Endpoint configuration is
//! environment-sourced and never committed.

/// Human-readable application name.
pub const APP_NAME: &str = "LibreModeler";

/// Returns the current application version from package metadata.
#[must_use]
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Returns a one-line "name version" description used by CLI output.
#[must_use]
pub fn describe() -> String {
    format!("{APP_NAME} {}", version())
}

pub mod asset_delivery;
pub mod backend;
pub mod bake;
pub mod benchmark;
pub mod capability;
pub mod checks;
pub mod contracts;
pub mod error;
pub mod evidence;
pub mod feedback;
pub mod id;
pub mod interpret;
pub mod material;
pub mod operations;
pub mod plan;
pub mod provider;
pub mod records;
pub mod recovery;
pub mod registry;
pub mod run;
pub mod storage;
pub mod texture_deps;
pub mod units;
pub mod vision;

pub use asset_delivery::{
    ComparisonCheck, ConversionAspect, ConversionRecord, DeliveryReport, ExportEvidence,
    ExportedObjectEvidence, GltfContainerCounts, NativeMaterialEvidence, NativeMaterialImage,
    NativeObjectEvidence, NativeSourceEvidence, ReimportEvidence, ReimportedMaterialEvidence,
    ReimportedMaterialImage, ReimportedObjectEvidence, RoundTripComparison, SceneUnitFacts,
    TOLERANCE_DIMENSIONS_M, TOLERANCE_FACTOR, compare_object,
};
pub use backend::{
    BackendAdapter, CancellationToken, ExecutionContext, ExportRequest, ExportResult, HealthStatus,
    InspectedObject, InspectionReport, LifecycleState, RenderArtifact, RenderRequest, RenderView,
    execute_operation,
};
pub use bake::{BakeAssessment, BakeSourceKind, assess_bake_support};
pub use capability::{BackendDescriptor, OperationCapability};
pub use checks::{
    CheckKind, CheckPlan, CheckReport, CheckResult, CheckSpec, CheckStatus, CheckValue,
    GeometryMeasurements, MeasurementOutcome, PromotionDecision, TopologySummary, decide_promotion,
    evaluate_plan,
};
pub use contracts::{CONTRACT_VERSION, check_contract_version};
pub use error::{ContractError, ErrorCategory};
pub use evidence::{EvidenceKind, EvidenceRef};
pub use id::{
    ActionId, ArtifactId, AssumptionId, ConstraintId, ImageId, MAX_ID_LEN, MaterialId,
    MaterialRevisionId, ObjectId, PlanId, PlanStepId, ProjectId, ReferenceId, RevisionId, RunId,
};
pub use interpret::{
    ClaimSource, ComparisonVerdict, DimensionClaim, InterpretError, InterpretationConflict,
    InterpretationInput, InterpretationReport, MAX_RASTER_REFERENCE_BYTES, RasterImportReport,
    RasterImportSpec, RasterMedia, ResolvedDimension, SilhouetteComparison,
    SilhouetteComparisonRequest, SilhouetteFrame, SilhouetteInconclusiveReason,
    SilhouetteMeasurements, SilhouetteSource, compare_silhouettes, import_raster_reference,
    interpret_references,
};
pub use material::{
    ColorSpace, ImageDependencyIssue, ImageDependencyReport, ImageRole, MaterialAssignment,
    MaterialIntent, MaterialRevisionRecord, ResolvedImage, TextureReference, resolve_intent_images,
    resolve_texture_reference,
};
pub use operations::{
    Measurement, OperationName, OperationRequest, OperationResult, OperationStatus,
};
pub use plan::{
    Assumption, ClarificationOutcome, ContextBudget, ContextRecord, MAX_ASSUMPTIONS,
    MAX_PLAN_STEPS, MAX_PROPOSED_ASSUMPTIONS, MAX_SUMMARY_FINDINGS, PendingStep, Plan, PlanOutcome,
    PlanProviderInfo, PlanRejection, PlanSummary, PlannedStep, PlanningError, PlanningRequest,
    PlanningService, RejectionKind, RejectionReason, UserConstraint,
};
pub use provider::{
    CapabilityProbeOutcome, CapabilityState, ContentPart, FinishReason, GenerationLimits,
    KNOWN_IMAGE_MEDIA_TYPES, MAX_PROVIDER_IMAGE_BYTES, MAX_SCHEMA_DEPTH, ProviderAdapter,
    ProviderCapabilities, ProviderCapabilityId, ProviderDescriptor, ProviderFailure,
    ProviderFailureKind, ProviderImage, ProviderMessage, ProviderProbeReport, ProviderRequest,
    ProviderResponse, ProviderRole, ProviderToolCall, ProviderUsage, ResponseSchema, SchemaField,
    SchemaKind, ToolSchema,
};
pub use records::{
    ActionRecord, ArtifactRecord, DeclaredDimension, DimensionProvenance, MAX_FEATURE_LABEL_LEN,
    MAX_NOTE_LEN, ProjectManifest, Reference, ReferenceScale, Revision, RunRecord, SceneObject,
};
pub use registry::{
    FieldKind, FieldSpec, InputSchema, OperationDefinition, OperationEffect, OperationRegistry,
    standard_definitions,
};
pub use run::{
    PlannedAction, RunBudget, RunEngine, RunEvent, RunEventKind, RunOutcome, RunState,
    RunStateRecord,
};
pub use storage::{ProjectStore, StorageError};
pub use texture_deps::{
    ProjectTextureDependency, ProjectTextureIssue, ProjectTextureReport, ResolvedProjectTexture,
    collect_project_textures,
};
pub use units::{
    Axis, COORDINATE_HANDINESS, COORDINATE_UP_AXIS, Handedness, MILLIMETERS_PER_METER, Transform,
    Vector3, degrees_to_radians, meters_to_millimeters, millimeters_to_meters, radians_to_degrees,
    validate_finite,
};
pub use vision::{
    InconclusiveObservation, InconclusiveReason, OBSERVATION_SCHEMA_NAME, ObservationError,
    ObservationImage, ObservationImageRole, ObservationOutcome, ObservationProviderInfo,
    ObservationReport, ObservationRequest, VisualObservation, VisualObservationService,
    observation_schema,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_name_is_stable() {
        assert_eq!(APP_NAME, "LibreModeler");
    }

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }

    #[test]
    fn describe_combines_name_and_version() {
        assert_eq!(describe(), format!("{APP_NAME} {}", version()));
    }

    #[test]
    fn re_exports_resolve() {
        // Compile-time check that the public re-exports are wired up.
        let manifest =
            ProjectManifest::try_new(ProjectId::new("smoke").unwrap(), "Smoke project").unwrap();
        manifest.validate().unwrap();
        assert_eq!(manifest.contract_version, CONTRACT_VERSION);

        let err = Vector3::try_new(f64::NAN, 0.0, 0.0).unwrap_err();
        assert_eq!(err.category(), ErrorCategory::InvalidInput);
    }
}
