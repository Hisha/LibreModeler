//! LM-011 acceptance criterion A2: opt-in live endpoint smoke test.
//!
//! The test is inert unless `LIBREMODELOR_PROVIDER_LIVE=1` is set in the
//! environment; in that case it reads the endpoint configuration from the
//! standard environment variables (see [`ProviderConfig::from_env`]) and
//! exercises a real OpenAI-compatible endpoint: probe + one small text
//! completion. No credential is ever committed: the API key (if any) comes
//! from `LIBREMODELOR_PROVIDER_API_KEY` and is redacted from all outputs.
//!
//! Run with:
//!
//! ```sh
//! LIBREMODELOR_PROVIDER_LIVE=1 \
//! LIBREMODELOR_PROVIDER_BASE_URL=http://127.0.0.1:1234/v1 \
//! LIBREMODELOR_PROVIDER_MODEL=local-model \
//! cargo test -p libremodeler-providers --test live_smoke -- --nocapture
//! ```

use libremodeler_core::backend::CancellationToken;
use libremodeler_providers::provider::{
    CapabilityState, ContentPart, GenerationLimits, ProviderAdapter, ProviderCapabilityId,
    ProviderMessage, ProviderRequest, ProviderRole,
};
use libremodeler_providers::{OpenAiCompatibleAdapter, ProviderConfig};

#[test]
fn live_endpoint_smoke() {
    let live = std::env::var("LIBREMODELOR_PROVIDER_LIVE").unwrap_or_default();
    if live != "1" {
        eprintln!(
            "SKIP: live provider smoke test is inert. Set LIBREMODELOR_PROVIDER_LIVE=1 and \
             configure LIBREMODELOR_PROVIDER_BASE_URL / LIBREMODELOR_PROVIDER_MODEL \
             (optionally LIBREMODELOR_PROVIDER_API_KEY) to run it against a real endpoint."
        );
        return;
    }

    // Configuration comes entirely from the environment; nothing is
    // committed to the repository.
    let config = ProviderConfig::from_env().expect("live provider config must be valid");
    let adapter = OpenAiCompatibleAdapter::new(config).expect("adapter must construct");
    println!(
        "live smoke: endpoint {} model {}",
        adapter.base_url(),
        adapter.model()
    );

    // 1. Probe: the endpoint must be reachable and produce a parseable
    //    completion (baseline Verified). No feature is declared from the
    //    environment, so only the baseline is exercised.
    let report = adapter.probe().expect("live probe must succeed");
    let baseline = report
        .outcomes
        .iter()
        .find(|outcome| outcome.capability == ProviderCapabilityId::Baseline)
        .expect("probe must report the baseline");
    assert_eq!(
        baseline.state,
        CapabilityState::Verified,
        "baseline probe must verify against a live endpoint: {}",
        baseline.detail
    );
    println!("live smoke: probe outcomes:");
    for outcome in &report.outcomes {
        println!(
            "  {} = {:?} ({})",
            outcome.capability.label(),
            outcome.state,
            outcome.detail
        );
    }

    // 2. One small text completion through the full path (build, send,
    //    parse, validate). The token budget leaves headroom for
    //    reasoning models, which emit `reasoning_content` before the
    //    final content: a 16-token budget was observed to truncate
    //    mid-reasoning (`finish=Length`, empty content) against a real
    //    reasoning endpoint, which would silently weaken this check.
    let request = ProviderRequest::try_new(
        vec![
            ProviderMessage::try_new(
                ProviderRole::User,
                vec![ContentPart::Text("Reply with exactly: ok".to_owned())],
            )
            .expect("valid probe message"),
        ],
        GenerationLimits::try_new(Some(64), None).expect("valid limits"),
    )
    .expect("valid request");
    let response = adapter
        .complete(&request, &CancellationToken::new())
        .expect("live completion must succeed");
    println!(
        "live smoke: completion finish={:?} model={:?} text={:?}",
        response.finish_reason, response.model, response.text
    );
    assert!(
        response
            .text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty()),
        "live endpoint must return visible content for a trivial prompt \
         (got {:?}); if the endpoint is a reasoning model, raise the \
         token budget above",
        response.text
    );
}
