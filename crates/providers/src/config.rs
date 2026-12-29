//! Provider configuration and credential handling (LM-011; DESIGN.md 5.2, 13.3).
//!
//! Configuration is fail-closed: the base URL must be a plain-HTTP local
//! endpoint (TLS and remote transport are later assignments — DESIGN.md
//! 13.3), identifiers are validated tokens, timeouts must be positive and
//! credentials are environment-only. [`Secret`] has no `Serialize` impl and
//! redacts itself in `Debug` and `Display` output so credentials can never
//! leak through logs, errors or serialized state.

use libremodeler_core::provider::{
    KNOWN_IMAGE_MEDIA_TYPES, MAX_PROVIDER_IMAGE_BYTES, ProviderCapabilities, ProviderFailure,
};
use std::fmt;
use std::time::Duration;

/// Environment variable carrying the endpoint base URL (required by
/// [`ProviderConfig::from_env`]).
pub const ENV_BASE_URL: &str = "LIBREMODELOR_PROVIDER_BASE_URL";
/// Environment variable carrying the model identifier (required).
pub const ENV_MODEL: &str = "LIBREMODELOR_PROVIDER_MODEL";
/// Environment variable carrying the API key (optional; most local servers
/// need no authentication).
pub const ENV_API_KEY: &str = "LIBREMODELOR_PROVIDER_API_KEY";
/// Environment variable carrying the connect timeout in whole seconds.
pub const ENV_CONNECT_TIMEOUT_SECS: &str = "LIBREMODELOR_PROVIDER_CONNECT_TIMEOUT_SECS";
/// Environment variable carrying the total per-request timeout in whole seconds.
pub const ENV_TOTAL_TIMEOUT_SECS: &str = "LIBREMODELOR_PROVIDER_TOTAL_TIMEOUT_SECS";

/// Default connect timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default total per-request timeout.
pub const DEFAULT_TOTAL_TIMEOUT: Duration = Duration::from_secs(120);
/// Default cap on a single image payload, in bytes (10 MiB; DESIGN.md 13.3
/// "Limit request sizes").
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// A credential that redacts itself everywhere it could leak.
///
/// The value is never printed by [`Debug`] or [`Display`] and the type has
/// no `Serialize` implementation, so it cannot end up in logs, error
/// details or serialized configuration by accident.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    /// Wraps a credential value. Empty values are allowed but treated as
    /// "not set" by configuration validation.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Whether the wrapped value is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The raw value. Callers must never log, serialize or embed this in
    /// error details; redaction happens in [`crate::redact`].
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Validated configuration for an OpenAI-compatible provider adapter.
///
/// Construct with [`ProviderConfig::new`] and adjust with the `with_*`
/// builders (all fields re-validate on every change), or read the standard
/// environment variables with [`ProviderConfig::from_env`].
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// Endpoint base URL; plain HTTP only, no trailing slash.
    pub(crate) base_url: String,
    /// Model identifier sent with every request.
    pub(crate) model: String,
    /// Optional API key credential.
    pub(crate) api_key: Option<Secret>,
    /// Connect timeout enforced by the HTTP client.
    pub(crate) connect_timeout: Duration,
    /// Total per-request timeout enforced by the HTTP client.
    pub(crate) total_timeout: Duration,
    /// Cap on a single image payload, in bytes.
    pub(crate) max_image_bytes: usize,
    /// Whether image input is declared supported.
    pub(crate) supports_image_input: bool,
    /// Whether tool calls are declared supported.
    pub(crate) supports_tool_calls: bool,
    /// Whether structured output (`response_format`) is declared supported.
    pub(crate) supports_structured_output: bool,
    /// Declared context window in tokens, when known.
    pub(crate) context_limit_tokens: Option<u64>,
    /// Declared accepted image media types (subset of
    /// [`KNOWN_IMAGE_MEDIA_TYPES`]).
    pub(crate) supported_image_formats: Vec<String>,
}

impl ProviderConfig {
    /// Creates a configuration for a local endpoint and model.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderFailure`] (kind `invalid_request`) when the base
    /// URL is not a plain-HTTP URL with a host, or the model identifier is
    /// not a valid token.
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, ProviderFailure> {
        let base_url = validate_base_url(&base_url.into())?;
        let model = validate_model(&model.into())?;
        Ok(Self {
            base_url,
            model,
            api_key: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            total_timeout: DEFAULT_TOTAL_TIMEOUT,
            max_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
            supports_image_input: false,
            supports_tool_calls: false,
            supports_structured_output: false,
            context_limit_tokens: None,
            supported_image_formats: Vec::new(),
        })
    }

    /// Sets the API key credential. An empty key is treated as unset.
    #[must_use]
    pub fn with_api_key(mut self, api_key: Option<Secret>) -> Self {
        self.api_key = api_key.filter(|key| !key.is_empty());
        self
    }

    /// Sets the connect and total timeouts; both must be positive and the
    /// total must be at least the connect timeout.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderFailure`] (kind `invalid_request`) for zero
    /// timeouts or a total shorter than the connect timeout.
    pub fn with_timeouts(
        mut self,
        connect_timeout: Duration,
        total_timeout: Duration,
    ) -> Result<Self, ProviderFailure> {
        if connect_timeout.is_zero() || total_timeout.is_zero() {
            return Err(ProviderFailure::invalid_request(
                "timeouts must be positive",
            ));
        }
        if total_timeout < connect_timeout {
            return Err(ProviderFailure::invalid_request(
                "total timeout must be at least the connect timeout",
            ));
        }
        self.connect_timeout = connect_timeout;
        self.total_timeout = total_timeout;
        Ok(self)
    }

    /// Sets the per-image payload cap; must be positive and within the
    /// core hard cap.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderFailure`] (kind `invalid_request`) otherwise.
    pub fn with_max_image_bytes(mut self, max_image_bytes: usize) -> Result<Self, ProviderFailure> {
        if max_image_bytes == 0 || max_image_bytes > MAX_PROVIDER_IMAGE_BYTES {
            return Err(ProviderFailure::invalid_request(format!(
                "max image bytes must be within 1..={MAX_PROVIDER_IMAGE_BYTES}"
            )));
        }
        self.max_image_bytes = max_image_bytes;
        Ok(self)
    }

    /// Declares image-input support.
    #[must_use]
    pub fn with_image_input(mut self, supports: bool) -> Self {
        self.supports_image_input = supports;
        self
    }

    /// Declares tool-call support.
    #[must_use]
    pub fn with_tool_calls(mut self, supports: bool) -> Self {
        self.supports_tool_calls = supports;
        self
    }

    /// Declares structured-output (`response_format`) support.
    #[must_use]
    pub fn with_structured_output(mut self, supports: bool) -> Self {
        self.supports_structured_output = supports;
        self
    }

    /// Declares the context window in tokens.
    #[must_use]
    pub fn with_context_limit(mut self, context_limit_tokens: u64) -> Self {
        self.context_limit_tokens = Some(context_limit_tokens);
        self
    }

    /// Declares the accepted image media types; each must be a known raster
    /// type and duplicates are rejected.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderFailure`] (kind `invalid_request`) for unknown or
    /// duplicate media types.
    pub fn with_supported_image_formats(
        mut self,
        formats: Vec<String>,
    ) -> Result<Self, ProviderFailure> {
        let mut normalized: Vec<String> = Vec::with_capacity(formats.len());
        for format in formats {
            let format = format.trim().to_ascii_lowercase();
            if !KNOWN_IMAGE_MEDIA_TYPES.contains(&format.as_str()) {
                return Err(ProviderFailure::invalid_request(format!(
                    "unsupported image media type '{format}'; supported: {}",
                    KNOWN_IMAGE_MEDIA_TYPES.join(", ")
                )));
            }
            if normalized.contains(&format) {
                return Err(ProviderFailure::invalid_request(format!(
                    "duplicate image media type '{format}'"
                )));
            }
            normalized.push(format);
        }
        self.supported_image_formats = normalized;
        Ok(self)
    }

    /// The capability descriptor declared by this configuration: declared
    /// features start [`ProviderCapabilities`]-`Configured`, undeclared
    /// features start `Unavailable`. Streaming is never declared (no LM-011
    /// adapter implements it).
    #[must_use]
    pub fn declared_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::from_declared(
            self.supports_image_input,
            self.supports_tool_calls,
            self.supports_structured_output,
            self.context_limit_tokens,
            self.supported_image_formats.clone(),
        )
    }

    /// Builds a configuration from the standard environment variables:
    /// [`ENV_BASE_URL`] and [`ENV_MODEL`] are required, [`ENV_API_KEY`],
    /// [`ENV_CONNECT_TIMEOUT_SECS`] and [`ENV_TOTAL_TIMEOUT_SECS`] are
    /// optional. Capability declarations are programmatic only (see
    /// `docs/provider-contract.md`).
    ///
    /// # Errors
    ///
    /// Returns [`ProviderFailure`] (kind `invalid_request`) when a required
    /// variable is missing, a timeout is not a positive integer number of
    /// seconds, or the base URL / model fail validation.
    pub fn from_env() -> Result<Self, ProviderFailure> {
        let base_url = std::env::var(ENV_BASE_URL).map_err(|_| {
            ProviderFailure::invalid_request(format!(
                "missing required environment variable {ENV_BASE_URL}"
            ))
        })?;
        let model = std::env::var(ENV_MODEL).map_err(|_| {
            ProviderFailure::invalid_request(format!(
                "missing required environment variable {ENV_MODEL}"
            ))
        })?;
        let api_key = std::env::var(ENV_API_KEY).ok();
        let connect_timeout = read_timeout_secs(ENV_CONNECT_TIMEOUT_SECS)?;
        let total_timeout = read_timeout_secs(ENV_TOTAL_TIMEOUT_SECS)?;

        let config = Self::new(base_url, model)?.with_api_key(api_key.map(Secret::new));
        // Bind the defaults before the match: `with_timeouts` consumes the
        // config, so the fallback durations must be copied out first.
        let default_connect = config.connect_timeout;
        let default_total = config.total_timeout;
        let config = match (connect_timeout, total_timeout) {
            (Some(connect), Some(total)) => {
                config.with_timeouts(connect, total).map_err(|failure| {
                    ProviderFailure::invalid_request(format!(
                        "{ENV_CONNECT_TIMEOUT_SECS}/{ENV_TOTAL_TIMEOUT_SECS}: {}",
                        failure.detail
                    ))
                })?
            }
            (Some(connect), None) => {
                config
                    .with_timeouts(connect, default_total)
                    .map_err(|failure| {
                        ProviderFailure::invalid_request(format!(
                            "{ENV_CONNECT_TIMEOUT_SECS}: {}",
                            failure.detail
                        ))
                    })?
            }
            (None, Some(total)) => {
                config
                    .with_timeouts(default_connect, total)
                    .map_err(|failure| {
                        ProviderFailure::invalid_request(format!(
                            "{ENV_TOTAL_TIMEOUT_SECS}: {}",
                            failure.detail
                        ))
                    })?
            }
            (None, None) => config,
        };
        Ok(config)
    }
}

fn read_timeout_secs(name: &str) -> Result<Option<Duration>, ProviderFailure> {
    let Some(raw) = std::env::var(name).ok() else {
        return Ok(None);
    };
    let seconds: u64 = raw.trim().parse().map_err(|_| {
        ProviderFailure::invalid_request(format!(
            "{name} must be a positive integer number of seconds"
        ))
    })?;
    if seconds == 0 {
        return Err(ProviderFailure::invalid_request(format!(
            "{name} must be positive"
        )));
    }
    Ok(Some(Duration::from_secs(seconds)))
}

/// Validates and normalizes a base URL: plain HTTP only, with a host, no
/// userinfo, query or fragment; trailing slashes are stripped. Any path
/// prefix (such as `/v1`) is preserved with its original case.
fn validate_base_url(base_url: &str) -> Result<String, ProviderFailure> {
    let trimmed = base_url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Err(ProviderFailure::invalid_request(
            "https endpoints are not supported in LM-011 (local plain-HTTP transport only); \
             see DESIGN.md 13.3 for the planned remote transport",
        ));
    }
    if !lower.starts_with("http://") {
        return Err(ProviderFailure::invalid_request(
            "base URL must be a plain-HTTP URL (http://host[:port][/path])",
        ));
    }
    // Original casing preserved after the scheme (paths are case-sensitive).
    let rest = &trimmed["http://".len()..];
    if rest.contains('@') {
        return Err(ProviderFailure::invalid_request(
            "base URL must not contain credentials",
        ));
    }
    for (separator, name) in [('?', "query"), ('#', "fragment")] {
        if rest.contains(separator) {
            return Err(ProviderFailure::invalid_request(format!(
                "base URL must not contain a {name}"
            )));
        }
    }
    let authority = rest.trim_end_matches('/');
    if authority.is_empty() || authority.starts_with('/') {
        return Err(ProviderFailure::invalid_request(
            "base URL must include a host",
        ));
    }
    Ok(format!("http://{authority}"))
}

/// Validates a model identifier: non-empty token (no whitespace or control
/// characters), at most 128 characters.
fn validate_model(model: &str) -> Result<String, ProviderFailure> {
    let model = model.trim();
    if model.is_empty() {
        return Err(ProviderFailure::invalid_request(
            "model identifier must not be empty",
        ));
    }
    if model.chars().count() > 128 {
        return Err(ProviderFailure::invalid_request(
            "model identifier must be at most 128 characters",
        ));
    }
    if model.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ProviderFailure::invalid_request(
            "model identifier must not contain whitespace or control characters",
        ));
    }
    Ok(model.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use libremodeler_core::provider::CapabilityState;

    #[test]
    fn secret_redacts_itself() {
        let secret = Secret::new("sk- super-secret-value");
        assert_eq!(format!("{secret:?}"), "Secret([REDACTED])");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert!(!format!("{secret:?}").contains("sk-"));
        assert!(!secret.is_empty());
        assert!(Secret::new("").is_empty());
    }

    #[test]
    fn base_url_validation() {
        let config = ProviderConfig::new("http://127.0.0.1:1234", "test-model").unwrap();
        assert_eq!(config.base_url, "http://127.0.0.1:1234");

        // Trailing slash stripped; version prefix allowed.
        let config = ProviderConfig::new("http://127.0.0.1:1234/v1/", "m").unwrap();
        assert_eq!(config.base_url, "http://127.0.0.1:1234/v1");

        // https rejected with a clear reason.
        let err = ProviderConfig::new("https://api.example.com/v1", "m").unwrap_err();
        assert_eq!(err.kind.label(), "invalid_request");
        assert!(err.detail.contains("https"));

        // Other schemes, missing host, credentials, query, fragment rejected.
        assert!(ProviderConfig::new("ftp://host", "m").is_err());
        assert!(ProviderConfig::new("not a url", "m").is_err());
        assert!(ProviderConfig::new("http://", "m").is_err());
        assert!(ProviderConfig::new("http://user:pass@host", "m").is_err());
        assert!(ProviderConfig::new("http://host?key=1", "m").is_err());
        assert!(ProviderConfig::new("http://host#frag", "m").is_err());
    }

    #[test]
    fn model_validation() {
        assert!(ProviderConfig::new("http://host", "").is_err());
        assert!(ProviderConfig::new("http://host", "   ").is_err());
        assert!(ProviderConfig::new("http://host", "two words").is_err());
        assert!(ProviderConfig::new("http://host", "tab\tname").is_err());
        assert!(ProviderConfig::new("http://host", "x".repeat(129)).is_err());
        let config = ProviderConfig::new("http://host", "  local-model  ").unwrap();
        assert_eq!(config.model, "local-model");
    }

    #[test]
    fn timeout_validation() {
        assert!(
            ProviderConfig::new("http://host", "m")
                .unwrap()
                .with_timeouts(Duration::ZERO, Duration::from_secs(10))
                .is_err()
        );
        assert!(
            ProviderConfig::new("http://host", "m")
                .unwrap()
                .with_timeouts(Duration::from_secs(10), Duration::from_secs(5))
                .is_err()
        );
        let config = ProviderConfig::new("http://host", "m")
            .unwrap()
            .with_timeouts(Duration::from_secs(1), Duration::from_secs(30))
            .unwrap();
        assert_eq!(config.connect_timeout, Duration::from_secs(1));
        assert_eq!(config.total_timeout, Duration::from_secs(30));
    }

    #[test]
    fn image_cap_validation() {
        assert!(
            ProviderConfig::new("http://host", "m")
                .unwrap()
                .with_max_image_bytes(0)
                .is_err()
        );
        assert!(
            ProviderConfig::new("http://host", "m")
                .unwrap()
                .with_max_image_bytes(MAX_PROVIDER_IMAGE_BYTES + 1)
                .is_err()
        );
        assert!(
            ProviderConfig::new("http://host", "m")
                .unwrap()
                .with_max_image_bytes(1024)
                .is_ok()
        );
    }

    #[test]
    fn image_format_validation() {
        assert!(
            ProviderConfig::new("http://host", "m")
                .unwrap()
                .with_supported_image_formats(vec!["image/tiff".to_owned()])
                .is_err()
        );
        assert!(
            ProviderConfig::new("http://host", "m")
                .unwrap()
                .with_supported_image_formats(vec!["image/png".to_owned(), "image/png".to_owned()])
                .is_err()
        );
        let config = ProviderConfig::new("http://host", "m")
            .unwrap()
            .with_supported_image_formats(vec![" IMAGE/PNG ".to_owned(), "image/jpeg".to_owned()])
            .unwrap();
        assert_eq!(
            config.supported_image_formats,
            vec!["image/png".to_owned(), "image/jpeg".to_owned()]
        );
    }

    #[test]
    fn api_key_empty_treated_as_unset() {
        // Whitespace-only keys are kept (they are not "empty"), but truly
        // empty keys are dropped.
        let config = ProviderConfig::new("http://host", "m")
            .unwrap()
            .with_api_key(Some(Secret::new("  ")));
        assert!(config.api_key.is_some());
        let config = ProviderConfig::new("http://host", "m")
            .unwrap()
            .with_api_key(Some(Secret::new("")));
        assert!(config.api_key.is_none());
    }

    #[test]
    fn declared_capabilities_mapping() {
        let config = ProviderConfig::new("http://host", "m")
            .unwrap()
            .with_image_input(true)
            .with_context_limit(4096);
        let caps = config.declared_capabilities();
        assert_eq!(caps.image_input, CapabilityState::Configured);
        assert_eq!(caps.tool_calls, CapabilityState::Unavailable);
        assert_eq!(caps.structured_output, CapabilityState::Unavailable);
        assert_eq!(caps.streaming, CapabilityState::Unavailable);
        assert_eq!(caps.context_limit_tokens, Some(4096));
    }
}
