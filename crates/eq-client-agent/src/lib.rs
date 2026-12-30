//! Versioned policy messages, observations and goal rules for graphical and headless clients.
//!
//! A decoded action still requires live gameplay validation and a matching
//! session, epoch and tick before dispatch.

mod action;
mod actors;
mod arbitrate;
mod capture;
mod commands;
mod controller;
mod decision;
mod dispatch;
mod events;
mod evidence;
mod frame;
mod generations;
mod goal;
mod heuristic;
mod ipc;
mod link;
mod manual;
mod obs;
mod observe;
mod options;
mod outcomes;
mod receipts;
mod record;
mod resources;
mod selector;
mod sensing;
mod steering;
mod store;
mod timeline;

pub use action::*;
pub use actors::*;
pub use arbitrate::*;
pub use capture::CaptureInterval;
pub use commands::*;
pub use controller::*;
pub use decision::*;
pub use dispatch::{AgentDispatch, DispatchFrame};
pub use eq_network_game::{abilities::Ability, combat::ConColor};
pub use events::*;
pub use evidence::ObservationOwner;
pub use frame::{Frame, FrameError, MAX_FRAME_BYTES, decode_frame, encode_frame};
pub use goal::*;
pub use heuristic::HeuristicMeleePolicy;
pub use ipc::*;
pub use link::*;
pub use obs::*;
pub use observe::*;
pub use options::*;
pub use outcomes::CommandEvidence;
pub use receipts::*;
pub use record::{EQTRAJ_MAGIC, HostKind, TrajectoryFileHeader, rightward_heading_delta};
pub use resources::*;
pub use selector::*;
pub use sensing::*;
pub use steering::*;
pub use store::*;
pub use timeline::*;

use serde::{Deserialize, Serialize};

/// Version of the batch envelope exchanged with the local inference server.
pub const PROTOCOL_VERSION: u16 = 1;
/// Version of the observation, intent and recording schema.
pub const OBS_SCHEMA_VERSION: u16 = 1;
/// Maximum number of nearby actors in a single observation.
pub const MAX_NEARBY_ACTORS: usize = 24;

/// Version one ability order for the observation and the policy head.
pub const MELEE_ABILITIES: [Ability; 12] = [
    Ability::Kick,
    Ability::Bash,
    Ability::Backstab,
    Ability::Frenzy,
    Ability::FlyingKick,
    Ability::RoundKick,
    Ability::TigerClaw,
    Ability::EagleStrike,
    Ability::DragonPunch,
    Ability::Taunt,
    Ability::Mend,
    Ability::BindWound,
];

/// One observation, scoped to a world admission and control owner. A
/// [`Self::is_terminal`] row closes the previous decision without a reply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentStepInput {
    /// Agent within this batch producer.
    pub agent_id: u32,
    /// Unique across sessions and recordings, including process restarts.
    pub session_id: u64,
    /// Changes whenever pending decisions lose authority.
    pub control_epoch: u64,
    /// Episode within this agent's session.
    pub episode_id: u64,
    /// Decision number echoed by the policy.
    pub tick_id: u64,
    /// Start a new episode and close the previous trajectory.
    pub episode_reset: bool,
    /// Reset recurrent state, including after manual handback.
    pub recurrent_reset: bool,
    /// The preceding decision missed its deadline.
    pub prev_tick_fallback: bool,
    /// State at the start of the decision interval.
    pub obs: AgentObservation,
}

impl AgentStepInput {
    /// A death observation is feedback only. Do not sample or reply to it.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        self.obs.events.contains(&AgentEvent::SelfDied)
    }
}

/// Inputs to one batched inference call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TickBatch {
    /// Version of the envelope.
    pub protocol_version: u16,
    /// Version shared by all observations and intents.
    pub schema_version: u16,
    /// Correlates this request with its reply.
    pub batch_tick_id: u64,
    /// Independently identified agents due for a decision.
    pub steps: Vec<AgentStepInput>,
}

/// A decision for exactly one agent and input tick.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentActionReply {
    /// Agent from the input step.
    pub agent_id: u32,
    /// Original world admission.
    pub session_id: u64,
    /// Original control owner generation.
    pub control_epoch: u64,
    /// Original decision number within the session.
    pub tick_id: u64,
    /// Version of the model that produced this decision.
    pub policy_version: u64,
    /// Requested actions, subject to validation by the host.
    pub intent: AgentIntent,
}

/// Replies to a batch, matched by identity rather than vector position.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionBatch {
    /// Version of the envelope.
    pub protocol_version: u16,
    /// Version shared by all observations and intents.
    pub schema_version: u16,
    /// Echo of the request's batch number.
    pub batch_tick_id: u64,
    /// Decisions for members of the input batch.
    pub actions: Vec<AgentActionReply>,
}

/// Who supplied the recorded actions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrajectorySource {
    /// Manual play without an active policy.
    Human,
    /// Manual correction during a policy episode.
    HumanTakeover,
    /// Built-in baseline.
    Heuristic,
    /// Local model identifier.
    Model(String),
}

/// Why the recorder counted this step separately in the report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TargetAttribution {
    #[default]
    Other,
    ConfirmedAssist,
}

/// One interval of play. The observation precedes every recorded input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrajectoryFrame {
    /// Recording schema version.
    pub schema_version: u16,
    /// Agent within this recording's producer.
    pub agent_id: u32,
    /// World admission within the recording.
    pub session_id: u64,
    /// Control owner generation.
    pub control_epoch: u64,
    /// Episode within the agent's session.
    pub episode_id: u64,
    /// Decision number at the start of the interval.
    pub tick_id: u64,
    /// First interval of an episode.
    pub episode_reset: bool,
    /// Clear recurrent state before processing this observation.
    pub recurrent_reset: bool,
    /// No timely policy reply for this interval.
    pub fallback_tick: bool,
    /// Recorder-only attribution. Never encoded in v1.
    #[serde(skip)]
    pub(crate) target_attribution: TargetAttribution,
    /// Provider of this interval's actions.
    pub source: TrajectorySource,
    /// State sampled before input.
    pub obs: AgentObservation,
    /// One choice per head during this interval.
    pub intent: AgentIntent,
    /// Other manual inputs in the same heads, in input order.
    pub extra_human_actions: Vec<CombatOverflowAction>,
    /// Time-weighted mean of forward, strafe and turn over the interval.
    /// Positive turns go right. EQ headings increase to the left.
    pub applied_steer: [f32; 3],
    /// Validation and settlement evidence observed during the interval.
    pub action_outcomes: Vec<ActionOutcome>,
}
