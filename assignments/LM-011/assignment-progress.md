# LM-011 — Progress

**Status**  In progress — implementation complete and verified (all checks
green); the live endpoint smoke run (A002) is **blocked**: no
OpenAI-compatible endpoint is configured in this environment. Per the
completion rule the assignment stays incomplete until the live run
executes or the owner waives it.

## Baseline

HEAD `05bc383` (= `origin/main`, LM-010 register close-out), clean tree, 262
workspace tests passing. Date 2026-12-28.

Dependency LM-005 (CLI and run state machine) is complete, pushed and CI-green;
LM-006…LM-010 also complete. Environment: **no local OpenAI-compatible
inference endpoint is configured** — `127.0.0.1` ports 1234/8080/11434/5000/8000
all refuse connections and no provider environment variables are set (checked
with curl + `env`). The opt-in live smoke test (acceptance A2) can therefore be
provided and its skip path exercised, but a **live provider run is blocked** in
this environment; recorded per the assignment's verification rules and the
completion rule ("If a required live test cannot run, record the remaining
blocker"). Cargo has crates.io access (verified with a scratch project).

## Objective

Deliver the M2 provider layer (DESIGN.md 5, 13): define provider requests,
responses, capability descriptors and structured failures; implement a
configurable local OpenAI-compatible endpoint adapter with model identifier,
timeouts, cancellation and secret handling; support text and image request
payloads and validated structured responses where the endpoint supports them;
probe or explicitly verify capabilities and treat unsupported vision or tool
features as unavailable. Scope boundary (verbatim): "No dependency on Qwen4 or
any hosted service. Live tests require a configured endpoint."

## Design decisions (routine choices within DESIGN.md 3.4, 5.2, 13; ADR 0001/0002/0005)

1. **Contract home — `crates/core/src/provider.rs`.** The provider contract is
   a shared domain contract (LM-012 vision service and LM-013 planning will
   depend on it, not on a specific adapter), exactly like the backend contract
   in `core::backend` (ADR 0005). It defines: normalized request (roles, text
   and image parts, tool schemas, generation limits — DESIGN.md 5.2 "Normalize
   requests into roles, text, image references, tool schemas, and generation
   limits"), normalized response (text, tool calls, finish reason, usage),
   capability descriptors with an explicit state machine, structured failures
   (`ProviderFailure` with kinds, mapped onto the single `ContractError`
   taxonomy of DESIGN.md 11.4), the capability probe report, and the
   `ProviderAdapter` trait (discovery/capabilities, probe, complete with a
   `CancellationToken`).
2. **Adapter home — new `crates/providers`** (package `libremodeler-providers`)
   holding the OpenAI-compatible implementation and keeping "provider-specific
   wire formats … in adapters" (DESIGN.md 5.2). DESIGN.md 3.4 lists
   `providers/` separately from `backends/`, and the dependency profile
   diverges (HTTP transport vs Blender process launching), which is the ADR
   0001 bar for a new crate. Recorded in ADR 0006.
3. **HTTP transport — `ureq` 3.6, synchronous, `default-features = false` +
   `json`.** No async runtime (DESIGN.md 3.3: "The design does not require a
   particular async runtime"). TLS features are excluded: LM-011 is *local*
   transport; `https://` endpoints are rejected at configuration validation
   with a structured error (remote/authenticated transport is DESIGN.md 13.3
   worker territory, a later assignment). `base64` 0.23 is added for image
   data-URL encoding — the same version ureq itself depends on, so no new tree
   weight. License review: ureq MIT/Apache-2.0, base64 Apache-2.0/MIT; both
   pure-Rust-compatible, Linux+Windows supported; recorded in ADR 0006 and
   `Cargo.lock`.
4. **Timeouts and cancellation — reuse `core::backend::CancellationToken`.**
   `ProviderConfig` carries connect and total (global) timeouts enforced by the
   HTTP client (`timeout_connect`, `timeout_global`). Cancellation is checked
   before the request and *during* the wait: the exchange runs on a short-lived
   worker thread and the caller polls a channel, so a token fired mid-flight
   yields a structured `Cancelled` failure immediately. The detached worker is
   bounded by the total timeout (it cannot leak past it); per DESIGN.md 13.3
   this is honestly documented as a connection that could not be stopped
   mid-read. Tests cover pre-cancelled (server observes no request) and
   mid-flight cancellation (server delays).
5. **Capabilities — explicit state machine `Unavailable` / `Configured` /
   `Verified`** (acceptance A3: "differences between configured and verified
   capabilities"). Config declares expectations (`Configured`); undeclared
   features start `Unavailable` ("Protocol compatibility alone does not
   guarantee vision or structured tool calls", DESIGN.md 5.2). `probe()` runs
   an explicit baseline inference request (fatal on failure) plus one minimal
   request per configured feature capability, upgrading to `Verified` or
   downgrading to `Unavailable` with a recorded reason. `complete()` refuses
   requests needing a `Unavailable` capability with
   `MissingCapability`, and self-heals: runtime evidence that the endpoint
   rejects a feature (e.g. "model does not support images") downgrades the
   cached state to `Unavailable` and reports the structured failure.
6. **Validated structured responses — local schema validation always.**
   `ResponseSchema`/`SchemaField` (recursive: boolean/integer/number/string/
   array/object, required flags, enum values, numeric bounds; bounded depth
   during validation) is requested from the endpoint via `response_format:
   json_schema` where supported, and the returned content is parsed and
   validated **locally regardless** ("Validate every returned operation
   against the local schema even if the provider claims to enforce it",
   DESIGN.md 5.2). Tool-call arguments are validated against the offered
   tool's parameter schema; unknown tool names are malformed responses.
   Schemas are flat-or-recursive descriptors built in code — the wire JSON
   Schema is generated by the adapter.
7. **Secret handling — environment-only credentials, fail-closed types.**
   The API key is read only from `LIBREMODELOR_PROVIDER_API_KEY` (optional —
   many local servers need no auth) or passed programmatically; it is wrapped
   in a `Secret` newtype that has no `Serialize` impl and whose `Debug`/
   `Display` print `[REDACTED]`. Every wire-derived string embedded in
   failures, logs or probe records passes through a `redact()` scrubber.
   Credentials never enter project files, fixtures or committed test data
   (assignment: "Never record credentials or private endpoint secrets").
8. **Provider types are internal service contracts.** Like LM-005's
   `PlannedAction`, they are in-memory service types (not persisted or
   exchanged documents under `docs/contract-compatibility.md` §1–3), so they
   carry no `contract_version` and need no standalone fixtures; the exchanged
   wire format is OpenAI's, defined by the endpoint, and exercised by the mock
   server tests. §7 ("What is not versioned") is the precedent. If a later
   assignment persists provider exchanges, versioning is decided there.
9. **Image payloads.** `ProviderImage { media_type, data }` with validation
   (non-empty, known raster type png/jpeg/gif/webp per DESIGN.md 6.1, size cap
   default 10 MiB, configurable — DESIGN.md 13.3 "Limit request sizes"). The
   adapter encodes `data:<mime>;base64,<…>` for the wire. No remote image URL
   fetching (local transport scope; avoids SSRF surface).
10. **No CLI surface in this assignment.** LM-011 delivers the contract,
    adapter, tests and docs; provider CLI commands and the agent loop arrive
    with LM-012/LM-013 (their dependencies name LM-011). Config is
    programmatic (`ProviderConfig`) plus documented `from_env()` variables.

## Requirements register

| ID | Assignment section | Requirement / case | Verification method | Expected | Actual | Evidence | Status |
|---|---|---|---|---|---|---|---|
| R001 | Requirements | Define provider requests, responses, capability descriptors and structured failures | Core unit tests + inspection | `crates/core/src/provider.rs`: normalized request (roles, text/image parts, tool schemas, generation limits), response (text, tool calls, finish reason, usage), `ProviderCapabilities` + state machine, `ProviderFailure` kinds mapped to `ContractError`, `ProviderAdapter` trait; all types validated, serializable, tested | Delivered: `ProviderRequest`/`ProviderMessage`/`ContentPart`/`ProviderImage` (validated), `GenerationLimits`, `ResponseSchema`/`SchemaField` (strict recursive validation), `ToolSchema`, `ProviderResponse`/`ProviderToolCall`/`FinishReason`/`ProviderUsage`, `CapabilityState`+`ProviderCapabilities`, `ProviderFailure` (12 kinds → `ContractError` mapping), `ProviderDescriptor`, probe types, `ProviderAdapter` trait; 137 core lib tests pass | `02-test-workspace.log` (core: 137 passed); inspection of `crates/core/src/provider.rs` | COMPLETE |
| R002 | Requirements | Implement configurable endpoint, model identifier, timeouts, cancellation and secret handling | Unit + mock-server integration tests | `ProviderConfig` (http-only base URL validation, model id, connect/total timeouts); `CancellationToken` pre-request + mid-flight; `Secret` redaction (Debug/Display/no Serialize) + `redact()` on wire-derived detail; env-only credentials | Delivered in `crates/providers`: `ProviderConfig` (http-only URL + token model validation, positive timeouts with total ≥ connect, image cap), `Secret` newtype (redacted `Debug`/`Display`, no `Serialize`; config `Debug` cannot leak), redaction scrubber + truncation on all wire-derived detail, `from_env()` credentials, `CancellationToken` checked pre-request and mid-flight (worker thread + channel poll) | `02-test-workspace.log` (providers lib: 34 passed; openai_mock: 21 passed incl. redaction + cancellation tests); `06-scope-boundary.log` | COMPLETE |
| R003 | Requirements | Support text and image request payloads and validated structured responses where the endpoint supports them | Mock-server integration tests | Text and image (`data:` URL) payloads on the wire; `response_format: json_schema` request; local schema validation of structured content (SchemaMismatch on violation); tool-call arguments validated against offered schemas; unknown tool = malformed | Delivered: text + image parts encoded as `data:<mime>;base64,…` (payload round-trip asserted on the wire); tools advertised as function tools; tool-result round-trip with correlation id; `response_format: json_schema` (strict) request; returned content parsed and schema-validated locally regardless of endpoint claims (`SchemaMismatch` on violation); tool arguments validated against the offered schema; unknown tool name and invalid arguments JSON → `Malformed` | `02-test-workspace.log` (openai_mock: `text_completion_success_and_wire_shape`, `image_request_sends_data_url`, `tool_call_flow_and_result_round_trip`, `structured_output_request_shape`, `malformed_response_bodies`, `tool_call_protocol_errors`) | COMPLETE |
| R004 | Requirements | Probe or explicitly verify capabilities; treat unsupported vision or tool features as unavailable | Mock-server integration tests | `probe()` baseline + per-feature verification (Verified/Unavailable + reason); `complete()` gates on capability state (MissingCapability); runtime unsupported evidence downgrades cached state | Delivered: `probe()` runs baseline (fatal on failure) + one minimal request per declared feature; outcomes Verified/Unavailable/Configured-inconclusive with reasons, applied to the cached descriptor; `complete()` refuses `Unavailable`-feature requests pre-send with `Unsupported` (→ `MissingCapability`), zero network requests; runtime negation evidence downgrades cached state and carries the triggering status; negation about an unused feature is ignored | `02-test-workspace.log` (openai_mock: `undeclared_capabilities_fail_before_sending`, `unsupported_response_downgrades_cached_capability`, `evidence_about_an_unused_feature_does_not_downgrade`, 6 probe tests) | COMPLETE |
| R005 | Scope boundaries | No dependency on Qwen4 or any hosted service; live tests require a configured endpoint | Inspection + grep | No vendor/model names in code or fixtures; generic OpenAI-compatible client; live test gated behind opt-in env var | Verified: grep for qwen/anthropic/claude/gemini/llama/mistral/gpt- over `crates/`, `tools/`, `fixtures/` returns no matches; dependencies are generic `ureq` + `base64` only (no vendor SDK); `https://` appears only in the config validation rejection and its test (no hardcoded remote endpoint); live test gated on `LIBREMODELOR_PROVIDER_LIVE=1` | `06-scope-boundary.log` | COMPLETE |
| A001 | Acceptance criteria | Use a mock HTTP server to test successful, malformed, timeout and unsupported responses | Integration tests with in-test mock server | `crates/providers/tests/` mock server (std::net, scripted behaviors) covering: success (text/image/tools/structured/chunked), malformed (bad JSON, wrong shape, schema mismatch), timeout, unsupported (vision/tool rejection, error envelopes, status mapping), cancellation, secret never in errors | Delivered: `tests/common/mod.rs` (std-only `TcpListener` mock: scripted status/body/delay, request capture) + `tests/openai_mock.rs` (21 tests): success flows with wire-shape assertions; malformed (bad JSON, wrong shape, empty choices, wrong content type, bad arguments JSON, unknown tool, schema violation); timeout (slow server + short total timeout, retryable); unsupported (gating, downgrade, unused-feature evidence); status classes 400/401/403/404/429/500/503 with kind+retryable+status assertions; cancellation (pre-cancelled: 0 requests; mid-flight: prompt `Cancelled`); secret redaction (server echoes key in 500 body → detail clean + `[REDACTED]`; `Authorization: Bearer` asserted); probe semantics (all-verified, rejected, inconclusive, accepted-but-not-exercised, baseline failure, determinism) | `02-test-workspace.log` (openai_mock: 21 passed, 0 failed) | COMPLETE |
| A002 | Acceptance criteria | Provide an opt-in live endpoint smoke test without committing credentials | Test provided; skip path exercised; live run blocked in this environment | `tests/live_smoke.rs` gated on `LIBREMODELOR_PROVIDER_LIVE=1` + endpoint env vars; unconfigured → loud skip, pass; configured → probe + inference assertions; all inputs from env, nothing committed | Test provided and skip path exercised (loud SKIP message, exit 0, no credentials anywhere in the repo or evidence). **LIVE RUN BLOCKED:** no OpenAI-compatible endpoint is configured in this environment — no `LIBREMODELOR_PROVIDER_*` variables set and ports 1234/8080/11434/5000/8000 all closed (re-probed during close-out). Exact reason recorded per the verification rules; per the completion rule the assignment remains incomplete until the live run executes or the owner waives it | `04-live-smoke-skip.log`; `05-live-blocker-env.log` | BLOCKED (live run) |
| A003 | Acceptance criteria | Document differences between configured and verified capabilities | Inspection | `docs/provider-contract.md` documents Unavailable/Configured/Verified semantics, probe behavior, gating and downgrade rules | Delivered: `docs/provider-contract.md` §3 (three-state table + state diagram; "Configuration declares expectations; only a probe can produce knowledge"), §4 probe semantics, §5 gating + runtime downgrade, §6 failure taxonomy, §7 env config, §8 secrets, §9 timeouts/cancellation/versioning | inspection of `docs/provider-contract.md` | COMPLETE |
| D001 | Verification | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `timeout`-wrapped `cargo test --workspace`, `python3 tools/verify_assignment_pack.py` pass | CLI | exit 0 each | All four exit 0 on the final tree: fmt clean; clippy clean (`-D warnings`); workspace tests 23 binaries, 0 failed (core 137, providers lib 34, openai_mock 21, live_smoke 1-skip); pack verifier "Pack valid: 34 assignments, ordered dependencies and design checksum" | `00-fmt.log`, `01-clippy.log`, `02-test-workspace.log`, `03-pack-verify.log` | COMPLETE |
| D002 | Deliverable | Evidence saved under `assignments/LM-011/evidence/`; no credentials recorded | Inspection | Numbered logs + targeted logs, git-ignored per repo convention; no secrets in any artifact | 7 evidence logs, each ending `exit=0`; grep over the evidence dir for credential-like strings (`sk-`, `Bearer`, `API_KEY=`) returns nothing; evidence dir is git-ignored (`.gitignore` lines 34–36; only `.gitkeep` tracked) | grep check run during close-out (inline, clean); `git check-ignore` convention | COMPLETE |
| D003 | Deliverable | `assignment-progress.md` updated; work committed and pushed; CI checked | Inspection | Register maintained throughout; commits pushed to `origin/main` (authorized); CI green on implementation SHA | Register maintained throughout and finalized at close-out. Implementation commit `907752f` pushed to `origin/main`; CI run 52450358978 (headSha `907752fe53686e8c64ca898bd6bdd3b72643cc2b`) completed **success** (Lint ✓, Build ✓, Test ✓). This register-update commit follows | `07-ci.log`; `gh run view 52450358978` | COMPLETE |

## Work sequence

- [x] Read `DESIGN.md` (5, 13), `AGENTS.md`, this assignment; inspect existing
      code (core backend contract, registry schemas, error taxonomy), ADRs
      0001/0002/0005, contract-compatibility rules, CI workflow; probe for a
      local endpoint (none found — recorded above).
- [x] Write this register (In progress) with plan and requirement rows.
- [x] Core: `crates/core/src/provider.rs` (contract types, trait, schema
      validation, failure mapping) + unit tests + lib.rs export.
- [x] New crate `crates/providers`: config + secret, wire format, transport
      (ureq, timeouts, cancellation, redaction), OpenAI-compatible adapter
      (request build, response parse, probe, capability state) + unit tests.
- [x] Mock HTTP server harness + integration tests (success/malformed/timeout/
      unsupported/cancellation/secrets) + opt-in live smoke test.
- [x] Docs: `docs/provider-contract.md`, ADR 0006 (providers crate + HTTP
      dependency decision).
- [x] Run fmt/clippy/test + assignment-pack verifier; capture evidence `00`…`06`.
- [ ] Resolve the live-smoke blocker (configured endpoint or owner decision);
      then close the register (Complete) with CI run ids; two-commit
      close-out; stop.

## Decisions and limitations

Decision record: the ten design decisions are listed above; the crate
placement and HTTP transport choices are additionally recorded in
`docs/adr/0006-providers-crate.md` and the contract behavior in
`docs/provider-contract.md`.

Limitations (honest scope of what was verified):

1. **Live endpoint smoke run not executed** (the only open item): no
   OpenAI-compatible endpoint exists in this environment (see Baseline and
   `05-live-blocker-env.log`). The opt-in test is provided and its skip path
   is exercised; the configured path is covered by the mock-server suite but
   not by a real endpoint. Per the completion rule the assignment is left
   incomplete on this basis.
2. **Mid-flight cancellation is cooperative at the caller level.** The
   exchange runs on a detached worker bounded by the total timeout; a fired
   token makes `complete()` return `Cancelled` promptly, but an in-flight
   HTTP connection may continue reading until the timeout bounds it
   (DESIGN.md 13.3: "Report processes that could not be stopped").
3. **Response body cap.** `ureq`'s `read_to_string` caps bodies at 10 MiB;
   larger 2xx payloads surface as retryable `Transport` failures rather than
   partial parses.
4. **Streaming is never available.** No adapter implements it; the capability
   state is hardcoded `Unavailable` (descriptor field exists for the
   DESIGN.md 5.2 enumeration).
5. **`https://` endpoints are rejected at configuration validation** by
   design (LM-011 is local transport); authenticated remote transport is
   DESIGN.md 13.3 worker territory, a later assignment.
6. **Probe-inconclusive outcomes leave capabilities `Configured`** (not
   verified, not disproven) by design: transport/rate-limit/server errors
   during a probe are not evidence about the feature itself.
7. **Windows is unverified for this crate** like the rest of the workspace;
   ureq/base64 are pure-Rust with no C build under the chosen features, so
   no new platform risk is introduced, but no Windows run was performed.

## Handoff

Read `assignment.md` and this register. Everything except the live endpoint
smoke run is delivered and verified (register rows R001–R005, A001, A003,
D001–D003 COMPLETE; evidence `00`–`07`; CI run 52450358978 green on
implementation SHA `907752f`). The remaining blocker is A002's
live run: it needs a configured OpenAI-compatible endpoint
(`LIBREMODELOR_PROVIDER_BASE_URL` / `..._MODEL`, optionally `..._API_KEY`)
and `LIBREMODELOR_PROVIDER_LIVE=1`, or an explicit owner waiver. LM-012
depends on LM-011 and must not start until this register is closed. Do not
start LM-012 without an explicit instruction.