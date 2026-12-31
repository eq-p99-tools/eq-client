"""Authoritative Phase 1 MessagePack wire contract matching crates/eq-client-agent.

Wire encoding matches Rust `rmp_serde::to_vec_named` + `serde` default enum tagging:
- Structs serialize as named maps with explicit `snake_case` keys.
- Optionals serialize explicitly (`None` -> MessagePack `nil`).
- Unit enum variants serialize as PascalCase strings (e.g., `"Idle"`, `"Kick"`).
- Tuple/newtype enum variants serialize as single-key maps (e.g., `{"Model": "bc_v1"}`).
- Struct enum variants serialize as single-key maps wrapping a named-field map
  (e.g., `{"Steer": {"forward": 1.0, "strafe": 0.0, "turn": 0.0}}`).
- IPC and `.eqtraj` records use `[u32 big-endian length][MessagePack bytes]` framing
  with a hard 4 MiB frame cap (`MAX_IPC_FRAME_BYTES`).
"""

from __future__ import annotations

import struct
from dataclasses import dataclass, field
from typing import Any, BinaryIO, Literal

import msgpack

from eq_agent_trainer.constants import (
    ACTOR_KINDS,
    COMBAT_ROLES,
    CON_COLOR_SLOTS,
    HOSTILITY_KINDS,
    MAX_IPC_FRAME_BYTES,
    OBS_SCHEMA_VERSION,
    POSTURE_KINDS,
    PROTOCOL_VERSION,
)

HostKind = Literal["Graphical", "Headless"]
CombatRole = Literal["Solo", "MainTank", "MeleeDps"]
PostureKind = Literal["Standing", "Sitting", "Ducking", "Feigned", "Dead"]
PostureChoice = Literal["Stand", "Sit"]
ActorKind = Literal["Npc", "Player", "NpcCorpse", "PlayerCorpse"]
Hostility = Literal["Unknown", "Friendly", "Neutral", "Hostile"]
ChatChannel = Literal["Say", "Group", "Tell"]
FeedbackKind = Literal[
    "TooFarAway",
    "CannotSeeTarget",
    "TargetDead",
    "NotStanding",
    "Stunned",
    "AbilityNotReady",
]
ConfirmationKind = Literal[
    "TargetChanged",
    "AttackChanged",
    "AbilityStarted",
    "PostureChanged",
    "Considered",
    "SocialSubmitted",
]
ActionHead = Literal["Locomotion", "Target", "AutoAttack", "Ability", "Posture", "Social"]
RejectionReason = Literal[
    "StaleRevision",
    "TargetNotAttackable",
    "TargetPendingConfirmation",
    "AbilityNotReady",
    "OutOfMeleeRange",
    "NotStanding",
    "InCombat",
    "PostureConflict",
    "ControlRevoked",
    "QueueFull",
]

HOST_KINDS: frozenset[str] = frozenset({"Graphical", "Headless"})
POSTURE_CHOICES: frozenset[str] = frozenset({"Stand", "Sit"})
CHAT_CHANNELS: frozenset[str] = frozenset({"Say", "Group", "Tell"})
FEEDBACK_KINDS: frozenset[str] = frozenset(
    {
        "TooFarAway",
        "CannotSeeTarget",
        "TargetDead",
        "NotStanding",
        "Stunned",
        "AbilityNotReady",
    }
)
CONFIRMATION_KINDS: frozenset[str] = frozenset(
    {
        "TargetChanged",
        "AttackChanged",
        "AbilityStarted",
        "PostureChanged",
        "Considered",
        "SocialSubmitted",
    }
)
ACTION_HEADS: frozenset[str] = frozenset(
    {"Locomotion", "Target", "AutoAttack", "Ability", "Posture", "Social"}
)
REJECTION_REASONS: frozenset[str] = frozenset(
    {
        "StaleRevision",
        "TargetNotAttackable",
        "TargetPendingConfirmation",
        "AbilityNotReady",
        "OutOfMeleeRange",
        "NotStanding",
        "InCombat",
        "PostureConflict",
        "ControlRevoked",
        "QueueFull",
    }
)
# Exact 24 variants of eq_network_game::abilities::Ability::ALL.
ALL_ABILITIES_TUPLE: tuple[str, ...] = (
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
    "Hide",
    "Sneak",
    "Forage",
    "Mend",
    "FeignDeath",
    "SenseHeading",
    "PickPockets",
    "Begging",
    "SenseTraps",
    "DisarmTraps",
    "PickLock",
    "Tracking",
    "BindWound",
    "Fishing",
)
ALL_ABILITIES: frozenset[str] = frozenset(ALL_ABILITIES_TUPLE)
UNIT_CON_COLORS: frozenset[str] = frozenset(c for c in CON_COLOR_SLOTS if c != "Other")

_FRAME_HEADER = struct.Struct(">I")


class ProtocolVersionError(ValueError):
    """Raised when an IPC message carries an unsupported `protocol_version`."""


class SchemaVersionError(ValueError):
    """Raised when an observation, trajectory, or IPC payload has a bad `schema_version`."""


def _require_map(value: Any, name: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise ValueError(f"Expected map for {name}, got {type(value).__name__}")
    return value


def _require_key(mapping: dict[str, Any], key: str, struct_name: str) -> Any:
    if key not in mapping:
        raise ValueError(f"Missing required field {key!r} in {struct_name}")
    return mapping[key]


def _require_enum_str(value: Any, valid: frozenset[str] | tuple[str, ...], name: str) -> str:
    if not isinstance(value, str) or value not in valid:
        raise ValueError(f"Invalid {name}: {value!r}")
    return value


def _require_seq(value: Any, name: str) -> list[Any] | tuple[Any, ...]:
    if not isinstance(value, (list, tuple)):
        raise ValueError(f"Expected sequence for {name}, got {type(value).__name__}")
    return value


def _require_vec3(value: Any, name: str) -> tuple[float, float, float]:
    if not isinstance(value, (list, tuple)) or len(value) != 3:
        raise ValueError(f"Expected 3-element array for {name}, got {value!r}")
    return (float(value[0]), float(value[1]), float(value[2]))


def _require_rays8(value: Any, name: str) -> tuple[float, ...]:
    if not isinstance(value, (list, tuple)) or len(value) != 8:
        raise ValueError(f"Expected 8-element array for {name}, got {value!r}")
    return tuple(float(v) for v in value)


def _split_tagged_enum(value: Any, name: str) -> tuple[str, Any]:
    """Split a serde externally-tagged enum into `(variant_name, payload)`."""
    if isinstance(value, str):
        return (value, None)
    if isinstance(value, dict) and len(value) == 1:
        tag, payload = next(iter(value.items()))
        if not isinstance(tag, str):
            raise ValueError(f"Enum tag for {name} must be str, got {type(tag).__name__}")
        return (tag, payload)
    raise ValueError(f"Invalid externally-tagged enum for {name}: {value!r}")


# ---------------------------------------------------------------------------
# Supporting types
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class ConColorValue:
    """Wire representation of `eq_network_game::combat::ConColor`."""

    kind: str
    other_code: int | None = None

    def __post_init__(self) -> None:
        if self.kind == "Other":
            if self.other_code is None:
                raise ValueError("ConColorValue(kind='Other') requires other_code")
        elif self.kind not in UNIT_CON_COLORS or self.other_code is not None:
            raise ValueError(f"Invalid ConColorValue: kind={self.kind!r}, code={self.other_code!r}")

    def to_wire(self) -> str | dict[str, int]:
        if self.kind == "Other":
            assert self.other_code is not None
            return {"Other": int(self.other_code)}
        return self.kind

    @classmethod
    def from_wire(cls, raw: Any) -> ConColorValue:
        tag, payload = _split_tagged_enum(raw, "ConColor")
        if tag == "Other":
            if not isinstance(payload, int) or isinstance(payload, bool):
                raise ValueError(f"ConColor::Other expects u32, got {payload!r}")
            return cls(kind="Other", other_code=int(payload))
        if tag in UNIT_CON_COLORS and payload is None:
            return cls(kind=tag)
        raise ValueError(f"Invalid ConColor variant: {raw!r}")


@dataclass(frozen=True, slots=True)
class PendingInviteObs:
    """Pending group invitation observed in `AgentObservation`."""

    invitation_id: int
    inviter: str = ""

    def to_wire(self) -> dict[str, Any]:
        return {"invitation_id": int(self.invitation_id), "inviter": str(self.inviter)}

    @classmethod
    def from_wire(cls, raw: Any) -> PendingInviteObs:
        m = _require_map(raw, "PendingInviteObs")
        return cls(
            invitation_id=int(_require_key(m, "invitation_id", "PendingInviteObs")),
            inviter=str(_require_key(m, "inviter", "PendingInviteObs")),
        )


@dataclass(frozen=True, slots=True)
class ActionOutcomeStage:
    """Wire representation of `ActionOutcomeStage`."""

    kind: Literal["Rejected", "Sent", "Confirmed", "Failed", "TimedOut"]
    reason: str | None = None
    command_seq: int | None = None
    confirmation: str | None = None
    feedback: str | None = None

    def to_wire(self) -> str | dict[str, Any]:
        if self.kind == "TimedOut":
            return "TimedOut"
        if self.kind == "Rejected":
            return {
                "Rejected": _require_enum_str(self.reason, REJECTION_REASONS, "RejectionReason")
            }
        if self.kind == "Sent":
            assert self.command_seq is not None
            return {"Sent": {"command_seq": int(self.command_seq)}}
        if self.kind == "Confirmed":
            return {
                "Confirmed": _require_enum_str(
                    self.confirmation, CONFIRMATION_KINDS, "ConfirmationKind"
                )
            }
        if self.kind == "Failed":
            return {"Failed": _require_enum_str(self.feedback, FEEDBACK_KINDS, "FeedbackKind")}
        raise ValueError(f"Unknown ActionOutcomeStage kind: {self.kind!r}")

    @classmethod
    def from_wire(cls, raw: Any) -> ActionOutcomeStage:
        tag, payload = _split_tagged_enum(raw, "ActionOutcomeStage")
        if tag == "TimedOut" and payload is None:
            return cls(kind="TimedOut")
        if tag == "Rejected":
            return cls(
                kind="Rejected",
                reason=_require_enum_str(payload, REJECTION_REASONS, "RejectionReason"),
            )
        if tag == "Sent":
            m = _require_map(payload, "ActionOutcomeStage::Sent")
            return cls(
                kind="Sent",
                command_seq=int(_require_key(m, "command_seq", "ActionOutcomeStage::Sent")),
            )
        if tag == "Confirmed":
            return cls(
                kind="Confirmed",
                confirmation=_require_enum_str(payload, CONFIRMATION_KINDS, "ConfirmationKind"),
            )
        if tag == "Failed":
            return cls(
                kind="Failed",
                feedback=_require_enum_str(payload, FEEDBACK_KINDS, "FeedbackKind"),
            )
        raise ValueError(f"Invalid ActionOutcomeStage: {raw!r}")


@dataclass(frozen=True, slots=True)
class ActionOutcome:
    """Delayed outcome attribution for a previously emitted discrete action."""

    origin_tick_id: int
    head: ActionHead
    stage: ActionOutcomeStage

    def to_wire(self) -> dict[str, Any]:
        return {
            "origin_tick_id": int(self.origin_tick_id),
            "head": _require_enum_str(self.head, ACTION_HEADS, "ActionHead"),
            "stage": self.stage.to_wire(),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> ActionOutcome:
        m = _require_map(raw, "ActionOutcome")
        head = _require_enum_str(
            _require_key(m, "head", "ActionOutcome"), ACTION_HEADS, "ActionHead"
        )
        return cls(
            origin_tick_id=int(_require_key(m, "origin_tick_id", "ActionOutcome")),
            head=head,  # type: ignore[arg-type]
            stage=ActionOutcomeStage.from_wire(_require_key(m, "stage", "ActionOutcome")),
        )


@dataclass(frozen=True, slots=True)
class TrajectorySource:
    """Origin of a recorded `TrajectoryFrame`."""

    kind: Literal["Human", "HumanTakeover", "Heuristic", "Model"]
    model_id: str | None = None

    def __post_init__(self) -> None:
        if self.kind == "Model":
            if self.model_id is None:
                raise ValueError("TrajectorySource(kind='Model') requires model_id")
        elif self.kind not in ("Human", "HumanTakeover", "Heuristic") or self.model_id is not None:
            raise ValueError(f"Invalid TrajectorySource: {self.kind!r}, {self.model_id!r}")

    def to_wire(self) -> str | dict[str, str]:
        if self.kind == "Model":
            assert self.model_id is not None
            return {"Model": str(self.model_id)}
        return self.kind

    @classmethod
    def from_wire(cls, raw: Any) -> TrajectorySource:
        tag, payload = _split_tagged_enum(raw, "TrajectorySource")
        if tag in ("Human", "HumanTakeover", "Heuristic") and payload is None:
            return cls(kind=tag)  # type: ignore[arg-type]
        if tag == "Model" and isinstance(payload, str):
            return cls(kind="Model", model_id=payload)
        raise ValueError(f"Invalid TrajectorySource: {raw!r}")


# ---------------------------------------------------------------------------
# Goal directives
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class CampFilter:
    """Eligibility filter attached to `GoalDirective::HoldCamp`."""

    allow_neutral: bool = False
    max_con_color: ConColorValue | None = None
    allowed_names: tuple[str, ...] = ()
    excluded_names: tuple[str, ...] = ()

    def to_wire(self) -> dict[str, Any]:
        return {
            "allow_neutral": bool(self.allow_neutral),
            "max_con_color": None if self.max_con_color is None else self.max_con_color.to_wire(),
            "allowed_names": list(self.allowed_names),
            "excluded_names": list(self.excluded_names),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> CampFilter:
        m = _require_map(raw, "CampFilter")
        raw_max_con = _require_key(m, "max_con_color", "CampFilter")
        return cls(
            allow_neutral=bool(_require_key(m, "allow_neutral", "CampFilter")),
            max_con_color=None if raw_max_con is None else ConColorValue.from_wire(raw_max_con),
            allowed_names=tuple(str(s) for s in _require_key(m, "allowed_names", "CampFilter")),
            excluded_names=tuple(str(s) for s in _require_key(m, "excluded_names", "CampFilter")),
        )


@dataclass(frozen=True, slots=True)
class GoalDirective:
    """Tagged union for all 7 Phase 1 `GoalDirective` variants."""

    kind: Literal[
        "Idle",
        "HoldCamp",
        "EngageTarget",
        "AssistMember",
        "FollowMember",
        "Rest",
        "MoveTo",
    ]
    x: float = 0.0
    y: float = 0.0
    z: float = 0.0
    radius: float = 0.0
    role: CombatRole | None = None
    camp_filter: CampFilter = field(default_factory=CampFilter)
    spawn_id: int | None = None
    revision: int | None = None
    member_spawn_id: int | None = None
    member_revision: int | None = None
    distance: float = 0.0
    target_hp_pct: int = 0
    stop_radius: float = 0.0

    def to_wire(self) -> str | dict[str, Any]:
        if self.kind == "Idle":
            return "Idle"
        if self.kind == "HoldCamp":
            role = _require_enum_str(self.role, COMBAT_ROLES, "CombatRole")
            return {
                "HoldCamp": {
                    "x": float(self.x),
                    "y": float(self.y),
                    "z": float(self.z),
                    "radius": float(self.radius),
                    "role": role,
                    "filter": self.camp_filter.to_wire(),
                }
            }
        if self.kind == "EngageTarget":
            role = _require_enum_str(self.role, COMBAT_ROLES, "CombatRole")
            assert self.spawn_id is not None and self.revision is not None
            return {
                "EngageTarget": {
                    "spawn_id": int(self.spawn_id),
                    "revision": int(self.revision),
                    "role": role,
                }
            }
        if self.kind == "AssistMember":
            role = _require_enum_str(self.role, COMBAT_ROLES, "CombatRole")
            assert self.member_spawn_id is not None and self.member_revision is not None
            return {
                "AssistMember": {
                    "member_spawn_id": int(self.member_spawn_id),
                    "member_revision": int(self.member_revision),
                    "role": role,
                }
            }
        if self.kind == "FollowMember":
            assert self.member_spawn_id is not None and self.member_revision is not None
            return {
                "FollowMember": {
                    "member_spawn_id": int(self.member_spawn_id),
                    "member_revision": int(self.member_revision),
                    "distance": float(self.distance),
                }
            }
        if self.kind == "Rest":
            return {"Rest": {"target_hp_pct": int(self.target_hp_pct)}}
        if self.kind == "MoveTo":
            return {
                "MoveTo": {
                    "x": float(self.x),
                    "y": float(self.y),
                    "z": float(self.z),
                    "stop_radius": float(self.stop_radius),
                }
            }
        raise ValueError(f"Unknown GoalDirective kind: {self.kind!r}")

    @classmethod
    def from_wire(cls, raw: Any) -> GoalDirective:
        tag, payload = _split_tagged_enum(raw, "GoalDirective")
        if tag == "Idle" and payload is None:
            return cls(kind="Idle")
        m = _require_map(payload, f"GoalDirective::{tag}")
        if tag == "HoldCamp":
            role = _require_enum_str(_require_key(m, "role", tag), COMBAT_ROLES, "CombatRole")
            return cls(
                kind="HoldCamp",
                x=float(_require_key(m, "x", tag)),
                y=float(_require_key(m, "y", tag)),
                z=float(_require_key(m, "z", tag)),
                radius=float(_require_key(m, "radius", tag)),
                role=role,  # type: ignore[arg-type]
                camp_filter=CampFilter.from_wire(_require_key(m, "filter", tag)),
            )
        if tag == "EngageTarget":
            role = _require_enum_str(_require_key(m, "role", tag), COMBAT_ROLES, "CombatRole")
            return cls(
                kind="EngageTarget",
                spawn_id=int(_require_key(m, "spawn_id", tag)),
                revision=int(_require_key(m, "revision", tag)),
                role=role,  # type: ignore[arg-type]
            )
        if tag == "AssistMember":
            role = _require_enum_str(_require_key(m, "role", tag), COMBAT_ROLES, "CombatRole")
            return cls(
                kind="AssistMember",
                member_spawn_id=int(_require_key(m, "member_spawn_id", tag)),
                member_revision=int(_require_key(m, "member_revision", tag)),
                role=role,  # type: ignore[arg-type]
            )
        if tag == "FollowMember":
            return cls(
                kind="FollowMember",
                member_spawn_id=int(_require_key(m, "member_spawn_id", tag)),
                member_revision=int(_require_key(m, "member_revision", tag)),
                distance=float(_require_key(m, "distance", tag)),
            )
        if tag == "Rest":
            return cls(kind="Rest", target_hp_pct=int(_require_key(m, "target_hp_pct", tag)))
        if tag == "MoveTo":
            return cls(
                kind="MoveTo",
                x=float(_require_key(m, "x", tag)),
                y=float(_require_key(m, "y", tag)),
                z=float(_require_key(m, "z", tag)),
                stop_radius=float(_require_key(m, "stop_radius", tag)),
            )
        raise ValueError(f"Unknown GoalDirective variant: {tag!r}")


# ---------------------------------------------------------------------------
# Observations & events
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class AbilityState:
    """State of a single ability slot in `SelfObs`."""

    ability: str
    has_skill: bool
    ready: bool
    remaining_ms: int

    def to_wire(self) -> dict[str, Any]:
        return {
            "ability": _require_enum_str(self.ability, ALL_ABILITIES, "Ability"),
            "has_skill": bool(self.has_skill),
            "ready": bool(self.ready),
            "remaining_ms": int(self.remaining_ms),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> AbilityState:
        m = _require_map(raw, "AbilityState")
        return cls(
            ability=_require_enum_str(
                _require_key(m, "ability", "AbilityState"), ALL_ABILITIES, "Ability"
            ),
            has_skill=bool(_require_key(m, "has_skill", "AbilityState")),
            ready=bool(_require_key(m, "ready", "AbilityState")),
            remaining_ms=int(_require_key(m, "remaining_ms", "AbilityState")),
        )


@dataclass(frozen=True, slots=True)
class SelfObs:
    """Self state snapshot in `AgentObservation`."""

    spawn_id: int
    level: int
    class_id: int
    pos: tuple[float, float, float]
    vel: tuple[float, float, float]
    heading: float
    posture: PostureKind
    stunned: bool
    unconscious: bool
    stuck: bool
    hp_pct: int
    hp_cur: int | None
    hp_max: int | None
    endurance_pct: int | None
    auto_attack_on: bool
    abilities: tuple[AbilityState, ...] = ()
    buff_ids: tuple[tuple[int, int], ...] = ()

    def to_wire(self) -> dict[str, Any]:
        return {
            "spawn_id": int(self.spawn_id),
            "level": int(self.level),
            "class_id": int(self.class_id),
            "pos": [float(self.pos[0]), float(self.pos[1]), float(self.pos[2])],
            "vel": [float(self.vel[0]), float(self.vel[1]), float(self.vel[2])],
            "heading": float(self.heading),
            "posture": _require_enum_str(self.posture, POSTURE_KINDS, "PostureKind"),
            "stunned": bool(self.stunned),
            "unconscious": bool(self.unconscious),
            "stuck": bool(self.stuck),
            "hp_pct": int(self.hp_pct),
            "hp_cur": None if self.hp_cur is None else int(self.hp_cur),
            "hp_max": None if self.hp_max is None else int(self.hp_max),
            "endurance_pct": None if self.endurance_pct is None else int(self.endurance_pct),
            "auto_attack_on": bool(self.auto_attack_on),
            "abilities": [a.to_wire() for a in self.abilities],
            "buff_ids": [[int(a), int(b)] for a, b in self.buff_ids],
        }

    @classmethod
    def from_wire(cls, raw: Any) -> SelfObs:
        m = _require_map(raw, "SelfObs")
        posture = _require_enum_str(
            _require_key(m, "posture", "SelfObs"), POSTURE_KINDS, "PostureKind"
        )
        hp_cur = _require_key(m, "hp_cur", "SelfObs")
        hp_max = _require_key(m, "hp_max", "SelfObs")
        endurance = _require_key(m, "endurance_pct", "SelfObs")
        raw_buffs = _require_key(m, "buff_ids", "SelfObs")
        buffs = tuple((int(pair[0]), int(pair[1])) for pair in raw_buffs)
        return cls(
            spawn_id=int(_require_key(m, "spawn_id", "SelfObs")),
            level=int(_require_key(m, "level", "SelfObs")),
            class_id=int(_require_key(m, "class_id", "SelfObs")),
            pos=_require_vec3(_require_key(m, "pos", "SelfObs"), "SelfObs.pos"),
            vel=_require_vec3(_require_key(m, "vel", "SelfObs"), "SelfObs.vel"),
            heading=float(_require_key(m, "heading", "SelfObs")),
            posture=posture,  # type: ignore[arg-type]
            stunned=bool(_require_key(m, "stunned", "SelfObs")),
            unconscious=bool(_require_key(m, "unconscious", "SelfObs")),
            stuck=bool(_require_key(m, "stuck", "SelfObs")),
            hp_pct=int(_require_key(m, "hp_pct", "SelfObs")),
            hp_cur=None if hp_cur is None else int(hp_cur),
            hp_max=None if hp_max is None else int(hp_max),
            endurance_pct=None if endurance is None else int(endurance),
            auto_attack_on=bool(_require_key(m, "auto_attack_on", "SelfObs")),
            abilities=tuple(
                AbilityState.from_wire(a) for a in _require_key(m, "abilities", "SelfObs")
            ),
            buff_ids=buffs,
        )


@dataclass(frozen=True, slots=True)
class ActorObs:
    """Nearby actor or current target snapshot."""

    spawn_id: int
    revision: int
    kind: ActorKind
    name: str
    level: int | None
    con_known: bool
    con_color: ConColorValue | None
    hostility: Hostility
    attackable: bool
    goal_authorized: bool
    hp_pct: int | None
    pos: tuple[float, float, float]
    vel: tuple[float, float, float]
    heading: float
    body_radius: float
    in_melee_range: bool
    melee_reach: float
    distance: float
    rel_bearing: float
    target_facing_rel: float
    posture: PostureKind
    is_group_member: bool
    is_hitting_me: bool
    hitting_group_member: int | None

    def to_wire(self) -> dict[str, Any]:
        return {
            "spawn_id": int(self.spawn_id),
            "revision": int(self.revision),
            "kind": _require_enum_str(self.kind, ACTOR_KINDS, "ActorKind"),
            "name": str(self.name),
            "level": None if self.level is None else int(self.level),
            "con_known": bool(self.con_known),
            "con_color": None if self.con_color is None else self.con_color.to_wire(),
            "hostility": _require_enum_str(self.hostility, HOSTILITY_KINDS, "Hostility"),
            "attackable": bool(self.attackable),
            "goal_authorized": bool(self.goal_authorized),
            "hp_pct": None if self.hp_pct is None else int(self.hp_pct),
            "pos": [float(self.pos[0]), float(self.pos[1]), float(self.pos[2])],
            "vel": [float(self.vel[0]), float(self.vel[1]), float(self.vel[2])],
            "heading": float(self.heading),
            "body_radius": float(self.body_radius),
            "in_melee_range": bool(self.in_melee_range),
            "melee_reach": float(self.melee_reach),
            "distance": float(self.distance),
            "rel_bearing": float(self.rel_bearing),
            "target_facing_rel": float(self.target_facing_rel),
            "posture": _require_enum_str(self.posture, POSTURE_KINDS, "PostureKind"),
            "is_group_member": bool(self.is_group_member),
            "is_hitting_me": bool(self.is_hitting_me),
            "hitting_group_member": None
            if self.hitting_group_member is None
            else int(self.hitting_group_member),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> ActorObs:
        m = _require_map(raw, "ActorObs")
        kind = _require_enum_str(_require_key(m, "kind", "ActorObs"), ACTOR_KINDS, "ActorKind")
        hostility = _require_enum_str(
            _require_key(m, "hostility", "ActorObs"), HOSTILITY_KINDS, "Hostility"
        )
        posture = _require_enum_str(
            _require_key(m, "posture", "ActorObs"), POSTURE_KINDS, "PostureKind"
        )
        level = _require_key(m, "level", "ActorObs")
        raw_con = _require_key(m, "con_color", "ActorObs")
        hp_pct = _require_key(m, "hp_pct", "ActorObs")
        hitting_gm = _require_key(m, "hitting_group_member", "ActorObs")
        return cls(
            spawn_id=int(_require_key(m, "spawn_id", "ActorObs")),
            revision=int(_require_key(m, "revision", "ActorObs")),
            kind=kind,  # type: ignore[arg-type]
            name=str(_require_key(m, "name", "ActorObs")),
            level=None if level is None else int(level),
            con_known=bool(_require_key(m, "con_known", "ActorObs")),
            con_color=None if raw_con is None else ConColorValue.from_wire(raw_con),
            hostility=hostility,  # type: ignore[arg-type]
            attackable=bool(_require_key(m, "attackable", "ActorObs")),
            goal_authorized=bool(_require_key(m, "goal_authorized", "ActorObs")),
            hp_pct=None if hp_pct is None else int(hp_pct),
            pos=_require_vec3(_require_key(m, "pos", "ActorObs"), "ActorObs.pos"),
            vel=_require_vec3(_require_key(m, "vel", "ActorObs"), "ActorObs.vel"),
            heading=float(_require_key(m, "heading", "ActorObs")),
            body_radius=float(_require_key(m, "body_radius", "ActorObs")),
            in_melee_range=bool(_require_key(m, "in_melee_range", "ActorObs")),
            melee_reach=float(_require_key(m, "melee_reach", "ActorObs")),
            distance=float(_require_key(m, "distance", "ActorObs")),
            rel_bearing=float(_require_key(m, "rel_bearing", "ActorObs")),
            target_facing_rel=float(_require_key(m, "target_facing_rel", "ActorObs")),
            posture=posture,  # type: ignore[arg-type]
            is_group_member=bool(_require_key(m, "is_group_member", "ActorObs")),
            is_hitting_me=bool(_require_key(m, "is_hitting_me", "ActorObs")),
            hitting_group_member=None if hitting_gm is None else int(hitting_gm),
        )


@dataclass(frozen=True, slots=True)
class GroupMemberObs:
    """Party roster entry in `AgentObservation`."""

    roster_index: int
    name: str
    spawn_id: int | None
    revision: int | None
    class_id: int | None
    hp_pct: int | None
    pos: tuple[float, float, float] | None
    distance: float | None
    is_leader: bool

    def to_wire(self) -> dict[str, Any]:
        return {
            "roster_index": int(self.roster_index),
            "name": str(self.name),
            "spawn_id": None if self.spawn_id is None else int(self.spawn_id),
            "revision": None if self.revision is None else int(self.revision),
            "class_id": None if self.class_id is None else int(self.class_id),
            "hp_pct": None if self.hp_pct is None else int(self.hp_pct),
            "pos": None
            if self.pos is None
            else [float(self.pos[0]), float(self.pos[1]), float(self.pos[2])],
            "distance": None if self.distance is None else float(self.distance),
            "is_leader": bool(self.is_leader),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> GroupMemberObs:
        m = _require_map(raw, "GroupMemberObs")
        spawn_id = _require_key(m, "spawn_id", "GroupMemberObs")
        revision = _require_key(m, "revision", "GroupMemberObs")
        class_id = _require_key(m, "class_id", "GroupMemberObs")
        hp_pct = _require_key(m, "hp_pct", "GroupMemberObs")
        pos = _require_key(m, "pos", "GroupMemberObs")
        distance = _require_key(m, "distance", "GroupMemberObs")
        return cls(
            roster_index=int(_require_key(m, "roster_index", "GroupMemberObs")),
            name=str(_require_key(m, "name", "GroupMemberObs")),
            spawn_id=None if spawn_id is None else int(spawn_id),
            revision=None if revision is None else int(revision),
            class_id=None if class_id is None else int(class_id),
            hp_pct=None if hp_pct is None else int(hp_pct),
            pos=None if pos is None else _require_vec3(pos, "GroupMemberObs.pos"),
            distance=None if distance is None else float(distance),
            is_leader=bool(_require_key(m, "is_leader", "GroupMemberObs")),
        )


@dataclass(frozen=True, slots=True)
class NavHintObs:
    """Local navmesh reachability, line-of-sight, and clearance rays."""

    navmesh_ready: bool
    target_reachable: bool | None
    target_los: bool | None
    clearance_rays: tuple[float, ...] = (50.0, 50.0, 50.0, 50.0, 50.0, 50.0, 50.0, 50.0)

    def to_wire(self) -> dict[str, Any]:
        return {
            "navmesh_ready": bool(self.navmesh_ready),
            "target_reachable": None
            if self.target_reachable is None
            else bool(self.target_reachable),
            "target_los": None if self.target_los is None else bool(self.target_los),
            "clearance_rays": [float(r) for r in _require_rays8(self.clearance_rays, "rays")],
        }

    @classmethod
    def from_wire(cls, raw: Any) -> NavHintObs:
        m = _require_map(raw, "NavHintObs")
        tr = _require_key(m, "target_reachable", "NavHintObs")
        los = _require_key(m, "target_los", "NavHintObs")
        return cls(
            navmesh_ready=bool(_require_key(m, "navmesh_ready", "NavHintObs")),
            target_reachable=None if tr is None else bool(tr),
            target_los=None if los is None else bool(los),
            clearance_rays=_require_rays8(
                _require_key(m, "clearance_rays", "NavHintObs"), "NavHintObs.clearance_rays"
            ),
        )


@dataclass(frozen=True, slots=True)
class AgentEvent:
    """Tagged union for `AgentEvent` entries in `AgentObservation.events`."""

    kind: Literal[
        "CombatHit",
        "ActionFeedback",
        "ActorDied",
        "SelfDied",
        "SelfRespawned",
        "ZoneChanged",
        "Chat",
    ]
    attacker_id: int | None = None
    defender_id: int | None = None
    damage: int = 0
    is_melee: bool = False
    feedback: FeedbackKind | None = None
    spawn_id: int | None = None
    was_target: bool = False
    zone: str = ""
    admission_id: int = 0
    channel: ChatChannel | None = None
    sender: str = ""
    text: str = ""
    is_damage_shield: bool = False

    def to_wire(self) -> str | dict[str, Any]:
        if self.kind == "SelfDied":
            return "SelfDied"
        if self.kind == "CombatHit":
            return {
                "CombatHit": {
                    "attacker_id": None if self.attacker_id is None else int(self.attacker_id),
                    "defender_id": None if self.defender_id is None else int(self.defender_id),
                    "damage": int(self.damage),
                    "is_melee": bool(self.is_melee),
                    **({"is_damage_shield": True} if self.is_damage_shield else {}),
                }
            }
        if self.kind == "ActionFeedback":
            return {
                "ActionFeedback": _require_enum_str(self.feedback, FEEDBACK_KINDS, "FeedbackKind")
            }
        if self.kind == "ActorDied":
            assert self.spawn_id is not None
            return {
                "ActorDied": {
                    "spawn_id": int(self.spawn_id),
                    "was_target": bool(self.was_target),
                }
            }
        if self.kind == "SelfRespawned":
            return {"SelfRespawned": {"zone": str(self.zone)}}
        if self.kind == "ZoneChanged":
            return {
                "ZoneChanged": {
                    "zone": str(self.zone),
                    "admission_id": int(self.admission_id),
                }
            }
        if self.kind == "Chat":
            return {
                "Chat": {
                    "channel": _require_enum_str(self.channel, CHAT_CHANNELS, "ChatChannel"),
                    "sender": str(self.sender),
                    "text": str(self.text),
                }
            }
        raise ValueError(f"Unknown AgentEvent kind: {self.kind!r}")

    @classmethod
    def from_wire(cls, raw: Any) -> AgentEvent:
        tag, payload = _split_tagged_enum(raw, "AgentEvent")
        if tag == "SelfDied" and payload is None:
            return cls(kind="SelfDied")
        if tag == "ActionFeedback":
            fb = _require_enum_str(payload, FEEDBACK_KINDS, "FeedbackKind")
            return cls(kind="ActionFeedback", feedback=fb)  # type: ignore[arg-type]
        m = _require_map(payload, f"AgentEvent::{tag}")
        if tag == "CombatHit":
            att = _require_key(m, "attacker_id", tag)
            dfn = _require_key(m, "defender_id", tag)
            return cls(
                kind="CombatHit",
                attacker_id=None if att is None else int(att),
                defender_id=None if dfn is None else int(dfn),
                damage=int(_require_key(m, "damage", tag)),
                is_melee=bool(_require_key(m, "is_melee", tag)),
                is_damage_shield=m.get("is_damage_shield", False) is True,
            )
        if tag == "ActorDied":
            return cls(
                kind="ActorDied",
                spawn_id=int(_require_key(m, "spawn_id", tag)),
                was_target=bool(_require_key(m, "was_target", tag)),
            )
        if tag == "SelfRespawned":
            return cls(kind="SelfRespawned", zone=str(_require_key(m, "zone", tag)))
        if tag == "ZoneChanged":
            return cls(
                kind="ZoneChanged",
                zone=str(_require_key(m, "zone", tag)),
                admission_id=int(_require_key(m, "admission_id", tag)),
            )
        if tag == "Chat":
            ch = _require_enum_str(_require_key(m, "channel", tag), CHAT_CHANNELS, "ChatChannel")
            return cls(
                kind="Chat",
                channel=ch,  # type: ignore[arg-type]
                sender=str(_require_key(m, "sender", tag)),
                text=str(_require_key(m, "text", tag)),
            )
        raise ValueError(f"Unknown AgentEvent variant: {tag!r}")


@dataclass(frozen=True, slots=True)
class AgentObservation:
    """Full per-tick observation emitted by Rust (`crates/eq-client-agent`)."""

    schema_version: int
    tick_ms: int
    admission_id: int
    zone: str
    goal: GoalDirective
    goal_has_live_target: bool
    self_state: SelfObs
    target: ActorObs | None
    nearby: tuple[ActorObs, ...]
    group: tuple[GroupMemberObs, ...]
    pending_invite: PendingInviteObs | None
    nav_hint: NavHintObs
    events: tuple[AgentEvent, ...] = ()
    action_outcomes: tuple[ActionOutcome, ...] = ()

    def to_wire(self) -> dict[str, Any]:
        return {
            "schema_version": int(self.schema_version),
            "tick_ms": int(self.tick_ms),
            "admission_id": int(self.admission_id),
            "zone": str(self.zone),
            "goal": self.goal.to_wire(),
            "goal_has_live_target": bool(self.goal_has_live_target),
            "self_state": self.self_state.to_wire(),
            "target": None if self.target is None else self.target.to_wire(),
            "nearby": [a.to_wire() for a in self.nearby],
            "group": [g.to_wire() for g in self.group],
            "pending_invite": None
            if self.pending_invite is None
            else self.pending_invite.to_wire(),
            "nav_hint": self.nav_hint.to_wire(),
            "events": [e.to_wire() for e in self.events],
            "action_outcomes": [o.to_wire() for o in self.action_outcomes],
        }

    @classmethod
    def from_wire(cls, raw: Any) -> AgentObservation:
        m = _require_map(raw, "AgentObservation")
        schema_version = int(_require_key(m, "schema_version", "AgentObservation"))
        if schema_version != OBS_SCHEMA_VERSION:
            raise SchemaVersionError(
                f"Unsupported AgentObservation schema_version={schema_version} "
                f"(expected {OBS_SCHEMA_VERSION})"
            )
        raw_target = _require_key(m, "target", "AgentObservation")
        raw_invite = _require_key(m, "pending_invite", "AgentObservation")
        return cls(
            schema_version=schema_version,
            tick_ms=int(_require_key(m, "tick_ms", "AgentObservation")),
            admission_id=int(_require_key(m, "admission_id", "AgentObservation")),
            zone=str(_require_key(m, "zone", "AgentObservation")),
            goal=GoalDirective.from_wire(_require_key(m, "goal", "AgentObservation")),
            goal_has_live_target=bool(_require_key(m, "goal_has_live_target", "AgentObservation")),
            self_state=SelfObs.from_wire(_require_key(m, "self_state", "AgentObservation")),
            target=None if raw_target is None else ActorObs.from_wire(raw_target),
            nearby=tuple(
                ActorObs.from_wire(a) for a in _require_key(m, "nearby", "AgentObservation")
            ),
            group=tuple(
                GroupMemberObs.from_wire(g) for g in _require_key(m, "group", "AgentObservation")
            ),
            pending_invite=None if raw_invite is None else PendingInviteObs.from_wire(raw_invite),
            nav_hint=NavHintObs.from_wire(_require_key(m, "nav_hint", "AgentObservation")),
            events=tuple(
                AgentEvent.from_wire(e) for e in _require_key(m, "events", "AgentObservation")
            ),
            action_outcomes=tuple(
                ActionOutcome.from_wire(o)
                for o in _require_key(m, "action_outcomes", "AgentObservation")
            ),
        )


# ---------------------------------------------------------------------------
# Structured concurrent actions
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class TargetAction:
    """Target head action inside `CombatIntent`."""

    kind: Literal["Select", "Clear", "Assist", "Consider"]
    spawn_id: int | None = None
    revision: int | None = None
    member_spawn_id: int | None = None
    member_revision: int | None = None

    def to_wire(self) -> str | dict[str, Any]:
        if self.kind == "Clear":
            return "Clear"
        if self.kind in ("Select", "Consider"):
            assert self.spawn_id is not None and self.revision is not None
            return {
                self.kind: {
                    "spawn_id": int(self.spawn_id),
                    "revision": int(self.revision),
                }
            }
        if self.kind == "Assist":
            assert self.member_spawn_id is not None and self.member_revision is not None
            return {
                "Assist": {
                    "member_spawn_id": int(self.member_spawn_id),
                    "member_revision": int(self.member_revision),
                }
            }
        raise ValueError(f"Unknown TargetAction kind: {self.kind!r}")

    @classmethod
    def from_wire(cls, raw: Any) -> TargetAction:
        tag, payload = _split_tagged_enum(raw, "TargetAction")
        if tag == "Clear" and payload is None:
            return cls(kind="Clear")
        m = _require_map(payload, f"TargetAction::{tag}")
        if tag in ("Select", "Consider"):
            return cls(
                kind=tag,  # type: ignore[arg-type]
                spawn_id=int(_require_key(m, "spawn_id", tag)),
                revision=int(_require_key(m, "revision", tag)),
            )
        if tag == "Assist":
            return cls(
                kind="Assist",
                member_spawn_id=int(_require_key(m, "member_spawn_id", tag)),
                member_revision=int(_require_key(m, "member_revision", tag)),
            )
        raise ValueError(f"Unknown TargetAction variant: {tag!r}")


@dataclass(frozen=True, slots=True)
class CombatIntent:
    """Structured single-choice-per-head combat actions for one tick."""

    target: TargetAction | None = None
    auto_attack: bool | None = None
    ability: str | None = None
    posture: PostureChoice | None = None

    def to_wire(self) -> dict[str, Any]:
        return {
            "target": None if self.target is None else self.target.to_wire(),
            "auto_attack": None if self.auto_attack is None else bool(self.auto_attack),
            "ability": None
            if self.ability is None
            else _require_enum_str(self.ability, ALL_ABILITIES, "Ability"),
            "posture": None
            if self.posture is None
            else _require_enum_str(self.posture, POSTURE_CHOICES, "PostureChoice"),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> CombatIntent:
        m = _require_map(raw, "CombatIntent")
        raw_target = _require_key(m, "target", "CombatIntent")
        raw_atk = _require_key(m, "auto_attack", "CombatIntent")
        raw_ab = _require_key(m, "ability", "CombatIntent")
        raw_pos = _require_key(m, "posture", "CombatIntent")
        return cls(
            target=None if raw_target is None else TargetAction.from_wire(raw_target),
            auto_attack=None if raw_atk is None else bool(raw_atk),
            ability=None if raw_ab is None else _require_enum_str(raw_ab, ALL_ABILITIES, "Ability"),
            posture=None
            if raw_pos is None
            else _require_enum_str(raw_pos, POSTURE_CHOICES, "PostureChoice"),  # type: ignore[arg-type]
        )


@dataclass(frozen=True, slots=True)
class CombatOverflowAction:
    """Extra human combat action pressed within the same 100 ms tick."""

    kind: Literal["Target", "AutoAttack", "Ability", "Posture"]
    target: TargetAction | None = None
    auto_attack: bool | None = None
    ability: str | None = None
    posture: PostureChoice | None = None

    def to_wire(self) -> dict[str, Any]:
        if self.kind == "Target":
            assert self.target is not None
            return {"Target": self.target.to_wire()}
        if self.kind == "AutoAttack":
            assert self.auto_attack is not None
            return {"AutoAttack": bool(self.auto_attack)}
        if self.kind == "Ability":
            return {"Ability": _require_enum_str(self.ability, ALL_ABILITIES, "Ability")}
        if self.kind == "Posture":
            return {"Posture": _require_enum_str(self.posture, POSTURE_CHOICES, "PostureChoice")}
        raise ValueError(f"Unknown CombatOverflowAction kind: {self.kind!r}")

    @classmethod
    def from_wire(cls, raw: Any) -> CombatOverflowAction:
        tag, payload = _split_tagged_enum(raw, "CombatOverflowAction")
        if tag == "Target":
            return cls(kind="Target", target=TargetAction.from_wire(payload))
        if tag == "AutoAttack":
            return cls(kind="AutoAttack", auto_attack=bool(payload))
        if tag == "Ability":
            return cls(kind="Ability", ability=_require_enum_str(payload, ALL_ABILITIES, "Ability"))
        if tag == "Posture":
            pos = _require_enum_str(payload, POSTURE_CHOICES, "PostureChoice")
            return cls(kind="Posture", posture=pos)  # type: ignore[arg-type]
        raise ValueError(f"Unknown CombatOverflowAction variant: {tag!r}")


@dataclass(frozen=True, slots=True)
class SocialAction:
    """Social/group action emitted alongside combat and locomotion."""

    kind: Literal["GroupInvite", "GroupAccept", "GroupDecline", "GroupDisband", "Chat"]
    spawn_id: int | None = None
    revision: int | None = None
    invitation_id: int | None = None
    channel: ChatChannel | None = None
    target: str | None = None
    text: str = ""

    def to_wire(self) -> str | dict[str, Any]:
        if self.kind == "GroupDisband":
            return "GroupDisband"
        if self.kind == "GroupInvite":
            assert self.spawn_id is not None and self.revision is not None
            return {
                "GroupInvite": {
                    "spawn_id": int(self.spawn_id),
                    "revision": int(self.revision),
                }
            }
        if self.kind in ("GroupAccept", "GroupDecline"):
            assert self.invitation_id is not None
            return {self.kind: {"invitation_id": int(self.invitation_id)}}
        if self.kind == "Chat":
            return {
                "Chat": {
                    "channel": _require_enum_str(self.channel, CHAT_CHANNELS, "ChatChannel"),
                    "target": None if self.target is None else str(self.target),
                    "text": str(self.text),
                }
            }
        raise ValueError(f"Unknown SocialAction kind: {self.kind!r}")

    @classmethod
    def from_wire(cls, raw: Any) -> SocialAction:
        tag, payload = _split_tagged_enum(raw, "SocialAction")
        if tag == "GroupDisband" and payload is None:
            return cls(kind="GroupDisband")
        m = _require_map(payload, f"SocialAction::{tag}")
        if tag == "GroupInvite":
            return cls(
                kind="GroupInvite",
                spawn_id=int(_require_key(m, "spawn_id", tag)),
                revision=int(_require_key(m, "revision", tag)),
            )
        if tag in ("GroupAccept", "GroupDecline"):
            return cls(
                kind=tag,  # type: ignore[arg-type]
                invitation_id=int(_require_key(m, "invitation_id", tag)),
            )
        if tag == "Chat":
            ch = _require_enum_str(_require_key(m, "channel", tag), CHAT_CHANNELS, "ChatChannel")
            raw_target = _require_key(m, "target", tag)
            return cls(
                kind="Chat",
                channel=ch,  # type: ignore[arg-type]
                target=None if raw_target is None else str(raw_target),
                text=str(_require_key(m, "text", tag)),
            )
        raise ValueError(f"Unknown SocialAction variant: {tag!r}")


@dataclass(frozen=True, slots=True)
class LocomotionIntent:
    """Tagged union for `LocomotionIntent` (4 model modes + runtime-only `FaceHeading`)."""

    kind: Literal["Idle", "Steer", "StickTarget", "NavigateTo", "FaceHeading"] = "Idle"
    forward: float = 0.0
    strafe: float = 0.0
    turn: float = 0.0
    spawn_id: int | None = None
    revision: int | None = None
    desired_range: float = 0.0
    behind: bool = False
    x: float = 0.0
    y: float = 0.0
    z: float = 0.0
    stop_radius: float = 0.0
    heading: float = 0.0

    def to_wire(self) -> str | dict[str, Any]:
        if self.kind == "Idle":
            return "Idle"
        if self.kind == "Steer":
            return {
                "Steer": {
                    "forward": float(self.forward),
                    "strafe": float(self.strafe),
                    "turn": float(self.turn),
                }
            }
        if self.kind == "StickTarget":
            assert self.spawn_id is not None and self.revision is not None
            return {
                "StickTarget": {
                    "spawn_id": int(self.spawn_id),
                    "revision": int(self.revision),
                    "desired_range": float(self.desired_range),
                    "behind": bool(self.behind),
                }
            }
        if self.kind == "NavigateTo":
            return {
                "NavigateTo": {
                    "x": float(self.x),
                    "y": float(self.y),
                    "z": float(self.z),
                    "stop_radius": float(self.stop_radius),
                }
            }
        if self.kind == "FaceHeading":
            return {"FaceHeading": float(self.heading)}
        raise ValueError(f"Unknown LocomotionIntent kind: {self.kind!r}")

    @classmethod
    def from_wire(cls, raw: Any) -> LocomotionIntent:
        tag, payload = _split_tagged_enum(raw, "LocomotionIntent")
        if tag == "Idle" and payload is None:
            return cls(kind="Idle")
        if tag == "FaceHeading":
            return cls(kind="FaceHeading", heading=float(payload))
        m = _require_map(payload, f"LocomotionIntent::{tag}")
        if tag == "Steer":
            return cls(
                kind="Steer",
                forward=float(_require_key(m, "forward", tag)),
                strafe=float(_require_key(m, "strafe", tag)),
                turn=float(_require_key(m, "turn", tag)),
            )
        if tag == "StickTarget":
            return cls(
                kind="StickTarget",
                spawn_id=int(_require_key(m, "spawn_id", tag)),
                revision=int(_require_key(m, "revision", tag)),
                desired_range=float(_require_key(m, "desired_range", tag)),
                behind=bool(_require_key(m, "behind", tag)),
            )
        if tag == "NavigateTo":
            return cls(
                kind="NavigateTo",
                x=float(_require_key(m, "x", tag)),
                y=float(_require_key(m, "y", tag)),
                z=float(_require_key(m, "z", tag)),
                stop_radius=float(_require_key(m, "stop_radius", tag)),
            )
        raise ValueError(f"Unknown LocomotionIntent variant: {tag!r}")


@dataclass(frozen=True, slots=True)
class AgentIntent:
    """Complete per-tick concurrent intent."""

    locomotion: LocomotionIntent = field(default_factory=LocomotionIntent)
    combat: CombatIntent = field(default_factory=CombatIntent)
    social: tuple[SocialAction, ...] = ()

    def to_wire(self) -> dict[str, Any]:
        return {
            "locomotion": self.locomotion.to_wire(),
            "combat": self.combat.to_wire(),
            "social": [s.to_wire() for s in self.social],
        }

    @classmethod
    def from_wire(cls, raw: Any) -> AgentIntent:
        m = _require_map(raw, "AgentIntent")
        return cls(
            locomotion=LocomotionIntent.from_wire(_require_key(m, "locomotion", "AgentIntent")),
            combat=CombatIntent.from_wire(_require_key(m, "combat", "AgentIntent")),
            social=tuple(
                SocialAction.from_wire(s) for s in _require_key(m, "social", "AgentIntent")
            ),
        )


# ---------------------------------------------------------------------------
# Batched IPC envelopes
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class AgentStepInput:
    """Single agent step inside a `TickBatch`."""

    agent_id: int
    session_id: int
    control_epoch: int
    episode_id: int
    tick_id: int
    episode_reset: bool
    recurrent_reset: bool
    prev_tick_fallback: bool
    obs: AgentObservation

    def to_wire(self) -> dict[str, Any]:
        return {
            "agent_id": int(self.agent_id),
            "session_id": int(self.session_id),
            "control_epoch": int(self.control_epoch),
            "episode_id": int(self.episode_id),
            "tick_id": int(self.tick_id),
            "episode_reset": bool(self.episode_reset),
            "recurrent_reset": bool(self.recurrent_reset),
            "prev_tick_fallback": bool(self.prev_tick_fallback),
            "obs": self.obs.to_wire(),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> AgentStepInput:
        m = _require_map(raw, "AgentStepInput")
        return cls(
            agent_id=int(_require_key(m, "agent_id", "AgentStepInput")),
            session_id=int(_require_key(m, "session_id", "AgentStepInput")),
            control_epoch=int(_require_key(m, "control_epoch", "AgentStepInput")),
            episode_id=int(_require_key(m, "episode_id", "AgentStepInput")),
            tick_id=int(_require_key(m, "tick_id", "AgentStepInput")),
            episode_reset=bool(_require_key(m, "episode_reset", "AgentStepInput")),
            recurrent_reset=bool(_require_key(m, "recurrent_reset", "AgentStepInput")),
            prev_tick_fallback=bool(_require_key(m, "prev_tick_fallback", "AgentStepInput")),
            obs=AgentObservation.from_wire(_require_key(m, "obs", "AgentStepInput")),
        )


@dataclass(frozen=True, slots=True)
class TickBatch:
    """Batched observations sent from Rust host to Python IPC server."""

    protocol_version: int
    schema_version: int
    batch_tick_id: int
    steps: tuple[AgentStepInput, ...]

    def to_wire(self) -> dict[str, Any]:
        return {
            "protocol_version": int(self.protocol_version),
            "schema_version": int(self.schema_version),
            "batch_tick_id": int(self.batch_tick_id),
            "steps": [s.to_wire() for s in self.steps],
        }

    @classmethod
    def from_wire(cls, raw: Any) -> TickBatch:
        m = _require_map(raw, "TickBatch")
        pv = int(_require_key(m, "protocol_version", "TickBatch"))
        sv = int(_require_key(m, "schema_version", "TickBatch"))
        if pv != PROTOCOL_VERSION:
            raise ProtocolVersionError(
                f"Unsupported TickBatch protocol_version={pv} (expected {PROTOCOL_VERSION})"
            )
        if sv != OBS_SCHEMA_VERSION:
            raise SchemaVersionError(
                f"Unsupported TickBatch schema_version={sv} (expected {OBS_SCHEMA_VERSION})"
            )
        return cls(
            protocol_version=pv,
            schema_version=sv,
            batch_tick_id=int(_require_key(m, "batch_tick_id", "TickBatch")),
            steps=tuple(
                AgentStepInput.from_wire(s)
                for s in _require_seq(_require_key(m, "steps", "TickBatch"), "TickBatch.steps")
            ),
        )


@dataclass(frozen=True, slots=True)
class AgentActionReply:
    """Single agent reply inside an `ActionBatch`."""

    agent_id: int
    session_id: int
    control_epoch: int
    tick_id: int
    policy_version: int
    intent: AgentIntent

    def to_wire(self) -> dict[str, Any]:
        return {
            "agent_id": int(self.agent_id),
            "session_id": int(self.session_id),
            "control_epoch": int(self.control_epoch),
            "tick_id": int(self.tick_id),
            "policy_version": int(self.policy_version),
            "intent": self.intent.to_wire(),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> AgentActionReply:
        m = _require_map(raw, "AgentActionReply")
        return cls(
            agent_id=int(_require_key(m, "agent_id", "AgentActionReply")),
            session_id=int(_require_key(m, "session_id", "AgentActionReply")),
            control_epoch=int(_require_key(m, "control_epoch", "AgentActionReply")),
            tick_id=int(_require_key(m, "tick_id", "AgentActionReply")),
            policy_version=int(_require_key(m, "policy_version", "AgentActionReply")),
            intent=AgentIntent.from_wire(_require_key(m, "intent", "AgentActionReply")),
        )


@dataclass(frozen=True, slots=True)
class ActionBatch:
    """Batched action replies sent from Python IPC server back to Rust host."""

    protocol_version: int
    schema_version: int
    batch_tick_id: int
    actions: tuple[AgentActionReply, ...]

    def to_wire(self) -> dict[str, Any]:
        return {
            "protocol_version": int(self.protocol_version),
            "schema_version": int(self.schema_version),
            "batch_tick_id": int(self.batch_tick_id),
            "actions": [a.to_wire() for a in self.actions],
        }

    @classmethod
    def from_wire(cls, raw: Any) -> ActionBatch:
        m = _require_map(raw, "ActionBatch")
        pv = int(_require_key(m, "protocol_version", "ActionBatch"))
        sv = int(_require_key(m, "schema_version", "ActionBatch"))
        if pv != PROTOCOL_VERSION:
            raise ProtocolVersionError(
                f"Unsupported ActionBatch protocol_version={pv} (expected {PROTOCOL_VERSION})"
            )
        if sv != OBS_SCHEMA_VERSION:
            raise SchemaVersionError(
                f"Unsupported ActionBatch schema_version={sv} (expected {OBS_SCHEMA_VERSION})"
            )
        return cls(
            protocol_version=pv,
            schema_version=sv,
            batch_tick_id=int(_require_key(m, "batch_tick_id", "ActionBatch")),
            actions=tuple(
                AgentActionReply.from_wire(a)
                for a in _require_seq(
                    _require_key(m, "actions", "ActionBatch"), "ActionBatch.actions"
                )
            ),
        )


# ---------------------------------------------------------------------------
# Trajectory file records (.eqtraj)
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class TrajectoryFileHeader:
    """Header written immediately after `EQTRJ001` magic bytes in `.eqtraj` files."""

    schema_version: int
    created_unix_ms: int
    zstd_compressed: bool
    debug_text_included: bool
    host_kind: HostKind

    def to_wire(self) -> dict[str, Any]:
        return {
            "schema_version": int(self.schema_version),
            "created_unix_ms": int(self.created_unix_ms),
            "zstd_compressed": bool(self.zstd_compressed),
            "debug_text_included": bool(self.debug_text_included),
            "host_kind": _require_enum_str(self.host_kind, HOST_KINDS, "HostKind"),
        }

    @classmethod
    def from_wire(cls, raw: Any) -> TrajectoryFileHeader:
        m = _require_map(raw, "TrajectoryFileHeader")
        sv = int(_require_key(m, "schema_version", "TrajectoryFileHeader"))
        if sv != OBS_SCHEMA_VERSION:
            raise SchemaVersionError(
                f"Unsupported TrajectoryFileHeader schema_version={sv} "
                f"(expected {OBS_SCHEMA_VERSION})"
            )
        host_kind = _require_enum_str(
            _require_key(m, "host_kind", "TrajectoryFileHeader"), HOST_KINDS, "HostKind"
        )
        return cls(
            schema_version=sv,
            created_unix_ms=int(_require_key(m, "created_unix_ms", "TrajectoryFileHeader")),
            zstd_compressed=bool(_require_key(m, "zstd_compressed", "TrajectoryFileHeader")),
            debug_text_included=bool(
                _require_key(m, "debug_text_included", "TrajectoryFileHeader")
            ),
            host_kind=host_kind,  # type: ignore[arg-type]
        )


@dataclass(frozen=True, slots=True)
class TrajectoryFrame:
    """Single causal `(obs_t -> intent & applied_steer in [t, t+1))` frame."""

    schema_version: int
    agent_id: int
    session_id: int
    control_epoch: int
    episode_id: int
    tick_id: int
    episode_reset: bool
    recurrent_reset: bool
    fallback_tick: bool
    source: TrajectorySource
    obs: AgentObservation
    intent: AgentIntent
    extra_human_actions: tuple[CombatOverflowAction, ...] = ()
    applied_steer: tuple[float, float, float] = (0.0, 0.0, 0.0)
    action_outcomes: tuple[ActionOutcome, ...] = ()

    def to_wire(self) -> dict[str, Any]:
        return {
            "schema_version": int(self.schema_version),
            "agent_id": int(self.agent_id),
            "session_id": int(self.session_id),
            "control_epoch": int(self.control_epoch),
            "episode_id": int(self.episode_id),
            "tick_id": int(self.tick_id),
            "episode_reset": bool(self.episode_reset),
            "recurrent_reset": bool(self.recurrent_reset),
            "fallback_tick": bool(self.fallback_tick),
            "source": self.source.to_wire(),
            "obs": self.obs.to_wire(),
            "intent": self.intent.to_wire(),
            "extra_human_actions": [a.to_wire() for a in self.extra_human_actions],
            "applied_steer": [
                float(self.applied_steer[0]),
                float(self.applied_steer[1]),
                float(self.applied_steer[2]),
            ],
            "action_outcomes": [o.to_wire() for o in self.action_outcomes],
        }

    @classmethod
    def from_wire(cls, raw: Any) -> TrajectoryFrame:
        m = _require_map(raw, "TrajectoryFrame")
        sv = int(_require_key(m, "schema_version", "TrajectoryFrame"))
        if sv != OBS_SCHEMA_VERSION:
            raise SchemaVersionError(
                f"Unsupported TrajectoryFrame schema_version={sv} (expected {OBS_SCHEMA_VERSION})"
            )
        return cls(
            schema_version=sv,
            agent_id=int(_require_key(m, "agent_id", "TrajectoryFrame")),
            session_id=int(_require_key(m, "session_id", "TrajectoryFrame")),
            control_epoch=int(_require_key(m, "control_epoch", "TrajectoryFrame")),
            episode_id=int(_require_key(m, "episode_id", "TrajectoryFrame")),
            tick_id=int(_require_key(m, "tick_id", "TrajectoryFrame")),
            episode_reset=bool(_require_key(m, "episode_reset", "TrajectoryFrame")),
            recurrent_reset=bool(_require_key(m, "recurrent_reset", "TrajectoryFrame")),
            fallback_tick=bool(_require_key(m, "fallback_tick", "TrajectoryFrame")),
            source=TrajectorySource.from_wire(_require_key(m, "source", "TrajectoryFrame")),
            obs=AgentObservation.from_wire(_require_key(m, "obs", "TrajectoryFrame")),
            intent=AgentIntent.from_wire(_require_key(m, "intent", "TrajectoryFrame")),
            extra_human_actions=tuple(
                CombatOverflowAction.from_wire(a)
                for a in _require_key(m, "extra_human_actions", "TrajectoryFrame")
            ),
            applied_steer=_require_vec3(
                _require_key(m, "applied_steer", "TrajectoryFrame"),
                "TrajectoryFrame.applied_steer",
            ),
            action_outcomes=tuple(
                ActionOutcome.from_wire(o)
                for o in _require_key(m, "action_outcomes", "TrajectoryFrame")
            ),
        )


# ---------------------------------------------------------------------------
# MessagePack serialization & length-prefixed framing
# ---------------------------------------------------------------------------


def encode_msgpack(obj: Any, *, single_float: bool = False) -> bytes:
    """Serialize a wire dict or dataclass (via `.to_wire()`) to MessagePack bytes."""
    wire = obj.to_wire() if hasattr(obj, "to_wire") else obj
    return msgpack.packb(wire, use_bin_type=True, use_single_float=single_float)


def decode_msgpack(data: bytes) -> Any:
    """Deserialize MessagePack bytes into raw Python maps/lists/primitives."""
    return msgpack.unpackb(data, raw=False, strict_map_key=False)


def pack_length_prefixed(payload: bytes) -> bytes:
    """Prefix a MessagePack payload with a big-endian u32 length, enforcing the 4 MiB cap."""
    n = len(payload)
    if n > MAX_IPC_FRAME_BYTES:
        raise ValueError(
            f"Frame payload length {n} exceeds MAX_IPC_FRAME_BYTES ({MAX_IPC_FRAME_BYTES})"
        )
    return _FRAME_HEADER.pack(n) + payload


def read_exact(stream: BinaryIO, n: int) -> bytes:
    """Read exactly `n` bytes from `stream`, raising `EOFError` on premature EOF."""
    chunks: list[bytes] = []
    remaining = n
    while remaining > 0:
        chunk = stream.read(remaining)
        if not chunk:
            if not chunks:
                raise EOFError("Unexpected EOF")
            raise EOFError(f"Truncated stream: expected {n} bytes, got {n - remaining}")
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks) if len(chunks) > 1 else chunks[0]


def read_length_prefixed(stream: BinaryIO) -> bytes | None:
    """Read one `[u32 BE len][payload]` frame; returns `None` on clean EOF before the header."""
    chunks: list[bytes] = []
    remaining = _FRAME_HEADER.size
    while remaining > 0:
        chunk = stream.read(remaining)
        if not chunk:
            if not chunks:
                return None
            got = _FRAME_HEADER.size - remaining
            raise EOFError(f"Truncated frame length header: got {got} bytes")
        chunks.append(chunk)
        remaining -= len(chunk)
    header = b"".join(chunks) if len(chunks) > 1 else chunks[0]
    (length,) = _FRAME_HEADER.unpack(header)
    if length > MAX_IPC_FRAME_BYTES:
        raise ValueError(
            f"Frame length {length} exceeds MAX_IPC_FRAME_BYTES ({MAX_IPC_FRAME_BYTES})"
        )
    if length == 0:
        return b""
    return read_exact(stream, length)
