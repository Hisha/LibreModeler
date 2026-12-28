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
//! - [`extensions`]: namespaced extension operation definitions shipped as
//!   plain data outside core.
//! - [`contract_tests`]: the shared backend contract suite that every
//!   adapter must pass.

pub mod blender;
pub mod contract_tests;
pub mod extensions;
pub mod mock;

pub use blender::{
    BRIDGE_OPERATIONS, BRIDGE_PROTOCOL_VERSION, BRIDGE_SCRIPT, BlenderConfig, BlenderVersion,
    BridgeError, BridgeRequest, BridgeResponse, DiscoveryReport, HealthResult, discover,
    health_result, probe_autoexec_support, probe_version, run_job,
};
pub use extensions::{MOCK_NAMESPACE, widget_probe_definition};
pub use mock::MockAdapter;
