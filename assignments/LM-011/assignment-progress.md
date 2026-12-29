# LM-011 — Progress

**Status**  Complete

All requirements and acceptance criteria have evidence (register below).
The live endpoint smoke run (A002) executed successfully on 2026-12-29
against the owner-provided local endpoint; the earlier environment blocker
was resolved by the owner supplying the endpoint (see A002 and Baseline).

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

**Resolution (2026-12-29):** the owner provided a local OpenAI-compatible
endpoint (`http://192.168.10.25:8091/v1`, model `qwen4-35b-strata`, no API key
required) for the live run. The smoke test executed successfully — see A002 and
evidence `08`/`09`. Endpoint configuration lives only in runtime environment
variables and these records, never in committed source (the adapter is generic;
R005 grep remains clean).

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
| A002 | Acceptance criteria | Provide an opt-in live endpoint smoke test without committing credentials | Test provided; skip path exercised; live run against owner-provided endpoint | `tests/live_smoke.rs` gated on `LIBREMODELOR_PROVIDER_LIVE=1` + endpoint env vars; unconfigured → loud skip, pass; configured → probe + inference assertions; all inputs from env, nothing committed | Test provided; skip path exercised (loud SKIP, exit 0, no credentials). **Live run executed 2026-12-29** against the owner-provided local endpoint `http://192.168.10.25:8091/v1` (model `qwen4-35b-strata`; no API key needed; configuration via env vars only, never committed). First run passed but exposed a weak check: the endpoint serves a reasoning model, and the 16-token budget truncated mid-`reasoning_content` (`finish=Length`, empty content). The smoke test was hardened (64-token budget matching the probe's, plus a non-empty-content assertion) and re-run: baseline probe **Verified** ("endpoint generated a completion (2 chars)"), completion **`finish=Stop`, content `"ok"`**, model echoed, exit 0. Both runs recorded | `04-live-smoke-skip.log`, `05-live-blocker-env.log` (pre-resolution), `08-live-smoke.log` (first run), `09-live-smoke-final.log` (hardened run) | COMPLETE |
| A003 | Acceptance criteria | Document differences between configured and verified capabilities | Inspection | `docs/provider-contract.md` documents Unavailable/Configured/Verified semantics, probe behavior, gating and downgrade rules | Delivered: `docs/provider-contract.md` §3 (three-state table + state diagram; "Configuration declares expectations; only a probe can produce knowledge"), §4 probe semantics, §5 gating + runtime downgrade, §6 failure taxonomy, §7 env config, §8 secrets, §9 timeouts/cancellation/versioning | inspection of `docs/provider-contract.md` | COMPLETE |
| D001 | Verification | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `timeout`-wrapped `cargo test --workspace`, `python3 tools/verify_assignment_pack.py` pass | CLI | exit 0 each | All four exit 0 on the final tree: fmt clean; clippy clean (`-D warnings`); workspace tests 23 binaries, 0 failed (core 137, providers lib 34, openai_mock 21, live_smoke 1-skip); pack verifier "Pack valid: 34 assignments, ordered dependencies and design checksum" | `00-fmt.log`, `01-clippy.log`, `02-test-workspace.log`, `03-pack-verify.log` | COMPLETE |
| D002 | Deliverable | Evidence saved under `assignments/LM-011/evidence/`; no credentials recorded | Inspection | Numbered logs + targeted logs, git-ignored per repo convention; no secrets in any artifact | 10 evidence logs (`00`–`09`), each ending `exit=0`; grep over the evidence dir for credential-like strings (`sk-`, `Bearer`, `API_KEY=`) returns nothing; evidence dir is git-ignored (`.gitignore` lines 34–36; only `.gitkeep` tracked). Endpoint URL/model appear only in runtime env vars, the register (owner-directed record) and git-ignored evidence — never in source | grep check re-run over final evidence (inline, clean); `git check-ignore` convention | COMPLETE |
| D003 | Deliverable | `assignment-progress.md` updated; work committed and pushed; CI checked | Inspection | Register maintained throughout; commits pushed to `origin/main` (authorized); CI green on implementation SHA | Register maintained throughout and finalized at close-out. Implementation commit `907752f` pushed; CI run 52450358978 (headSha `907752fe53686e8c64ca898bd6bdd3b72643cc2b`) **success** (Lint ✓, Build ✓, Test ✓). Close-out commit (this register + hardened `live_smoke.rs` from the live-run finding; all gates re-run on the final tree, evidence `00`–`03` regenerated) pushed after; its CI run verified green before reporting (`07-ci.log`) | `07-ci.log`; `gh run view 52450358978` | COMPLETE |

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
- [x] Resolve the live-smoke blocker: the owner provided a local endpoint
      (2026-12-29); the smoke test ran successfully (evidence `08`/`09`) after
      hardening its token budget for reasoning models. Register closed
      (Complete) with CI run ids; two-commit close-out done; stop.

## Decisions and limitations

Decision record: the ten design decisions are listed above; the crate
placement and HTTP transport choices are additionally recorded in
`docs/adr/0006-providers-crate.md` and the contract behavior in
`docs/provider-contract.md`.

Limitations (honest scope of what was verified):

1. **Live verification covers the baseline path only.** The live smoke run
   exercised probe (baseline Verified) and one small text completion against
   the owner-provided endpoint; the image/tool/structured probe paths are
   covered by the mock-server suite (21 tests) but not against a real
   endpoint with those features declared. Feature probing against a real
   multimodal endpoint remains future work.
2. **Reasoning-model token budgets.** The first live run showed that a
   reasoning endpoint can exhaust a small `max_tokens` budget on
   `reasoning_content` before emitting visible content (`finish=Length`,
   empty text). The smoke test now uses a 64-token budget (matching the
   probe) and asserts non-empty content; callers choosing small budgets
   should be aware of this behavior. The wire parser ignores unknown
   fields such as `reasoning_content` (lenient, per contract).
3. **Mid-flight cancellation is cooperative at the caller level.** The
   exchange runs on a detached worker bounded by the total timeout; a fired
   token makes `complete()` return `Cancelled` promptly, but an in-flight
   HTTP connection may continue reading until the timeout bounds it
   (DESIGN.md 13.3: "Report processes that could not be stopped").
4. **Response body cap.** `ureq`'s `read_to_string` caps bodies at 10 MiB;
   larger 2xx payloads surface as retryable `Transport` failures rather than
   partial parses.
5. **Streaming is never available.** No adapter implements it; the capability
   state is hardcoded `Unavailable` (descriptor field exists for the
   DESIGN.md 5.2 enumeration).
6. **`https://` endpoints are rejected at configuration validation** by
   design (LM-011 is local transport); authenticated remote transport is
   DESIGN.md 13.3 worker territory, a later assignment.
7. **Probe-inconclusive outcomes leave capabilities `Configured`** (not
   verified, not disproven) by design: transport/rate-limit/server errors
   during a probe are not evidence about the feature itself.
8. **Windows is unverified for this crate** like the rest of the workspace;
   ureq/base64 are pure-Rust with no C build under the chosen features, so
   no new platform risk is introduced, but no Windows run was performed.

## Handoff

Read `assignment.md` and this register. LM-011 is **Complete**: every
requirement and acceptance criterion has evidence (rows R001–R005,
A001–A003, D001–D003), evidence `00`–`09` is under `evidence/`, and CI was
green on the implementation SHA (`907752f`, run 52450358978) and the
close-out commits. The next eligible assignment is LM-012 (vision service,
depends on LM-011) — do not start it without an explicit instruction.