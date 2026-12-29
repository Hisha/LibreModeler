//! Planning and context management (LM-013; DESIGN.md 3.5, 5.3, 6, 7.3).
//!
//! Translates task goals into bounded, validated plans: user constraints,
//! inferred assumptions, step dependencies and expected revisions are
//! represented as typed contracts; capability schemas, evidence and images
//! are assembled within configurable context budgets; every model-proposed
//! operation is validated against the [`OperationRegistry`] before a plan
//! exists; and plans plus compact summaries are persisted with references to
//! authoritative constraints and evidence.
//!
//! Trust model (DESIGN.md 3.5): *the model proposes; the core validates*.
//! The [`PlanningService`] never executes anything — a [`Plan`] is a
//! document for the orchestrator (LM-014), and an untrusted or malformed
//! response yields a structured [`PlanOutcome::Rejected`], never a plan.
//! Authoritative user constraints are caller-owned: the model may record
//! inferences as [`Assumption`]s but never edits or contradicts
//! [`UserConstraint`]s.
//!
//! Proposal transport is prompt-based JSON with strict local parsing and
//! registry validation (no `ResponseSchema` is attached: operation
//! `arguments` are arbitrary JSON at proposal time and the LM-011 schema
//! contract is deliberately fail-closed with no free-form object kind; see
//! `docs/planning.md`). Safety never depends on endpoint structured-output
//! support.

use crate::backend::CancellationToken;
use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::ContractError;
use crate::evidence::{EvidenceKind, EvidenceRef};
use crate::id::{
    AssumptionId, ConstraintId, ImageId, PlanId, PlanStepId, ProjectId, RevisionId, RunId,
};
use crate::operations::OperationName;
use crate::provider::{
    ContentPart, FinishReason, GenerationLimits, ProviderAdapter, ProviderFailure, ProviderMessage,
    ProviderRequest, ProviderResponse, ProviderRole,
};
use crate::registry::{FieldKind, OperationDefinition, OperationRegistry};
use crate::vision::{ImageLoadError, ObservationImage, image_label, load_image_payload};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::path::Path;
use std::sync::Arc;

/// Maximum number of steps a plan may carry (DESIGN.md 6.4: "Plan a bounded
/// set of operations").
pub const MAX_PLAN_STEPS: usize = 32;

/// Maximum number of assumptions a plan may carry (seeded plus proposed).
pub const MAX_ASSUMPTIONS: usize = 32;

/// Maximum number of assumptions a single proposal may add.
pub const MAX_PROPOSED_ASSUMPTIONS: usize = 8;

/// Maximum number of findings a persisted plan summary may carry
/// (DESIGN.md 3.5: "Keep a bounded history").
pub const MAX_SUMMARY_FINDINGS: usize = 32;

/// The system instructions sent with every planning request.
///
/// The exact JSON shape is spelled out here so endpoints without
/// `response_format` support can still produce conforming content; the
/// service parses strictly by hand regardless (DESIGN.md 5.2: validate
/// locally, always).
const SYSTEM_INSTRUCTIONS: &str = "\
You are the planning agent of a CAD modeling workflow. You translate a \
task goal into a bounded plan of operations. You never execute anything: \
the core validates every proposal and executes only validated plans.\n\
\n\
You are given the task goal, authoritative user constraints (the plan must \
never contradict them), previously recorded assumptions, the registered \
operations you may use with their argument schemas, evidence references, \
and possibly images of the current state.\n\
\n\
Propose exactly one JSON object, with no surrounding text. Either ask for \
clarification:\n\
{\"clarification\": {\"question\": \"...\", \"reason\": \"...\"}}\n\
\n\
or propose steps:\n\
{\"assumptions\": [{\"statement\": \"...\"}], \"steps\": [\n\
  {\"step_id\": \"s1\", \"operation\": \"<registered operation name>\", \n\
   \"version\": 1, \"arguments\": {}, \"depends_on\": [\"s0\"]}\n\
]}\n\
\n\
Rules:\n\
- Use only operations from the supplied list. If the task cannot be \
achieved with them, say so in \"clarification\" instead of inventing \
operations or arguments.\n\
- \"arguments\" must be a JSON object matching the operation's schema: \
only declared fields, correct kinds, required fields present, enum values \
and bounds respected.\n\
- \"step_id\" values are short unique tokens (for example \"s1\", \"s2\"). \
\"depends_on\" lists step ids that must complete first; dependencies must \
form an acyclic graph. \"version\" may be omitted when the operation has \
a single registered version.\n\
- Keep the plan bounded (at most 32 steps) and ordered so each step \
follows from its dependencies.\n\
- Record any inference you make as an \"assumption\" statement; never \
present an assumption as a user constraint.\n\
- If the goal is consequential-ambiguous — a decision only the user can \
make, missing critical information, or conflicting constraints — propose \
\"clarification\" instead of steps: ask one focused question and explain \
why it matters.\n\
- Do not include any other keys. Do not claim work is complete.\n";

// ---------------------------------------------------------------------------
// Constraints and assumptions
// ---------------------------------------------------------------------------

/// An authoritative user constraint (DESIGN.md 5.3: authoritative
/// constraints are kept separate from model-generated content).
///
/// Constraints are caller-owned: the planning service includes them in the
/// context unconditionally (they are never trimmed) and the plan carries
/// them through unchanged. The model may not edit them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserConstraint {
    /// Identifier persisted summaries reference.
    pub constraint_id: ConstraintId,
    /// The constraint statement; must not be empty.
    pub statement: String,
}

impl UserConstraint {
    /// Creates and validates a user constraint.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty statement.
    pub fn try_new(
        constraint_id: ConstraintId,
        statement: impl Into<String>,
    ) -> Result<Self, ContractError> {
        let statement = statement.into();
        if statement.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "statement",
                "must not be empty",
            ));
        }
        Ok(Self {
            constraint_id,
            statement,
        })
    }

    /// Re-validates the constraint.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        Self::try_new(self.constraint_id.clone(), self.statement.clone()).map(|_| ())
    }
}

/// An inferred assumption (DESIGN.md 6.2: assumptions are recorded and kept
/// reversible, never authoritative).
///
/// Assumptions are inferences — seeded by the caller from earlier context
/// or added by the planning model — and are always kept separate from
/// [`UserConstraint`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Assumption {
    /// Identifier persisted summaries reference.
    pub assumption_id: AssumptionId,
    /// The inferred statement; must not be empty.
    pub statement: String,
}

impl Assumption {
    /// Creates and validates an assumption.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty statement.
    pub fn try_new(
        assumption_id: AssumptionId,
        statement: impl Into<String>,
    ) -> Result<Self, ContractError> {
        let statement = statement.into();
        if statement.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "statement",
                "must not be empty",
            ));
        }
        Ok(Self {
            assumption_id,
            statement,
        })
    }

    /// Re-validates the assumption.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        Self::try_new(self.assumption_id.clone(), self.statement.clone()).map(|_| ())
    }
}

// ---------------------------------------------------------------------------
// Planned steps and plans
// ---------------------------------------------------------------------------

/// One step of a plan: an operation proposal plus its dependency and
/// revision expectations (DESIGN.md 7.3: "plans form ordered steps with
/// dependencies").
///
/// `expected_revision` is assigned by the planning service, never taken
/// from the model: only the plan's base revision is known at plan time, so
/// a pin is sound exactly for dependency-free steps (DESIGN.md 3.5, 5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedStep {
    /// Unique step identifier referenced by `depends_on`.
    pub step_id: PlanStepId,
    /// The registered operation to execute.
    pub operation: OperationName,
    /// Pinned operation schema version; `None` defers to registry
    /// resolution (which rejects unpinned requests when several versions
    /// are registered).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// Operation arguments; validated against the operation's input schema
    /// before the plan is produced.
    pub arguments: Value,
    /// Step ids that must complete before this step; must form an acyclic
    /// graph across the plan.
    pub depends_on: Vec<PlanStepId>,
    /// The revision this step is expected to apply to. Pinned to the plan's
    /// base revision for dependency-free steps; `None` for steps with
    /// dependencies (the revision they produce is unknown until execution).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<RevisionId>,
}

impl PlannedStep {
    /// Creates and validates a planned step.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for a version below 1,
    /// non-object arguments, a self-dependency or a repeated dependency.
    pub fn try_new(
        step_id: PlanStepId,
        operation: OperationName,
        version: Option<u32>,
        arguments: Value,
        depends_on: Vec<PlanStepId>,
        expected_revision: Option<RevisionId>,
    ) -> Result<Self, ContractError> {
        if let Some(version) = version
            && version < 1
        {
            return Err(ContractError::invalid_field(
                "version",
                "must be at least 1",
            ));
        }
        if !arguments.is_object() {
            return Err(ContractError::invalid_field(
                "arguments",
                "must be a JSON object",
            ));
        }
        let mut seen: BTreeSet<&PlanStepId> = BTreeSet::new();
        for dependency in &depends_on {
            // Self-dependencies are cycles: the graph checker (which owns
            // every cycle diagnosis) reports them, so they are accepted
            // here and rejected at the graph level.
            if !seen.insert(dependency) {
                return Err(ContractError::invalid_field(
                    "depends_on",
                    format!("step '{}' repeats dependency '{dependency}'", step_id),
                ));
            }
        }
        Ok(Self {
            step_id,
            operation,
            version,
            arguments,
            depends_on,
            expected_revision,
        })
    }

    /// Re-validates the step.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        Self::try_new(
            self.step_id.clone(),
            self.operation.clone(),
            self.version,
            self.arguments.clone(),
            self.depends_on.clone(),
            self.expected_revision.clone(),
        )
        .map(|_| ())
    }
}

/// A validated plan: the core's bounded, reviewed proposal for one run
/// (DESIGN.md 3.5, 5.3, 7.3). Plans are documents for the orchestrator;
/// the planning service never executes them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Plan identifier (caller-assigned, deterministic).
    pub plan_id: PlanId,
    /// Owning project; storage enforces project isolation.
    pub project_id: ProjectId,
    /// Owning run (DESIGN.md 3.5: plans belong to runs).
    pub run_id: RunId,
    /// The task goal the plan serves.
    pub goal: String,
    /// The project revision the plan was built against. A plan is stale
    /// when the current revision differs
    /// ([`Self::check_revision_consistency`], DESIGN.md 5.3).
    pub base_revision: RevisionId,
    /// Authoritative user constraints; carried through unchanged.
    pub constraints: Vec<UserConstraint>,
    /// Recorded assumptions (seeded plus model-proposed), never
    /// authoritative.
    pub assumptions: Vec<Assumption>,
    /// Validated steps; at least one and at most [`MAX_PLAN_STEPS`].
    pub steps: Vec<PlannedStep>,
    /// What was actually supplied to the inference (DESIGN.md 5.3: "Record
    /// what was supplied to each inference step").
    pub context: ContextRecord,
    /// Provider provenance for the exchange that produced the plan.
    pub provider: PlanProviderInfo,
}

impl Plan {
    /// Creates a plan with the current contract version, carrying the given
    /// fields. Validation happens in [`Self::validate`].
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        plan_id: PlanId,
        project_id: ProjectId,
        run_id: RunId,
        goal: impl Into<String>,
        base_revision: RevisionId,
        constraints: Vec<UserConstraint>,
        assumptions: Vec<Assumption>,
        steps: Vec<PlannedStep>,
        context: ContextRecord,
        provider: PlanProviderInfo,
    ) -> Self {
        Self {
            contract_version: CONTRACT_VERSION,
            plan_id,
            project_id,
            run_id,
            goal: goal.into(),
            base_revision,
            constraints,
            assumptions,
            steps,
            context,
            provider,
        }
    }

    /// Validates the whole plan.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError`] for an unsupported contract version, an
    /// empty goal, duplicate constraint/assumption/step ids, more than
    /// [`MAX_PLAN_STEPS`] steps, no steps, unknown or cyclic step
    /// dependencies, an invalid context record or provider provenance, or
    /// an `expected_revision` pin that is stale or attached to a dependent
    /// step.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("plan", self.contract_version)?;
        if self.goal.trim().is_empty() {
            return Err(ContractError::invalid_field("goal", "must not be empty"));
        }
        let mut constraint_ids: BTreeSet<&str> = BTreeSet::new();
        for constraint in &self.constraints {
            constraint.validate()?;
            if !constraint_ids.insert(constraint.constraint_id.as_str()) {
                return Err(ContractError::invalid_id(
                    ConstraintId::KIND,
                    format!("duplicate constraint id '{}'", constraint.constraint_id),
                ));
            }
        }
        if self.assumptions.len() > MAX_ASSUMPTIONS {
            return Err(ContractError::invalid_field(
                "assumptions",
                format!(
                    "plan carries {} assumptions; the limit is {MAX_ASSUMPTIONS}",
                    self.assumptions.len()
                ),
            ));
        }
        let mut assumption_ids: BTreeSet<&str> = BTreeSet::new();
        for assumption in &self.assumptions {
            assumption.validate()?;
            if !assumption_ids.insert(assumption.assumption_id.as_str()) {
                return Err(ContractError::invalid_id(
                    AssumptionId::KIND,
                    format!("duplicate assumption id '{}'", assumption.assumption_id),
                ));
            }
        }
        if self.steps.is_empty() {
            return Err(ContractError::invalid_field(
                "steps",
                "a plan must contain at least one step; when the goal is \
                 ambiguous or not achievable the model must request \
                 clarification instead (DESIGN.md 3.5)",
            ));
        }
        if self.steps.len() > MAX_PLAN_STEPS {
            return Err(ContractError::invalid_field(
                "steps",
                format!(
                    "plan carries {} steps; the limit is {MAX_PLAN_STEPS}",
                    self.steps.len()
                ),
            ));
        }
        let mut step_ids: BTreeSet<&str> = BTreeSet::new();
        for step in &self.steps {
            step.validate()?;
            if !step_ids.insert(step.step_id.as_str()) {
                return Err(ContractError::invalid_id(
                    PlanStepId::KIND,
                    format!("duplicate step id '{}'", step.step_id),
                ));
            }
        }
        check_step_graph(&self.steps).map_err(|violations| {
            ContractError::invalid_field(
                "steps",
                violations
                    .iter()
                    .map(RejectionReason::render)
                    .collect::<Vec<_>>()
                    .join("; "),
            )
        })?;
        for step in &self.steps {
            let Some(expected) = &step.expected_revision else {
                continue;
            };
            if !step.depends_on.is_empty() {
                return Err(ContractError::invalid_field(
                    "steps",
                    format!(
                        "step '{}' has dependencies but pins expected \
                         revision '{expected}'; only dependency-free steps \
                         may pin the base revision",
                        step.step_id
                    ),
                ));
            }
            if expected != &self.base_revision {
                return Err(ContractError::invalid_field(
                    "steps",
                    format!(
                        "step '{}' pins expected revision '{expected}' but \
                         the plan's base revision is '{}' (stale plan)",
                        step.step_id, self.base_revision
                    ),
                ));
            }
        }
        self.context.validate()?;
        self.provider.validate()
    }

    /// Checks that the plan is still consistent with the current project
    /// revision (DESIGN.md 5.3: a resumed run re-checks revision
    /// consistency before acting on a plan).
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `current` differs from
    /// the plan's base revision: the plan is stale and must be rebuilt.
    pub fn check_revision_consistency(&self, current: &RevisionId) -> Result<(), ContractError> {
        if self.base_revision != *current {
            return Err(ContractError::invalid_field(
                "base_revision",
                format!(
                    "plan '{}' was built for revision '{}' but the current \
                     revision is '{}'; the plan is stale and must be \
                     re-planned before execution",
                    self.plan_id, self.base_revision, current
                ),
            ));
        }
        Ok(())
    }

    /// Returns the steps in a deterministic execution order: dependencies
    /// before dependents, ties broken by proposal order (DESIGN.md 7.3).
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when the dependency graph is
    /// cyclic or carries unknown dependencies (a hand-built plan bypassing
    /// [`Self::validate`]; validated plans never fail here).
    pub fn execution_order(&self) -> Result<Vec<&PlannedStep>, ContractError> {
        let positions: HashMap<&str, usize> = self
            .steps
            .iter()
            .enumerate()
            .map(|(index, step)| (step.step_id.as_str(), index))
            .collect();
        let mut emitted = vec![false; self.steps.len()];
        let mut order: Vec<&PlannedStep> = Vec::with_capacity(self.steps.len());
        for _ in 0..self.steps.len() {
            let next = (0..self.steps.len()).find(|index| {
                !emitted[*index]
                    && self.steps[*index].depends_on.iter().all(|dependency| {
                        positions
                            .get(dependency.as_str())
                            .is_some_and(|position| emitted[*position])
                    })
            });
            match next {
                Some(index) => {
                    emitted[index] = true;
                    order.push(&self.steps[index]);
                }
                None => {
                    return Err(ContractError::invalid_field(
                        "steps",
                        "the dependency graph admits no linear order \
                         (cycle or unknown dependency)",
                    ));
                }
            }
        }
        Ok(order)
    }
}

/// Checks the plan-level step graph: every dependency must resolve and the
/// graph must be acyclic.
fn check_step_graph(steps: &[PlannedStep]) -> Result<(), Vec<RejectionReason>> {
    let positions: HashMap<&str, usize> = steps
        .iter()
        .enumerate()
        .map(|(index, step)| (step.step_id.as_str(), index))
        .collect();
    let mut reasons = Vec::new();
    for step in steps {
        for dependency in &step.depends_on {
            if !positions.contains_key(dependency.as_str()) {
                reasons.push(rejection(
                    RejectionKind::UnknownDependency,
                    format!(
                        "step '{}' depends on unknown step '{}'",
                        step.step_id, dependency
                    ),
                ));
            }
        }
    }
    if !reasons.is_empty() {
        return Err(reasons);
    }
    if let Some(cycle) = find_cycle(steps, &positions) {
        reasons.push(rejection(
            RejectionKind::CyclicDependency,
            format!("cyclic dependency: {}", cycle.join(" -> ")),
        ));
        return Err(reasons);
    }
    Ok(())
}

/// Depth-first search for a back edge in the step graph (depth is bounded
/// by [`MAX_PLAN_STEPS`]). Returns the cycle as step-id strings, e.g.
/// `["s1", "s2", "s1"]`.
fn find_cycle(steps: &[PlannedStep], positions: &HashMap<&str, usize>) -> Option<Vec<String>> {
    // 0 = unvisited, 1 = on the current path, 2 = finished.
    let mut color = vec![0u8; steps.len()];
    let mut path: Vec<usize> = Vec::new();
    for start in 0..steps.len() {
        if color[start] == 0 {
            let mut cycle = Vec::new();
            let mut stack = vec![(start, steps[start].depends_on.iter().peekable())];
            // Iterative DFS with an explicit dependency-cursor stack keeps
            // the traversal free of recursion limits by construction.
            color[start] = 1;
            path.push(start);
            'outer: while let Some((node, cursor)) = stack.last_mut() {
                match cursor.next() {
                    Some(dependency) => {
                        let position = match positions.get(dependency.as_str()) {
                            Some(position) => *position,
                            None => continue,
                        };
                        match color[position] {
                            1 => {
                                let from = path
                                    .iter()
                                    .position(|entry| *entry == position)
                                    .unwrap_or_default();
                                cycle = path[from..]
                                    .iter()
                                    .map(|entry| steps[*entry].step_id.to_string())
                                    .collect();
                                cycle.push(dependency.to_string());
                                break 'outer;
                            }
                            2 => continue,
                            _ => {
                                color[position] = 1;
                                path.push(position);
                                stack
                                    .push((position, steps[position].depends_on.iter().peekable()));
                            }
                        }
                    }
                    None => {
                        color[*node] = 2;
                        path.pop();
                        stack.pop();
                    }
                }
            }
            if !cycle.is_empty() {
                return Some(cycle);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Context budgeting (DESIGN.md 5.3)
// ---------------------------------------------------------------------------

/// Configurable limits for what may be supplied to one inference
/// (DESIGN.md 5.3: "supply relevant capability schemas, evidence and images
/// within configurable context budgets").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudget {
    /// Estimated token budget for the assembled text context. The goal,
    /// user constraints and assumptions are mandatory and always included
    /// even when they exceed the budget (acceptance criterion A002); the
    /// budget governs the optional material (capability schemas).
    pub max_tokens: u32,
    /// Maximum number of images sent, in declared order.
    pub max_images: usize,
    /// Maximum number of evidence references rendered in full. References
    /// beyond the cap are never silently dropped: they are recorded as
    /// omitted (with their full references) in the [`ContextRecord`].
    pub max_evidence: usize,
}

impl ContextBudget {
    /// Creates and validates a context budget.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for `max_tokens` below 1.
    pub fn try_new(
        max_tokens: u32,
        max_images: usize,
        max_evidence: usize,
    ) -> Result<Self, ContractError> {
        if max_tokens < 1 {
            return Err(ContractError::invalid_field(
                "max_tokens",
                "must be at least 1",
            ));
        }
        Ok(Self {
            max_tokens,
            max_images,
            max_evidence,
        })
    }

    /// Re-validates the budget.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        Self::try_new(self.max_tokens, self.max_images, self.max_evidence).map(|_| ())
    }
}

/// A record of what was actually supplied to one inference step
/// (DESIGN.md 5.3: "Record what was supplied to each inference step").
/// Persisted with the plan so a resumed run can see exactly which
/// constraints, capabilities, evidence and images grounded it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextRecord {
    /// The budget this assembly worked under.
    pub budget: ContextBudget,
    /// Estimated tokens of the assembled text context (the
    /// `ceil(bytes/4)` heuristic — an estimate, never a measurement).
    pub estimated_tokens: u64,
    /// Ids of the user constraints supplied (always all of them:
    /// constraints are never trimmed, acceptance criterion A002).
    pub constraints_supplied: Vec<ConstraintId>,
    /// Ids of the assumptions supplied.
    pub assumptions_supplied: Vec<AssumptionId>,
    /// Operations whose schemas fitted the token budget, in registry order.
    pub capabilities_included: Vec<OperationName>,
    /// Number of operations omitted because the token budget was exhausted.
    pub capabilities_omitted: usize,
    /// Evidence references rendered in full.
    pub evidence_included: Vec<EvidenceRef>,
    /// Evidence references omitted by the count cap, still recorded in
    /// full (never silently dropped, acceptance criterion A002).
    pub evidence_omitted: Vec<EvidenceRef>,
    /// Ids of the images sent.
    pub images_supplied: Vec<ImageId>,
    /// Ids of the declared images not sent (beyond `max_images`).
    pub images_omitted: Vec<ImageId>,
}

impl ContextRecord {
    /// Validates the record.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError`] for an invalid budget, duplicate
    /// constraint/assumption/image ids, invalid evidence references, or an
    /// image that is both supplied and omitted (the assembly invariant).
    pub fn validate(&self) -> Result<(), ContractError> {
        self.budget.validate()?;
        let mut constraints: BTreeSet<&str> = BTreeSet::new();
        for id in &self.constraints_supplied {
            if !constraints.insert(id.as_str()) {
                return Err(ContractError::invalid_id(
                    ConstraintId::KIND,
                    format!("duplicate constraint id '{id}' in context record"),
                ));
            }
        }
        let mut assumptions: BTreeSet<&str> = BTreeSet::new();
        for id in &self.assumptions_supplied {
            if !assumptions.insert(id.as_str()) {
                return Err(ContractError::invalid_id(
                    AssumptionId::KIND,
                    format!("duplicate assumption id '{id}' in context record"),
                ));
            }
        }
        for reference in self.evidence_included.iter().chain(&self.evidence_omitted) {
            reference.validate()?;
        }
        let mut supplied: BTreeSet<&str> = BTreeSet::new();
        for id in &self.images_supplied {
            if !supplied.insert(id.as_str()) {
                return Err(ContractError::invalid_id(
                    ImageId::KIND,
                    format!("duplicate image id '{id}' in context record"),
                ));
            }
        }
        let mut omitted: BTreeSet<&str> = BTreeSet::new();
        for id in &self.images_omitted {
            if !omitted.insert(id.as_str()) {
                return Err(ContractError::invalid_id(
                    ImageId::KIND,
                    format!("duplicate image id '{id}' in context record"),
                ));
            }
            if supplied.contains(id.as_str()) {
                return Err(ContractError::invalid_id(
                    ImageId::KIND,
                    format!("image '{id}' is recorded as both supplied and omitted"),
                ));
            }
        }
        Ok(())
    }
}

/// The result of one context assembly: the prompt sections plus the record
/// of what was supplied. Internal to the planning service.
pub(crate) struct ContextAssembly {
    /// Text sections, in prompt order (goal, constraints, assumptions,
    /// evidence, capabilities).
    sections: Vec<String>,
    /// What was supplied, for persistence.
    record: ContextRecord,
}

/// Assembles the text context within `budget` and records what was
/// supplied.
///
/// Invariants (acceptance criterion A002): the goal, every user constraint
/// and every assumption are always included regardless of the token budget;
/// every evidence reference appears in `evidence_included` or
/// `evidence_omitted` (never silently dropped). Capability schemas are
/// included greedily in registry order while they fit the remaining token
/// budget; images are capped by count.
pub(crate) fn assemble_context(
    goal: &str,
    constraints: &[UserConstraint],
    assumptions: &[Assumption],
    evidence: &[EvidenceRef],
    capabilities: &[&OperationDefinition],
    images: &[ObservationImage],
    budget: &ContextBudget,
) -> ContextAssembly {
    let mut sections = vec![format!("Goal: {}", goal.trim())];

    let mut constraints_text =
        String::from("User constraints (authoritative — the plan must never contradict them):");
    if constraints.is_empty() {
        constraints_text.push_str(" none recorded.");
    } else {
        for constraint in constraints {
            constraints_text.push_str(&format!(
                "\n- [{}] {}",
                constraint.constraint_id,
                constraint.statement.trim()
            ));
        }
    }
    sections.push(constraints_text);

    let mut assumptions_text =
        String::from("Recorded assumptions (inferences; not authoritative):");
    if assumptions.is_empty() {
        assumptions_text.push_str(" none recorded.");
    } else {
        for assumption in assumptions {
            assumptions_text.push_str(&format!(
                "\n- [{}] {}",
                assumption.assumption_id,
                assumption.statement.trim()
            ));
        }
    }
    sections.push(assumptions_text);

    // Evidence: count-capped; every reference is recorded either way.
    let evidence_included: Vec<EvidenceRef> =
        evidence.iter().take(budget.max_evidence).cloned().collect();
    let evidence_omitted: Vec<EvidenceRef> =
        evidence.iter().skip(budget.max_evidence).cloned().collect();
    let mut evidence_text = String::from("Evidence references:");
    if evidence_included.is_empty() && evidence.is_empty() {
        evidence_text.push_str(" none supplied.");
    } else {
        for reference in &evidence_included {
            evidence_text.push_str(&format!("\n- {}", render_evidence(reference)));
        }
        if !evidence_omitted.is_empty() {
            evidence_text.push_str(&format!(
                "\n({} further reference(s) omitted by the context budget; \
                 recorded in full in the plan context record)",
                evidence_omitted.len()
            ));
        }
    }
    sections.push(evidence_text);

    // Capabilities: greedy token budgeting over registry order.
    let mut used: u64 = sections
        .iter()
        .map(|section| estimate_tokens(section))
        .sum();
    let mut capabilities_included: Vec<OperationName> = Vec::new();
    let mut capabilities_text = String::from("Registered operations available for planning:");
    let mut capabilities_omitted = 0usize;
    for definition in capabilities {
        let entry = render_capability(definition);
        let cost = estimate_tokens(&entry);
        if used + cost <= u64::from(budget.max_tokens) {
            capabilities_text.push('\n');
            capabilities_text.push_str(&entry);
            capabilities_included.push(definition.name.clone());
            used += cost;
        } else {
            capabilities_omitted += 1;
        }
    }
    if capabilities_included.is_empty() {
        if capabilities.is_empty() {
            capabilities_text.push_str(" none; the registry is empty.");
        } else {
            capabilities_text.push_str(&format!(
                " none fitted the context budget ({} operation(s) omitted); \
                 propose clarification instead of steps when no supplied \
                 operation can serve the goal.",
                capabilities_omitted
            ));
        }
    }
    sections.push(capabilities_text);

    let images_supplied: Vec<ImageId> = images
        .iter()
        .take(budget.max_images)
        .map(|image| image.image_id.clone())
        .collect();
    let images_omitted: Vec<ImageId> = images
        .iter()
        .skip(budget.max_images)
        .map(|image| image.image_id.clone())
        .collect();

    let record = ContextRecord {
        budget: *budget,
        estimated_tokens: used,
        constraints_supplied: constraints
            .iter()
            .map(|constraint| constraint.constraint_id.clone())
            .collect(),
        assumptions_supplied: assumptions
            .iter()
            .map(|assumption| assumption.assumption_id.clone())
            .collect(),
        capabilities_included,
        capabilities_omitted,
        evidence_included,
        evidence_omitted,
        images_supplied,
        images_omitted,
    };
    ContextAssembly { sections, record }
}

/// Deterministic token estimate for prompt text: `ceil(bytes / 4)`. This
/// is the LM-012 convention — an estimate for budgeting, never a
/// measurement of endpoint tokenization (image token costs are
/// endpoint-specific and deliberately not estimated here).
fn estimate_tokens(text: &str) -> u64 {
    u64::try_from(text.len())
        .expect("text length fits u64")
        .div_ceil(4)
}

/// Renders one registered operation as a capability entry.
fn render_capability(definition: &OperationDefinition) -> String {
    let mut text = format!(
        "- {} v{}: {}",
        definition.name, definition.version, definition.description
    );
    if definition.input.fields.is_empty() {
        text.push_str(" (takes no arguments)");
    } else {
        text.push_str("\n  arguments:");
        for field in &definition.input.fields {
            text.push_str(&format!(
                "\n    {} ({}{}): {}",
                field.name,
                field_kind_label(field.kind),
                if field.required {
                    ", required"
                } else {
                    ", optional"
                },
                field.description
            ));
            if !field.enum_values.is_empty() {
                text.push_str(&format!(
                    "; allowed values: {}",
                    field.enum_values.join(", ")
                ));
            }
            match (field.minimum, field.maximum) {
                (Some(minimum), Some(maximum)) => {
                    text.push_str(&format!("; range {minimum}..={maximum}"));
                }
                (Some(minimum), None) => {
                    text.push_str(&format!("; minimum {minimum}"));
                }
                (None, Some(maximum)) => {
                    text.push_str(&format!("; maximum {maximum}"));
                }
                (None, None) => {}
            }
        }
    }
    text
}

fn field_kind_label(kind: FieldKind) -> &'static str {
    match kind {
        FieldKind::Boolean => "boolean",
        FieldKind::Integer => "integer",
        FieldKind::Number => "number",
        FieldKind::String => "string",
    }
}

fn evidence_kind_label(kind: EvidenceKind) -> &'static str {
    match kind {
        EvidenceKind::Log => "log",
        EvidenceKind::Image => "image",
        EvidenceKind::Mesh => "mesh",
        EvidenceKind::Report => "report",
    }
}

fn render_evidence(reference: &EvidenceRef) -> String {
    let mut text = format!(
        "{}: {}",
        evidence_kind_label(reference.kind),
        reference.path
    );
    if let Some(checksum) = &reference.sha256 {
        text.push_str(&format!(" (sha256 {checksum})"));
    }
    if let Some(description) = &reference.description {
        text.push_str(&format!(" — {description}"));
    }
    text
}

// ---------------------------------------------------------------------------
// Outcomes
// ---------------------------------------------------------------------------

/// The classification of a proposal rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionKind {
    /// The response was not the requested JSON shape (parse failure,
    /// unexpected keys, invalid identifiers).
    MalformedResponse,
    /// A proposed operation is not registered (or not a valid name).
    UnknownOperation,
    /// Arguments failed registry validation, or the pinned version is not
    /// available.
    InvalidArguments,
    /// `depends_on` references a step the proposal does not declare.
    UnknownDependency,
    /// The dependency graph contains a cycle.
    CyclicDependency,
    /// Two steps share a `step_id`.
    DuplicateStepId,
    /// The proposal contains no steps (and no clarification).
    NoSteps,
    /// The proposal carries more than [`MAX_PLAN_STEPS`] steps.
    TooManySteps,
    /// The provider's response cannot be trusted as a proposal (truncated,
    /// filtered, empty or otherwise unreliable finish).
    UnreliableResponse,
    /// The proposal adds more assumptions than the plan can carry.
    TooManyAssumptions,
}

impl RejectionKind {
    /// The human-readable label used in reports.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MalformedResponse => "malformed response",
            Self::UnknownOperation => "unknown operation",
            Self::InvalidArguments => "invalid arguments",
            Self::UnknownDependency => "unknown dependency",
            Self::CyclicDependency => "cyclic dependency",
            Self::DuplicateStepId => "duplicate step id",
            Self::NoSteps => "no steps",
            Self::TooManySteps => "too many steps",
            Self::UnreliableResponse => "unreliable response",
            Self::TooManyAssumptions => "too many assumptions",
        }
    }
}

impl fmt::Display for RejectionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One structured rejection reason: a classification plus a concrete
/// detail for the user or the orchestrator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RejectionReason {
    /// The rejection classification.
    pub kind: RejectionKind,
    /// The concrete detail; must not be empty.
    pub detail: String,
}

impl RejectionReason {
    fn new(kind: RejectionKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    fn render(&self) -> String {
        format!("[{}] {}", self.kind, self.detail)
    }
}

impl fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

fn rejection(kind: RejectionKind, detail: impl Into<String>) -> RejectionReason {
    RejectionReason::new(kind, detail)
}

fn malformed(detail: impl Into<String>) -> RejectionReason {
    rejection(RejectionKind::MalformedResponse, detail)
}

/// A structured rejection of a model proposal (DESIGN.md 3.5: the core
/// validates model proposals; an untrusted response never becomes a plan).
/// Reasons are collected rather than failing on the first problem so one
/// exchange can report everything wrong with a proposal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanRejection {
    /// Why the proposal was rejected; always non-empty.
    pub reasons: Vec<RejectionReason>,
}

impl PlanRejection {
    /// Validates the rejection.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty reason list or
    /// an empty detail.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.reasons.is_empty() {
            return Err(ContractError::invalid_field(
                "reasons",
                "a rejection must carry at least one reason",
            ));
        }
        for reason in &self.reasons {
            if reason.detail.trim().is_empty() {
                return Err(ContractError::invalid_field(
                    "reasons",
                    "a rejection reason detail must not be empty",
                ));
            }
        }
        Ok(())
    }
}

impl fmt::Display for PlanRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reasons = self
            .reasons
            .iter()
            .map(RejectionReason::render)
            .collect::<Vec<_>>()
            .join("; ");
        write!(f, "proposal rejected: {reasons}")
    }
}

/// Provenance of the exchange that produced a plan (DESIGN.md 10.4: record
/// inputs and results).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanProviderInfo {
    /// Adapter provider id.
    pub provider_id: String,
    /// Human-readable provider name.
    pub display_name: String,
    /// Wire protocol label.
    pub protocol: String,
    /// Model identifier echoed by the endpoint, when reported; it may
    /// differ from the requested model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_echo: Option<String>,
    /// Post-exchange image-input capability state label.
    pub image_input: String,
    /// Whether structured output was requested. Always `false` in this
    /// build: proposals are prompt-based JSON with strict local parsing
    /// (see the module docs and `docs/planning.md`).
    pub structured_output_requested: bool,
}

impl PlanProviderInfo {
    /// Validates the provenance record.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty id, name,
    /// protocol or capability label.
    pub fn validate(&self) -> Result<(), ContractError> {
        for (field, value) in [
            ("provider_id", &self.provider_id),
            ("display_name", &self.display_name),
            ("protocol", &self.protocol),
            ("image_input", &self.image_input),
        ] {
            if value.trim().is_empty() {
                return Err(ContractError::invalid_field(field, "must not be empty"));
            }
        }
        Ok(())
    }
}

/// A clarification request from the planning model for consequential
/// ambiguity (DESIGN.md 6.4: request clarification rather than guessing).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClarificationOutcome {
    /// The focused question for the user.
    pub question: String,
    /// Why the question is consequential.
    pub reason: String,
    /// Provenance of the exchange that produced the request.
    pub provider: PlanProviderInfo,
}

impl ClarificationOutcome {
    /// Validates the clarification.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] for an empty question,
    /// reason or invalid provenance.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.question.trim().is_empty() {
            return Err(ContractError::invalid_field(
                "question",
                "must not be empty",
            ));
        }
        if self.reason.trim().is_empty() {
            return Err(ContractError::invalid_field("reason", "must not be empty"));
        }
        self.provider.validate()
    }
}

/// The result of one planning exchange. A [`PlanOutcome::Planned`] plan has
/// passed registry validation and contract validation; every other variant
/// is a safe landing: clarification goes to the user, rejection records why
/// nothing will be executed.
#[derive(Debug, Clone, PartialEq)]
pub enum PlanOutcome {
    /// A validated plan.
    Planned(Box<Plan>),
    /// The model requested user clarification instead of proposing steps.
    NeedsClarification(Box<ClarificationOutcome>),
    /// The proposal was rejected; `reasons` explains why.
    Rejected(Box<PlanRejection>),
}

impl PlanOutcome {
    /// The validated plan, when the outcome is [`PlanOutcome::Planned`].
    #[must_use]
    pub fn plan(&self) -> Option<&Plan> {
        match self {
            Self::Planned(plan) => Some(plan),
            Self::NeedsClarification(_) | Self::Rejected(_) => None,
        }
    }

    /// The clarification request, when the outcome is
    /// [`PlanOutcome::NeedsClarification`].
    #[must_use]
    pub fn clarification(&self) -> Option<&ClarificationOutcome> {
        match self {
            Self::NeedsClarification(clarification) => Some(clarification),
            Self::Planned(_) | Self::Rejected(_) => None,
        }
    }

    /// The rejection, when the outcome is [`PlanOutcome::Rejected`].
    #[must_use]
    pub fn rejection(&self) -> Option<&PlanRejection> {
        match self {
            Self::Rejected(rejection) => Some(rejection),
            Self::Planned(_) | Self::NeedsClarification(_) => None,
        }
    }
}

/// Why a planning attempt failed before (or beyond) producing an outcome.
/// Distinct from [`PlanOutcome::Rejected`], which describes the verdict on
/// a well-formed exchange.
#[derive(Debug)]
pub enum PlanningError {
    /// The exchange with the provider failed (transport, timeout,
    /// cancellation, HTTP, auth, rate limit, server, malformed or internal).
    Provider(ProviderFailure),
    /// Planning could not be set up: an invalid request, an inaccessible
    /// image directory, or a declared image that cannot be loaded or does
    /// not verify (fail-closed: a silently missing reference would weaken
    /// every step grounded in it).
    Setup(ContractError),
    /// The request declares images but the configured provider has no
    /// image input, so the declared visual context cannot be honored.
    /// Planning never proceeds with silently ungrounded context.
    ImagesWithoutImageInput,
}

impl fmt::Display for PlanningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(failure) => write!(f, "planning exchange failed: {failure}"),
            Self::Setup(error) => write!(f, "planning setup failed: {error}"),
            Self::ImagesWithoutImageInput => write!(
                f,
                "the planning request supplies images but the configured \
                 provider has no image input"
            ),
        }
    }
}

impl std::error::Error for PlanningError {}

impl From<ProviderFailure> for PlanningError {
    fn from(failure: ProviderFailure) -> Self {
        Self::Provider(failure)
    }
}

// ---------------------------------------------------------------------------
// Planning requests
// ---------------------------------------------------------------------------

/// A request to produce one plan (caller-owned inputs; the model supplies
/// nothing authoritative).
#[derive(Debug, Clone, PartialEq)]
pub struct PlanningRequest {
    /// Plan identifier; caller-assigned so retries are deterministic.
    pub plan_id: PlanId,
    /// Owning project.
    pub project_id: ProjectId,
    /// Owning run.
    pub run_id: RunId,
    /// The task goal; must not be empty.
    pub goal: String,
    /// The project revision the plan is built against.
    pub base_revision: RevisionId,
    /// Authoritative user constraints; always supplied in full.
    pub constraints: Vec<UserConstraint>,
    /// Previously recorded assumptions (seeded context).
    pub assumptions: Vec<Assumption>,
    /// Evidence references relevant to the goal.
    pub evidence: Vec<EvidenceRef>,
    /// Images relevant to the goal (LM-012 declarations, loaded and
    /// verified under the caller-provided image directory).
    pub images: Vec<ObservationImage>,
    /// Context budget for the exchange.
    pub budget: ContextBudget,
    /// Token budget for the response; at least 1.
    pub max_output_tokens: u32,
}

impl PlanningRequest {
    /// Creates and validates a planning request.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError`] for an empty goal, duplicate constraint,
    /// assumption or image ids, more than [`MAX_ASSUMPTIONS`] assumptions,
    /// invalid evidence references, an invalid budget or a
    /// `max_output_tokens` below 1.
    #[allow(clippy::too_many_arguments)]
    pub fn try_new(
        plan_id: PlanId,
        project_id: ProjectId,
        run_id: RunId,
        goal: impl Into<String>,
        base_revision: RevisionId,
        constraints: Vec<UserConstraint>,
        assumptions: Vec<Assumption>,
        evidence: Vec<EvidenceRef>,
        images: Vec<ObservationImage>,
        budget: ContextBudget,
        max_output_tokens: u32,
    ) -> Result<Self, ContractError> {
        let request = Self {
            plan_id,
            project_id,
            run_id,
            goal: goal.into(),
            base_revision,
            constraints,
            assumptions,
            evidence,
            images,
            budget,
            max_output_tokens,
        };
        request.validate()?;
        Ok(request)
    }

    /// Re-validates the whole request.
    ///
    /// # Errors
    ///
    /// As [`Self::try_new`].
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.goal.trim().is_empty() {
            return Err(ContractError::invalid_field("goal", "must not be empty"));
        }
        if self.max_output_tokens < 1 {
            return Err(ContractError::invalid_field(
                "max_output_tokens",
                "must be at least 1",
            ));
        }
        self.budget.validate()?;
        let mut constraint_ids: BTreeSet<&str> = BTreeSet::new();
        for constraint in &self.constraints {
            constraint.validate()?;
            if !constraint_ids.insert(constraint.constraint_id.as_str()) {
                return Err(ContractError::invalid_id(
                    ConstraintId::KIND,
                    format!("duplicate constraint id '{}'", constraint.constraint_id),
                ));
            }
        }
        if self.assumptions.len() > MAX_ASSUMPTIONS {
            return Err(ContractError::invalid_field(
                "assumptions",
                format!(
                    "request carries {} assumptions; the limit is {MAX_ASSUMPTIONS}",
                    self.assumptions.len()
                ),
            ));
        }
        let mut assumption_ids: BTreeSet<&str> = BTreeSet::new();
        for assumption in &self.assumptions {
            assumption.validate()?;
            if !assumption_ids.insert(assumption.assumption_id.as_str()) {
                return Err(ContractError::invalid_id(
                    AssumptionId::KIND,
                    format!("duplicate assumption id '{}'", assumption.assumption_id),
                ));
            }
        }
        for reference in &self.evidence {
            reference.validate()?;
        }
        let mut image_ids: BTreeSet<&str> = BTreeSet::new();
        for image in &self.images {
            image.validate()?;
            if !image_ids.insert(image.image_id.as_str()) {
                return Err(ContractError::invalid_id(
                    ImageId::KIND,
                    format!("duplicate image id '{}'", image.image_id),
                ));
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Plan summaries (DESIGN.md 5.3)
// ---------------------------------------------------------------------------

/// A compact, pending view of a plan (DESIGN.md 5.3: "checkpoint and
/// summarize"). Summaries carry references — constraint and assumption ids,
/// full evidence references, bounded findings — so a resumed run can see
/// the task state without replaying the whole plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanSummary {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// The plan this summarizes.
    pub plan_id: PlanId,
    /// Owning project; storage enforces project isolation.
    pub project_id: ProjectId,
    /// Owning run.
    pub run_id: RunId,
    /// The task goal.
    pub goal: String,
    /// The project revision this summary reflects.
    pub current_revision: RevisionId,
    /// References to the authoritative constraints (by id).
    pub constraints: Vec<ConstraintId>,
    /// References to the recorded assumptions (by id).
    pub assumptions: Vec<AssumptionId>,
    /// Steps not yet completed, without arguments (the plan is the
    /// execution source; the summary is the state view). `depends_on`
    /// entries may reference steps already completed and therefore absent
    /// from this list.
    pub pending_steps: Vec<PendingStep>,
    /// Bounded findings recorded so far (at most
    /// [`MAX_SUMMARY_FINDINGS`]).
    pub findings: Vec<String>,
    /// Evidence references relevant to the task (full references).
    pub evidence: Vec<EvidenceRef>,
}

impl PlanSummary {
    /// Creates a summary with the current contract version.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        plan_id: PlanId,
        project_id: ProjectId,
        run_id: RunId,
        goal: impl Into<String>,
        current_revision: RevisionId,
        constraints: Vec<ConstraintId>,
        assumptions: Vec<AssumptionId>,
        pending_steps: Vec<PendingStep>,
        findings: Vec<String>,
        evidence: Vec<EvidenceRef>,
    ) -> Self {
        Self {
            contract_version: CONTRACT_VERSION,
            plan_id,
            project_id,
            run_id,
            goal: goal.into(),
            current_revision,
            constraints,
            assumptions,
            pending_steps,
            findings,
            evidence,
        }
    }

    /// Builds the initial summary of a fresh plan: every step pending, the
    /// current revision is the plan's base revision, findings empty and the
    /// evidence taken from the recorded context.
    #[must_use]
    pub fn from_plan(plan: &Plan) -> Self {
        Self {
            contract_version: CONTRACT_VERSION,
            plan_id: plan.plan_id.clone(),
            project_id: plan.project_id.clone(),
            run_id: plan.run_id.clone(),
            goal: plan.goal.clone(),
            current_revision: plan.base_revision.clone(),
            constraints: plan
                .constraints
                .iter()
                .map(|constraint| constraint.constraint_id.clone())
                .collect(),
            assumptions: plan
                .assumptions
                .iter()
                .map(|assumption| assumption.assumption_id.clone())
                .collect(),
            pending_steps: plan
                .steps
                .iter()
                .map(|step| PendingStep {
                    step_id: step.step_id.clone(),
                    operation: step.operation.clone(),
                    version: step.version,
                    depends_on: step.depends_on.clone(),
                    expected_revision: step.expected_revision.clone(),
                })
                .collect(),
            findings: Vec::new(),
            evidence: plan.context.evidence_included.clone(),
        }
    }

    /// Validates the summary.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError`] for an unsupported contract version, an
    /// empty goal, duplicate constraint/assumption/step ids, self- or
    /// repeated step dependencies, more than [`MAX_SUMMARY_FINDINGS`]
    /// findings or an empty finding, or invalid evidence references.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("plan summary", self.contract_version)?;
        if self.goal.trim().is_empty() {
            return Err(ContractError::invalid_field("goal", "must not be empty"));
        }
        let mut constraint_ids: BTreeSet<&str> = BTreeSet::new();
        for id in &self.constraints {
            if !constraint_ids.insert(id.as_str()) {
                return Err(ContractError::invalid_id(
                    ConstraintId::KIND,
                    format!("duplicate constraint id '{id}' in summary"),
                ));
            }
        }
        let mut assumption_ids: BTreeSet<&str> = BTreeSet::new();
        for id in &self.assumptions {
            if !assumption_ids.insert(id.as_str()) {
                return Err(ContractError::invalid_id(
                    AssumptionId::KIND,
                    format!("duplicate assumption id '{id}' in summary"),
                ));
            }
        }
        if self.findings.len() > MAX_SUMMARY_FINDINGS {
            return Err(ContractError::invalid_field(
                "findings",
                format!(
                    "summary carries {} findings; the limit is \
                     {MAX_SUMMARY_FINDINGS}",
                    self.findings.len()
                ),
            ));
        }
        for finding in &self.findings {
            if finding.trim().is_empty() {
                return Err(ContractError::invalid_field(
                    "findings",
                    "a finding must not be empty",
                ));
            }
        }
        let mut step_ids: BTreeSet<&str> = BTreeSet::new();
        for step in &self.pending_steps {
            if !step_ids.insert(step.step_id.as_str()) {
                return Err(ContractError::invalid_id(
                    PlanStepId::KIND,
                    format!("duplicate step id '{}' in summary", step.step_id),
                ));
            }
            let mut seen: BTreeSet<&PlanStepId> = BTreeSet::new();
            for dependency in &step.depends_on {
                if dependency == &step.step_id {
                    return Err(ContractError::invalid_field(
                        "pending_steps",
                        format!("step '{}' depends on itself", step.step_id),
                    ));
                }
                if !seen.insert(dependency) {
                    return Err(ContractError::invalid_field(
                        "pending_steps",
                        format!("step '{}' repeats dependency '{dependency}'", step.step_id),
                    ));
                }
            }
        }
        for reference in &self.evidence {
            reference.validate()?;
        }
        Ok(())
    }
}

/// One not-yet-completed step of a [`PlanSummary`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingStep {
    /// The step identifier.
    pub step_id: PlanStepId,
    /// The registered operation.
    pub operation: OperationName,
    /// The pinned operation schema version, when pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// Step ids that must complete first (possibly completed steps absent
    /// from this summary).
    pub depends_on: Vec<PlanStepId>,
    /// The revision this step is expected to apply to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<RevisionId>,
}

// ---------------------------------------------------------------------------
// Proposal parsing (strict, local — DESIGN.md 5.2)
// ---------------------------------------------------------------------------

/// One step as proposed by the model, before registry validation.
#[derive(Debug)]
struct ProposedStep {
    step_id: String,
    operation: String,
    version: Option<u32>,
    arguments: Value,
    depends_on: Vec<String>,
}

/// A parsed model proposal.
#[derive(Debug)]
enum Proposal {
    /// The model asks the user a clarifying question.
    Clarify { question: String, reason: String },
    /// The model proposes steps (plus optional new assumption statements).
    Steps {
        assumptions: Vec<String>,
        steps: Vec<ProposedStep>,
    },
}

/// Parses the model's proposal text strictly. Every problem is collected
/// (one exchange reports everything wrong); any problem rejects the
/// proposal.
fn parse_proposal(text: &str) -> Result<Proposal, Vec<RejectionReason>> {
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            return Err(vec![malformed(format!(
                "response is not valid JSON: {error}"
            ))]);
        }
    };
    let Some(object) = value.as_object() else {
        return Err(vec![malformed("response is not a JSON object")]);
    };

    let mut reasons = Vec::new();
    for key in object.keys() {
        if !matches!(key.as_str(), "clarification" | "assumptions" | "steps") {
            reasons.push(malformed(format!("unexpected top-level key '{key}'")));
        }
    }

    // A valid clarification takes precedence over everything else (the
    // planner asks the user instead of guessing); sibling keys are ignored.
    if let Some(clarification) = object.get("clarification") {
        let mut clarification_reasons = Vec::new();
        if let Some((question, reason)) =
            parse_clarification(clarification, &mut clarification_reasons)
        {
            return Ok(Proposal::Clarify { question, reason });
        }
        clarification_reasons.extend(reasons);
        return Err(clarification_reasons);
    }

    let Some(steps_value) = object.get("steps") else {
        reasons.push(rejection(
            RejectionKind::NoSteps,
            "the proposal contains neither 'clarification' nor 'steps'",
        ));
        return Err(reasons);
    };
    let Some(array) = steps_value.as_array() else {
        reasons.push(malformed("'steps' must be an array"));
        return Err(reasons);
    };
    if array.is_empty() {
        reasons.push(rejection(
            RejectionKind::NoSteps,
            "the proposal contains no steps; if the goal is ambiguous or \
             not achievable, propose 'clarification' instead",
        ));
        return Err(reasons);
    }
    if array.len() > MAX_PLAN_STEPS {
        reasons.push(rejection(
            RejectionKind::TooManySteps,
            format!(
                "the proposal contains {} steps; the limit is {MAX_PLAN_STEPS}",
                array.len()
            ),
        ));
    }

    let mut steps = Vec::with_capacity(array.len());
    for step in array {
        if let Some(parsed) = parse_step(step, &mut reasons) {
            if steps
                .iter()
                .any(|existing: &ProposedStep| existing.step_id == parsed.step_id)
            {
                reasons.push(rejection(
                    RejectionKind::DuplicateStepId,
                    format!("duplicate step id '{}'", parsed.step_id),
                ));
            }
            steps.push(parsed);
        }
    }

    let assumptions = match object.get("assumptions") {
        None => Vec::new(),
        Some(value) => parse_assumptions(value, &mut reasons)?,
    };
    if !reasons.is_empty() {
        return Err(reasons);
    }
    Ok(Proposal::Steps { assumptions, steps })
}

fn parse_clarification(
    value: &Value,
    reasons: &mut Vec<RejectionReason>,
) -> Option<(String, String)> {
    let Some(object) = value.as_object() else {
        reasons.push(malformed("'clarification' must be a JSON object"));
        return None;
    };
    let mut question = None;
    let mut reason = None;
    for (key, value) in object {
        match key.as_str() {
            "question" => match value.as_str().map(str::trim) {
                Some(question_text) if !question_text.is_empty() => {
                    question = Some(question_text.to_owned());
                }
                _ => reasons.push(malformed(
                    "clarification 'question' must be a non-empty string",
                )),
            },
            "reason" => match value.as_str().map(str::trim) {
                Some(reason_text) if !reason_text.is_empty() => {
                    reason = Some(reason_text.to_owned());
                }
                _ => reasons.push(malformed(
                    "clarification 'reason' must be a non-empty string",
                )),
            },
            other => reasons.push(malformed(format!("unexpected clarification key '{other}'"))),
        }
    }
    if !object.contains_key("question") {
        reasons.push(malformed("clarification is missing 'question'"));
    }
    if !object.contains_key("reason") {
        reasons.push(malformed("clarification is missing 'reason'"));
    }
    match (question, reason) {
        (Some(question), Some(reason)) => Some((question, reason)),
        _ => None,
    }
}

fn parse_step(value: &Value, reasons: &mut Vec<RejectionReason>) -> Option<ProposedStep> {
    let Some(object) = value.as_object() else {
        reasons.push(malformed("each step must be a JSON object"));
        return None;
    };
    let mut step_id = None;
    let mut operation = None;
    let mut version = None;
    let mut arguments = None;
    let mut depends_on = Vec::new();
    for (key, value) in object {
        match key.as_str() {
            "step_id" => match value.as_str() {
                Some(text) => match PlanStepId::new(text) {
                    Ok(id) => step_id = Some(id.as_str().to_owned()),
                    Err(error) => reasons.push(malformed(format!(
                        "step_id '{text}' is not a valid identifier: {error}"
                    ))),
                },
                None => reasons.push(malformed("'step_id' must be a string")),
            },
            "operation" => match value.as_str() {
                Some(text) if !text.trim().is_empty() => operation = Some(text.to_owned()),
                _ => reasons.push(malformed("'operation' must be a non-empty string")),
            },
            "version" => match value.as_u64() {
                Some(number) if number <= u64::from(u32::MAX) && number >= 1 => {
                    version = Some(number as u32);
                }
                _ => reasons.push(malformed("'version' must be an integer >= 1")),
            },
            "arguments" => match value.as_object() {
                Some(fields) => arguments = Some(Value::Object(fields.clone())),
                None => reasons.push(malformed("'arguments' must be a JSON object")),
            },
            "depends_on" => match value.as_array() {
                Some(dependencies) => {
                    let mut seen: BTreeSet<String> = BTreeSet::new();
                    let mut parsed = Vec::with_capacity(dependencies.len());
                    let mut failed = false;
                    for (index, dependency) in dependencies.iter().enumerate() {
                        match dependency
                            .as_str()
                            .and_then(|text| PlanStepId::new(text).ok())
                        {
                            Some(id) => {
                                if !seen.insert(id.as_str().to_owned()) {
                                    reasons.push(malformed(format!(
                                        "'depends_on' repeats step '{id}'"
                                    )));
                                    failed = true;
                                }
                                parsed.push(id.as_str().to_owned());
                            }
                            None => {
                                reasons.push(malformed(format!(
                                    "'depends_on'[{index}] is not a valid step identifier"
                                )));
                                failed = true;
                            }
                        }
                    }
                    if !failed {
                        depends_on = parsed;
                    }
                }
                None => reasons.push(malformed(
                    "'depends_on' must be an array of step identifiers",
                )),
            },
            "expected_revision" => reasons.push(malformed(
                "key 'expected_revision' is not accepted in proposals; the \
                 planner assigns expected revisions",
            )),
            other => reasons.push(malformed(format!("unexpected step key '{other}'"))),
        }
    }
    if !object.contains_key("arguments") {
        reasons.push(malformed("step is missing 'arguments'"));
    }
    let Some(step_id) = step_id else {
        reasons.push(malformed("step is missing 'step_id'"));
        return None;
    };
    let Some(operation) = operation else {
        reasons.push(malformed("step is missing 'operation'"));
        return None;
    };
    let arguments = arguments?;
    Some(ProposedStep {
        step_id,
        operation,
        version,
        arguments,
        depends_on,
    })
}

fn parse_assumptions(
    value: &Value,
    reasons: &mut Vec<RejectionReason>,
) -> Result<Vec<String>, Vec<RejectionReason>> {
    let Some(array) = value.as_array() else {
        reasons.push(malformed("'assumptions' must be an array"));
        return Err(std::mem::take(reasons));
    };
    if array.len() > MAX_PROPOSED_ASSUMPTIONS {
        reasons.push(malformed(format!(
            "the proposal adds {} assumptions; the limit is \
             {MAX_PROPOSED_ASSUMPTIONS}",
            array.len()
        )));
    }
    let mut statements = Vec::with_capacity(array.len());
    for (index, item) in array.iter().enumerate() {
        let Some(object) = item.as_object() else {
            reasons.push(malformed(format!(
                "assumption {index} must be a JSON object"
            )));
            continue;
        };
        for key in object.keys() {
            if key != "statement" {
                reasons.push(malformed(format!("unexpected assumption key '{key}'")));
            }
        }
        match object
            .get("statement")
            .and_then(Value::as_str)
            .map(str::trim)
        {
            Some(statement) if !statement.is_empty() => {
                statements.push(statement.to_owned());
            }
            _ => {
                if object.contains_key("statement") {
                    reasons.push(malformed(format!(
                        "assumption {index} 'statement' must be a non-empty string"
                    )));
                } else {
                    reasons.push(malformed(format!(
                        "assumption {index} is missing 'statement'"
                    )));
                }
            }
        }
    }
    if !reasons.is_empty() {
        return Err(std::mem::take(reasons));
    }
    Ok(statements)
}

// ---------------------------------------------------------------------------
// Step validation against the registry (DESIGN.md 3.5: the core validates)
// ---------------------------------------------------------------------------

/// Validates proposed steps against the operation registry and assembles
/// [`PlannedStep`]s with service-assigned expected revisions.
///
/// Every problem is collected: unknown operations, arguments rejected by
/// the operation schema, unavailable versions, unknown dependencies and
/// dependency cycles. A step with dependencies never carries an expected
/// revision (only the base revision is known at plan time); a
/// dependency-free step is pinned to the base revision.
fn validate_steps(
    proposed: &[ProposedStep],
    base_revision: &RevisionId,
    registry: &OperationRegistry,
) -> Result<Vec<PlannedStep>, Vec<RejectionReason>> {
    let mut reasons = Vec::new();
    let mut steps = Vec::with_capacity(proposed.len());
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for step in proposed {
        if !seen.insert(step.step_id.clone()) {
            reasons.push(rejection(
                RejectionKind::DuplicateStepId,
                format!("duplicate step id '{}'", step.step_id),
            ));
            continue;
        }
        let name = match OperationName::new(step.operation.clone()) {
            Ok(name) => name,
            Err(error) => {
                reasons.push(rejection(
                    RejectionKind::UnknownOperation,
                    format!(
                        "step '{}': operation '{}' is not a valid operation \
                         name: {error}",
                        step.step_id, step.operation
                    ),
                ));
                continue;
            }
        };
        let definition = match registry.resolve(&name, step.version) {
            Ok(definition) => definition,
            Err(error) => {
                let kind = match &error {
                    ContractError::InvalidField { field, .. } if field == "operation" => {
                        RejectionKind::UnknownOperation
                    }
                    _ => RejectionKind::InvalidArguments,
                };
                reasons.push(rejection(kind, format!("step '{}': {error}", step.step_id)));
                continue;
            }
        };
        if let Err(error) = registry.validate_arguments(definition, &step.arguments) {
            reasons.push(rejection(
                RejectionKind::InvalidArguments,
                format!("step '{}': arguments rejected: {error}", step.step_id),
            ));
            continue;
        }
        let mut depends_on = Vec::with_capacity(step.depends_on.len());
        let mut ids_valid = true;
        for dependency in &step.depends_on {
            match PlanStepId::new(dependency.clone()) {
                Ok(id) => depends_on.push(id),
                Err(error) => {
                    reasons.push(malformed(format!(
                        "step '{}': dependency '{dependency}' is not a \
                         valid step identifier: {error}",
                        step.step_id
                    )));
                    ids_valid = false;
                }
            }
        }
        if !ids_valid {
            continue;
        }
        let expected_revision = if step.depends_on.is_empty() {
            Some(base_revision.clone())
        } else {
            None
        };
        match PlanStepId::new(step.step_id.clone()) {
            Ok(step_id) => match PlannedStep::try_new(
                step_id,
                name,
                step.version,
                step.arguments.clone(),
                depends_on,
                expected_revision,
            ) {
                Ok(built) => steps.push(built),
                Err(error) => reasons.push(rejection(
                    RejectionKind::MalformedResponse,
                    format!("step '{}': {error}", step.step_id),
                )),
            },
            Err(error) => reasons.push(rejection(
                RejectionKind::MalformedResponse,
                format!("step '{}': {error}", step.step_id),
            )),
        }
    }
    if !reasons.is_empty() {
        return Err(reasons);
    }
    check_step_graph(&steps)?;
    Ok(steps)
}

/// Generates a deterministic assumption id not already in use.
fn generate_assumption_id(existing: &[Assumption]) -> AssumptionId {
    let mut counter = 0usize;
    loop {
        let candidate = format!("assumption-{counter:03}");
        if !existing
            .iter()
            .any(|assumption| assumption.assumption_id.as_str() == candidate)
        {
            return AssumptionId::new(candidate)
                .expect("generated assumption ids are valid tokens");
        }
        counter += 1;
    }
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

/// One declared image loaded from disk and verified for sending.
struct LoadedPlanImage {
    spec: ObservationImage,
    payload: crate::provider::ProviderImage,
}

/// The planning service (DESIGN.md 3.5, 5.3, 6, 7.3): one planning agent
/// translating task goals into bounded, validated plans.
///
/// Works with any [`ProviderAdapter`]; the arrangement (native multimodal
/// provider or a separately configured planning provider) is a wiring
/// choice of the caller and invisible to the contract. The service never
/// executes proposed operations — it validates them and produces plan
/// documents for the orchestrator (LM-014).
#[derive(Clone)]
pub struct PlanningService {
    adapter: Arc<dyn ProviderAdapter>,
}

impl PlanningService {
    /// Creates a service around a provider adapter.
    #[must_use]
    pub fn new(adapter: Arc<dyn ProviderAdapter>) -> Self {
        Self { adapter }
    }

    /// Plans one task.
    ///
    /// Flow (DESIGN.md 3.5, 5.3): validate the request, gate on the
    /// provider's image-input capability *before any filesystem access*,
    /// load and verify the images that fit the budget, assemble the context
    /// within budget, exchange with the provider, then parse and validate
    /// the proposal strictly and locally. Failures of the exchange are
    /// [`PlanningError`]; verdicts on the proposal are
    /// [`PlanOutcome`]s.
    ///
    /// # Errors
    ///
    /// Returns [`PlanningError::Setup`] for an invalid request, an
    /// inaccessible image directory or a declared image that cannot be
    /// loaded or verified; [`PlanningError::Provider`] for exchange
    /// failures; and [`PlanningError::ImagesWithoutImageInput`] when the
    /// request declares images the provider cannot see.
    pub fn plan(
        &self,
        request: &PlanningRequest,
        registry: &OperationRegistry,
        image_dir: &Path,
        cancellation: &CancellationToken,
    ) -> Result<PlanOutcome, PlanningError> {
        // Defensive re-validation: request fields are public, so callers
        // can bypass construction (LM-011/012 pattern: validate before acting).
        request.validate().map_err(PlanningError::Setup)?;

        // A3: images the provider cannot see are never silently dropped —
        // and the check precedes any filesystem access or exchange.
        let images_to_send: Vec<&ObservationImage> = request
            .images
            .iter()
            .take(request.budget.max_images)
            .collect();
        let capabilities = self.adapter.capabilities();
        if !images_to_send.is_empty() && !capabilities.image_input_available() {
            return Err(PlanningError::ImagesWithoutImageInput);
        }

        // Load and verify every image that will be sent before the exchange
        // (fail-closed: a silently missing reference would weaken every
        // step grounded in it).
        let mut loaded: Vec<LoadedPlanImage> = Vec::with_capacity(images_to_send.len());
        if !images_to_send.is_empty() {
            let base_dir = fs::canonicalize(image_dir).map_err(|error| {
                PlanningError::Setup(ContractError::invalid_field(
                    "image_dir",
                    format!(
                        "image directory '{}' is not accessible: {error}",
                        image_dir.display()
                    ),
                ))
            })?;
            for spec in images_to_send {
                let payload = load_image_payload(spec, &base_dir).map_err(|error| {
                    let detail = match error {
                        ImageLoadError::Missing(detail) | ImageLoadError::Incompatible(detail) => {
                            detail
                        }
                    };
                    PlanningError::Setup(ContractError::invalid_field("images", detail))
                })?;
                loaded.push(LoadedPlanImage {
                    spec: spec.clone(),
                    payload,
                });
            }
        }

        // Assemble the context within budget and record what was supplied.
        let definitions: Vec<&OperationDefinition> = registry.definitions().collect();
        let assembly = assemble_context(
            &request.goal,
            &request.constraints,
            &request.assumptions,
            &request.evidence,
            &definitions,
            &request.images,
            &request.budget,
        );

        // Build the request: system instructions, then the assembled
        // context, then each image introduced by its label. No
        // ResponseSchema is attached (module docs): proposals are
        // prompt-based JSON with strict local parsing.
        let mut parts = vec![ContentPart::Text(format!(
            "Plan the following task.\n\n{}",
            assembly.sections.join("\n\n")
        ))];
        for image in &loaded {
            parts.push(ContentPart::Text(image_label(&image.spec)));
            parts.push(ContentPart::Image(image.payload.clone()));
        }
        parts.push(ContentPart::Text(
            "Propose the plan now as the single JSON object described in \
             the instructions."
                .to_owned(),
        ));
        let provider_request = ProviderRequest::try_new(
            vec![
                ProviderMessage::try_new(
                    ProviderRole::System,
                    vec![ContentPart::Text(SYSTEM_INSTRUCTIONS.to_owned())],
                )
                .map_err(PlanningError::Setup)?,
                ProviderMessage::try_new(ProviderRole::User, parts)
                    .map_err(PlanningError::Setup)?,
            ],
            GenerationLimits::try_new(Some(request.max_output_tokens), None)
                .map_err(PlanningError::Setup)?,
        )
        .map_err(PlanningError::Setup)?;

        // The exchange. Cancellation is the adapter's contract (checked
        // before sending and while waiting); failures propagate unchanged.
        let response = self
            .adapter
            .complete(&provider_request, cancellation)
            .map_err(PlanningError::Provider)?;
        let provider = self.provider_info(&response);

        // An unreliable finish can never yield a plan, whatever the text
        // contains (a truncated proposal is not a proposal).
        match response.finish_reason {
            FinishReason::Length => {
                return Ok(rejected(rejection(
                    RejectionKind::UnreliableResponse,
                    "the response was truncated at the token limit; a \
                     truncated proposal is never a plan",
                )));
            }
            FinishReason::ContentFilter => {
                return Ok(rejected(rejection(
                    RejectionKind::UnreliableResponse,
                    "the provider's content filter intervened",
                )));
            }
            FinishReason::ToolCalls => {
                return Ok(rejected(rejection(
                    RejectionKind::UnreliableResponse,
                    "the provider returned tool calls; planning expects a \
                     text proposal",
                )));
            }
            FinishReason::Stop | FinishReason::Other(_) => {}
        }
        let Some(text) = response.text else {
            return Ok(rejected(rejection(
                RejectionKind::UnreliableResponse,
                "the provider returned no content",
            )));
        };

        // Parse strictly, validate against the registry, build the plan.
        match parse_proposal(&text) {
            Err(reasons) => Ok(rejected_many(reasons)),
            Ok(Proposal::Clarify { question, reason }) => Ok(PlanOutcome::NeedsClarification(
                Box::new(ClarificationOutcome {
                    question,
                    reason,
                    provider,
                }),
            )),
            Ok(Proposal::Steps { assumptions, steps }) => {
                match validate_steps(&steps, &request.base_revision, registry) {
                    Err(reasons) => Ok(rejected_many(reasons)),
                    Ok(steps) => {
                        // Merge model-proposed assumptions: exact duplicates of
                        // recorded assumptions are skipped; ids are generated
                        // deterministically; the total stays within
                        // MAX_ASSUMPTIONS.
                        let mut merged = request.assumptions.clone();
                        for statement in assumptions {
                            if merged
                                .iter()
                                .any(|existing| existing.statement == statement)
                            {
                                continue;
                            }
                            if merged.len() >= MAX_ASSUMPTIONS {
                                return Ok(rejected(rejection(
                                    RejectionKind::TooManyAssumptions,
                                    format!(
                                        "the proposal adds assumptions beyond \
                                     the plan's capacity of {MAX_ASSUMPTIONS}"
                                    ),
                                )));
                            }
                            match Assumption::try_new(generate_assumption_id(&merged), statement) {
                                Ok(assumption) => merged.push(assumption),
                                Err(error) => {
                                    return Ok(rejected(rejection(
                                        RejectionKind::MalformedResponse,
                                        format!("proposed assumption rejected: {error}"),
                                    )));
                                }
                            }
                        }
                        let plan = Plan::new(
                            request.plan_id.clone(),
                            request.project_id.clone(),
                            request.run_id.clone(),
                            request.goal.clone(),
                            request.base_revision.clone(),
                            request.constraints.clone(),
                            merged,
                            steps,
                            assembly.record.clone(),
                            provider,
                        );
                        // The plan must validate: every gate above ran, so a
                        // failure here is an internal inconsistency — fail
                        // closed rather than emit an unvalidated plan.
                        if let Err(error) = plan.validate() {
                            return Err(PlanningError::Setup(error));
                        }
                        Ok(PlanOutcome::Planned(Box::new(plan)))
                    }
                }
            }
        }
    }

    /// Records the exchange provenance with the post-exchange capability
    /// states (runtime downgrades during the exchange are reflected).
    fn provider_info(&self, response: &ProviderResponse) -> PlanProviderInfo {
        let descriptor = self.adapter.descriptor();
        let after = self.adapter.capabilities();
        PlanProviderInfo {
            provider_id: descriptor.provider_id.clone(),
            display_name: descriptor.display_name.clone(),
            protocol: descriptor.protocol.clone(),
            model_echo: response.model.clone(),
            image_input: crate::vision::capability_state_label(after.image_input).to_owned(),
            structured_output_requested: false,
        }
    }
}

fn rejected(reason: RejectionReason) -> PlanOutcome {
    PlanOutcome::Rejected(Box::new(PlanRejection {
        reasons: vec![reason],
    }))
}

fn rejected_many(reasons: Vec<RejectionReason>) -> PlanOutcome {
    PlanOutcome::Rejected(Box::new(PlanRejection { reasons }))
}

#[cfg(test)]
mod tests;
