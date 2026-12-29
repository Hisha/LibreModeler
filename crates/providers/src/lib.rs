//! Model provider adapters for LibreModeler (LM-011).
//!
//! This crate implements the [`libremodeler_core::provider`] contract over
//! concrete inference endpoints. The initial transport is a local
//! OpenAI-compatible chat-completions endpoint (plain HTTP; TLS and remote
//! transport are later assignments — DESIGN.md 13.3).
//!
//! See `docs/provider-contract.md` for the configured-vs-verified
//! capability model and [`libremodeler_core::provider`] for the contract
//! types.
//!
//! ```no_run
//! use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig, Secret};
//! use libremodeler_providers::provider::{ProviderAdapter, ProviderRequest};
//! # fn main() -> Result<(), libremodeler_providers::provider::ProviderFailure> {
//! let config = ProviderConfig::new("http://127.0.0.1:1234/v1", "local-model")?
//!     .with_api_key(Some(Secret::new(std::env::var("KEY").unwrap_or_default())));
//! let adapter = OpenAiCompatibleAdapter::new(config)?;
//! let report = adapter.probe()?;
//! println!("{:?}", report.outcomes.len());
//! # let request: ProviderRequest = unimplemented!();
//! let _response = adapter.complete(&request, &Default::default())?;
//! # Ok(())
//! # }
//! ```

mod adapter;
mod config;
mod redact;
mod transport;
mod wire;

pub use adapter::OpenAiCompatibleAdapter;
pub use config::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_MAX_IMAGE_BYTES, DEFAULT_TOTAL_TIMEOUT, ENV_API_KEY,
    ENV_BASE_URL, ENV_CONNECT_TIMEOUT_SECS, ENV_MODEL, ENV_TOTAL_TIMEOUT_SECS, ProviderConfig,
    Secret,
};

/// Re-export of the core provider contract so consumers of this crate do
/// not need a direct `libremodeler-core` dependency for provider types.
pub use libremodeler_core::provider;
