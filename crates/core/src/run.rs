//! Run state machine, run events and the deterministic run engine
//! (LM-005; DESIGN.md 3.5, 11.3).
//!
//! DESIGN.md 3.5: "Use a bounded state machine for task execution. A run
//! starts in a prepared state after input validation. It moves through
//! planning, execution, inspection, and evaluation. Evaluation can lead to
//! another correction cycle, completion, a request for user input, or an
//! incomplete result. Cancellation and failure preserve the last verified
//! checkpoint." and "The core owns transitions and validates model
//! proposals."
//!
//! This module provides:
//!
//! - [`RunState`]: the ten bounded states with an enforced transition table
//!   ([`RunState::can_transition`]); terminal states have no outgoing edges.
//! - [`RunBudget`]: configurable execution budgets (action limit, runtime
//!   limit); both are optional and unbounded by default.
//! - [`RunEvent`] / [`RunEventKind`]: the structured event stream DESIGN.md
//!   3.5 requires ("state changes, tool results, findings, budget use, and
//!   requests for user decisions"). The variant set is fixed up front to the
//!   full DESIGN.md 3.5 enumeration because adding enum variants later
//!   requires a contract version bump (docs/contract-compatibility.md §5).
//! - [`RunStateRecord`]: the persisted run state cache
//!   (`runs/<run_id>/run_state.json`).
//! - [`PlannedAction`]: the DESIGN.md 3.5 action tuple (action id, operation,
//!   operation version, validated arguments, expected input revision).
//! - [`ActionJournal`] / [`JournalEntry`]: the durable intent/completion
//!   records written around every side effect (LM-015; DESIGN.md 11.3:
//!   "Persist checkpoints before and after side effects. Distinguish an
//!   action that was requested from one confirmed complete.").
//! - [`InterruptedResolution`]: the user decision (retry or skip) that
//!   resolves an action whose outcome is uncertain after an interruption.
//! - [`RunEngine`]: the deterministic executor. It enforces the transition
//!   table, persists events and state, journals action intent and completion
//!   around each operation, checks cancellation (token hook and
//!   durable marker), budgets and expected revisions before executing each
//!   action through [`execute_operation`], and drives a run from `prepared`
//!   to a terminal state (`completed`, `incomplete`, `failed`, `cancelled`).
//!   A run survives process death: [`RunEngine::load`] rebuilds the pending
//!   queue from the journal, confirms completed actions against the durable
//!   event log, and refuses to resume until every uncertain action carries a
//!   user decision (LM-015 crash reconciliation).
//!
//! No model calls are made (LM-005 scope boundary): the workflow supports
//! "deterministic execution without an AI planner for testing and explicitly
//! requested manual operations" (DESIGN.md 3.5). A run therefore never
//! enters [`RunState::Waiting`] on its own; the state and the
//! [`RunEventKind::UserDecisionRequested`] variant exist for the planner
//! roles that arrive with later assignments.

use std::collections::VecDeque;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::backend::{BackendAdapter, CancellationToken, ExecutionContext, execute_operation};
use crate::contracts::{CONTRACT_VERSION, check_contract_version};
use crate::error::{ContractError, ErrorCategory};
use crate::id::{ActionId, RevisionId, RunId};
use crate::operations::{OperationName, OperationRequest, OperationStatus};
use crate::records::RunRecord;
use crate::registry::OperationRegistry;
use crate::storage::{ProjectStore, StorageError};

/// The bounded states of a run (DESIGN.md 3.5; LM-005).
///
/// A run starts [`RunState::Prepared`], moves through
/// [`RunState::Planning`], [`RunState::Executing`], [`RunState::Inspecting`]
/// and [`RunState::Evaluating`], and ends in one of the terminal states
/// [`RunState::Completed`], [`RunState::Incomplete`], [`RunState::Failed`]
/// or [`RunState::Cancelled`]. [`RunState::Waiting`] models a run that
/// requested a user decision; it resolves back to planning or execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    /// Input validated; the run has not started planning yet.
    Prepared,
    /// The plan is being built or reviewed.
    Planning,
    /// Planned actions are being executed.
    Executing,
    /// Scene state is being inspected after execution.
    Inspecting,
    /// Results are being evaluated (completion, correction cycle, wait).
    Evaluating,
    /// A user decision was requested; the run awaits input.
    Waiting,
    /// The run completed successfully. Terminal.
    Completed,
    /// The run ended with a partial result (e.g. a budget was exhausted).
    /// Terminal.
    Incomplete,
    /// The run failed with a structured error. Terminal.
    Failed,
    /// The run was cancelled. Terminal.
    Cancelled,
}

impl RunState {
    /// All states, in lifecycle order followed by the terminal states.
    pub const ALL: [RunState; 10] = [
        RunState::Prepared,
        RunState::Planning,
        RunState::Executing,
        RunState::Inspecting,
        RunState::Evaluating,
        RunState::Waiting,
        RunState::Completed,
        RunState::Incomplete,
        RunState::Failed,
        RunState::Cancelled,
    ];

    /// Returns whether `self` is a terminal state (no outgoing transitions).
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            RunState::Completed | RunState::Incomplete | RunState::Failed | RunState::Cancelled
        )
    }

    /// Returns whether a transition `from -> to` is allowed by the LM-005
    /// transition table.
    ///
    /// The table (DESIGN.md 3.5):
    ///
    /// | from | allowed targets |
    /// |---|---|
    /// | `prepared` | `planning`, `failed`, `cancelled` |
    /// | `planning` | `executing`, `failed`, `cancelled` |
    /// | `executing` | `inspecting`, `incomplete`, `failed`, `cancelled` |
    /// | `inspecting` | `evaluating`, `failed`, `cancelled` |
    /// | `evaluating` | `executing`, `completed`, `incomplete`, `waiting`, `failed`, `cancelled` |
    /// | `waiting` | `planning`, `executing`, `failed`, `cancelled` |
    ///
    /// Terminal states have no outgoing edges. Every non-terminal state can
    /// fail or be cancelled at any time (DESIGN.md 3.5: "Cancellation and
    /// failure preserve the last verified checkpoint").
    #[must_use]
    pub fn can_transition(from: RunState, to: RunState) -> bool {
        match from {
            RunState::Prepared => {
                matches!(
                    to,
                    RunState::Planning | RunState::Failed | RunState::Cancelled
                )
            }
            RunState::Planning => {
                matches!(
                    to,
                    RunState::Executing | RunState::Failed | RunState::Cancelled
                )
            }
            RunState::Executing => matches!(
                to,
                RunState::Inspecting
                    | RunState::Incomplete
                    | RunState::Failed
                    | RunState::Cancelled
            ),
            RunState::Inspecting => {
                matches!(
                    to,
                    RunState::Evaluating | RunState::Failed | RunState::Cancelled
                )
            }
            RunState::Evaluating => matches!(
                to,
                RunState::Executing
                    | RunState::Completed
                    | RunState::Incomplete
                    | RunState::Waiting
                    | RunState::Failed
                    | RunState::Cancelled
            ),
            RunState::Waiting => matches!(
                to,
                RunState::Planning | RunState::Executing | RunState::Failed | RunState::Cancelled
            ),
            RunState::Completed | RunState::Incomplete | RunState::Failed | RunState::Cancelled => {
                false
            }
        }
    }
}

/// Execution budgets for a run (DESIGN.md 3.5: "budget use"; 13.3: "Limit
/// request sizes, timeouts, process counts"). Both limits are optional;
/// an unset limit is unbounded. Exhaustion ends the run as
/// [`RunState::Incomplete`] with a [`RunEventKind::BudgetUsed`] event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RunBudget {
    /// Maximum number of actions the run may execute; unbounded when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_actions: Option<u32>,
    /// Maximum wall-clock runtime in seconds; unbounded when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runtime_secs: Option<u64>,
}

impl RunBudget {
    /// Creates an unbounded budget.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the action limit (consuming builder).
    #[must_use]
    pub fn with_max_actions(mut self, max_actions: u32) -> Self {
        self.max_actions = Some(max_actions);
        self
    }

    /// Sets the runtime limit in seconds (consuming builder).
    #[must_use]
    pub fn with_max_runtime_secs(mut self, max_runtime_secs: u64) -> Self {
        self.max_runtime_secs = Some(max_runtime_secs);
        self
    }
}

/// A structured run event (DESIGN.md 3.5: "Expose structured events for
/// state changes, tool results, findings, budget use, and requests for user
/// decisions").
///
/// Events persist one JSON object per line in `runs/<run_id>/events.jsonl`
/// (the full audit record). `seq` is 1-based and contiguous per run; `at`
/// carries Unix seconds when a real clock stamp is available. The engine
/// leaves `at` unset so persisted event streams stay deterministic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunEvent {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Run that recorded this event (owner).
    pub run_id: RunId,
    /// 1-based event sequence number within the run; must be at least 1.
    pub seq: u64,
    /// Unix seconds when the event was recorded; unset by the deterministic
    /// engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// The event payload.
    pub kind: RunEventKind,
}

impl RunEvent {
    /// Creates an event with the current contract version.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `seq` is 0.
    pub fn try_new(run_id: RunId, seq: u64, kind: RunEventKind) -> Result<Self, ContractError> {
        let event = Self {
            contract_version: CONTRACT_VERSION,
            run_id,
            seq,
            at: None,
            kind,
        };
        event.validate()?;
        Ok(event)
    }

    /// Re-validates the event, including its contract version and kind.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions, or
    /// [`ContractError::InvalidField`] for a zero `seq` or an invalid kind.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("run event", self.contract_version)?;
        if self.seq == 0 {
            return Err(ContractError::invalid_field("seq", "must be at least 1"));
        }
        self.kind.validate()
    }
}

/// The payload of a [`RunEvent`].
///
/// The variant set covers the full DESIGN.md 3.5 event enumeration up front
/// (state changes, tool/action results, findings, budget use, user-decision
/// requests) so later assignments do not need to add enum variants — that
/// would require a contract version bump (docs/contract-compatibility.md
/// §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEventKind {
    /// The run changed state.
    StateChanged {
        /// State before the transition.
        from: RunState,
        /// State after the transition.
        to: RunState,
    },
    /// An action started executing.
    ActionStarted {
        /// Identifier of the action (DESIGN.md 3.5 action tuple).
        action_id: ActionId,
        /// Operation the action executes.
        operation: OperationName,
    },
    /// An action finished (succeeded, failed or was cancelled before
    /// completion).
    ActionFinished {
        /// Identifier of the action.
        action_id: ActionId,
        /// Terminal status of the action.
        status: OperationStatus,
        /// Structured failure; required for `failed`, forbidden otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ContractError>,
    },
    /// An observation or finding from an action or an inspection.
    Finding {
        /// Action that produced the finding, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_id: Option<ActionId>,
        /// Human-readable finding; must be non-empty.
        message: String,
    },
    /// A budget was exhausted.
    BudgetUsed {
        /// Budget that was exhausted; known values are `actions` and
        /// `runtime`. Must be non-empty.
        resource: String,
        /// Value used at the time of the event (action count or elapsed
        /// seconds).
        used: u64,
    },
    /// The run requested a user decision (DESIGN.md 3.5: "a request for
    /// user input").
    UserDecisionRequested {
        /// The question put to the user; must be non-empty.
        prompt: String,
    },
}

impl RunEventKind {
    /// Re-validates the kind's fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when a `state_changed` event
    /// does not change state, an `action_finished` event pairs a non-failed
    /// status with an error (or a failed status without one), or a text
    /// field is empty.
    pub fn validate(&self) -> Result<(), ContractError> {
        match self {
            Self::StateChanged { from, to } => {
                if from == to {
                    return Err(ContractError::invalid_field(
                        "kind.to",
                        "a state change must change state",
                    ));
                }
                Ok(())
            }
            Self::ActionStarted { .. } => Ok(()),
            Self::ActionFinished { status, error, .. } => match status {
                OperationStatus::Failed => {
                    if error.is_none() {
                        return Err(ContractError::invalid_field(
                            "kind.error",
                            "a failed action must carry a structured error",
                        ));
                    }
                    Ok(())
                }
                OperationStatus::Succeeded | OperationStatus::Cancelled => {
                    if error.is_some() {
                        return Err(ContractError::invalid_field(
                            "kind.error",
                            "only failed actions may carry an error",
                        ));
                    }
                    Ok(())
                }
                OperationStatus::Queued | OperationStatus::Running => {
                    Err(ContractError::invalid_field(
                        "kind.status",
                        "action_finished must record a terminal status",
                    ))
                }
            },
            Self::Finding { message, .. } => {
                if message.is_empty() {
                    return Err(ContractError::invalid_field(
                        "kind.message",
                        "must not be empty",
                    ));
                }
                Ok(())
            }
            Self::BudgetUsed { resource, .. } => {
                if resource.is_empty() {
                    return Err(ContractError::invalid_field(
                        "kind.resource",
                        "must not be empty",
                    ));
                }
                Ok(())
            }
            Self::UserDecisionRequested { prompt } => {
                if prompt.is_empty() {
                    return Err(ContractError::invalid_field(
                        "kind.prompt",
                        "must not be empty",
                    ));
                }
                Ok(())
            }
        }
    }
}

/// The persisted run state cache (`runs/<run_id>/run_state.json`;
/// DESIGN.md 11.3: a run records its budget, current step and accepted
/// revision).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunStateRecord {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Run this state belongs to (owner).
    pub run_id: RunId,
    /// Current state in the run state machine.
    pub state: RunState,
    /// Execution budgets for this run.
    pub budget: RunBudget,
    /// Number of actions executed so far.
    pub actions_executed: u32,
    /// Last accepted revision, chained from operation results; `None` until
    /// an action reports a revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<RevisionId>,
    /// Sequence number of the last persisted event; must not exceed the
    /// number of events on disk (a crash between event append and state
    /// write leaves the state file one event behind, which stays valid).
    pub last_event_seq: u64,
}

impl RunStateRecord {
    /// Creates a prepared state record with the given budgets.
    pub fn try_new(run_id: RunId, budget: RunBudget) -> Result<Self, ContractError> {
        let record = Self {
            contract_version: CONTRACT_VERSION,
            run_id,
            state: RunState::Prepared,
            budget,
            actions_executed: 0,
            current_revision: None,
            last_event_seq: 0,
        };
        record.validate()?;
        Ok(record)
    }

    /// Re-validates the state record.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions.
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("run state", self.contract_version)
    }
}

/// One planned action of a run (DESIGN.md 3.5: "Each action has a run ID,
/// action ID, expected input revision, operation version, and validated
/// arguments").
///
/// The run ID lives on the owning [`RunEngine`]. Pending actions are journaled
/// durably by the engine (LM-015); this shape itself has no standalone
/// contract fixture, so it serializes like the other in-memory contract
/// inputs (embedded precedent: `InputSchema`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedAction {
    /// Identifier of this action; unique within the run.
    pub action_id: ActionId,
    /// Operation the action executes.
    pub operation: OperationName,
    /// Operation schema version to validate against; `None` resolves to the
    /// single registered version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// Operation arguments; must be a JSON object.
    pub arguments: serde_json::Value,
    /// Input revision the action expects; a mismatch is rejected as stale
    /// before execution (DESIGN.md 3.5: "Reject stale revisions").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<RevisionId>,
}

impl PlannedAction {
    /// Creates a planned action, validating its fields.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `arguments` is not a
    /// JSON object.
    pub fn try_new(
        action_id: ActionId,
        operation: OperationName,
        version: Option<u32>,
        arguments: serde_json::Value,
        expected_revision: Option<RevisionId>,
    ) -> Result<Self, ContractError> {
        let action = Self {
            action_id,
            operation,
            version,
            arguments,
            expected_revision,
        };
        action.validate()?;
        Ok(action)
    }

    /// Re-validates the action.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] when `arguments` is not a
    /// JSON object.
    pub fn validate(&self) -> Result<(), ContractError> {
        if !self.arguments.is_object() {
            return Err(ContractError::invalid_field(
                "arguments",
                "must be a JSON object",
            ));
        }
        Ok(())
    }
}

/// One journaled action of a run (LM-015; DESIGN.md 11.3: "Distinguish an
/// action that was requested from one confirmed complete").
///
/// The embedded [`PlannedAction`] is the intent record (written before the
/// side effect); [`JournalEntry::status`] tracks the lifecycle:
///
/// - `queued`: intent persisted, operation not dispatched yet — safe to
///   execute exactly once on resume;
/// - `running`: dispatched; the operation may or may not have run. Without a
///   matching `action_finished` event in the durable log the outcome is
///   uncertain and requires a user decision ([`InterruptedResolution`]);
/// - terminal (`succeeded`, `failed`, `cancelled`): completion confirmed and
///   persisted — never repeated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalEntry {
    /// The planned action this entry journals.
    pub action: PlannedAction,
    /// Lifecycle status of the action.
    pub status: OperationStatus,
    /// Optional note recorded with a user decision (retry/skip), a failure or
    /// a cancellation; must be kept when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The durable action journal of a run (`runs/<run_id>/actions.json`;
/// LM-015, DESIGN.md 11.3: "Persist checkpoints before and after side
/// effects").
///
/// The engine rewrites the whole journal atomically at every lifecycle point,
/// so a crash leaves either the previous journal or the new one on disk. On
/// resume, [`RunEngine::load`] rebuilds the pending queue from the journal and
/// reconciles `running` entries against the append-only event log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionJournal {
    /// Contract version; must equal [`CONTRACT_VERSION`].
    pub contract_version: u32,
    /// Run this journal belongs to (owner).
    pub run_id: RunId,
    /// Journaled actions in scheduling order; action ids are unique.
    pub entries: Vec<JournalEntry>,
}

impl ActionJournal {
    /// Creates an empty journal with the current contract version.
    #[must_use]
    pub fn new(run_id: RunId) -> Self {
        Self {
            contract_version: CONTRACT_VERSION,
            run_id,
            entries: Vec::new(),
        }
    }

    /// Re-validates the journal: contract version, unique action ids and each
    /// entry's action.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::UnsupportedVersion`] for stale versions,
    /// [`ContractError::InvalidField`] for duplicate action ids or an invalid
    /// embedded action (non-object arguments).
    pub fn validate(&self) -> Result<(), ContractError> {
        check_contract_version("action journal", self.contract_version)?;
        let mut seen: Vec<&ActionId> = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            entry.action.validate()?;
            if seen.contains(&&entry.action.action_id) {
                return Err(ContractError::invalid_field(
                    "entries",
                    format!("duplicate action id '{}'", entry.action.action_id),
                ));
            }
            seen.push(&entry.action.action_id);
        }
        Ok(())
    }

    /// Returns the entry for `action_id`, if present.
    #[must_use]
    pub fn entry(&self, action_id: &ActionId) -> Option<&JournalEntry> {
        self.entries
            .iter()
            .find(|entry| entry.action.action_id == *action_id)
    }

    /// Mutably borrows the entry for `action_id`, if present.
    fn entry_mut(&mut self, action_id: &ActionId) -> Option<&mut JournalEntry> {
        self.entries
            .iter_mut()
            .find(|entry| entry.action.action_id == *action_id)
    }
}

/// The user decision resolving an interrupted action (LM-015; DESIGN.md
/// 11.3: "Operations that cannot be safely repeated must require
/// reconciliation or restoration").
///
/// An action is interrupted when its journal entry is `running` but no
/// `action_finished` event survived the interruption: the side effect may or
/// may not have happened, so repeating it is never automatic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptedResolution {
    /// The user authorized repeating the action after inspecting the evidence:
    /// it re-enters the pending queue (at the front — it was the in-flight
    /// action) and executes exactly once more.
    Retry,
    /// The user accepted the uncertainty: the entry is recorded as `cancelled`
    /// with a note and the action is never repeated.
    Skip,
}

/// The outcome of a [`RunEngine::run_pending`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOutcome {
    /// Terminal (or stopped) state the run reached.
    pub state: RunState,
    /// Total actions executed for the run.
    pub actions_executed: u32,
    /// Sequence number of the last persisted event.
    pub last_event_seq: u64,
}

/// Maps a storage error onto a contract error. Resource exhaustion keeps
/// its category (DESIGN.md 11.4); every other storage problem is an
/// internal fault from the contract API's point of view, with the storage
/// error and its category preserved in the detail.
fn map_storage_error(err: StorageError) -> ContractError {
    match err.category() {
        ErrorCategory::ResourceExhausted => ContractError::resource_exhausted(err.to_string()),
        other => ContractError::internal_fault(format!(
            "storage error ({}): {err}",
            category_label(other)
        )),
    }
}

/// Returns the wire label of an error category (matches the `ErrorCategory`
/// serialization).
fn category_label(category: ErrorCategory) -> &'static str {
    match category {
        ErrorCategory::InvalidInput => "invalid_input",
        ErrorCategory::UnsupportedVersion => "unsupported_version",
        ErrorCategory::MissingCapability => "missing_capability",
        ErrorCategory::BackendFailure => "backend_failure",
        ErrorCategory::ResourceExhausted => "resource_exhausted",
        ErrorCategory::Cancelled => "cancelled",
        ErrorCategory::InternalFault => "internal_fault",
    }
}

/// The deterministic run engine (LM-005; DESIGN.md 3.5, 11.3).
///
/// The engine owns the transition logic, the event stream and the budget
/// and revision checks; it borrows the [`ProjectStore`] for persistence.
/// Execution goes through [`execute_operation`], so registry validation and
/// backend capability checks apply before any adapter runs.
///
/// # Scope
///
/// - No model calls: [`RunEngine::run_pending`] executes the scheduled
///   actions deterministically; there is no AI planner. A run never enters
///   [`RunState::Waiting`] on its own.
/// - Crash recovery (LM-015): scheduled actions are journaled
///   ([`ActionJournal`]) and survive a restart. Resuming reconciles each
///   action against the durable event log; uncertain actions require a user
///   decision before the run continues.
/// - The runtime budget is measured from engine creation or load.
pub struct RunEngine<'a> {
    store: &'a ProjectStore,
    record: RunRecord,
    state: RunStateRecord,
    journal: ActionJournal,
    pending: VecDeque<PlannedAction>,
    scheduled_ids: Vec<ActionId>,
    interrupted: Vec<ActionId>,
    cancellation: CancellationToken,
    started: Instant,
}

impl<'a> RunEngine<'a> {
    /// Creates a new run in [`RunState::Prepared`] and persists its record
    /// and state.
    ///
    /// # Errors
    ///
    /// Propagates record validation, ownership and storage errors (mapped
    /// through [`map_storage_error`]).
    pub fn create(
        store: &'a ProjectStore,
        run_id: RunId,
        revision_id: RevisionId,
        budget: RunBudget,
    ) -> Result<Self, ContractError> {
        let record = RunRecord::try_new(
            run_id.clone(),
            store.project_id().clone(),
            revision_id.clone(),
        )?;
        store.save_run(&record).map_err(map_storage_error)?;
        let mut state = RunStateRecord::try_new(run_id, budget)?;
        // The run operates on its base revision (DESIGN.md 11.3); expected
        // revisions chain from there through operation results.
        state.current_revision = Some(revision_id);
        store
            .save_run_state(&record, &state)
            .map_err(map_storage_error)?;
        let journal = ActionJournal::new(record.run_id.clone());
        Ok(Self::from_parts(store, record, state, journal))
    }

    /// Loads an existing run's record, persisted state and action journal.
    ///
    /// Resume reconciliation (LM-015; DESIGN.md 11.3: "After interruption,
    /// inspect persisted artifacts and operation IDs before retrying"):
    ///
    /// - `queued` journal entries rebuild the pending queue (the intent
    ///   survived; the operation never dispatched, so executing it once on
    ///   resume repeats nothing);
    /// - terminal entries are skipped (confirmed complete — never repeated);
    /// - `running` entries are reconciled against the durable event log: a
    ///   surviving `action_finished` event confirms the operation ran to a
    ///   terminal status before the interruption (no repeat, no user
    ///   decision); without one the outcome is uncertain and the action is
    ///   listed by [`RunEngine::interrupted_actions`] until resolved with
    ///   [`RunEngine::resolve_interrupted`].
    ///
    /// A missing journal reads as empty (a run may not have scheduled any
    /// action yet); a corrupt journal is a structured error, never guessed
    /// past.
    ///
    /// # Errors
    ///
    /// Propagates storage and validation errors (mapped through
    /// [`map_storage_error`]), including a run id whose record and state
    /// disagree and a corrupt action journal.
    pub fn load(store: &'a ProjectStore, run_id: &RunId) -> Result<Self, ContractError> {
        let record = store.load_run_record(run_id).map_err(map_storage_error)?;
        let state = store.load_run_state(run_id).map_err(map_storage_error)?;
        if state.run_id != record.run_id {
            return Err(ContractError::invalid_field(
                "run_id",
                "run state and run record disagree",
            ));
        }
        let mut journal = match store.load_action_journal(run_id) {
            Ok(journal) => journal,
            Err(StorageError::NotFound { .. }) => ActionJournal::new(record.run_id.clone()),
            Err(err) => return Err(map_storage_error(err)),
        };
        let events = store
            .run_events(&record.run_id)
            .map_err(map_storage_error)?;

        let mut pending = VecDeque::new();
        let mut scheduled_ids = Vec::new();
        let mut interrupted = Vec::new();
        for index in 0..journal.entries.len() {
            let action_id = journal.entries[index].action.action_id.clone();
            scheduled_ids.push(action_id.clone());
            match journal.entries[index].status {
                OperationStatus::Queued => {
                    let action = journal.entries[index].action.clone();
                    pending.push_back(action);
                }
                OperationStatus::Running => {
                    // A `running` entry is confirmed complete only when its
                    // durable `action_finished` event survived the
                    // interruption (the event log is fsync-durable before the
                    // journal status update, so the event is the authority).
                    let confirmed = events.iter().find_map(|event| match &event.kind {
                        RunEventKind::ActionFinished {
                            action_id: event_id,
                            status,
                            ..
                        } if event_id == &action_id => Some(*status),
                        _ => None,
                    });
                    match confirmed {
                        Some(status) => {
                            // The operation reached a terminal status before
                            // the interruption: never repeat it, and keep the
                            // in-memory journal consistent with the log.
                            journal.entries[index].status = status;
                        }
                        None => interrupted.push(action_id),
                    }
                }
                OperationStatus::Succeeded
                | OperationStatus::Failed
                | OperationStatus::Cancelled => {}
            }
        }

        Ok(Self {
            store,
            record,
            state,
            journal,
            pending,
            scheduled_ids,
            interrupted,
            cancellation: CancellationToken::new(),
            started: Instant::now(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        store: &'a ProjectStore,
        record: RunRecord,
        state: RunStateRecord,
        journal: ActionJournal,
    ) -> Self {
        Self {
            store,
            record,
            state,
            journal,
            pending: VecDeque::new(),
            scheduled_ids: Vec::new(),
            interrupted: Vec::new(),
            cancellation: CancellationToken::new(),
            started: Instant::now(),
        }
    }

    /// Returns the persisted run record.
    #[must_use]
    pub fn record(&self) -> &RunRecord {
        &self.record
    }

    /// Returns the current persisted state record.
    #[must_use]
    pub fn state(&self) -> &RunStateRecord {
        &self.state
    }

    /// Returns the current state in the run state machine.
    #[must_use]
    pub fn current_state(&self) -> RunState {
        self.state.state
    }

    /// Returns the number of actions scheduled but not yet executed.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Returns a clone of the cancellation token handed to adapters.
    #[must_use]
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    /// Cancellation hook: signals cancellation to the engine and to every
    /// adapter holding a token clone. The next check point (each action of
    /// [`RunEngine::run_pending`]) stops the run and transitions it to
    /// [`RunState::Cancelled`].
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    /// Schedules an action for [`RunEngine::run_pending`].
    ///
    /// The intent record is journaled durably (LM-015; DESIGN.md 11.3)
    /// before the action can be executed: a crash after this call leaves
    /// the action `queued` in the journal, and a resumed run executes it
    /// exactly once. The in-memory state only commits when the journal
    /// write succeeded, so a failed write changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] tagged `action_id` when the
    /// action id was already scheduled in this run, the action's own
    /// validation error (non-object arguments), or mapped storage errors.
    pub fn schedule(&mut self, action: PlannedAction) -> Result<(), ContractError> {
        action.validate()?;
        if self.scheduled_ids.contains(&action.action_id) {
            return Err(ContractError::invalid_field(
                "action_id",
                format!("action '{}' is already scheduled", action.action_id),
            ));
        }
        let mut journal = self.journal.clone();
        journal.entries.push(JournalEntry {
            action: action.clone(),
            status: OperationStatus::Queued,
            note: None,
        });
        self.store
            .save_action_journal(&journal)
            .map_err(map_storage_error)?;
        self.journal = journal;
        self.scheduled_ids.push(action.action_id.clone());
        self.pending.push_back(action);
        Ok(())
    }

    /// Returns the durable action journal (LM-015): intent and completion
    /// records for every action ever scheduled in this run.
    #[must_use]
    pub fn journal(&self) -> &ActionJournal {
        &self.journal
    }

    /// Returns the actions whose outcome is uncertain after an interruption
    /// (LM-015): journal entries stuck at `running` without a durable
    /// `action_finished` event. Each one requires a
    /// [`RunEngine::resolve_interrupted`] decision before [`RunEngine::run_pending`]
    /// will resume the run.
    #[must_use]
    pub fn interrupted_actions(&self) -> &[ActionId] {
        &self.interrupted
    }

    /// Records the user decision for an interrupted action (LM-015;
    /// DESIGN.md 11.3: "Operations that cannot be safely repeated must
    /// require reconciliation or restoration").
    ///
    /// The decision event is persisted first, then the journal entry is
    /// updated; a crash between the two leaves the action interrupted again,
    /// so the decision must be re-recorded — it is never silently lost.
    ///
    /// - [`InterruptedResolution::Retry`] re-queues the action at the front
    ///   of the pending queue (it was the in-flight action) and is an
    ///   explicit user authorization to repeat the side effect.
    /// - [`InterruptedResolution::Skip`] records the entry as `cancelled`
    ///   with a note; the action is never repeated.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] tagged `action_id` when the
    /// action is not currently interrupted, or mapped storage errors.
    pub fn resolve_interrupted(
        &mut self,
        action_id: &ActionId,
        resolution: InterruptedResolution,
    ) -> Result<(), ContractError> {
        if !self.interrupted.contains(action_id) {
            return Err(ContractError::invalid_field(
                "action_id",
                format!("action '{action_id}' is not interrupted"),
            ));
        }
        let (status, note, message) = match resolution {
            InterruptedResolution::Retry => (
                OperationStatus::Queued,
                "user authorized retry after interruption".to_owned(),
                format!("interrupted action '{action_id}' resolved: retry"),
            ),
            InterruptedResolution::Skip => (
                OperationStatus::Cancelled,
                "user accepted the uncertain outcome; action not repeated".to_owned(),
                format!("interrupted action '{action_id}' resolved: skip"),
            ),
        };
        self.record_event(RunEventKind::Finding {
            action_id: Some(action_id.clone()),
            message,
        })?;
        self.journal_set_status(action_id, status, Some(&note))?;
        if resolution == InterruptedResolution::Retry
            && let Some(entry) = self.journal.entry(action_id)
        {
            // Re-enqueue at the front: this was the in-flight action.
            self.pending.push_front(entry.action.clone());
        }
        self.interrupted.retain(|id| id != action_id);
        Ok(())
    }

    /// Sets a journal entry's status (committing the change only when the
    /// atomic journal write succeeded) and persists the journal. A note set
    /// here is kept across later status updates (it records how the entry
    /// reached its current status, e.g. a user decision).
    fn journal_set_status(
        &mut self,
        action_id: &ActionId,
        status: OperationStatus,
        note: Option<&str>,
    ) -> Result<(), ContractError> {
        let mut journal = self.journal.clone();
        let Some(entry) = journal.entry_mut(action_id) else {
            return Err(ContractError::invalid_field(
                "action_id",
                format!("action '{action_id}' is not journaled"),
            ));
        };
        entry.status = status;
        if let Some(note) = note {
            entry.note = Some(note.to_owned());
        }
        self.store
            .save_action_journal(&journal)
            .map_err(map_storage_error)?;
        self.journal = journal;
        Ok(())
    }

    /// Transitions the run to `to`, enforcing the transition table, and
    /// persists the `state_changed` event followed by the state record.
    ///
    /// When cancelled (token hook or durable marker), only a transition to
    /// [`RunState::Cancelled`] is allowed. Entering `cancelled` also writes
    /// the durable cancellation marker so other processes observe it.
    ///
    /// # Errors
    ///
    /// Returns [`ContractError::InvalidField`] tagged `state` when the
    /// transition is not allowed, [`ContractError::Cancelled`] when a
    /// cancellation is pending and `to` is not `cancelled`, or mapped
    /// storage errors.
    pub fn transition(&mut self, to: RunState) -> Result<RunEvent, ContractError> {
        let from = self.state.state;
        if self.cancellation.is_cancelled() && to != RunState::Cancelled {
            return Err(ContractError::cancelled(
                "run is cancelled; only the cancelled transition is allowed",
            ));
        }
        if !RunState::can_transition(from, to) {
            return Err(ContractError::invalid_field(
                "state",
                format!("cannot transition from {from:?} to {to:?}"),
            ));
        }
        let event = self.append_event(RunEventKind::StateChanged { from, to })?;
        self.state.state = to;
        self.state.last_event_seq = event.seq;
        self.store
            .save_run_state(&self.record, &self.state)
            .map_err(map_storage_error)?;
        if to == RunState::Cancelled {
            // Durable cancellation marker (cross-process hook; idempotent).
            self.store
                .request_run_cancellation(&self.record.run_id)
                .map_err(map_storage_error)?;
        }
        Ok(event)
    }

    /// Records an arbitrary event (findings, budget use, user-decision
    /// requests) and persists it. The state does not change.
    ///
    /// # Errors
    ///
    /// Propagates event validation and mapped storage errors.
    pub fn record_event(&mut self, kind: RunEventKind) -> Result<RunEvent, ContractError> {
        let event = self.append_event(kind)?;
        self.state.last_event_seq = event.seq;
        self.store
            .save_run_state(&self.record, &self.state)
            .map_err(map_storage_error)?;
        Ok(event)
    }

    /// Appends one event with the next sequence number to the persisted
    /// event log (without updating the in-memory state).
    fn append_event(&mut self, kind: RunEventKind) -> Result<RunEvent, ContractError> {
        let seq = self.state.last_event_seq + 1;
        let event = RunEvent::try_new(self.record.run_id.clone(), seq, kind)?;
        self.store
            .append_run_events(&self.record.run_id, std::slice::from_ref(&event))
            .map_err(map_storage_error)?;
        Ok(event)
    }

    /// Returns whether cancellation was requested, via the token hook or
    /// the durable marker.
    fn cancellation_requested(&self) -> Result<bool, ContractError> {
        Ok(self.cancellation.is_cancelled()
            || self
                .store
                .run_cancellation_requested(&self.record.run_id)
                .map_err(map_storage_error)?)
    }

    /// Checks the runtime budget; returns the exhausted marker event when
    /// the limit has passed.
    fn runtime_budget_exhausted(&self) -> Option<RunEventKind> {
        let limit = self.state.budget.max_runtime_secs?;
        let elapsed = self.started.elapsed().as_secs();
        (elapsed >= limit).then_some(RunEventKind::BudgetUsed {
            resource: "runtime".to_owned(),
            used: elapsed,
        })
    }

    /// Checks the action budget; returns the exhausted marker event when
    /// the limit is reached.
    fn action_budget_exhausted(&self) -> Option<RunEventKind> {
        let limit = self.state.budget.max_actions?;
        (self.state.actions_executed >= limit).then_some(RunEventKind::BudgetUsed {
            resource: "actions".to_owned(),
            used: u64::from(self.state.actions_executed),
        })
    }

    /// Stops a run for a budget exhaustion: records the marker event and
    /// transitions to [`RunState::Incomplete`], returning the outcome.
    fn stop_incomplete(&mut self, kind: RunEventKind) -> Result<RunOutcome, ContractError> {
        self.record_event(kind)?;
        self.transition(RunState::Incomplete)?;
        Ok(self.outcome())
    }

    fn outcome(&self) -> RunOutcome {
        RunOutcome {
            state: self.state.state,
            actions_executed: self.state.actions_executed,
            last_event_seq: self.state.last_event_seq,
        }
    }

    /// Executes the scheduled actions deterministically (DESIGN.md 3.5:
    /// "deterministic execution without an AI planner for testing").
    ///
    /// Per action the engine checks, in order: cancellation (token hook and
    /// durable marker), the runtime budget, the action budget, and the
    /// expected revision (stale revisions are rejected before execution).
    /// Accepted actions run through [`execute_operation`]; the resulting
    /// revision chains into [`RunStateRecord::current_revision`]. After the
    /// queue drains, the engine inspects through the adapter, evaluates and
    /// completes the run.
    ///
    /// # Errors
    ///
    /// Returns [`Err`] with the structured error when the run fails (a
    /// rejected or failed action, an inspection failure, an illegal
    /// transition or a storage problem). Cancellation and budget stops
    /// return `Ok` with the corresponding [`RunOutcome`].
    pub fn run_pending(
        &mut self,
        registry: &OperationRegistry,
        adapter: &mut dyn BackendAdapter,
    ) -> Result<RunOutcome, ContractError> {
        if self.state.state.is_terminal() {
            return Err(ContractError::invalid_field(
                "state",
                format!("run is already in terminal state {:?}", self.state.state),
            ));
        }
        if self.cancellation_requested()? {
            self.transition(RunState::Cancelled)?;
            return Ok(self.outcome());
        }

        // LM-015 resume reconciliation: a journal entry stuck at `running`
        // without a durable `action_finished` event has an uncertain outcome
        // (DESIGN.md 11.3: "Operations that cannot be safely repeated must
        // require reconciliation or restoration"). The run refuses to resume
        // until the user resolves every such action with
        // [`RunEngine::resolve_interrupted`]. The request is recorded as a
        // durable event; the run keeps its current state — the LM-005
        // transition table has no edge into `waiting` from here, and
        // fabricating one would misrepresent the run.
        if !self.interrupted.is_empty() {
            let ids: Vec<String> = self.interrupted.iter().map(ActionId::to_string).collect();
            self.record_event(RunEventKind::UserDecisionRequested {
                prompt: format!(
                    "action(s) {} were interrupted with an uncertain outcome; \
                     resolve each with a retry or skip decision before resuming",
                    ids.join(", ")
                ),
            })?;
            return Err(ContractError::invalid_field(
                "state",
                format!(
                    "run has {} interrupted action(s) requiring a user decision: {}",
                    self.interrupted.len(),
                    ids.join(", ")
                ),
            ));
        }
        // Normalize the entry state for execution. A fresh run passes
        // through planning into execution; the event stream records both
        // edges (DESIGN.md 3.5).
        match self.state.state {
            RunState::Prepared => {
                self.transition(RunState::Planning)?;
                self.transition(RunState::Executing)?;
            }
            RunState::Planning | RunState::Waiting | RunState::Evaluating => {
                self.transition(RunState::Executing)?;
            }
            RunState::Inspecting => {
                // Re-entry edge: re-evaluate, then resume execution.
                self.transition(RunState::Evaluating)?;
                self.transition(RunState::Executing)?;
            }
            RunState::Executing => {}
            RunState::Completed | RunState::Incomplete | RunState::Failed | RunState::Cancelled => {
                unreachable!("terminal states rejected above")
            }
        }

        while let Some(action) = self.pending.pop_front() {
            if self.cancellation_requested()? {
                self.transition(RunState::Cancelled)?;
                return Ok(self.outcome());
            }
            if let Some(kind) = self.runtime_budget_exhausted() {
                return self.stop_incomplete(kind);
            }
            if let Some(kind) = self.action_budget_exhausted() {
                return self.stop_incomplete(kind);
            }
            if let Some(expected) = &action.expected_revision
                && Some(expected) != self.state.current_revision.as_ref()
            {
                // Stale revision: reject before execution (DESIGN.md 3.5).
                let err = ContractError::invalid_field(
                    "expected_revision",
                    format!(
                        "stale revision: action expects {}, run accepted {}",
                        expected,
                        self.state
                            .current_revision
                            .as_ref()
                            .map(RevisionId::to_string)
                            .unwrap_or_else(|| "none".to_owned())
                    ),
                );
                self.record_action_started(&action)?;
                // LM-015: journal the dispatch checkpoint. The `running`
                // marker is written after the durable `action_started` event
                // and before any dispatch, so a crash leaves either a
                // `queued` entry (never dispatched — resume executes it
                // exactly once) or a `running` entry (possibly dispatched —
                // resume reconciles it against the event log).
                self.journal_set_status(&action.action_id, OperationStatus::Running, None)?;
                self.record_action_finished(&action, OperationStatus::Failed, Some(&err))?;
                self.journal_set_status(&action.action_id, OperationStatus::Failed, None)?;
                self.transition(RunState::Failed)?;
                return Err(err);
            }

            self.record_action_started(&action)?;
            self.journal_set_status(&action.action_id, OperationStatus::Running, None)?;
            let request =
                OperationRequest::try_new(action.operation.clone(), action.arguments.clone())?;
            let mut context = ExecutionContext::new(action.expected_revision.clone());
            context.cancellation = self.cancellation.clone();
            let result = execute_operation(registry, adapter, &request, &context);
            match result {
                Ok(result) => {
                    self.record_action_finished(&action, result.status, result.error.as_ref())?;
                    // LM-015: the completion record follows the durable
                    // `action_finished` event; a crash in between leaves the
                    // journal at `running` with the event as the confirmation
                    // source, so resume never repeats the operation.
                    match result.status {
                        OperationStatus::Failed => {
                            self.journal_set_status(
                                &action.action_id,
                                OperationStatus::Failed,
                                None,
                            )?;
                            let err = result.error.clone().unwrap_or_else(|| {
                                ContractError::backend_failure(
                                    adapter.descriptor().backend_id.clone(),
                                    "operation failed without a structured error",
                                )
                            });
                            self.transition(RunState::Failed)?;
                            return Err(err);
                        }
                        OperationStatus::Cancelled => {
                            self.journal_set_status(
                                &action.action_id,
                                OperationStatus::Cancelled,
                                None,
                            )?;
                            self.transition(RunState::Cancelled)?;
                            return Ok(self.outcome());
                        }
                        OperationStatus::Succeeded
                        | OperationStatus::Queued
                        | OperationStatus::Running => {
                            self.journal_set_status(&action.action_id, result.status, None)?;
                            if let Some(revision) = result.revision {
                                self.state.current_revision = Some(revision);
                            }
                            self.state.actions_executed =
                                self.state.actions_executed.saturating_add(1);
                            self.persist_state()?;
                        }
                    }
                }
                Err(err) => {
                    // Rejected before execution (validation, capability,
                    // lifecycle, cancellation, deadline, stale revision at
                    // the adapter layer).
                    let status = match err.category() {
                        ErrorCategory::Cancelled => OperationStatus::Cancelled,
                        _ => OperationStatus::Failed,
                    };
                    let error = match err.category() {
                        ErrorCategory::Cancelled => None,
                        _ => Some(err.clone()),
                    };
                    self.record_action_finished(&action, status, error.as_ref())?;
                    self.journal_set_status(&action.action_id, status, None)?;
                    match err.category() {
                        ErrorCategory::Cancelled => {
                            self.transition(RunState::Cancelled)?;
                            return Ok(self.outcome());
                        }
                        _ => {
                            self.transition(RunState::Failed)?;
                            return Err(err);
                        }
                    }
                }
            }
        }

        // Inspection phase: query the adapter for the scene state.
        if self.cancellation_requested()? {
            self.transition(RunState::Cancelled)?;
            return Ok(self.outcome());
        }
        self.transition(RunState::Inspecting)?;
        let mut context = ExecutionContext::new(self.state.current_revision.clone());
        context.cancellation = self.cancellation.clone();
        let report = match adapter.inspect(&context) {
            Ok(report) => report,
            Err(err) => {
                self.transition(RunState::Failed)?;
                return Err(err);
            }
        };
        self.record_event(RunEventKind::Finding {
            action_id: None,
            message: format!(
                "inspection observed {} object(s) at revision {}",
                report.objects.len(),
                report.revision_id
            ),
        })?;

        // Evaluation phase: with no planner (LM-005 scope), evaluation
        // deterministically completes the run once the action queue is
        // empty and no budget stop occurred.
        self.transition(RunState::Evaluating)?;
        self.transition(RunState::Completed)?;
        Ok(self.outcome())
    }

    fn record_action_started(&mut self, action: &PlannedAction) -> Result<(), ContractError> {
        self.record_event(RunEventKind::ActionStarted {
            action_id: action.action_id.clone(),
            operation: action.operation.clone(),
        })?;
        Ok(())
    }

    fn record_action_finished(
        &mut self,
        action: &PlannedAction,
        status: OperationStatus,
        error: Option<&ContractError>,
    ) -> Result<(), ContractError> {
        self.record_event(RunEventKind::ActionFinished {
            action_id: action.action_id.clone(),
            status,
            error: error.cloned(),
        })?;
        Ok(())
    }

    fn persist_state(&self) -> Result<(), ContractError> {
        self.store
            .save_run_state(&self.record, &self.state)
            .map_err(map_storage_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run_id() -> RunId {
        RunId::new("run-1").unwrap()
    }

    fn action_id(value: &str) -> ActionId {
        ActionId::new(value).unwrap()
    }

    fn cylinder(action: &str) -> PlannedAction {
        PlannedAction::try_new(
            action_id(action),
            OperationName::new("mesh.create_cylinder").unwrap(),
            None,
            json!({"radius_m": 0.03, "height_m": 0.01, "segments": 8, "object_id": "hub"}),
            None,
        )
        .unwrap()
    }

    // -------------------------------------------------------------------------
    // Transition table
    // -------------------------------------------------------------------------

    #[test]
    fn transition_table_matches_the_documented_edges() {
        let allowed: &[(RunState, RunState)] = &[
            (RunState::Prepared, RunState::Planning),
            (RunState::Prepared, RunState::Failed),
            (RunState::Prepared, RunState::Cancelled),
            (RunState::Planning, RunState::Executing),
            (RunState::Planning, RunState::Failed),
            (RunState::Planning, RunState::Cancelled),
            (RunState::Executing, RunState::Inspecting),
            (RunState::Executing, RunState::Incomplete),
            (RunState::Executing, RunState::Failed),
            (RunState::Executing, RunState::Cancelled),
            (RunState::Inspecting, RunState::Evaluating),
            (RunState::Inspecting, RunState::Failed),
            (RunState::Inspecting, RunState::Cancelled),
            (RunState::Evaluating, RunState::Executing),
            (RunState::Evaluating, RunState::Completed),
            (RunState::Evaluating, RunState::Incomplete),
            (RunState::Evaluating, RunState::Waiting),
            (RunState::Evaluating, RunState::Failed),
            (RunState::Evaluating, RunState::Cancelled),
            (RunState::Waiting, RunState::Planning),
            (RunState::Waiting, RunState::Executing),
            (RunState::Waiting, RunState::Failed),
            (RunState::Waiting, RunState::Cancelled),
        ];
        for (from, to) in allowed {
            assert!(
                RunState::can_transition(*from, *to),
                "edge {from:?} -> {to:?} must be allowed"
            );
        }
        // Every pair not in the table is rejected.
        for from in RunState::ALL {
            for to in RunState::ALL {
                let expected = allowed.contains(&(from, to));
                assert_eq!(
                    RunState::can_transition(from, to),
                    expected,
                    "transition {from:?} -> {to:?}"
                );
            }
        }
    }

    #[test]
    fn terminal_states_have_no_outgoing_edges() {
        for state in [
            RunState::Completed,
            RunState::Incomplete,
            RunState::Failed,
            RunState::Cancelled,
        ] {
            assert!(state.is_terminal());
            for to in RunState::ALL {
                assert!(
                    !RunState::can_transition(state, to),
                    "terminal state {state:?} must not transition to {to:?}"
                );
            }
        }
        for state in RunState::ALL {
            if !state.is_terminal() {
                assert!(!state.is_terminal());
                // Every non-terminal state can fail or be cancelled.
                assert!(RunState::can_transition(state, RunState::Failed));
                assert!(RunState::can_transition(state, RunState::Cancelled));
            }
        }
    }

    #[test]
    fn all_states_serialize_as_snake_case_strings() {
        for state in RunState::ALL {
            let json = serde_json::to_string(&state).unwrap();
            assert!(json.starts_with('"') && json.ends_with('"'));
            let back: RunState = serde_json::from_str(&json).unwrap();
            assert_eq!(back, state);
        }
        assert_eq!(
            serde_json::to_string(&RunState::Prepared).unwrap(),
            "\"prepared\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Cancelled).unwrap(),
            "\"cancelled\""
        );
    }

    #[test]
    fn run_state_serialization_names() {
        assert_eq!(
            serde_json::to_string(&RunState::Prepared).unwrap(),
            "\"prepared\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Planning).unwrap(),
            "\"planning\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Executing).unwrap(),
            "\"executing\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Inspecting).unwrap(),
            "\"inspecting\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Evaluating).unwrap(),
            "\"evaluating\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Waiting).unwrap(),
            "\"waiting\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Completed).unwrap(),
            "\"completed\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Incomplete).unwrap(),
            "\"incomplete\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Failed).unwrap(),
            "\"failed\""
        );
        assert_eq!(
            serde_json::to_string(&RunState::Cancelled).unwrap(),
            "\"cancelled\""
        );
    }

    // -------------------------------------------------------------------------
    // Events
    // -------------------------------------------------------------------------

    #[test]
    fn event_seq_must_be_at_least_one() {
        let err = RunEvent::try_new(
            run_id(),
            0,
            RunEventKind::UserDecisionRequested {
                prompt: "continue?".into(),
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "seq"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn state_changed_events_must_change_state() {
        let kind = RunEventKind::StateChanged {
            from: RunState::Planning,
            to: RunState::Planning,
        };
        let err = kind.validate().unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "kind.to"),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn action_finished_pairs_status_and_error() {
        // Failed without an error is rejected.
        let err = RunEventKind::ActionFinished {
            action_id: action_id("act-1"),
            status: OperationStatus::Failed,
            error: None,
        }
        .validate()
        .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "kind.error"),
            "unexpected error: {err:?}"
        );

        // Succeeded with an error is rejected.
        let err = RunEventKind::ActionFinished {
            action_id: action_id("act-1"),
            status: OperationStatus::Succeeded,
            error: Some(ContractError::cancelled("x")),
        }
        .validate()
        .unwrap_err();
        assert!(matches!(err, ContractError::InvalidField { .. }));

        // Non-terminal statuses are rejected.
        for status in [OperationStatus::Queued, OperationStatus::Running] {
            let err = RunEventKind::ActionFinished {
                action_id: action_id("act-1"),
                status,
                error: None,
            }
            .validate()
            .unwrap_err();
            assert!(
                matches!(err, ContractError::InvalidField { ref field, .. } if field == "kind.status"),
                "unexpected error for {status:?}: {err:?}"
            );
        }

        // Valid pairings pass.
        RunEventKind::ActionFinished {
            action_id: action_id("act-1"),
            status: OperationStatus::Succeeded,
            error: None,
        }
        .validate()
        .unwrap();
        RunEventKind::ActionFinished {
            action_id: action_id("act-1"),
            status: OperationStatus::Cancelled,
            error: None,
        }
        .validate()
        .unwrap();
    }

    #[test]
    fn text_fields_reject_empty_values() {
        let err = RunEventKind::Finding {
            action_id: None,
            message: String::new(),
        }
        .validate()
        .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "kind.message")
        );

        let err = RunEventKind::BudgetUsed {
            resource: String::new(),
            used: 1,
        }
        .validate()
        .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "kind.resource")
        );

        let err = RunEventKind::UserDecisionRequested {
            prompt: String::new(),
        }
        .validate()
        .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "kind.prompt")
        );
    }

    #[test]
    fn event_kinds_serialize_with_type_tags() {
        let event = RunEvent::try_new(
            run_id(),
            3,
            RunEventKind::StateChanged {
                from: RunState::Prepared,
                to: RunState::Planning,
            },
        )
        .unwrap();
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["kind"]["type"], "state_changed");
        assert_eq!(json["kind"]["from"], "prepared");
        assert_eq!(json["kind"]["to"], "planning");
        // Optional fields are omitted when unset.
        assert!(json.get("at").is_none());

        let finished = RunEvent::try_new(
            run_id(),
            4,
            RunEventKind::ActionFinished {
                action_id: action_id("act-1"),
                status: OperationStatus::Failed,
                error: Some(ContractError::backend_failure("mock", "scripted")),
            },
        )
        .unwrap();
        let json = serde_json::to_value(&finished).unwrap();
        assert_eq!(json["kind"]["type"], "action_finished");
        assert_eq!(json["kind"]["status"], "failed");
        assert_eq!(json["kind"]["error"]["category"], "backend_failure");

        // Unknown event kinds fail closed (enum variants are contract).
        let bad = json!({
            "contract_version": CONTRACT_VERSION,
            "run_id": "run-1",
            "seq": 1,
            "kind": {"type": "not_a_real_event"}
        });
        assert!(serde_json::from_value::<RunEvent>(bad).is_err());
    }

    // -------------------------------------------------------------------------
    // Budgets, state records and planned actions
    // -------------------------------------------------------------------------

    #[test]
    fn budget_builders_and_wire_form() {
        let budget = RunBudget::new()
            .with_max_actions(5)
            .with_max_runtime_secs(300);
        assert_eq!(budget.max_actions, Some(5));
        assert_eq!(budget.max_runtime_secs, Some(300));

        let json = serde_json::to_value(budget).unwrap();
        assert_eq!(json, json!({"max_actions": 5, "max_runtime_secs": 300}));

        // Unset limits are omitted; missing keys deserialize to None.
        let json = serde_json::to_value(RunBudget::new()).unwrap();
        assert_eq!(json, json!({}));
        let back: RunBudget = serde_json::from_value(json).unwrap();
        assert_eq!(back, RunBudget::new());
    }

    #[test]
    fn state_record_starts_prepared_and_validates_versions() {
        let record = RunStateRecord::try_new(run_id(), RunBudget::new()).unwrap();
        assert_eq!(record.state, RunState::Prepared);
        assert_eq!(record.actions_executed, 0);
        assert_eq!(record.last_event_seq, 0);
        assert!(record.current_revision.is_none());
        record.validate().unwrap();

        let stale = RunStateRecord {
            contract_version: CONTRACT_VERSION + 1,
            ..record
        };
        assert_eq!(
            stale.validate().unwrap_err().category(),
            ErrorCategory::UnsupportedVersion
        );
    }

    #[test]
    fn planned_actions_require_object_arguments() {
        let err = PlannedAction::try_new(
            action_id("act-1"),
            OperationName::new("mesh.create_cylinder").unwrap(),
            None,
            json!([1, 2, 3]),
            None,
        )
        .unwrap_err();
        assert!(
            matches!(err, ContractError::InvalidField { ref field, .. } if field == "arguments"),
            "unexpected error: {err:?}"
        );

        let action = cylinder("act-1");
        action.validate().unwrap();
        let json = serde_json::to_value(&action).unwrap();
        assert!(json.get("version").is_none());
        assert!(json.get("expected_revision").is_none());
    }

    #[test]
    fn storage_errors_map_to_contract_errors() {
        // Resource exhaustion keeps its category.
        let err = map_storage_error(StorageError::LockHeld {
            path: std::path::PathBuf::from("x"),
            holder: "h".into(),
        });
        assert_eq!(err.category(), ErrorCategory::ResourceExhausted);

        // Everything else becomes an internal fault carrying the storage
        // category in the detail.
        let err = map_storage_error(StorageError::NotFound {
            path: std::path::PathBuf::from("x"),
        });
        assert_eq!(err.category(), ErrorCategory::InternalFault);
        assert!(err.to_string().contains("invalid_input"), "detail: {err}");

        let err = map_storage_error(StorageError::FutureVersion {
            found: 2,
            supported: 1,
        });
        assert_eq!(err.category(), ErrorCategory::InternalFault);
        assert!(
            err.to_string().contains("unsupported_version"),
            "detail: {err}"
        );
    }

    #[test]
    fn category_labels_match_serialization() {
        for category in [
            ErrorCategory::InvalidInput,
            ErrorCategory::UnsupportedVersion,
            ErrorCategory::MissingCapability,
            ErrorCategory::BackendFailure,
            ErrorCategory::ResourceExhausted,
            ErrorCategory::Cancelled,
            ErrorCategory::InternalFault,
        ] {
            let serialized = serde_json::to_string(&category).unwrap();
            let label = format!("\"{}\"", category_label(category));
            assert_eq!(serialized, label);
        }
    }
}
