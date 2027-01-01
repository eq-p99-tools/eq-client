//! A policy's view of one admitted character at a single decision tick.
//!
//! Optional fields keep their keys when no value is known. The status and
//! combat groups below share the enclosing map on the wire.

use crate::{Ability, ActionOutcome, ChatChannel, ConColor, FeedbackKind, GoalDirective};
use serde::{Deserialize, Serialize};

/// Clockwise bearing to an actor in radians, relative to the observer's EQ
/// heading. World X increases west, Y north and Z up. Supply the target's
/// position minus the observer's. Swap actors for the target-facing angle.
/// With no horizontal separation both directions are undefined. Encode
/// both as positive zero, independent of heading and signed zero inputs.
#[must_use]
pub fn relative_bearing(dx: f32, dy: f32, heading: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    if dx == 0. && dy == 0. {
        return 0.;
    }
    (heading / 512.0 * TAU - dx.atan2(dy) + PI).rem_euclid(TAU) - PI
}

/// Snapshot, event delta and action results available before choosing input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentObservation {
    /// Version of the observation schema.
    pub schema_version: u16,
    /// Host tick time in milliseconds.
    pub tick_ms: u64,
    /// World admission that scopes spawn revisions and invitations.
    pub admission_id: u64,
    /// Current zone short name.
    pub zone: String,
    /// Directive in force for this decision.
    pub goal: GoalDirective,
    /// Whether the current goal has any eligible living opponent left.
    pub goal_has_live_target: bool,
    /// The controlled character.
    pub self_state: SelfObs,
    /// Current selection, if observed.
    pub target: Option<ActorObs>,
    /// Up to [`crate::MAX_NEARBY_ACTORS`] actors sorted by 3D distance.
    pub nearby: Vec<ActorObs>,
    /// Leader first, then present members by spawn ID and others by roster index.
    pub group: Vec<GroupMemberObs>,
    /// Current group invitation, if any.
    pub pending_invite: Option<PendingInviteObs>,
    /// Local geometry and path information.
    pub nav_hint: NavHintObs,
    /// Events since the previous observation, in receipt order.
    pub events: Vec<AgentEvent>,
    /// Settled or rejected actions keyed by their original decision tick.
    pub action_outcomes: Vec<ActionOutcome>,
}

/// Character state available to the controller.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelfObs {
    /// Character's spawn ID in this admission.
    pub spawn_id: u16,
    /// Current level.
    pub level: u8,
    /// Numeric character class.
    pub class_id: u8,
    /// World position in EQ axis order.
    pub pos: [f32; 3],
    /// How far the character moved since the previous decision, per second, in
    /// the same axes as the position. Not the speed of the last frame.
    pub vel: [f32; 3],
    /// Absolute heading in `[0, 512)`, excluded from Tier 1 neural input.
    pub heading: f32,
    /// Observed body posture.
    pub posture: PostureKind,
    /// Independent conditions that can interrupt movement or combat.
    #[serde(flatten)]
    pub status: SelfStatusObs,
    /// Health as a percentage of maximum.
    pub hp_pct: u8,
    /// Exact current hit points when known.
    pub hp_cur: Option<i64>,
    /// Exact maximum hit points when known.
    pub hp_max: Option<i64>,
    /// Remaining endurance as a percentage when known.
    pub endurance_pct: Option<u8>,
    /// Current auto-attack state.
    pub auto_attack_on: bool,
    /// Readiness of the twelve melee abilities used by the policy.
    pub abilities: Vec<AbilityState>,
    /// Active buff identifiers and their associated duration values.
    pub buff_ids: Vec<(u32, u32)>,
}

/// Conditions that may coexist on the controlled character.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfStatusObs {
    /// The character is stunned.
    pub stunned: bool,
    /// The character is unconscious.
    pub unconscious: bool,
    /// The movement controller detected a lack of progress.
    pub stuck: bool,
}

/// Readiness of one canonical ability at the observation tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbilityState {
    /// Ability whose recovery and prerequisites were checked.
    pub ability: Ability,
    /// The character has this skill.
    pub has_skill: bool,
    /// Shared recovery and ability-specific prerequisites permit use.
    pub ready: bool,
    /// Milliseconds left on the applicable recovery timer.
    pub remaining_ms: u32,
}

/// Body state exposed to the policy for a character or nearby actor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostureKind {
    /// Upright.
    Standing,
    /// Seated.
    Sitting,
    /// Crouching.
    Ducking,
    /// Feigning death.
    Feigned,
    /// Dead.
    Dead,
}

/// Actor class used by the observation schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActorKind {
    /// Living non-player character.
    Npc,
    /// Living player character.
    Player,
    /// Corpse of a non-player character.
    NpcCorpse,
    /// Corpse of a player character.
    PlayerCorpse,
}

/// Disposition inferred from consideration and recent attacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Hostility {
    /// Neither consideration nor combat has established a disposition.
    Unknown,
    /// A friendly actor or a protected interaction partner.
    Friendly,
    /// A non-aggressive actor requiring explicit authorization from the goal.
    Neutral,
    /// A threatening actor or one attacking the character or group.
    Hostile,
}

/// An actor with a revision that distinguishes reuse of its spawn ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActorObs {
    /// Spawn ID in the current admission.
    pub spawn_id: u16,
    /// Revision of this spawn identity.
    pub revision: u64,
    /// Player, non-player character or corresponding corpse.
    pub kind: ActorKind,
    /// Display name, blank in default trajectory recordings.
    pub name: String,
    /// Observed level, if known.
    pub level: Option<u8>,
    /// The client has received a consideration result for this actor.
    pub con_known: bool,
    /// Consideration color, available only after a result.
    pub con_color: Option<ConColor>,
    /// Current disposition toward the character and its group.
    pub hostility: Hostility,
    /// Rust's verdict on whether combat rules permit attacking this actor.
    pub attackable: bool,
    /// Health percentage, if known.
    pub hp_pct: Option<u8>,
    /// Position carried from the last report to this tick in EQ world axes.
    pub pos: [f32; 3],
    /// Reported velocity or settled forward pace in EQ world units per second.
    pub vel: [f32; 3],
    /// Absolute EQ heading.
    pub heading: f32,
    /// Observed body radius in world units.
    pub body_radius: f32,
    /// Goal authorization, melee reach and recent attack evidence.
    #[serde(flatten)]
    pub combat: ActorCombatObs,
    /// Three-dimensional distance from the controlled character.
    pub distance: f32,
    /// From self toward the actor in radians from −π to π, positive right.
    pub rel_bearing: f32,
    /// From the actor toward self in radians from −π to π, positive right.
    pub target_facing_rel: f32,
    /// Observed body posture.
    pub posture: PostureKind,
    /// This actor belongs to the character's group.
    pub is_group_member: bool,
}

/// Combat observations about a single actor.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActorCombatObs {
    /// Whether the current directive and camp filter authorize this actor.
    pub goal_authorized: bool,
    /// Result of the shared melee range check for this actor.
    pub in_melee_range: bool,
    /// Effective melee reach in world units.
    pub melee_reach: f32,
    /// The character is the latest melee victim within five seconds.
    /// A taunt or victim switch clears the previous attribution immediately.
    pub is_hitting_me: bool,
    /// Another group member's spawn ID when they are the latest melee victim.
    pub hitting_group_member: Option<u16>,
}

/// Group roster entry, retained even when its spawn is outside the zone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GroupMemberObs {
    /// Position in the source roster before observation sorting.
    pub roster_index: u8,
    /// Member name, blank in default trajectory recordings.
    pub name: String,
    /// In-zone spawn ID, if present.
    pub spawn_id: Option<u16>,
    /// Revision of the observed spawn identity, if present.
    pub revision: Option<u64>,
    /// Numeric character class when known.
    pub class_id: Option<u8>,
    /// Health percentage when known.
    pub hp_pct: Option<u8>,
    /// Observed position in EQ world axes.
    pub pos: Option<[f32; 3]>,
    /// Distance from the controlled character when known.
    pub distance: Option<f32>,
    /// This member leads the group.
    pub is_leader: bool,
}

/// Current invitation to join a group in this admission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingInviteObs {
    /// Local generation of the displayed invitation.
    pub invitation_id: u64,
    /// Inviter's name, blank in default trajectory recordings.
    pub inviter: String,
}

/// Navigation evidence at the current position and heading.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NavHintObs {
    /// The current zone's navigation mesh is ready.
    pub navmesh_ready: bool,
    /// Whether a path to the target exists, when checked.
    pub target_reachable: Option<bool>,
    /// Whether the target is in line of sight, when checked.
    pub target_los: Option<bool>,
    /// Horizontal clearances clockwise every 45 degrees from forward, capped at 50 units.
    pub clearance_rays: [f32; 8],
}

/// One event in the ordered delta between observations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AgentEvent {
    /// A combat result, including unsuccessful strikes.
    CombatHit {
        /// Attacker spawn ID when known.
        attacker_id: Option<u16>,
        /// Defender spawn ID when known.
        defender_id: Option<u16>,
        /// Damage dealt, zero for a miss, dodge or parry.
        damage: i32,
        /// The hit arose from melee combat.
        is_melee: bool,
        /// Damage returned by a shield. Older observations lack this evidence.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_damage_shield: bool,
    },
    /// Recognized feedback about a gameplay action.
    ActionFeedback(FeedbackKind),
    /// An observed actor died.
    ActorDied {
        /// Spawn ID of the actor.
        spawn_id: u16,
        /// The actor was selected when it died.
        was_target: bool,
    },
    /// The controlled character died.
    SelfDied,
    /// The controlled character returned to life.
    SelfRespawned {
        /// Zone where the character respawned.
        zone: String,
    },
    /// The character entered a new world admission.
    ZoneChanged {
        /// Destination zone.
        zone: String,
        /// Admission that scopes subsequent observations.
        admission_id: u64,
    },
    /// Received chat, omitted from default trajectory recordings.
    Chat {
        /// Channel on which the message arrived.
        channel: ChatChannel,
        /// Displayed sender.
        sender: String,
        /// Message text as observed by the character.
        text: String,
    },
}

#[cfg(test)]
mod tests {
    use super::relative_bearing;
    use std::f32::consts::FRAC_PI_2;

    #[test]
    fn east_is_right_when_facing_north() {
        assert!((relative_bearing(-1.0, 0.0, 0.0) - FRAC_PI_2).abs() < 1e-5);
        assert!((relative_bearing(1.0, 0.0, 0.0) + FRAC_PI_2).abs() < 1e-5);
        assert!((relative_bearing(0.0, 1.0, 128.0) - FRAC_PI_2).abs() < 1e-5);
    }
}
