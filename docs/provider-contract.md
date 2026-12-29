# Provider contract

**Implements:** LM-011 (DESIGN.md sections 5, 13; ADR 0005/0006).
**Code:** `crates/core/src/provider.rs` (contract), `crates/providers`
(OpenAI-compatible adapter: configuration, wire format, transport, probes).
**Contract rules:** `docs/contract-compatibility.md` (provider types are
in-memory service contracts, section 7 precedent — see section 9 below).

This document describes the model-provider contract and the first
OpenAI-compatible adapter, and is normative for LM-011 behavior. It is
deliberately model-independent (DESIGN.md 5: "No model name, parameter
count, quantization, or API vendor defines the core interface").

## 1. Placement and dependency direction

- The provider **contract** (`crates/core/src/provider.rs`:
  `ProviderAdapter`, `ProviderRequest`, `ProviderResponse`,
  `ProviderCapabilities`, `ProviderFailure`, probe types) is a shared
  domain contract and lives in `libremodeler-core`, exactly like the
  backend contract (`core::backend`, ADR 0005). Orchestration (LM-013)
  and the vision service (LM-012) depend on the contract, not on any
  adapter.
- Adapter **implementations** live outside core — currently
  `crates/providers` (package `libremodeler-providers`), which depends on
  `libremodeler-core` one-way and never the reverse (ADR 0006).
- Provider-specific wire formats (the chat-completions JSON) are confined
  to the adapter crate (DESIGN.md 5.2: "Keep provider-specific wire
  formats in adapters").

## 2. Request and response normalization

A `ProviderRequest` carries:

- `messages`: ordered `ProviderMessage` entries with a `ProviderRole`
  (`System`, `User`, `Assistant`, `Tool`) and a list of `ContentPart`
  (`Text` or validated `ProviderImage`);
- `limits`: `GenerationLimits` (optional `max_output_tokens`, optional
  finite `temperature` in 0.0..=2.0);
- `tools`: zero or more `ToolSchema` (name, description, parameter
  `ResponseSchema`);
- `response_schema`: an optional `ResponseSchema` for structured output.

`ProviderMessage::try_new` refuses the `Tool` role directly: tool results
must be built with `ProviderMessage::tool_result(tool_call_id, parts)`,
which requires a non-empty correlation id. Images are validated at
construction (non-empty payload, media type in the known raster set
`png`/`jpeg`/`gif`/`webp` per DESIGN.md 6.1, size cap — default 10 MiB,
configurable; hard cap 64 MiB).

A `ProviderResponse` carries:

- `text`: optional assistant text;
- `tool_calls`: parsed tool calls (`id`, `name`, validated `arguments`
  JSON value);
- `finish_reason`: `Stop`, `Length`, `ToolCalls`, `ContentFilter` or
  `Other` (unknown endpoint labels map to `Other`, never an error);
- `usage`: leniently parsed token telemetry (all fields optional);
- `model`: the endpoint-reported model identifier, when present.

Both request and response are validated **locally** before/after the
exchange: requests are re-validated defensively before sending
(DESIGN.md 13.1), and responses are parsed and schema-checked regardless
of what the endpoint claims (DESIGN.md 5.2: "Validate every returned
operation against the local schema even if the provider claims to
enforce it").

## 3. Capabilities: configured vs verified (acceptance A3)

Every capability (`image_input`, `tool_calls`, `structured_output`,
`streaming`) has an explicit three-state lifecycle:

```text
Unavailable ◀──(probe rejection / runtime rejection)
      ▲                 │
      │                 ▼
      └──────────── Configured ──(probe success)──▶ Verified
```

| State | Meaning | Requests needing the feature |
|---|---|---|
| `Unavailable` | Not supported: never declared, probe-rejected, or rejected at runtime. | Refused **before sending** with `Unsupported` (maps to `ContractError::MissingCapability`). |
| `Configured` | Declared by configuration but **not yet verified** against the endpoint. | Allowed. The descriptor must not claim verification. |
| `Verified` | An explicit probe request to the configured endpoint exercised the feature and the endpoint responded correctly. | Allowed. |

The distinction exists because DESIGN.md 5.2 states that "Protocol
compatibility alone does not guarantee vision or structured tool calls":
a server speaking the chat-completions protocol may silently ignore
`response_format`, never call tools, or reject image parts. Configuration
declares *expectations* (`Configured`); only a probe can produce
*knowledge* (`Verified`).

Rules:

- `ProviderCapabilities::from_declared` starts declared features at
  `Configured` and undeclared ones at `Unavailable`.
- `streaming` is always `Unavailable` in LM-011: no adapter implements
  streaming, so it can never be declared or verified.
- `context_limit_tokens` and `supported_image_formats` are descriptive
  declarations; they are not probed.
- The adapter caches capability state behind a mutex; `capabilities()`
  reflects probe outcomes and runtime downgrades.

## 4. Probing (`ProviderAdapter::probe`)

`probe()` runs explicit verification requests against the configured
endpoint and returns a `ProviderProbeReport` with one
`CapabilityProbeOutcome` per step:

1. **Baseline** — a minimal text completion. Failure here is fatal for
   the whole probe (the endpoint is unreachable or speaks a different
   protocol); the probe returns the `ProviderFailure` and changes no
   cached state.
2. **Image input** (only if declared) — a request carrying a real 1×1
   PNG data URL. 2xx with parseable content → `Verified`; endpoint
   rejection matching the feature → `Unavailable`; inconclusive →
   unchanged `Configured`.
3. **Tool calls** (only if declared) — a request offering one tool.
   2xx containing `tool_calls` → `Verified`; 2xx without tool calls →
   stays `Configured` ("accepted but not exercised"); rejection →
   `Unavailable`; inconclusive → unchanged.
4. **Structured output** (only if declared) — a request with a
   `response_format` schema whose content is validated locally against
   the schema. Content validates → `Verified`; otherwise →
   `Unavailable`.

Inconclusive means transport/timeout/rate-limit/server-error evidence:
the state stays `Configured` (neither verified nor disproven) and the
outcome detail says so. Probe outcomes are applied to the cached
descriptor, and repeated probes against the same endpoint are
deterministic.

## 5. Gating and runtime downgrade

`complete()` gates on the cached capability states **before** sending:

- a request using image input while `image_input` is `Unavailable`
  fails with `Unsupported` and zero network requests;
- likewise for tool requests and structured-output requests.

Self-healing: when the endpoint rejects a feature at runtime (a 4xx
whose error envelope negates exactly the feature the request used, e.g.
"this model does not support tool calls"), the adapter **downgrades the
cached state to `Unavailable`**, returns `Unsupported` carrying the
triggering HTTP status, and later requests for that feature fail locally
without touching the network. Negation evidence about a feature the
request did *not* use is ignored (no spurious downgrades).

## 6. Structured failures

`ProviderFailure { kind, detail, status, retryable }` classifies every
failure; `contract_error()` maps kinds onto the shared `ContractError`
taxonomy (DESIGN.md 11.4):

| Kind | Typical cause | `ContractError` category | Retryable |
|---|---|---|---|
| `InvalidRequest` | local validation refused the request | `InvalidInput` | no |
| `Transport` | connection refused, DNS, IO | `BackendFailure` | yes |
| `Timeout` | configured connect/total timeout fired | `ResourceExhausted` | yes |
| `Cancelled` | cancellation token fired | `Cancelled` | no |
| `Http` | other non-2xx status | `BackendFailure` | per status |
| `Auth` | 401/403 | `BackendFailure` | no |
| `RateLimited` | 429 | `BackendFailure` | yes |
| `Server` | 5xx | `BackendFailure` | yes |
| `Malformed` | 2xx payload unparseable or wrong shape | `BackendFailure` | no |
| `SchemaMismatch` | parsed content violates the local schema | `InvalidInput` | no |
| `Unsupported` | feature gated or endpoint-rejected | `MissingCapability` | no |
| `Internal` | adapter fault (e.g. worker spawn failure) | `InternalFault` | no |

Error-envelope messages are extracted from endpoint error bodies,
truncated, and passed through the credential scrubber (section 8)
before being stored in `detail`.

## 7. Configuration and environment

`ProviderConfig::new(base_url, model)` validates: plain-HTTP URL with a
host (`https://` is rejected at validation with a structured error —
LM-011 is *local* transport; authenticated remote transport is DESIGN.md
13.3 worker territory, a later assignment), and a token-shaped model
identifier. Builder methods set the API key, timeouts (both positive,
total ≥ connect), image size cap, capability declarations, context
limit and accepted image formats.

`ProviderConfig::from_env()` reads:

| Variable | Required | Meaning |
|---|---|---|
| `LIBREMODELOR_PROVIDER_BASE_URL` | yes | endpoint base URL, e.g. `http://127.0.0.1:1234/v1` |
| `LIBREMODELOR_PROVIDER_MODEL` | yes | model identifier |
| `LIBREMODELOR_PROVIDER_API_KEY` | no | bearer credential (empty = unset) |
| `LIBREMODELOR_PROVIDER_CONNECT_TIMEOUT_SECS` | no | connect timeout (default 5) |
| `LIBREMODELOR_PROVIDER_TOTAL_TIMEOUT_SECS` | no | total timeout (default 120) |

Capability declarations are programmatic only — environment variables
carry transport settings, not capability claims.

## 8. Secrets and redaction

- The API key is read only from the environment (table above) or passed
  programmatically; it is wrapped in a `Secret` newtype with **no
  `Serialize` impl** whose `Debug` and `Display` print `[REDACTED]`.
  `ProviderConfig`'s derived `Debug` therefore cannot leak the key.
- On the wire the key is sent only as an `Authorization: Bearer` header.
- Every wire-derived string embedded in failures, probe details or logs
  passes through a redaction scrubber: the configured key (and common
  `sk-`-style token shapes) is replaced with `[REDACTED]`, and details
  are length-truncated. Tests prove a server that echoes the key in an
  error body produces a clean failure detail.
- Credentials never enter project files, fixtures or committed test
  data (assignment: "Never record credentials or private endpoint
  secrets"); the live smoke test takes its configuration entirely from
  environment variables.

## 9. Timeouts, cancellation and versioning

- **Timeouts** are enforced by the HTTP client (connect and total/global)
  and surface as retryable `Timeout` failures.
- **Cancellation** reuses `core::backend::CancellationToken`. The token
  is checked before the request (a pre-cancelled request sends nothing);
  mid-flight, the exchange runs on a short-lived worker thread and the
  caller polls a channel, so a fired token yields `Cancelled` promptly.
  The detached worker is bounded by the total timeout; per DESIGN.md
  13.3 ("Report processes that could not be stopped") this is honestly
  documented: an in-flight HTTP connection cannot always be aborted
  mid-read, but the caller is never blocked beyond the configured
  timeout.
- **Versioning.** Like LM-005's `PlannedAction`, provider types are
  in-memory service contracts (not persisted or exchanged documents
  under `docs/contract-compatibility.md` §1–3), so they carry no
  `contract_version` and need no standalone fixtures. The exchanged wire
  format is OpenAI's, defined by the endpoint and exercised by the mock
  server tests. If a later assignment persists provider exchanges,
  versioning is decided there.

## 10. Testing

- **Unit tests** (`crates/core/src/provider.rs`,
  `crates/providers/src/*`): contract validation, wire build/parse,
  config validation, redaction.
- **Mock-server integration tests** (`crates/providers/tests/
  openai_mock.rs`, LM-011 acceptance A1): a std-only `TcpListener` mock
  endpoint covering successful text/image/tool/structured flows with
  wire-shape assertions, malformed responses, timeouts, cancellation
  (pre-send and mid-flight), HTTP status classification, capability
  gating/downgrade, secret redaction and probe semantics.
- **Live smoke test** (`crates/providers/tests/live_smoke.rs`,
  acceptance A2): opt-in via `LIBREMODELOR_PROVIDER_LIVE=1`; inert
  (loud skip) otherwise. It runs a probe and one small completion
  against a real configured endpoint with credentials from the
  environment only.