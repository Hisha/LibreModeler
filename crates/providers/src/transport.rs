//! HTTP transport for the OpenAI-compatible adapter (LM-011).
//!
//! Synchronous `ureq` exchange with two hard requirements from the
//! assignment:
//!
//! - **Timeouts**: connect and total (global) timeouts are enforced by the
//!   HTTP client itself ([`ProviderConfig::with_timeouts`]).
//! - **Cancellation**: the exchange runs on a short-lived worker thread
//!   while the caller polls a channel, so a [`CancellationToken`] fired
//!   mid-request yields a structured `Cancelled` failure immediately. The
//!   worker is detached and cannot outlive the client's total timeout; a
//!   connection already in flight cannot be aborted mid-read (DESIGN.md
//!   13.3), which this design documents honestly rather than pretending.
//!
//! Every failure is a [`ProviderFailure`] with a detail the adapter can
//! redact (the adapter owns the secret).

use crate::config::{ProviderConfig, Secret};
use crate::redact::{MAX_DETAIL_CHARS, redact_secret, truncate_detail};
use libremodeler_core::backend::CancellationToken;
use libremodeler_core::provider::ProviderFailure;
use std::sync::mpsc;
use std::time::Duration;

/// Poll interval while waiting for the exchange worker.
const CANCEL_POLL: Duration = Duration::from_millis(25);

/// The outcome of one HTTP exchange: a status plus the (size-capped) body.
pub(crate) struct ExchangeOutcome {
    /// HTTP status code.
    pub status: u16,
    /// Response body, decoded lossily and capped at the client's read limit.
    pub body: String,
}

/// Holds the HTTP client state for one configured endpoint.
pub(crate) struct Transport {
    agent: ureq::Agent,
    chat_url: String,
    api_key: Option<Secret>,
}

impl Transport {
    /// Builds the transport from validated configuration.
    ///
    /// # Errors
    ///
    /// Returns a `ProviderFailure` (kind `invalid_request`) when the
    /// derived chat URL cannot be parsed.
    pub fn new(config: &ProviderConfig) -> Result<Self, ProviderFailure> {
        let chat_url = format!("{}/chat/completions", config.base_url);
        // Fail fast on an unparseable URL instead of at first request.
        chat_url.parse::<ureq::http::Uri>().map_err(|error| {
            ProviderFailure::invalid_request(format!("invalid chat URL '{chat_url}': {error}"))
        })?;

        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .timeout_connect(Some(config.connect_timeout))
                .timeout_global(Some(config.total_timeout))
                // Status handling is ours: the adapter classifies 4xx/5xx
                // into structured failures with error-envelope details.
                .http_status_as_error(false)
                .user_agent(concat!("LibreModeler/", env!("CARGO_PKG_VERSION")))
                .build(),
        );
        Ok(Self {
            agent,
            chat_url,
            api_key: config.api_key.clone(),
        })
    }

    /// POSTs `body` (a JSON document) to the chat endpoint, honouring
    /// `cancellation`.
    ///
    /// # Errors
    ///
    /// - [`libremodeler_core::provider::ProviderFailureKind::Cancelled`]
    ///   when the token fires before or during the exchange;
    /// - timeout / transport failures mapped from the HTTP client;
    /// - otherwise returns the [`ExchangeOutcome`] for the adapter to
    ///   classify by status.
    pub fn post(
        &self,
        body: &str,
        cancellation: &CancellationToken,
    ) -> Result<ExchangeOutcome, ProviderFailure> {
        if cancellation.is_cancelled() {
            return Err(ProviderFailure::cancelled(
                "request cancelled before it was sent",
            ));
        }

        let agent = self.agent.clone();
        let url = self.chat_url.clone();
        let api_key = self.api_key.clone();
        let body = body.to_owned();
        let (sender, receiver) = mpsc::channel();

        let worker = std::thread::Builder::new()
            .name("provider-exchange".to_owned())
            .spawn(move || {
                let outcome = exchange_once(&agent, &url, api_key.as_ref(), &body);
                // If the caller already gave up (cancellation), the send
                // fails; the result is discarded and the thread ends.
                let _ = sender.send(outcome);
            })
            .map_err(|error| {
                ProviderFailure::internal(format!("failed to spawn exchange worker: {error}"))
            })?;

        loop {
            match receiver.recv_timeout(CANCEL_POLL) {
                Ok(Ok(outcome)) => return Ok(outcome),
                Ok(Err(failure)) => return Err(failure),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancellation.is_cancelled() {
                        // Dropping the handle detaches the thread: it runs
                        // to the client's total timeout and discards its
                        // result (the receiver is gone).
                        drop(worker);
                        return Err(ProviderFailure::cancelled(
                            "request cancelled while waiting for the endpoint",
                        ));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ProviderFailure::internal(
                        "exchange worker terminated without a result",
                    ));
                }
            }
        }
    }

    /// Redacts and bounds a wire-derived detail string.
    pub(crate) fn sanitize_detail(&self, detail: &str) -> String {
        truncate_detail(
            &redact_secret(detail, self.api_key.as_ref()),
            MAX_DETAIL_CHARS,
        )
    }
}

/// Performs one HTTP exchange and maps client errors to failures.
fn exchange_once(
    agent: &ureq::Agent,
    url: &str,
    api_key: Option<&Secret>,
    body: &str,
) -> Result<ExchangeOutcome, ProviderFailure> {
    let mut builder = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    if let Some(api_key) = api_key {
        builder = builder.header("Authorization", format!("Bearer {}", api_key.expose()));
    }
    let response = builder.send(body.to_owned()).map_err(map_ureq_error)?;
    let status = response.status().as_u16();
    let mut response = response;
    // Capped at the client's default 10 MiB read limit, lossy UTF-8.
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(map_ureq_error)?;
    Ok(ExchangeOutcome { status, body: text })
}

/// Maps a `ureq` client error onto a structured provider failure.
fn map_ureq_error(error: ureq::Error) -> ProviderFailure {
    match error {
        ureq::Error::Timeout(timeout) => {
            ProviderFailure::timeout(format!("request timed out ({timeout:?})"))
        }
        ureq::Error::Io(ref io_error) if io_error.kind() == std::io::ErrorKind::TimedOut => {
            ProviderFailure::timeout(format!("request timed out ({io_error})"))
        }
        ureq::Error::Io(io_error) => {
            ProviderFailure::transport(format!("network error: {io_error}"))
        }
        ureq::Error::ConnectionFailed => ProviderFailure::transport("connection failed"),
        ureq::Error::HostNotFound => ProviderFailure::transport("host not found"),
        ureq::Error::BadUri(uri) => {
            ProviderFailure::invalid_request(format!("invalid endpoint URL '{uri}'"))
        }
        ureq::Error::StatusCode(status) => {
            ProviderFailure::http(status, "transport reported an unexpected status")
        }
        other => ProviderFailure::transport(format!("transport error: {other:?}")),
    }
}
