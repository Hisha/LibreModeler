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
//! - [`extensions`]: namespaced extension operation definitions shipped as
//!   plain data outside core.
//! - [`contract_tests`]: the shared backend contract suite that every
//!   adapter must pass.

pub mod contract_tests;
pub mod extensions;
pub mod mock;

pub use extensions::{MOCK_NAMESPACE, widget_probe_definition};
pub use mock::MockAdapter;
