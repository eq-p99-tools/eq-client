"""Authoritative Phase 1 schema constants matching crates/eq-client-agent."""

from __future__ import annotations

PROTOCOL_VERSION: int = 1
OBS_SCHEMA_VERSION: int = 1
# The latest meaning of observed values this trainer understands. Mirrors
# crates/eq-client-agent/src/observe.rs::OBSERVATION_REVISION (2 = carried NPC motion + speed,
# 3 = the character's own speed over the whole step since the previous decision,
# 4 = a pull hold or a living camp tank can leave a creature unauthorized, and stuck only
# while asked to walk, 5 = group mana chat signals also gate the puller's goal_authorized).
OBSERVATION_REVISION: int = 5
# Full-compatibility revisions accepted unconditionally for both solo and group recordings
# (identical v1 frame layout and per-tick `goal_authorized` input; mixing 4 and 5 in training
# is allowed with a warning because revision 5 group recordings also reflect group mana chat
# pull holds whereas revision 4 group recordings do not).
COMPAT_OBSERVATION_REVISIONS: frozenset[int] = frozenset({4, OBSERVATION_REVISION})
# Solo-only recordings (no group) from revision 3 remain eligible alongside revisions 4 and 5
# when `FeaturizerConfig.mask_stuck` blanks the `stuck` flag across revisions.
SOLO_COMPAT_OBSERVATION_REVISION: int = 3
EQTRAJ_MAGIC: bytes = b"EQTRJ001"

MAX_NEARBY_ACTORS: int = 24
MAX_GROUP_MEMBERS: int = 6
MAX_IPC_FRAME_BYTES: int = 4 * 1024 * 1024  # 4 MiB

# Matches eq_client_movement::TURN_RATE = 240.0 EQ heading units/sec (168.75 deg/sec).
TURN_RATE_HEADING_UNITS_PER_SEC: float = 240.0

# 12 canonical Phase 1 melee Ability variants from eq_network_game::abilities::Ability.
ABILITY_SLOTS: tuple[str, ...] = (
    "Kick",
    "Bash",
    "Backstab",
    "Frenzy",
    "FlyingKick",
    "RoundKick",
    "TigerClaw",
    "EagleStrike",
    "DragonPunch",
    "Taunt",
    "Mend",
    "BindWound",
)

# 8-way one-hot matching eq_network_game::combat::ConColor.
CON_COLOR_SLOTS: tuple[str, ...] = (
    "Gray",
    "Green",
    "LightBlue",
    "Blue",
    "White",
    "Yellow",
    "Red",
    "Other",
)

POSTURE_KINDS: tuple[str, ...] = (
    "Standing",
    "Sitting",
    "Ducking",
    "Feigned",
    "Dead",
)

ACTOR_KINDS: tuple[str, ...] = (
    "Npc",
    "Player",
    "NpcCorpse",
    "PlayerCorpse",
)

HOSTILITY_KINDS: tuple[str, ...] = (
    "Unknown",
    "Friendly",
    "Neutral",
    "Hostile",
)

COMBAT_ROLES: tuple[str, ...] = (
    "Solo",
    "MainTank",
    "MeleeDps",
)

GOAL_DIRECTIVE_KINDS: tuple[str, ...] = (
    "Idle",
    "HoldCamp",
    "EngageTarget",
    "AssistMember",
    "FollowMember",
    "Rest",
    "MoveTo",
)

LOCOMOTION_MODES: tuple[str, ...] = (
    "Idle",
    "Steer",
    "StickTarget",
    "NavigateToGoal",
)
