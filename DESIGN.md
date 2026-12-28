# LibreModeler — Master Design

**Status:** Draft for architectural review  
**Revision:** 0.1  
**Date:** 2026-12-28  
**Target platforms:** Linux and Windows  
**Initial modeling backend:** Blender  
**Primary implementation language:** Rust

## 1. Purpose and scope

LibreModeler is a standalone, local-first, vision-enabled application for creating, editing, inspecting, validating, and exporting 3D models and animations. It coordinates AI models and modeling engines, maintains project state, and uses visual and geometric evidence to guide iterative work.

The long-term scope includes hard-surface and organic modeling, materials and textures, rigging, animation, and interoperable asset delivery. Blender is the first backend. The architecture must allow other modeling and CAD engines to be added as their capabilities are needed.

A user should be able to provide a description, reference images or drawings, known dimensions, and output requirements. LibreModeler should plan the work, execute supported operations, inspect the result, correct problems within a defined budget, and report what was achieved and what remains uncertain.

### 1.1 Intended users

- A solo creator using local AI and Blender to produce assets.
- A technical artist or CAD user who needs repeatable operations and measurable results.
- A developer adding an engine adapter or integrating the application into a larger asset pipeline.

### 1.2 Goals

1. Create previously unseen assets by composing general modeling operations and constraints.
2. Make visual inspection and geometric checks part of the task loop.
3. Work with interchangeable AI providers and modeling backends.
4. Run without OpenCode or a hosted AI service at runtime when suitable local components are available.
5. Preserve editable project files, provenance, checkpoints, and evidence.
6. Support Linux and Windows with shared core behavior.
7. Scale from CPU-assisted local inference to more capable hardware and optional remote workers.

### 1.3 Initial boundaries

The first usable release focuses on a bounded hard-surface workflow in Blender. It does not promise arbitrary single-image reconstruction, production-ready character animation, or engineering-certified CAD output. Those are distinct capabilities with separate acceptance criteria.

LibreModeler is not a replacement for Blender's interactive editor. Users may open its output in Blender for manual work. External edits must be detected or explicitly re-imported before automated work resumes.

## 2. Design principles

- **Quality first.** Prefer validated outputs and clear failure reports over speed or an unsupported claim of success.
- **Local first.** Support local inference, local files, and local Blender execution. Remote services require explicit configuration and consent.
- **Evidence driven.** A successful command is insufficient. Assess relevant geometry, rendered views, and requested deliverables.
- **Composable operations.** Provide reusable operations with documented contracts. Support new combinations and backend extensions.
- **Recoverable work.** Save plans, outputs, decisions, and checkpoints so interrupted tasks can resume safely.
- **Explicit uncertainty.** Distinguish measured facts, inferred features, user instructions, and unresolved assumptions.
- **Portable core.** Keep OS and engine integration at boundaries. Test behavior on both target platforms before claiming release support.
- **Incremental delivery.** Build a useful vertical slice early, then expand based on measured results.

## 3. System architecture

### 3.1 Components

| Component | Responsibility |
|---|---|
| Application core | Project lifecycle, task execution, policy, budgets, cancellation, and events |
| Agent orchestration | Planning, tool selection, structured responses, correction decisions, and model context |
| AI provider interface | Capability discovery, inference requests, image input, structured output, and cancellation |
| Vision service | Reference and render inspection, observations, uncertainty, and image provenance |
| Operation registry | Typed modeling operations, schemas, preconditions, and result contracts |
| Backend adapters | Engine capability discovery, execution, native files, inspection, rendering, and export |
| Validation service | Numerical, structural, visual, and deliverable checks with evidence |
| Project store | Manifest, assets, revisions, checkpoints, run history, and migration |
| Interfaces | CLI, TUI, and desktop GUI over the same application services |

The core owns workflow state. An AI response is a proposal until validated and accepted by the core. A backend performs operations and reports results. Interfaces submit commands and subscribe to events through application services.

### 3.2 Runtime boundaries

LibreModeler is a standalone program. OpenCode and Qwen4 may be used to develop it. OpenCode is not a runtime dependency. The runtime integrates model providers through its own interfaces.

The initial Blender adapter runs Blender in background mode with a controlled Python bridge using `bpy`. Prefer a separate process for each bounded job initially. A persistent worker may be added when measurements justify it and isolation, cancellation, and cleanup are specified.

### 3.3 Rust and integration languages

Use Rust for the application core, orchestration, typed contracts, persistence coordination, and interface services. Use Python for the Blender bridge where required by Blender's API. Future adapters may use the language required by their engine.

Keep UI, process launching, paths, and network transport behind interfaces. Choose crate versions during implementation, record them in the lockfile, and review licenses and platform support. The design does not require a particular async runtime or GUI library.

### 3.4 Suggested source organization

The exact crate split may change during implementation. Preserve these responsibility boundaries.

```text
LibreModeler/
  DESIGN.md
  AGENTS.md
  Cargo.toml
  crates/
    core/                 application services and domain types
    orchestration/        agent workflow and context
    providers/            AI provider adapters
    vision/               visual inspection contracts
    operations/           operation registry and schemas
    backends/             backend contracts and adapter integration
    project-store/        persistence and migrations
    cli/                  command-line entry point
    tui/                  terminal interface
    gui/                  desktop interface
  adapters/
    blender/              Python bridge and adapter tests
  schemas/                versioned external contracts
  fixtures/              original test assets and references
  tests/                 integration and end-to-end tests
  docs/                  user and developer documentation
  assignments/           development assignments and progress
```

Avoid splitting crates solely to match this example. Dependencies should point toward shared domain contracts, and core code must not depend on a UI or Blender implementation.

### 3.5 Agent execution lifecycle

Use a bounded state machine for task execution. A run starts in a prepared state after input validation. It moves through planning, execution, inspection, and evaluation. Evaluation can lead to another correction cycle, completion, a request for user input, or an incomplete result. Cancellation and failure preserve the last verified checkpoint.

The core owns transitions and validates model proposals. The model cannot directly mark a task complete or bypass a mandatory check. A user decision can resolve an ambiguity or change a requirement, with the change recorded in the run history.

Each action has a run ID, action ID, expected input revision, operation version, and validated arguments. Record the result and resulting revision before scheduling dependent actions. Reject stale revisions. A retry must check whether the action already completed and whether repeating it is safe.

Expose structured events for state changes, tool results, findings, budget use, and requests for user decisions. Interfaces may subscribe to these events or query persisted status. Keep a bounded history for inference while retaining the full audit record on disk.

A single planning agent is sufficient for the first release. Additional model roles may be introduced through the same contracts when evaluations show a benefit. The workflow must also support deterministic execution without an AI planner for testing and explicitly requested manual operations.

## 4. Platforms and deployment

Linux and Windows are official targets. Linux-first implementation is acceptable. Windows release readiness requires actual Windows testing and documented results. Until then, mark Windows support as planned or unverified for the affected release.

Use platform-native path handling, argument arrays for process execution, configurable executable locations, and OS-appropriate process termination. Do not assume Bash, PowerShell, a particular home directory, or a fixed Blender installation path.

### 4.1 Resource configuration

Hardware is a deployment option. Discover available resources where practical and allow explicit overrides. Never enforce a fixed VRAM minimum across the entire application.

| Example profile | Intended use |
|---|---|
| CPU-assisted | CPU inference or offloading where supported, bounded render settings |
| 8 GB GPU | Initial user environment, configurable offload and context limits |
| 16–32 GB GPU | Larger resident models or higher render budgets |
| High-memory / multi-worker | Larger models or parallel work where supported |

Profiles are presets, not capability guarantees. Inference memory, context size, model quantization, render memory, and engine availability vary independently. Report unavailable capabilities and offer a supported configuration or a clear failure.

Resource controls include concurrency, timeouts, memory limits where enforceable, render resolution, inference token limits, and storage budgets. Detecting hardware must not silently change user settings. CPU-only operation is supported when the chosen model and backend support it.

### 4.2 Local and remote execution

The default deployment is a single machine. AI inference and Blender may run on different explicitly configured machines. Optional remote workers require authenticated communication, explicit endpoints, bounded jobs, and clear data-transfer behavior.

Do not require a remote controller, cloud account, Docker, or a particular GPU vendor. Remote transport and worker implementation can follow the local vertical slice. Never expose a worker publicly by default.

## 5. AI independence and minimum capabilities

LibreModeler must support model-independent provider contracts. Qwen4 is an initial candidate for evaluation. No model name, parameter count, quantization, or API vendor defines the core interface.

### 5.1 Required capabilities

A complete autonomous modeling workflow requires:

1. **Planning and tool use.** A model must produce actionable plans and select supported operations using validated structured requests.
2. **Visual perception.** The workflow must inspect reference images and generated renders, with observations tied to the images and views used.
3. **Correction reasoning.** The workflow must use validation findings to propose bounded changes or explain why it cannot continue.

A native multimodal model can satisfy these requirements. A separate vision model can supply structured observations to a planning model. Both arrangements must support actual inspection of generated images during the task. Text-only descriptions supplied at startup do not satisfy the visual feedback requirement.

If visual perception is unavailable, allow explicit manual or deterministic operations where supported, clearly mark the session as lacking autonomous visual validation, and do not report full visual acceptance.

### 5.2 Provider contract

Providers expose capability discovery, inference, cancellation or timeout behavior, structured response support, and errors. Capabilities include image input, context limits, supported image formats, tool or schema support, and streaming where available.

Normalize requests into roles, text, image references, tool schemas, and generation limits. Keep provider-specific wire formats in adapters. Validate every returned operation against the local schema even if the provider claims to enforce it.

Initial integration may use a configurable local OpenAI-compatible endpoint. Discover or test capabilities with an explicit probe. Protocol compatibility alone does not guarantee vision or structured tool calls. Store credentials outside project files and redact them from logs.

### 5.3 Context management

Maintain a compact task state containing goals, constraints, current revision, relevant scene facts, recent findings, and pending actions. Include only the images and evidence needed for the current decision. Record what was supplied to each inference step.

When context limits approach, checkpoint and summarize with references to original evidence. Preserve authoritative user constraints separately from model-generated summaries. Resume by reloading persisted state and checking revision consistency.

## 6. Vision and reference interpretation

### 6.1 Inputs

Support descriptions and local reference files. The first implementation should accept common raster images and existing Blender files where supported by the adapter. Later work can add vector drawings, CAD files, image sets, and calibrated scans.

A reference record contains its ID, source, checksum, media type, dimensions, optional view label, coordinate or scale information, and user-provided notes. Record whether a dimension is explicit, inferred, or unknown. Preserve originals and create derived crops or annotations separately.

### 6.2 Spatial interpretation

Normalize available views into a documented coordinate convention. The core uses meters and a right-handed, Z-up coordinate system internally. Adapters convert units and axes explicitly and record conversions. Display units may differ. A drawing without scale cannot establish absolute dimensions.

Associate front, side, top, and perspective views with camera information where known. Treat unseen surfaces and occluded details as uncertain. Ask the user when conflicting references or consequential unknowns prevent a justified decision. Otherwise record assumptions and make them reversible.

### 6.3 Visual inspection

Render reproducible inspection views with recorded camera pose, projection, framing, lighting, resolution, and scene revision. Use orthographic views for dimension and silhouette comparisons when appropriate. Perspective views support shape and material review.

Vision observations should identify the reference and render IDs, relevant view or region, discrepancy, confidence or uncertainty, and suggested correction when available. Avoid treating a vision model's numeric confidence as a calibrated measurement.

Use deterministic image comparisons only when alignment, projection, and scale are known or documented. Do not compare unrelated views as if they were aligned. Geometry measurements take precedence for dimensional claims.

### 6.4 Feedback loop

1. Interpret inputs and record constraints and assumptions.
2. Plan a bounded set of operations.
3. Validate and execute against a specific project revision.
4. Measure geometry and render inspection views.
5. Compare evidence with requirements and references.
6. Accept, propose a correction, request clarification, or stop with findings.

Enforce a configurable iteration and resource budget. Preserve the best accepted revision. Repeated failure or lack of improvement must lead to a report and a recoverable stop.

## 7. Modeling capabilities and operations

### 7.1 Capability roadmap

| Area | Initial direction | Later expansion |
|---|---|---|
| Mesh modeling | Primitives, transforms, joins, selected modifiers, inspectable meshes | Topology editing, retopology, subdivision workflows |
| Hard surface | Dimensioned parts, bevels, booleans where supported, assemblies | Complex assemblies and constraint-driven workflows |
| Organic modeling | Define contracts and test fixtures as work begins | Sculpting, character and creature forms, deformation |
| Materials and UVs | Basic physically based materials and simple UV workflows | Texture sets, baking, advanced shading |
| Rigging | Define skeleton and binding contracts | Skinning, IK/FK, constraints, facial rigs |
| Animation | Define time and transform contracts | Keyframes, curves, motion editing and validation |
| CAD | Adapter contract and conversion metadata | Parametric features, constraints, precise solid workflows |

This roadmap expresses scope. Each feature requires a specific acceptance test before it is advertised as supported.

### 7.2 Operation registry

Expose small, composable operations with typed inputs and outputs. Examples include creating a mesh primitive, applying a transform, assigning a material, measuring bounds, and rendering a specified view. The model should be able to compose them into a new object.

An operation definition includes a stable name and version, description, input schema, output schema, capability requirements, preconditions, expected effects, and validation rules. State units and coordinate spaces for all measurements. Use stable object IDs instead of relying on display names.

An illustrative request, not a finalized wire schema, follows.

```json
{
  "operation": "mesh.create_cylinder",
  "version": 1,
  "arguments": {
    "radius_m": 0.03,
    "height_m": 0.012,
    "segments": 64,
    "object_id": "hub"
  }
}
```

Return structured results with affected IDs, resulting revision, measurements, warnings, errors, and evidence references. Validate inputs before execution. Reject unknown fields or operations according to the versioned schema. A rejected request must leave the project unchanged.

Prefer declarative operations over arbitrary generated code. Advanced extensions can introduce reviewed operations. Any future execution of model-generated scripts requires a separately authorized, restricted execution mode and explicit risk controls.

### 7.3 Plans and execution

Plans form ordered steps with dependencies, expected effects, validation checkpoints, and resource estimates where possible. The core checks permissions and capabilities before execution. Stop or replan when preconditions fail. Avoid unbounded tool loops.

Use transactions or staged revisions for changes. Validate staged output before promoting it to the current revision. If the backend cannot roll back a change, restore from the last checkpoint or mark the failed revision unusable. Preserve diagnostic evidence.

### 7.4 Scene and asset representation

Maintain a portable project manifest and a limited common representation of scene identity, transforms, object relationships, materials, and animation references. Backend-native data remains authoritative for features the common representation cannot express.

Record ownership of each artifact and its native source. Do not assume a lossless round trip through a generic mesh format. Record unsupported features and conversions, including lost constraints, modifier history, rig data, or material behavior.

## 8. Backend integration

### 8.1 Adapter contract

Each backend advertises its identity, version, supported operations, formats, resource needs, and known limitations. The core selects a backend based on requested capabilities and user configuration. Unsupported requests fail clearly or produce an explicit proposed alternative.

The contract covers:

- Health and version checks, executable discovery, and capability reporting.
- Loading or creating native workspaces and saving revisions.
- Executing supported operations with structured results.
- Inspecting geometry and scene state.
- Rendering views and returning artifacts with provenance.
- Exporting supported formats with conversion warnings.
- Cancellation, timeout, cleanup, and error reporting.

Support backend-specific operations through namespaced extensions with their own schemas. The core must be able to store and display their results without importing engine-specific code.

### 8.2 Blender first

The Blender adapter uses a configurable Blender executable and a versioned Python bridge. Run jobs in a project-specific working directory. Pass structured requests through files or a framed local protocol, with a separate structured result channel. Capture diagnostic output separately from protocol data.

Start with background execution and a supported Blender version selected during implementation. Document the tested version range. Do not infer compatibility from a successful launch alone. Bridge tests must exercise actual Blender operations.

Disable automatic execution of embedded scripts when loading untrusted files where supported. Treat .blend files, imported assets, and scripts as untrusted inputs. Configure import and export plugins explicitly and document limitations of isolation.

### 8.3 Future backends

CAD engines may expose solids, sketches, constraints, and feature histories that do not map directly to Blender meshes. Preserve their native documents and represent conversions as derived artifacts. A future CAD adapter must define units, tolerances, supported features, and export fidelity.

Use mock adapters and contract tests to validate the abstraction before implementing a second real backend. A mock does not establish compatibility with an unimplemented engine.

## 9. Materials, UVs, rigging and animation

### 9.1 Materials and textures

Represent material intent separately from backend-specific shader graphs. Start with base color, roughness, metallic, normal maps, and image references where supported. Track color space, texture paths, provenance, and missing resources.

Validate material assignments and UV availability for texture-based deliverables. Procedural shaders may require baking for export. Record bake settings and assess the result against the requested target.

Keep base geometry and material revisions independently traceable. For manufactured assets, support a clean base asset with later paint, markings, wear, and damage as separate stages.

### 9.2 Rigging

Rigging support includes skeleton hierarchy, rest pose, joint naming, constraints, skin binding, and inspection of deformation. Record coordinate spaces and units. Validate hierarchy consistency, weight normalization where applicable, and sampled deformation poses.

Anatomical quality and motion suitability require task-specific references and review. A valid skeleton alone does not establish that a character deforms well.

### 9.3 Animation

Represent frame rate, time range, channels, interpolation, and rig dependencies explicitly. Support initial keyframe animation before advanced motion editing. Inspect sampled poses and motion previews.

Validate timing, joint limits where defined, discontinuities, and target-specific export behavior. Where collision or foot contact matters, define measurable checks and their tolerances. Preserve editable animation data alongside exports.

## 10. Validation and quality assurance

### 10.1 Evidence types

| Evidence | Examples |
|---|---|
| Geometry | Bounds, dimensions, volume where meaningful, manifoldness, self-intersections |
| Scene | Object IDs, transforms, hierarchy, material assignments |
| Visual | Aligned silhouettes, reference comparisons, rendered views, region observations |
| Animation | Sampled poses, timing, deformation, curve checks |
| Deliverable | Export existence, re-import checks, units, missing dependencies |

Checks must state their applicability. An open surface need not be manifold in the same sense as a closed solid. Volume is not meaningful for every mesh. Record skipped checks and reasons.

### 10.2 Acceptance rules

Each task defines mandatory checks, tolerances, and optional quality indicators. The user can specify dimensions and tolerances. Defaults must be documented and tied to the task type. Avoid inventing precision when references lack scale.

For example, a dimensioned fixture might require a specified outer diameter within 0.1 mm, no non-finite coordinates, and a successful native save and reopen. That tolerance is an example, not a global default.

Report each check as pass, fail, skipped, or inconclusive with measured values and evidence. A required inconclusive check prevents an automatic pass. Visual similarity scores may assist comparison, but they cannot establish engineering accuracy by themselves.

### 10.3 Correction policy

Prioritize failed mandatory checks, then visual discrepancies. Propose a bounded change against a known revision and recheck affected requirements. Compare results to the previous accepted revision. Detect regressions, repeated actions, and lack of improvement.

Set limits on iterations, inference usage, elapsed time, and execution cost. On exhaustion, preserve the best accepted revision and report unresolved issues. If no revision meets requirements, mark the result incomplete.

### 10.4 Independent evaluation

Maintain original, licensed, or user-provided fixtures with known expectations. Include unseen test shapes and tasks to measure generalization beyond hardcoded examples. Record model, backend, settings, input hashes, and results.

Compare the guided workflow with a documented baseline under similar task and resource conditions. Report quality, completion rate, iterations, time, and intervention count. Avoid claiming improvement from a single successful example.

## 11. Project storage and recovery

### 11.1 Project contents

A project contains a versioned manifest, references, native backend files, derived assets, plans, run records, validation reports, and checkpoints. Use relative paths for portable content. Keep credentials and machine-specific executable paths outside the project.

Suggested layout

```text
project/
  project.json
  references/
  revisions/
  runs/
  exports/
  evidence/
```

The exact serialization format is a design implementation choice. Define a schema version, migration policy, and safe failure behavior before shipping. Preserve source artifacts and record derived file hashes.

### 11.2 Revisions and concurrency

Assign immutable revision IDs and record parent revisions, operations, backend versions, and artifact hashes. Save manifests atomically where the platform permits. Use a project lock or equivalent coordination to prevent conflicting writers.

An external edit changes the artifact hash. Prompt for explicit import or reconciliation before continuing from that file. Never silently overwrite an edited native asset. Export to new paths by default unless overwrite is authorized.

### 11.3 Run state

A run records its task, constraints, current step, plan, budget, accepted revision, pending actions, observations, and failures. Persist checkpoints before and after side effects. Distinguish an action that was requested from one confirmed complete.

After interruption, inspect persisted artifacts and operation IDs before retrying. Operations that cannot be safely repeated must require reconciliation or restoration. Resume from a verified checkpoint and retain the previous history.

### 11.4 Errors

Use structured error categories for invalid input, missing capability, backend failure, resource exhaustion, cancellation, and internal faults. Include actionable diagnostics and artifact references. Redact secrets and avoid embedding sensitive reference content in ordinary logs.

## 12. Interfaces and user experience

### 12.1 Shared application services

CLI, TUI, and GUI call the same core services. They share project formats, validation rules, and task state. Closing a monitoring interface should not corrupt an active run. Define process ownership and cancellation behavior explicitly.

### 12.2 CLI

Provide automation-friendly commands for project creation, capability inspection, task execution, status, cancellation, validation, and export. Define stable exit codes and machine-readable output. Send logs to a separate stream from structured command results.

Command names are provisional until the CLI contract is implemented. Example workflow

```text
libremodeler project init
libremodeler backend inspect blender
libremodeler task run --project <path> --task <file>
libremodeler run status --project <path> --run <id>
libremodeler project validate --project <path>
```

### 12.3 TUI

Provide a terminal view of task progress, current step, budget use, recent findings, and pending decisions. Support navigation to evidence paths and cancellation. The TUI is an early interface option after core CLI behavior is stable.

### 12.4 Desktop GUI

Provide project management, reference viewing, task setup, rendered previews, validation findings, and revision comparison. Support accessible keyboard navigation and readable error messages. A full 3D viewport can follow the initial GUI if the backend and rendering integration justify it.

Select GUI and TUI libraries through a small implementation evaluation. Rust libraries such as egui and Ratatui are candidates. Library selection must account for Linux and Windows packaging, accessibility, maintenance, and licensing.

### 12.5 User decisions

Allow users to approve consequential actions, resolve ambiguous references, change budgets, and inspect failed checks. Clearly distinguish automatic decisions from user decisions. The user can stop a task and retain recoverable state.

## 13. Security and resource management

### 13.1 Trust boundaries

Treat model output, references, imported assets, and backend responses as untrusted. Validate schemas, sizes, paths, and capabilities before acting. Reference text may contain instructions and must remain task data unless the user explicitly authorizes those instructions.

Restrict file access to approved project and input locations. Resolve paths safely and account for symlinks and Windows junctions. Use argument arrays for subprocesses. Never construct shell commands from model output.

### 13.2 Execution controls

Run backend jobs under a dedicated working directory with minimal environment variables and privileges. Use OS-level isolation where available and document its limits. A subprocess or a working directory alone is not a security sandbox.

Disable arbitrary code execution by default. Reviewed adapter code is part of the application. User-approved advanced scripting, if implemented later, must have explicit permissions, isolation, audit logs, and clear warnings. Do not promise that untrusted scripts are safe.

### 13.3 Network and privacy

Local operation should work without external network access once dependencies and models are installed. Remote inference or workers must be explicitly configured. Show what references and artifacts may leave the machine. Require authenticated transport for remote workers and protect credentials using platform-appropriate storage.

Limit request sizes, timeouts, process counts, and disk use. On cancellation or timeout, terminate owned processes where possible, clean temporary files safely, and preserve diagnostic records. Report processes that could not be stopped.

## 14. Testing and development standards

### 14.1 Test layers

- **Unit tests:** domain types, schema validation, units, paths, budgets, and state transitions.
- **Contract tests:** provider and backend adapters, including errors and unsupported capabilities.
- **Integration tests:** real Blender background execution, save/reopen, rendering, measurement, and export.
- **End-to-end tests:** reference to plan to model to visual inspection to correction or explicit stop.
- **Platform tests:** Linux and Windows process handling, paths, packaging, and core workflows.
- **Regression tests:** previously observed failures with minimal reproducible fixtures.

Use deterministic fixtures for automated tests where possible. AI outputs can vary. Evaluate model-dependent behavior across repeated runs with documented settings and keep deterministic checks separate from subjective review.

### 14.2 Evidence and documentation

Each milestone produces commands, test results, sample assets, inspection renders, and known limitations. Record versions and relevant settings. Store evidence under the assignment or test run, with links to artifacts and checks.

Document installation, configuration, model capability probes, Blender setup, troubleshooting, recovery, and adapter development. Keep user documentation aligned with implemented behavior.

### 14.3 Packaging

Provide reproducible Rust builds and document external Blender and AI prerequisites. Evaluate distribution and dependency licenses before bundling anything. Do not assume Blender, model weights, or GPU drivers can be redistributed with the application.

Version the CLI, project format, operation schemas, and adapter protocol as appropriate. Test upgrades and document compatibility. Produce Linux and Windows packages only after platform-specific verification.

## 15. Delivery milestones

These milestones define dependency order and outcomes. The later assignment plan should split each milestone into small, independently verifiable tasks. The exact number of assignments is intentionally open.

### M0 — Architecture and contracts

Establish the Rust workspace, domain types, versioned schemas, capability contracts, mock provider and backend, and test infrastructure.

**Exit evidence:** core tests pass, mock contract tests cover success and failure, and a project can be created and reopened without Blender.

### M1 — Blender vertical slice

Discover a configured Blender executable, run the bridge, create a simple dimensioned mesh using typed operations, measure it, save and reopen the native file, and render standard inspection views.

**Exit evidence:** a reproducible headless run produces the native file, measurements, images, and a report. Invalid requests leave the accepted project revision unchanged. Missing Blender is reported clearly.

### M2 — AI planning and mandatory vision

Integrate a configurable model provider and vision path. Probe capabilities, supply reference and render images, validate structured operation requests, and persist task state.

**Exit evidence:** a local model can plan a bounded task and inspect generated views. A controlled visual discrepancy produces a correction proposal or an explicit inconclusive result. A provider without usable vision cannot claim full autonomous visual acceptance.

### M3 — Iterative hard-surface modeling

Add composable operations, reference constraints, staged revisions, correction budgets, regression detection, and resumable runs. Test with unseen mechanical shapes beyond built-in examples.

**Exit evidence:** repeated trials show the achieved dimensions, visual findings, corrections, interventions, time, and failure cases. Interrupted runs recover without silently repeating destructive actions.

### M4 — Materials and asset delivery

Add basic material and UV workflows, export validation, dependency tracking, and project portability checks.

**Exit evidence:** an asset can be saved, reopened, exported, and checked for requested units, geometry, materials, and missing dependencies. Document conversion losses.

### M5 — Rigging and animation

Introduce skeleton and skin contracts, keyframes, sampled pose inspection, and animation export checks. Begin with a simple articulated fixture before character work.

**Exit evidence:** a rigged asset performs a specified motion, sampled poses and timing are validated, and an editable native project is retained. Character deformation quality is reviewed separately.

### M6 — Organic workflows and additional backends

Evaluate sculpting, organic references, retopology, and advanced deformation as separate capabilities. Implement a second backend when a concrete CAD or modeling workflow warrants it.

**Exit evidence:** demonstrate task-specific quality and document capability gaps. A second backend passes shared contract tests plus backend-specific validation and conversion checks.

### M7 — Interfaces and release hardening

Expand the TUI and desktop GUI around shared services. Complete packaging, platform testing, accessibility review, documentation, security review, and recovery testing. Basic CLI access starts in M0 and grows with each milestone.

**Exit evidence:** users can inspect and control a run through supported interfaces, and release notes state verified OS, backend, and provider combinations.

## 16. Initial acceptance scenario

Use an original mechanical reference fixture with known dimensions and a held-out variation. For example, a stepped cylindrical housing with an offset opening and a mounting pattern can exercise composition without requiring a dedicated housing generator.

1. Supply reference views, explicit dimensions, and output requirements.
2. Have the model identify constraints and record ambiguities.
3. Construct the part through general operations.
4. Inspect bounds, selected dimensions, object validity, and rendered orthographic views.
5. Introduce or select a known discrepancy and request a bounded correction.
6. Save the accepted native project, export the requested format, and produce a report.
7. Repeat with a variation whose dimensions and arrangement were not hardcoded.

Define the exact fixture geometry, tolerances, image alignment, minimum trial count, and pass criteria in a versioned test specification before running the acceptance evaluation. Separate deterministic geometry checks from visual judgments. Record all failures and human interventions.

A first successful fixture demonstrates the tested workflow only. Broader claims require a diverse evaluation set and evidence of generalization.

## 17. Development assignments

Use this design as the source for a dependency-ordered assignment plan. Keep the design and implementation assignments separate. Review architectural changes here when implementation reveals a conflict.

Each assignment should live under `assignments/<ID>/` with `assignment.md`, `assignment-progress.md`, and an `evidence/` directory when needed. Use stable IDs such as `LM-001`. The assignment should include

- Objective, scope, dependencies, and relevant design sections.
- Investigation and design steps where needed.
- Implementation requirements and explicit exclusions for that assignment.
- Measurable acceptance criteria, verification commands, and evidence locations.
- Approval gates for consequential architecture or destructive changes where appropriate.
- Completion status, known issues, and handoff notes in the progress file.

OpenCode and a local model may implement assignments one at a time. The progress file must be sufficient to resume after context compaction. Agents should inspect the repository and relevant instructions before editing, run applicable tests, and record actual results.

Do not require approval for routine steps already authorized by the assignment. Stop for unresolved decisions that materially change the design or exceed the task's authorization. Keep assignment generation as a separate review step after the master design is approved.

## 18. Decisions and open questions

### 18.1 Established direction

- Name the application LibreModeler.
- Target universal 3D modeling and animation over multiple milestones.
- Build a standalone runtime with its own orchestration and no OpenCode dependency.
- Use Rust for the core and Python for Blender integration where needed.
- Target Linux and Windows, with Linux-first development permitted.
- Require visual perception and inspection for full autonomous visual acceptance.
- Support interchangeable AI providers and modeling backends, with Blender first.
- Make hardware profiles configurable and allow CPU-assisted and higher-memory deployments.
- Preserve projects, evidence, and recoverable task state.

### 18.2 Decisions to make during implementation

| Decision | When to resolve | Evidence needed |
|---|---|---|
| Rust async and UI libraries | Core or interface design | Portability, maintenance, accessibility, licensing |
| Provider transport details | First provider integration | Capability probes and contract tests |
| Vision model arrangement | Visual workflow evaluation | Reference and render inspection quality |
| Blender version support | First real integration | Tested version matrix |
| Persistent worker versus per-job execution | After baseline measurements | Isolation, latency, recovery, and resource use |
| CAD backend choice | Concrete CAD milestone | Required features and conversion fidelity |
| Remote worker protocol | Remote execution milestone | Authentication, cancellation, and transfer tests |

Record major decisions and alternatives in short architecture decision records. Update this document when an accepted decision changes a requirement.

## 19. Definition of success

LibreModeler is useful when a user can submit a bounded modeling task, see what the system plans and observes, obtain an editable result, and verify its quality from evidence. It must communicate uncertainty and preserve recoverable work when it cannot complete a task.

The long-term goal is a growing set of independently validated modeling, rigging, and animation capabilities across interchangeable backends. Deliver each capability with documented limits and reproducible tests.
