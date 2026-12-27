//! Goals, per-tick decisions and the evidence that can settle an action.
//!
//! The intent records what was requested. An outcome refers back to that
//! request even when the evidence arrives several ticks later.

use crate::{Ability, ConColor};
use serde::{Deserialize, Serialize};

/// The player's part in the current fight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CombatRole {
    /// Fight independently.
    Solo,
    /// Keep opponents focused on this character.
    MainTank,
    /// Deal melee damage while another character holds attention.
    MeleeDps,
}

/// Rules for choosing opponents while defending a camp.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampFilter {
    /// Whether neutral opponents may be engaged.
    pub allow_neutral: bool,
    /// Highest allowed consideration color, or no upper limit when absent.
    pub max_con_color: Option<ConColor>,
    /// Case-insensitive names to include. An empty list imposes no name requirement.
    pub allowed_names: Vec<String>,
    /// Case-insensitive names to exclude, such as guards or quest characters.
    pub excluded_names: Vec<String>,
}

/// The goal that conditions decisions across ticks.
///
/// Actor references pair a spawn number with its observed revision. A reused
/// number cannot redirect an existing goal to a new actor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum GoalDirective {
    /// No active objective.
    Idle,
    /// Defend an area around a fixed point.
    HoldCamp {
        /// World x coordinate of the camp.
        x: f32,
        /// World y coordinate of the camp.
        y: f32,
        /// World z coordinate of the camp.
        z: f32,
        /// Radius of the defended area in world units.
        radius: f32,
        /// Combat responsibility at the camp.
        role: CombatRole,
        /// Eligibility rules for potential opponents.
        filter: CampFilter,
    },
    /// Engage a particular observed actor.
    EngageTarget {
        /// Spawn number of the intended opponent.
        spawn_id: u16,
        /// Observed incarnation of that spawn.
        revision: u64,
        /// Combat responsibility against this opponent.
        role: CombatRole,
    },
    /// Fight alongside the specified group member on their target.
    AssistMember {
        /// Spawn number of the group member.
        member_spawn_id: u16,
        /// Observed incarnation of the member's spawn.
        member_revision: u64,
        /// Combat responsibility while assisting.
        role: CombatRole,
    },
    /// Keep a chosen distance from a group member.
    FollowMember {
        /// Spawn number of the group member.
        member_spawn_id: u16,
        /// Observed incarnation of the member's spawn.
        member_revision: u64,
        /// Desired separation in world units.
        distance: f32,
    },
    /// Recover health until the requested threshold.
    Rest {
        /// Desired percentage of maximum hit points.
        target_hp_pct: u8,
    },
    /// Travel to a fixed point.
    MoveTo {
        /// World x coordinate of the destination.
        x: f32,
        /// World y coordinate of the destination.
        y: f32,
        /// World z coordinate of the destination.
        z: f32,
        /// Distance from the destination at which to stop.
        stop_radius: f32,
    },
}

/// The part of a decision that produced an outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionHead {
    /// Movement or turning.
    Locomotion,
    /// Selection, assist or consideration.
    Target,
    /// Explicit automatic attack state.
    AutoAttack,
    /// Use of one combat skill.
    Ability,
    /// Standing or sitting.
    Posture,
    /// A group or chat action.
    Social,
}

/// Why local validation prevented dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectionReason {
    /// The referenced identity is no longer current.
    StaleRevision,
    /// The active goal and observed hostility do not permit attacking.
    TargetNotAttackable,
    /// A selection change must settle before acting on the target.
    TargetPendingConfirmation,
    /// The required ability or recovery is unavailable.
    AbilityNotReady,
    /// The target lies beyond melee reach.
    OutOfMeleeRange,
    /// Standing has yet to be observed.
    NotStanding,
    /// Ongoing combat prevents the requested transition.
    InCombat,
    /// A requested posture conflicts with another action in the tick.
    PostureConflict,
    /// Authority to act ended before dispatch.
    ControlRevoked,
    /// The local command queue could not accept the request.
    QueueFull,
}

/// Evidence observed after dispatch that supports a specific action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfirmationKind {
    /// The observed selection matches the requested target change.
    TargetChanged,
    /// Automatic attack reached the requested state.
    AttackChanged,
    /// The requested ability began.
    AbilityStarted,
    /// The requested posture was observed.
    PostureChanged,
    /// A consideration result arrived for the requested actor.
    Considered,
    /// A social request was submitted. Its recipient's response remains unknown.
    SocialSubmitted,
}

/// Gameplay feedback that may explain why a dispatched action failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedbackKind {
    /// The target was beyond reach.
    TooFarAway,
    /// The character could not see the target.
    CannotSeeTarget,
    /// The target had died.
    TargetDead,
    /// The character needed to stand.
    NotStanding,
    /// A stun prevented execution.
    Stunned,
    /// The ability was unavailable when used.
    AbilityNotReady,
}

/// A reported step in the lifetime of one request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionOutcomeStage {
    /// Local validation refused the request before submission.
    Rejected(RejectionReason),
    /// The outbox accepted the command. Its effect is still unconfirmed.
    Sent {
        /// Sequence number identifying the submitted command.
        command_seq: u64,
    },
    /// Evidence reached the confirmation point for this kind of request.
    Confirmed(ConfirmationKind),
    /// Matching negative feedback arrived after submission.
    Failed(FeedbackKind),
    /// The confirmation window ended without decisive evidence.
    TimedOut,
}

/// A lifecycle update keyed by the original tick and head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionOutcome {
    /// Tick that requested the action, even for delayed feedback.
    pub origin_tick_id: u64,
    /// Which part of the original intent issued the request.
    pub head: ActionHead,
    /// The evidence or local verdict for this request.
    pub stage: ActionOutcomeStage,
}

/// Concurrent decisions for one tick. The default requests no actions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentIntent {
    /// Movement to apply alongside eligible combat actions.
    pub locomotion: LocomotionIntent,
    /// At most one request per combat head.
    pub combat: CombatIntent,
    /// Ordered, one-shot group and chat requests.
    pub social: Vec<SocialAction>,
}

/// Independent combat decisions. An absent choice leaves its head unchanged.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CombatIntent {
    /// A selection change blocks target-dependent attacks during this tick.
    pub target: Option<TargetAction>,
    /// Explicitly enable or disable automatic attack.
    pub auto_attack: Option<bool>,
    /// One canonical ability for this tick.
    pub ability: Option<Ability>,
    /// The requested posture, checked before attacks and movement.
    pub posture: Option<PostureChoice>,
}

/// A selection change or a query about an observed actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetAction {
    /// Select a particular actor.
    Select {
        /// Spawn number to select.
        spawn_id: u16,
        /// Observed incarnation of that spawn.
        revision: u64,
    },
    /// Clear the current selection.
    Clear,
    /// Ask for a group member's target and await the resulting selection.
    Assist {
        /// Spawn number of the member to assist.
        member_spawn_id: u16,
        /// Observed incarnation of the member's spawn.
        member_revision: u64,
    },
    /// Request a consideration result without changing selection.
    Consider {
        /// Spawn number to consider.
        spawn_id: u16,
        /// Observed incarnation of that spawn.
        revision: u64,
    },
}

/// A requested change to the character's posture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostureChoice {
    /// Rise to standing.
    Stand,
    /// Sit down.
    Sit,
}

/// Movement requested for one tick.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum LocomotionIntent {
    /// Release movement and turning inputs.
    #[default]
    Idle,
    /// Direct continuous input, with each component clamped to `[-1, 1]`.
    Steer {
        /// Forward or backward movement.
        forward: f32,
        /// Sideways movement.
        strafe: f32,
        /// Signed turn rate. Positive turns right, with 1.0 at 240 EQ heading units per second.
        turn: f32,
    },
    /// Pursue a specific actor and maintain melee position.
    StickTarget {
        /// Spawn number of the actor to pursue.
        spawn_id: u16,
        /// Observed incarnation of that spawn.
        revision: u64,
        /// Desired separation from the target in world units.
        desired_range: f32,
        /// Prefer a position in the target's rear arc.
        behind: bool,
    },
    /// Follow a route toward a fixed world point.
    NavigateTo {
        /// Destination x coordinate.
        x: f32,
        /// Destination y coordinate.
        y: f32,
        /// Destination z coordinate.
        z: f32,
        /// Distance from the destination at which to stop.
        stop_radius: f32,
    },
    /// Runtime heading helper recorded as applied steering for training.
    FaceHeading(f32),
}

/// Audience for a chat event or literal message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatChannel {
    /// Players within speaking distance.
    Say,
    /// The character's current group.
    Group,
    /// A private message to one character.
    Tell,
}

/// A discrete social request that must never be retried automatically.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SocialAction {
    /// Invite an observed player to the group.
    GroupInvite {
        /// Spawn number of the invited player.
        spawn_id: u16,
        /// Observed incarnation of that spawn.
        revision: u64,
    },
    /// Accept one specific outstanding group invitation.
    GroupAccept {
        /// Identity of the observed offer.
        invitation_id: u64,
    },
    /// Decline one specific outstanding group invitation.
    GroupDecline {
        /// Identity of the observed offer.
        invitation_id: u64,
    },
    /// Request group disbanding.
    GroupDisband,
    /// Send a literal line. Default trajectory recordings omit this action.
    Chat {
        /// Scope of the message.
        channel: ChatChannel,
        /// Recipient of a tell, absent for other channels.
        target: Option<String>,
        /// Player-visible text.
        text: String,
    },
}

/// An additional human request from a combat head already used this tick.
/// Extra presses remain in the trajectory for attribution without changing
/// the single primary choice for that head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CombatOverflowAction {
    /// An earlier selection or consideration request.
    Target(TargetAction),
    /// An earlier automatic attack state.
    AutoAttack(bool),
    /// An additional ability press.
    Ability(Ability),
    /// An earlier posture request.
    Posture(PostureChoice),
}
