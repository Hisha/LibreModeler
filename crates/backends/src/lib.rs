//! Backend adapter implementations for LibreModeler (LM-004; DESIGN.md 3.4,
//! 8).
//!
//! This crate holds adapter *implementations* and backend test tooling; the
//! adapter contract itself lives in `libremodeler-core` (`backend`,
//! `registry`). The dependency direction is strictly one-way —
//! `libremodeler-backends` depends on `libremodeler-core`, never the
//! reverse — so core never imports adapter code.
//!
//! Modules:
//!
//! - [`mock`]: a deterministic in-memory mock adapter for controlled
//!   success, failure, cancellation and unsupported capabilities. All its
//!   outputs are labeled synthetic; it proves the abstraction only and
//!   establishes no compatibility with any real modeling engine
//!   (DESIGN.md 8.3).
//! - [`blender`]: launcher and discovery for the controlled Blender
//!   background jobs (LM-006): argument-array process management, minimal
//!   environment, versioned Python bridge, structured result channel
//!   separate from logs, timeouts with kill-and-reap cleanup.
//! - [`blender_ops`]: typed request builders, staged native-file lifecycle
//!   and typed result parsers for the composable mesh operations
//!   (LM-007), plus geometry inspection and the revision promotion gate
//!   (LM-008; DESIGN.md 7.3, 10).
//! - [`extensions`]: namespaced extension operation definitions shipped as
//!   plain data outside core.
//! - [`contract_tests`]: the shared backend contract suite that every
//!   adapter must pass.
//! - [`workflow`]: the deterministic headless model → inspect → save
//!   workflow (LM-010; DESIGN.md M1 vertical slice): staged Blender
//!   operations, geometry checks, the promotion gate, inspection renders
//!   and the run report — no AI provider involved.
//! - [`benchmark`]: the LM-018 spec-driven real-geometry fixture builder
//!   (DESIGN.md 14.1, 16). It executes a versioned benchmark fixture's
//!   general-operation plan against a [`StagedScene`], dispatching solely on
//!   the general operation name (no per-fixture branching), so held-out
//!   variations are built by the same code path as the original.

pub mod benchmark;
pub mod blender;
pub mod blender_ops;
pub mod contract_tests;
pub mod extensions;
pub mod mock;
pub mod workflow;

pub use benchmark::{BuiltFixture, FixtureBuilder};
pub use blender::{
    BRIDGE_OPERATIONS, BRIDGE_PROTOCOL_VERSION, BRIDGE_SCRIPT, BlenderConfig, BlenderVersion,
    BridgeError, BridgeRequest, BridgeResponse, DiscoveryReport, HealthResult, discover,
    health_result, probe_autoexec_support, probe_version, run_job,
};
pub use blender_ops::{
    AppliedModifierRecord, ArrayModifierRecord, ArrayResult, AssetExportResult,
    AssetReimportResult, AssignedImageRecord, BevelLimitMethod, BevelModifierRecord, BevelResult,
    BooleanModifierRecord, BooleanOperation, BooleanResult, BooleanSolver, BridgeTransform,
    CreateResult, DescribeResult, FixtureKind, FixtureResult, InspectResult, JoinResult,
    MAX_DIMENSION_PX, MaterialAssignResult, OP_APPLY_MODIFIERS, OP_ARRAY, OP_ASSET_EXPORT,
    OP_ASSET_REIMPORT, OP_BEVEL, OP_BOOLEAN_DIFFERENCE, OP_BOOLEAN_INTERSECT, OP_BOOLEAN_UNION,
    OP_CREATE_CUBE, OP_CREATE_CYLINDER, OP_CREATE_FIXTURE, OP_CREATE_SPHERE, OP_JOIN,
    OP_MATERIAL_ASSIGN, OP_MESH_INSPECT, OP_SCENE_DESCRIBE, OP_SET_PARENT, OP_TRANSFORM,
    OP_UV_UNWRAP, OP_UV_VALIDATE, OP_VIEW_RENDER, ObjectRecord, ParentResult, PromotionOutcome,
    RenderDevice, RenderProvenance, StagedScene, TESTED_EXPORT_FORMATS, TopologyChange,
    TransformResult, UvBounds, UvOverlapExample, UvUnwrapResult, UvValidateResult,
    UvValidationSummary, VerifiedRender, ViewCameraInfo, ViewFraming, ViewLighting,
    ViewRenderResult, ViewRenderSettings, apply_modifiers_request, apply_modifiers_result,
    array_request, array_result, asset_export_request, asset_export_result, asset_reimport_request,
    asset_reimport_result, bevel_request, bevel_result, boolean_request, boolean_result,
    create_cube_request, create_cylinder_request, create_fixture_request, create_fixture_result,
    create_result, create_sphere_request, describe_request, describe_result, inspect_request,
    inspect_result, join_request, join_result, material_assign_request, material_assign_result,
    render_request, set_parent_request, set_parent_result, transform_request, transform_result,
    uv_unwrap_request, uv_unwrap_result, uv_validate_request, uv_validate_result,
    verify_render_output, view_render_result,
};
pub use extensions::{MOCK_NAMESPACE, widget_probe_definition};
pub use mock::MockAdapter;
