"""Egocentric observation featurizer, rolling EventRing aggregator, and hard action masks.

Strict invariance guarantee (docs/agent-training-spec.md Section 2):
- Zero raw strings (zone names, actor names, chat).
- Zero raw world `(x, y)` coordinates.
- Zero absolute compass heading (`sin(heading)` / `cos(heading)`).
- Every spatial feature is strictly egocentric (player-relative) in EQ world axes
  (X = west, Y = north, Z = up; heading h in [0, 512) with forward = (sin θ, cos θ),
  right = (-cos θ, sin θ) from `crates/eq-client-axes/src/lib.rs`).
"""

from __future__ import annotations

import json
import math
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

import numpy as np

from eq_agent_trainer.constants import (
    ABILITY_SLOTS,
    ACTOR_KINDS,
    COMBAT_ROLES,
    CON_COLOR_SLOTS,
    GOAL_DIRECTIVE_KINDS,
    HOSTILITY_KINDS,
    LOCOMOTION_MODES,
    MAX_GROUP_MEMBERS,
    MAX_NEARBY_ACTORS,
    OBS_SCHEMA_VERSION,
    POSTURE_KINDS,
)
from eq_agent_trainer.contract import (
    ActorObs,
    AgentIntent,
    AgentObservation,
    CombatIntent,
    GroupMemberObs,
    LocomotionIntent,
    TargetAction,
    TrajectoryFrame,
)

# EQ heading full turn = 512.0 units (crates/eq-client-axes/src/lib.rs).
EQ_FULL_TURN: float = 512.0
FEATURIZER_VERSION: int = 3
NUM_CLASSES: int = 16
NUM_EVENT_SIGNALS: int = 8
EVENT_TAUS_SEC: tuple[float, float] = (1.0, 5.0)
RECENCY_CAP_SEC: float = 10.0
RECENCY_CAP_MS: int = 10_000
HELPER_SWING_WINDOW_MS: int = 5_000
NPC_HIT_GROUP_WINDOW_MS: int = 2_000
# Reset causal combat recency memory on large stream time jumps when no explicit gap flag exists.
MEMORY_TIME_GAP_MS: int = 2_000

SELF_DIM: int = (
    7  # vitals & status
    + 3  # egocentric self velocity (fwd, right, z)
    + len(POSTURE_KINDS)  # 5
    + NUM_CLASSES  # 16
    + len(GOAL_DIRECTIVE_KINDS)  # 7
    + len(COMBAT_ROLES)  # 3
    + 8  # goal_has_live_target, dist, sin, cos, dz, radius, rest_hp, camp_allow_neutral
    + len(ABILITY_SLOTS) * 3  # 36
    + 5  # navmesh_ready, reachable (+known), los (+known)
    + 8  # clearance_rays[8]
    + NUM_EVENT_SIGNALS * len(EVENT_TAUS_SEC)  # 16
    + 1  # self_level / 60
    + 3  # npc_hit_group: seen, age/10s, within_2s
    + 2  # target_held: seen, age/10s
    + 1  # target_pending
    + 2  # target_confirmed: seen, age/10s
    + 2  # goal_changed: seen, age/10s
)  # 125

ENTITY_DIM: int = (
    len(ACTOR_KINDS)  # 4
    + len(HOSTILITY_KINDS)  # 4
    + 5  # attackable, goal_authorized, is_current_target, is_group_member, is_goal_subject
    + 7  # dist/100, log1p(dist)/5, dz/20, sin/cos rel_bearing, sin/cos target_facing_rel
    + 5  # body_radius/20, in_melee_range, melee_reach/30, rel_approach, rel_lateral
    + 2  # hp_pct/100, hp_known
    + 2  # (level - self_level)/10, level_known
    + 1  # con_known
    + len(CON_COLOR_SLOTS)  # 8
    + len(POSTURE_KINDS)  # 5
    + 3  # is_hitting_me, hitting_group_member_flag, victim_group_member_hp_pct/100
    + 1  # actor_outward_vel (actor.vel_xy · u / vel_scale)
    + 3  # helper_swung: seen, age/10s, within_5s
    + 2  # assist_member_swung: seen, age/10s
    + 2  # hit_me_recency: seen, age/10s
)  # 54

GROUP_DIM: int = 9  # in_zone, is_leader, hp, hp_known, dist, sin, cos, being_hit, is_goal_assist

# Action space dimensions (Section 3 of docs/agent-training-spec.md)
LOCOMOTION_MODE_DIM: int = len(LOCOMOTION_MODES)  # 4
STEER_DIM: int = 3
TARGET_PTR_NO_CHANGE: int = 0
TARGET_PTR_CLEAR: int = 1
TARGET_PTR_ASSIST_OFFSET: int = 2
TARGET_PTR_ENTITY_OFFSET: int = TARGET_PTR_ASSIST_OFFSET + MAX_GROUP_MEMBERS  # 8
TARGET_PTR_DIM: int = TARGET_PTR_ENTITY_OFFSET + MAX_NEARBY_ACTORS  # 32
AUTO_ATTACK_DIM: int = 3  # 0=NoOp, 1=AttackOn, 2=AttackOff
ABILITY_DIM: int = 1 + len(ABILITY_SLOTS)  # 13 (0=NoOp, 1..12=ABILITY_SLOTS)
POSTURE_DIM: int = 3  # 0=NoOp, 1=Stand, 2=Sit

COMBAT_GOAL_KINDS: frozenset[str] = frozenset({"HoldCamp", "EngageTarget", "AssistMember"})
SELF_UTILITY_ABILITIES: frozenset[str] = frozenset({"Mend", "BindWound"})
# Strikes (Recovery::Strike) and Taunt (OP_Taunt / EQEmu CombatRange) both require a living
# attackable target in melee range; Mend and BindWound do not.
MELEE_STRIKE_ABILITIES: frozenset[str] = frozenset(
    {
        "Kick",
        "Bash",
        "Backstab",
        "Frenzy",
        "FlyingKick",
        "RoundKick",
        "TigerClaw",
        "EagleStrike",
        "DragonPunch",
    }
)
TAUNT_ABILITIES: frozenset[str] = frozenset({"Taunt"})
MELEE_RANGE_REQUIRED_ABILITIES: frozenset[str] = MELEE_STRIKE_ABILITIES | TAUNT_ABILITIES

_POSTURE_INDEX: dict[str, int] = {k: i for i, k in enumerate(POSTURE_KINDS)}
_ACTOR_KIND_INDEX: dict[str, int] = {k: i for i, k in enumerate(ACTOR_KINDS)}
_HOSTILITY_INDEX: dict[str, int] = {k: i for i, k in enumerate(HOSTILITY_KINDS)}
_ROLE_INDEX: dict[str, int] = {k: i for i, k in enumerate(COMBAT_ROLES)}
_GOAL_INDEX: dict[str, int] = {k: i for i, k in enumerate(GOAL_DIRECTIVE_KINDS)}
_ABILITY_INDEX: dict[str, int] = {k: i for i, k in enumerate(ABILITY_SLOTS)}
_CON_COLOR_INDEX: dict[str, int] = {k: i for i, k in enumerate(CON_COLOR_SLOTS)}


@dataclass(frozen=True, slots=True)
class FeaturizerConfig:
    """Serializable metadata written to `featurizer_config.json` and checkpoints."""

    featurizer_version: int = FEATURIZER_VERSION
    obs_schema_version: int = OBS_SCHEMA_VERSION
    self_dim: int = SELF_DIM
    entity_dim: int = ENTITY_DIM
    group_dim: int = GROUP_DIM
    max_nearby_actors: int = MAX_NEARBY_ACTORS
    max_group_members: int = MAX_GROUP_MEMBERS
    target_ptr_dim: int = TARGET_PTR_DIM
    ability_slots: tuple[str, ...] = ABILITY_SLOTS
    con_color_slots: tuple[str, ...] = CON_COLOR_SLOTS
    clip_min: float = -5.0
    clip_max: float = 5.0
    vel_scale: float = 50.0
    dist_scale: float = 100.0
    dz_scale: float = 20.0
    radius_scale: float = 50.0
    body_radius_scale: float = 20.0
    melee_reach_scale: float = 30.0
    ray_scale: float = 50.0
    cooldown_scale_ms: float = 10000.0
    recency_cap_sec: float = RECENCY_CAP_SEC
    dmg_log_scale: float = 2.0
    allow_steer: bool = True
    # Blank `self_state.stuck` in `self_vec[6]` for both rev-3 solo and rev-4 recordings so
    # training and live serving never drift on `stuck` semantics.
    mask_stuck: bool = True

    def to_dict(self) -> dict[str, Any]:
        d = asdict(self)
        d["ability_slots"] = list(self.ability_slots)
        d["con_color_slots"] = list(self.con_color_slots)
        return d

    def save_json(self, path: Path | str) -> None:
        Path(path).write_text(json.dumps(self.to_dict(), indent=2) + "\n", encoding="utf-8")

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> FeaturizerConfig:
        if not isinstance(data, dict):
            raise ValueError(f"Expected dict for FeaturizerConfig, got {type(data).__name__}")
        ver = data.get("featurizer_version")
        if ver != FEATURIZER_VERSION:
            raise ValueError(
                f"Unsupported featurizer_version={ver!r}; expected {FEATURIZER_VERSION} "
                f"(self_dim={SELF_DIM}, entity_dim={ENTITY_DIM}, group_dim={GROUP_DIM}). "
                "Old checkpoints must be retrained with the current input format."
            )
        kwargs = dict(data)
        if "ability_slots" in kwargs:
            kwargs["ability_slots"] = tuple(kwargs["ability_slots"])
        if "con_color_slots" in kwargs:
            kwargs["con_color_slots"] = tuple(kwargs["con_color_slots"])
        cfg = cls(**kwargs)
        if cfg.self_dim != SELF_DIM or cfg.entity_dim != ENTITY_DIM or cfg.group_dim != GROUP_DIM:
            raise ValueError(
                f"Incompatible featurizer dimensions (self={cfg.self_dim}, "
                f"entity={cfg.entity_dim}, group={cfg.group_dim}); "
                f"expected ({SELF_DIM}, {ENTITY_DIM}, {GROUP_DIM})."
            )
        return cfg

    @classmethod
    def load_json(cls, path: Path | str) -> FeaturizerConfig:
        return cls.from_dict(json.loads(Path(path).read_text(encoding="utf-8")))


DEFAULT_FEATURIZER_CONFIG = FeaturizerConfig()


def _clip_finite(value: float, lo: float = -5.0, hi: float = 5.0) -> float:
    if math.isnan(value):
        return 0.0
    if value < lo:
        return lo
    if value > hi:
        return hi
    return float(value)


def heading_basis_xy(heading: float) -> tuple[tuple[float, float], tuple[float, float]]:
    """Return `(forward_xy, right_xy)` unit vectors in EQ world XY for `heading` in `[0, 512)`.

    Matches `crates/eq-client-axes/src/lib.rs`:
    `X` is west, `Y` is north, `forward = (sin θ, cos θ)`, `right = (-cos θ, sin θ)`.
    """
    theta = (float(heading) / EQ_FULL_TURN) * math.tau
    s = math.sin(theta)
    c = math.cos(theta)
    return ((s, c), (-c, s))


def world_xy_to_egocentric(
    dx: float, dy: float, self_heading: float
) -> tuple[float, float, float, float]:
    """Project world displacement `(dx, dy)` into `(local_fwd, local_right, sin_b, cos_b)`."""
    (fx, fy), (rx, ry) = heading_basis_xy(self_heading)
    local_fwd = dx * fx + dy * fy
    local_right = dx * rx + dy * ry
    dist_xy = math.hypot(local_fwd, local_right)
    if dist_xy > 1e-6:
        sin_b = local_right / dist_xy
        cos_b = local_fwd / dist_xy
    else:
        sin_b = 0.0
        cos_b = 1.0
    return (local_fwd, local_right, sin_b, cos_b)


def _iter_actors(obs: AgentObservation) -> list[ActorObs]:
    """Return `obs.target` followed by `obs.nearby` deduplicated by `spawn_id`.

    Matches `crates/eq-client-agent/src/heuristic.rs::actors`.
    """
    out: list[ActorObs] = []
    target_id = None if obs.target is None else obs.target.spawn_id
    if obs.target is not None:
        out.append(obs.target)
    for actor in obs.nearby:
        if target_id is None or actor.spawn_id != target_id:
            out.append(actor)
    return out


def _is_living(actor: ActorObs) -> bool:
    """Return True when `actor` is not dead, matching `arbitrate.rs::living`."""
    return actor.posture != "Dead"


def _actor_in(obs: AgentObservation, key: tuple[int, int]) -> ActorObs | None:
    """Resolve `key = (spawn_id, revision)` unambiguously, matching `arbitrate.rs::actor_in`."""
    if key[0] == 0 or key[1] == 0:
        return None
    selected = obs.target if (obs.target is not None and obs.target.spawn_id == key[0]) else None
    nearby_matches = [a for a in obs.nearby if a.spawn_id == key[0]]
    first = nearby_matches[0] if nearby_matches else None
    actor = selected if selected is not None else first
    if actor is None or (actor.spawn_id, actor.revision) != key or len(nearby_matches) > 1:
        return None
    if first is not None and ((first.spawn_id, first.revision) != key or first.kind != actor.kind):
        return None
    return actor


def _is_valid_group_member(obs: AgentObservation, key: tuple[int, int]) -> bool:
    """Return True if `key` uniquely identifies a living group member (`arbitrate.rs::member`)."""
    matching = [m for m in obs.group if m.spawn_id == key[0]]
    if len(matching) != 1:
        return False
    entry = matching[0]
    if key[0] == 0 or key[1] == 0 or key[0] == obs.self_state.spawn_id:
        return False
    if entry.revision != key[1]:
        return False
    if sum(1 for m in obs.group if m.roster_index == entry.roster_index) != 1:
        return False
    present_by_spawn = (obs.target is not None and obs.target.spawn_id == key[0]) or any(
        a.spawn_id == key[0] for a in obs.nearby
    )
    if not present_by_spawn:
        return True
    actor = _actor_in(obs, key)
    return actor is not None and actor.kind == "Player" and _is_living(actor)


def should_reset_combat_memory(
    prev_obs: AgentObservation | None,
    cur_obs: AgentObservation,
    *,
    same_session: bool = True,
    episode_reset: bool = False,
    recurrent_reset: bool = False,
    follows_gap: bool = False,
) -> bool:
    """Return True iff causal combat recency memory must reset to `"never"`.

    A character keeps remembering who hit whom across a goal change (`episode_reset`) or
    an exclusion cut piece. Memory resets ONLY on:
    - start of stream or session change (`prev_obs is None` or `not same_session`),
    - a recording/stream gap (`follows_gap`, `recurrent_reset and not episode_reset`,
      non-monotonic `tick_ms`, or a jump exceeding `MEMORY_TIME_GAP_MS`),
    - zoning (`admission_id` or `zone` changed, or `ZoneChanged` event),
    - character death (`Dead` posture or `SelfDied`/`SelfRespawned` event).
    """
    if prev_obs is None or not same_session or follows_gap:
        return True
    if recurrent_reset and not episode_reset:
        return True
    if cur_obs.tick_ms < prev_obs.tick_ms:
        return True
    if (cur_obs.tick_ms - prev_obs.tick_ms) > MEMORY_TIME_GAP_MS:
        return True
    if cur_obs.admission_id != prev_obs.admission_id or cur_obs.zone != prev_obs.zone:
        return True
    if prev_obs.self_state.posture == "Dead" or cur_obs.self_state.posture == "Dead":
        return True
    if any(ev.kind in ("ZoneChanged", "SelfDied", "SelfRespawned") for ev in cur_obs.events):
        return True
    return any(ev.kind in ("ZoneChanged", "SelfDied", "SelfRespawned") for ev in prev_obs.events)


def _cap_age_ratio(now_ms: int, at_ms: int, cap_sec: float) -> float:
    dt_s = max(0.0, (now_ms - at_ms) / 1000.0)
    if cap_sec <= 0.0:
        return 0.0
    return min(dt_s, cap_sec) / cap_sec


class EventRingAccumulator:
    """Causal per-agent rolling EventRing counters and combat recency memory.

    Tracks strictly client-observable facts from `obs`, `obs.events`, and `obs.action_outcomes`:
    - 1.0 s / 5.0 s decaying event & outcome counters (16 floats).
    - Latest melee swing by each living group member onto a living NPC (`focus.rs` `swings` and
      `heuristic.rs` `member_opponent`), capped at `RECENCY_CAP_SEC` (10 s) with `"never"`
      encoded distinctly as `(seen=0.0, age=0.0)`.
    - Latest non-damage-shield `damage > 0` hit by a living NPC onto a living group member
      (`focus.rs` `attacks`).
    - Latest `is_hitting_me` sighting per living actor (`steering.rs` `RearGuard`).
    - Own target-hold duration, generic `Target` outcome pending/confirmation recency, and
      seconds since `obs.goal` last changed.
    """

    __slots__ = (
        "_assist_member_swung_ms",
        "_config",
        "_counts",
        "_current_target_key",
        "_current_target_since_ms",
        "_goal_changed_ms",
        "_helper_swings",
        "_hit_me_last_ms",
        "_last_admission_id",
        "_last_goal",
        "_last_obs_dead",
        "_last_target_confirmed_ms",
        "_last_tick_ms",
        "_last_zone",
        "_npc_group_attacks",
        "_target_pending_ticks",
    )

    def __init__(self, config: FeaturizerConfig = DEFAULT_FEATURIZER_CONFIG) -> None:
        self._config = config
        self._counts = np.zeros((len(EVENT_TAUS_SEC), NUM_EVENT_SIGNALS), dtype=np.float64)
        self._last_tick_ms: int | None = None
        self._last_admission_id: int | None = None
        self._last_zone: str | None = None
        self._last_obs_dead: bool = False
        self._last_goal: Any = None
        self._goal_changed_ms: int | None = None
        # helper_key -> (npc_key, tick_ms), matching focus.rs::TankFocus::swings
        self._helper_swings: dict[tuple[int, int], tuple[tuple[int, int], int]] = {}
        # npc_key -> tick_ms of latest non-DS damage>0 hit on a living group member
        self._npc_group_attacks: dict[tuple[int, int], int] = {}
        # actor_key -> tick_ms when actor.is_hitting_me was last true
        self._hit_me_last_ms: dict[tuple[int, int], int] = {}
        self._current_target_key: tuple[int, int] | None = None
        self._current_target_since_ms: int | None = None
        self._target_pending_ticks: set[int] = set()
        self._last_target_confirmed_ms: int | None = None
        self._assist_member_swung_ms: dict[tuple[int, int], int] = {}

    def reset(self) -> None:
        """Reset all decaying counters and combat recency memory to `"never"`."""
        self._counts.fill(0.0)
        self._last_tick_ms = None
        self._last_admission_id = None
        self._last_zone = None
        self._last_obs_dead = False
        self._last_goal = None
        self._goal_changed_ms = None
        self._helper_swings.clear()
        self._npc_group_attacks.clear()
        self._hit_me_last_ms.clear()
        self._current_target_key = None
        self._current_target_since_ms = None
        self._target_pending_ticks.clear()
        self._last_target_confirmed_ms = None
        self._assist_member_swung_ms.clear()

    def update(self, obs: AgentObservation, *, reset: bool = False) -> np.ndarray:
        """Advance decay and causal combat memory to `obs.tick_ms`, returning `float32[16]`."""
        self_dead = obs.self_state.posture == "Dead" or any(
            ev.kind in ("SelfDied", "SelfRespawned") for ev in obs.events
        )
        zone_reset = (
            (self._last_admission_id is not None and obs.admission_id != self._last_admission_id)
            or (self._last_zone is not None and obs.zone != self._last_zone)
            or any(ev.kind == "ZoneChanged" for ev in obs.events)
        )
        time_reset = (
            self._last_tick_ms is None
            or obs.tick_ms < self._last_tick_ms
            or (obs.tick_ms - self._last_tick_ms) > MEMORY_TIME_GAP_MS
        )
        if reset or time_reset or zone_reset or self._last_obs_dead or self_dead:
            self.reset()
        else:
            assert self._last_tick_ms is not None
            dt_s = max(0.0, (obs.tick_ms - self._last_tick_ms) / 1000.0)
            if dt_s > 0.0:
                for i, tau in enumerate(EVENT_TAUS_SEC):
                    self._counts[i] *= math.exp(-dt_s / tau)

        now = int(obs.tick_ms)
        self._last_tick_ms = now
        self._last_admission_id = int(obs.admission_id)
        self._last_zone = str(obs.zone)
        self._last_obs_dead = self_dead

        # Track seconds since goal changed (starts as "never" after reset/start/gap/zone/death).
        if self._last_goal is None:
            self._last_goal = obs.goal
        elif obs.goal != self._last_goal:
            self._last_goal = obs.goal
            self._goal_changed_ms = now

        # Build living actor & living group member maps from this observation (matching focus.rs).
        living_actors_by_key: dict[tuple[int, int], ActorObs] = {}
        living_npcs_by_id: dict[int, tuple[int, int]] = {}
        for a in _iter_actors(obs):
            if _is_living(a):
                akey = (int(a.spawn_id), int(a.revision))
                living_actors_by_key[akey] = a
                if a.kind == "Npc":
                    living_npcs_by_id[int(a.spawn_id)] = akey

        living_helpers_by_id: dict[int, tuple[int, int]] = {}
        for m in obs.group:
            if m.spawn_id is None or m.revision is None:
                continue
            mkey = (int(m.spawn_id), int(m.revision))
            if _is_valid_group_member(obs, mkey):
                living_helpers_by_id[int(m.spawn_id)] = mkey

        # Prune departed, dead, or revision-changed actors from recency maps (matching focus.rs).
        self._helper_swings = {
            hkey: (nkey, at)
            for hkey, (nkey, at) in self._helper_swings.items()
            if living_helpers_by_id.get(hkey[0]) == hkey and living_npcs_by_id.get(nkey[0]) == nkey
        }
        self._npc_group_attacks = {
            nkey: at
            for nkey, at in self._npc_group_attacks.items()
            if living_npcs_by_id.get(nkey[0]) == nkey
        }
        self._hit_me_last_ms = {
            akey: at for akey, at in self._hit_me_last_ms.items() if akey in living_actors_by_key
        }
        for akey, a in living_actors_by_key.items():
            if a.is_hitting_me:
                self._hit_me_last_ms[akey] = now

        # Target-hold memory
        if obs.target is None or obs.target.posture == "Dead":
            self._current_target_key = None
            self._current_target_since_ms = None
        else:
            tkey = (int(obs.target.spawn_id), int(obs.target.revision))
            if self._current_target_key != tkey:
                self._current_target_key = tkey
                self._current_target_since_ms = now

        self_id = obs.self_state.spawn_id
        inc = np.zeros(NUM_EVENT_SIGNALS, dtype=np.float64)

        for ev in obs.events:
            if ev.kind == "CombatHit":
                if ev.damage > 0:
                    if ev.attacker_id == self_id:
                        inc[0] += float(ev.damage)
                    if ev.defender_id == self_id:
                        inc[1] += float(ev.damage)
                # Causal TankFocus / helper-swing tracking (focus.rs:45-70)
                if ev.is_melee and ev.attacker_id is not None:
                    hkey = living_helpers_by_id.get(int(ev.attacker_id))
                    if hkey is not None:
                        nkey = (
                            living_npcs_by_id.get(int(ev.defender_id))
                            if ev.defender_id is not None
                            else None
                        )
                        if nkey is not None:
                            self._helper_swings[hkey] = (nkey, now)
                        else:
                            self._helper_swings.pop(hkey, None)
                if (
                    ev.damage > 0
                    and not ev.is_damage_shield
                    and ev.attacker_id is not None
                    and ev.defender_id is not None
                    and int(ev.defender_id) in living_helpers_by_id
                ):
                    nkey = living_npcs_by_id.get(int(ev.attacker_id))
                    if nkey is not None:
                        self._npc_group_attacks[nkey] = now
            elif ev.kind == "ActionFeedback":
                if ev.feedback == "TooFarAway":
                    inc[2] += 1.0
                elif ev.feedback == "CannotSeeTarget":
                    inc[3] += 1.0
                elif ev.feedback == "NotStanding":
                    inc[4] += 1.0
                elif ev.feedback == "AbilityNotReady":
                    inc[5] += 1.0
            elif ev.kind == "ActorDied" and ev.was_target:
                inc[7] += 1.0

        # Count local Rust rejections separately and update generic Target outcome recency.
        for outcome in obs.action_outcomes:
            if outcome.head == "Target":
                if outcome.stage.kind == "Sent":
                    self._target_pending_ticks.add(int(outcome.origin_tick_id))
                else:
                    # Any answer ends the wait, also `Considered` for a consider request.
                    self._target_pending_ticks.discard(int(outcome.origin_tick_id))
                    if outcome.stage.confirmation == "TargetChanged":
                        self._last_target_confirmed_ms = now
            if outcome.stage.kind == "Rejected":
                reason = outcome.stage.reason
                if reason == "OutOfMeleeRange":
                    inc[2] += 1.0
                elif reason == "NotStanding":
                    inc[4] += 1.0
                elif reason == "AbilityNotReady":
                    inc[5] += 1.0
                elif reason == "TargetPendingConfirmation":
                    inc[6] += 1.0

        # Recompute assist-member swing cache for the current AssistMember directive (if any).
        self._assist_member_swung_ms.clear()
        if (
            obs.goal.kind == "AssistMember"
            and obs.goal.member_spawn_id is not None
            and obs.goal.member_revision is not None
        ):
            akey = (int(obs.goal.member_spawn_id), int(obs.goal.member_revision))
            entry = self._helper_swings.get(akey)
            if entry is not None:
                self._assist_member_swung_ms[entry[0]] = entry[1]

        self._counts += inc[None, :]
        logged = np.log1p(np.maximum(self._counts, 0.0))
        # Scale dmg_dealt (0) and dmg_taken (1) by 1 / dmg_log_scale so totals above 147 don't clip.
        logged[:, 0:2] /= self._config.dmg_log_scale
        encoded = logged.reshape(-1)
        return np.clip(encoded, self._config.clip_min, self._config.clip_max).astype(np.float32)

    def self_recency_features(self, now_ms: int) -> tuple[float, ...]:
        """Return 10 causal self recency scalars (all times capped at `recency_cap_sec`)."""
        cap = float(self._config.recency_cap_sec)
        if self._npc_group_attacks:
            latest_at = max(self._npc_group_attacks.values())
            dt_ms = max(0, now_ms - latest_at)
            npc_hit_seen = 1.0
            npc_hit_age = _cap_age_ratio(now_ms, latest_at, cap)
            npc_hit_2s = 1.0 if dt_ms < NPC_HIT_GROUP_WINDOW_MS else 0.0
        else:
            npc_hit_seen = 0.0
            npc_hit_age = 0.0
            npc_hit_2s = 0.0

        if self._current_target_key is not None and self._current_target_since_ms is not None:
            tgt_seen = 1.0
            tgt_age = _cap_age_ratio(now_ms, self._current_target_since_ms, cap)
        else:
            tgt_seen = 0.0
            tgt_age = 0.0

        tgt_pending = 1.0 if self._target_pending_ticks else 0.0

        if self._last_target_confirmed_ms is not None:
            conf_seen = 1.0
            conf_age = _cap_age_ratio(now_ms, self._last_target_confirmed_ms, cap)
        else:
            conf_seen = 0.0
            conf_age = 0.0

        if self._goal_changed_ms is not None:
            goal_seen = 1.0
            goal_age = _cap_age_ratio(now_ms, self._goal_changed_ms, cap)
        else:
            goal_seen = 0.0
            goal_age = 0.0

        return (
            npc_hit_seen,
            npc_hit_age,
            npc_hit_2s,
            tgt_seen,
            tgt_age,
            tgt_pending,
            conf_seen,
            conf_age,
            goal_seen,
            goal_age,
        )

    def entity_recency_features(
        self, actor_key: tuple[int, int], now_ms: int
    ) -> tuple[float, float, float, float, float, float, float]:
        """Return 7 causal entity recency scalars: helper_swung(3), assist_swung(2), hit_me(2)."""
        cap = float(self._config.recency_cap_sec)
        latest_swing: int | None = None
        for tgt_key, at_ms in self._helper_swings.values():
            if tgt_key == actor_key and (latest_swing is None or at_ms > latest_swing):
                latest_swing = at_ms
        if latest_swing is not None:
            hs_seen = 1.0
            hs_age = _cap_age_ratio(now_ms, latest_swing, cap)
            hs_5s = 1.0 if max(0, now_ms - latest_swing) < HELPER_SWING_WINDOW_MS else 0.0
        else:
            hs_seen = 0.0
            hs_age = 0.0
            hs_5s = 0.0

        assist_at = self._assist_member_swung_ms.get(actor_key)
        if assist_at is not None:
            as_seen = 1.0
            as_age = _cap_age_ratio(now_ms, assist_at, cap)
        else:
            as_seen = 0.0
            as_age = 0.0

        hit_at = self._hit_me_last_ms.get(actor_key)
        if hit_at is not None:
            hm_seen = 1.0
            hm_age = _cap_age_ratio(now_ms, hit_at, cap)
        else:
            hm_seen = 0.0
            hm_age = 0.0

        return (hs_seen, hs_age, hs_5s, as_seen, as_age, hm_seen, hm_age)


def select_ordered_entities(obs: AgentObservation) -> tuple[ActorObs, ...]:
    """Select up to `MAX_NEARBY_ACTORS` sorted by 3D distance, guaranteeing `obs.target` fits."""
    by_key: dict[tuple[int, int], ActorObs] = {}
    for actor in obs.nearby:
        key = (actor.spawn_id, actor.revision)
        if key not in by_key:
            by_key[key] = actor

    ordered = sorted(
        by_key.values(),
        key=lambda a: (
            a.distance if math.isfinite(a.distance) else float("inf"),
            a.spawn_id,
            a.revision,
        ),
    )
    selected = ordered[:MAX_NEARBY_ACTORS]

    if obs.target is not None:
        tkey = (obs.target.spawn_id, obs.target.revision)
        if not any((a.spawn_id, a.revision) == tkey for a in selected):
            if len(selected) < MAX_NEARBY_ACTORS:
                selected.append(obs.target)
                selected.sort(
                    key=lambda a: (
                        a.distance if math.isfinite(a.distance) else float("inf"),
                        a.spawn_id,
                        a.revision,
                    )
                )
            else:
                selected[-1] = obs.target

    return tuple(selected)


def select_ordered_group(obs: AgentObservation) -> tuple[GroupMemberObs, ...]:
    """Order up to 6 group members deterministically: leader, in-zone spawn_id, out-of-zone."""
    ordered = sorted(
        obs.group,
        key=lambda m: (
            0 if m.is_leader else 1,
            0 if m.spawn_id is not None else 1,
            m.spawn_id if m.spawn_id is not None else 0,
            m.roster_index,
        ),
    )
    return tuple(ordered[:MAX_GROUP_MEMBERS])


def resolve_goal_world_pos(
    obs: AgentObservation,
    entities: tuple[ActorObs, ...],
    group: tuple[GroupMemberObs, ...],
) -> tuple[float, float, float] | None:
    """Resolve the active goal's 3D target coordinate in world space, if any."""
    goal = obs.goal
    if goal.kind in ("HoldCamp", "MoveTo"):
        return (goal.x, goal.y, goal.z)
    if goal.kind == "EngageTarget":
        if (
            obs.target is not None
            and obs.target.spawn_id == goal.spawn_id
            and obs.target.revision == goal.revision
        ):
            return obs.target.pos
        for actor in entities:
            if actor.spawn_id == goal.spawn_id and actor.revision == goal.revision:
                return actor.pos
        return None
    if goal.kind in ("AssistMember", "FollowMember"):
        for member in group:
            if (
                member.spawn_id == goal.member_spawn_id
                and member.revision == goal.member_revision
                and member.pos is not None
            ):
                return member.pos
        for actor in entities:
            if actor.spawn_id == goal.member_spawn_id and actor.revision == goal.member_revision:
                return actor.pos
        return None
    return None


@dataclass(frozen=True, slots=True)
class ActionMasks:
    """Boolean validity masks for all factored policy heads (True = allowed)."""

    locomotion_mode: np.ndarray  # bool[4]
    steer_active: bool
    target_ptr: np.ndarray  # bool[32]
    auto_attack: np.ndarray  # bool[3]
    ability: np.ndarray  # bool[13]
    posture: np.ndarray  # bool[3]


@dataclass(frozen=True, slots=True)
class FeaturizedObservation:
    """Tensorized egocentric observation plus deterministic entity/group tables and masks."""

    self_vec: np.ndarray  # float32[SELF_DIM]
    entities: np.ndarray  # float32[24, ENTITY_DIM]
    entity_mask: np.ndarray  # bool[24]
    group: np.ndarray  # float32[6, GROUP_DIM]
    group_mask: np.ndarray  # bool[6]
    ordered_entities: tuple[ActorObs, ...]
    ordered_group: tuple[GroupMemberObs, ...]
    masks: ActionMasks


def target_ptr_changes_target(
    obs: AgentObservation,
    target_ptr_idx: int,
    ordered_entities: tuple[ActorObs, ...],
) -> bool:
    """Return True if Head 2 (`target_ptr_idx`) triggers the target-mutation barrier."""
    if target_ptr_idx == TARGET_PTR_NO_CHANGE:
        return False
    if target_ptr_idx == TARGET_PTR_CLEAR:
        return True
    if TARGET_PTR_ASSIST_OFFSET <= target_ptr_idx < TARGET_PTR_ENTITY_OFFSET:
        return True
    entity_slot = target_ptr_idx - TARGET_PTR_ENTITY_OFFSET
    if 0 <= entity_slot < len(ordered_entities):
        picked = ordered_entities[entity_slot]
        if obs.target is None:
            return True
        return (picked.spawn_id, picked.revision) != (obs.target.spawn_id, obs.target.revision)
    return False


def compute_action_masks(
    obs: AgentObservation,
    ordered_entities: tuple[ActorObs, ...],
    ordered_group: tuple[GroupMemberObs, ...],
    *,
    target_changed: bool = False,
    allow_steer: bool = True,
) -> ActionMasks:
    """Compute hard action masks matching Section 3 of `docs/agent-training-spec.md`.

    When `target_changed=True` (target-mutation barrier):
    - `AttackOn` and all `Ability` slots are masked out (`False`).
    - `AttackOff` remains **unmasked** whenever `obs.self_state.auto_attack_on == True`.
    """
    self_s = obs.self_state
    standing = self_s.posture == "Standing"
    alive = self_s.posture != "Dead"
    can_act = alive and not self_s.stunned and not self_s.unconscious

    # 1a. Locomotion Mode: [Idle, Steer, StickTarget, NavigateToGoal]
    loco_mask = np.zeros(LOCOMOTION_MODE_DIM, dtype=np.bool_)
    loco_mask[0] = True  # Idle always allowed
    loco_mask[1] = bool(allow_steer)  # Steer disabled for heuristic-only Stage 1 policies
    has_living_target = (
        obs.target is not None
        and obs.target.posture != "Dead"
        and obs.target.kind in ("Npc", "Player")
    )
    loco_mask[2] = has_living_target and can_act and standing
    goal_pos = resolve_goal_world_pos(obs, ordered_entities, ordered_group)
    has_spatial_dest = goal_pos is not None or obs.target is not None
    loco_mask[3] = bool(obs.nav_hint.navmesh_ready and has_spatial_dest and can_act and standing)

    # 1b. Continuous Steer zeroing gate
    steer_active = bool(allow_steer and self_s.posture != "Sitting" and can_act)

    # 2. Target Pointer: [NoChange, ClearTarget, Assist_0..5, Entity_0..23]
    target_mask = np.zeros(TARGET_PTR_DIM, dtype=np.bool_)
    target_mask[TARGET_PTR_NO_CHANGE] = True
    target_mask[TARGET_PTR_CLEAR] = obs.target is not None
    for i, member in enumerate(ordered_group):
        if member.spawn_id is not None and member.revision is not None:
            target_mask[TARGET_PTR_ASSIST_OFFSET + i] = True
    is_combat_goal = obs.goal.kind in COMBAT_GOAL_KINDS
    for j, actor in enumerate(ordered_entities):
        if is_combat_goal:
            target_mask[TARGET_PTR_ENTITY_OFFSET + j] = bool(actor.goal_authorized)
        else:
            target_mask[TARGET_PTR_ENTITY_OFFSET + j] = True

    # 3. Auto-Attack: [NoOp, AttackOn, AttackOff]
    # CRITICAL: AttackOff is NEVER masked by target_changed; only masked if !auto_attack_on.
    auto_attack_mask = np.zeros(AUTO_ATTACK_DIM, dtype=np.bool_)
    auto_attack_mask[0] = True
    target_attackable_living = (
        obs.target is not None and obs.target.attackable and obs.target.posture != "Dead"
    )
    auto_attack_mask[1] = bool(
        (not target_changed)
        and target_attackable_living
        and (not self_s.auto_attack_on)
        and standing
        and can_act
    )
    auto_attack_mask[2] = bool(self_s.auto_attack_on)

    # 4. Melee Ability: [NoOp, Ability_0..11]
    ability_mask = np.zeros(ABILITY_DIM, dtype=np.bool_)
    ability_mask[0] = True
    if (not target_changed) and standing and can_act:
        target_in_melee = bool(
            target_attackable_living and obs.target and obs.target.in_melee_range
        )
        ab_by_name = {a.ability: a for a in self_s.abilities}
        for k, name in enumerate(ABILITY_SLOTS):
            state = ab_by_name.get(name)
            if state is None or not state.has_skill or not state.ready:
                continue
            if name in MELEE_RANGE_REQUIRED_ABILITIES and not target_in_melee:
                continue
            ability_mask[1 + k] = True

    # 5. Posture: [NoOp, Stand, Sit]
    posture_mask = np.zeros(POSTURE_DIM, dtype=np.bool_)
    posture_mask[0] = True
    posture_mask[1] = bool((not standing) and can_act)
    being_hit = any(a.is_hitting_me for a in ordered_entities) or (
        obs.target is not None and obs.target.is_hitting_me
    )
    posture_mask[2] = bool(
        self_s.posture != "Sitting" and can_act and (not self_s.auto_attack_on) and (not being_hit)
    )

    return ActionMasks(
        locomotion_mode=loco_mask,
        steer_active=steer_active,
        target_ptr=target_mask,
        auto_attack=auto_attack_mask,
        ability=ability_mask,
        posture=posture_mask,
    )


def featurize_observation(
    obs: AgentObservation,
    *,
    event_ring: EventRingAccumulator | None = None,
    reset_event_ring: bool = False,
    target_changed: bool = False,
    config: FeaturizerConfig = DEFAULT_FEATURIZER_CONFIG,
) -> FeaturizedObservation:
    """Convert an `AgentObservation` into strictly egocentric, scale-normalized numpy tensors."""
    ordered_entities = select_ordered_entities(obs)
    ordered_group = select_ordered_group(obs)

    if event_ring is None:
        ring = EventRingAccumulator(config=config)
        event_feats = ring.update(obs, reset=True)
    else:
        ring = event_ring
        event_feats = ring.update(obs, reset=reset_event_ring)
    now_ms = int(obs.tick_ms)

    lo, hi = config.clip_min, config.clip_max
    self_s = obs.self_state
    sx, sy, sz = self_s.pos
    svx, svy, svz = self_s.vel
    (fx, fy), (rx, ry) = heading_basis_xy(self_s.heading)

    # --- A. Self + Goal vector ---
    self_vec = np.zeros(SELF_DIM, dtype=np.float32)
    off = 0

    # Vitals & status (7)
    self_vec[off] = _clip_finite(self_s.hp_pct / 100.0, 0.0, hi)
    if self_s.endurance_pct is not None:
        self_vec[off + 1] = _clip_finite(self_s.endurance_pct / 100.0, 0.0, hi)
        self_vec[off + 2] = 1.0
    self_vec[off + 3] = 1.0 if self_s.auto_attack_on else 0.0
    self_vec[off + 4] = 1.0 if self_s.stunned else 0.0
    self_vec[off + 5] = 1.0 if self_s.unconscious else 0.0
    self_vec[off + 6] = 0.0 if config.mask_stuck else (1.0 if self_s.stuck else 0.0)
    off += 7

    # Egocentric self velocity (3) — NO absolute heading
    local_fwd_vel = svx * fx + svy * fy
    local_right_vel = svx * rx + svy * ry
    self_vec[off] = _clip_finite(local_fwd_vel / config.vel_scale, lo, hi)
    self_vec[off + 1] = _clip_finite(local_right_vel / config.vel_scale, lo, hi)
    self_vec[off + 2] = _clip_finite(svz / config.vel_scale, lo, hi)
    off += 3

    # Posture (5) + class_id (16)
    p_idx = _POSTURE_INDEX.get(self_s.posture)
    if p_idx is not None:
        self_vec[off + p_idx] = 1.0
    off += len(POSTURE_KINDS)

    if 1 <= self_s.class_id <= NUM_CLASSES:
        self_vec[off + (self_s.class_id - 1)] = 1.0
    off += NUM_CLASSES

    # GoalDirective (7 + 3 + 8 = 18)
    goal = obs.goal
    g_idx = _GOAL_INDEX.get(goal.kind)
    if g_idx is not None:
        self_vec[off + g_idx] = 1.0
    off += len(GOAL_DIRECTIVE_KINDS)

    if goal.role is not None:
        r_idx = _ROLE_INDEX.get(goal.role)
        if r_idx is not None:
            self_vec[off + r_idx] = 1.0
    off += len(COMBAT_ROLES)

    self_vec[off] = 1.0 if obs.goal_has_live_target else 0.0
    goal_pos = resolve_goal_world_pos(obs, ordered_entities, ordered_group)
    if goal_pos is not None:
        gx, gy, gz = goal_pos
        gdx, gdy, gdz = gx - sx, gy - sy, gz - sz
        gdist = math.sqrt(gdx * gdx + gdy * gdy + gdz * gdz)
        _, _, gsin, gcos = world_xy_to_egocentric(gdx, gdy, self_s.heading)
        self_vec[off + 1] = _clip_finite(gdist / config.dist_scale, lo, hi)
        self_vec[off + 2] = _clip_finite(gsin, -1.0, 1.0)
        self_vec[off + 3] = _clip_finite(gcos, -1.0, 1.0)
        self_vec[off + 4] = _clip_finite(gdz / config.dz_scale, lo, hi)

    if goal.kind == "HoldCamp":
        self_vec[off + 5] = _clip_finite(goal.radius / config.radius_scale, lo, hi)
        self_vec[off + 7] = 1.0 if goal.camp_filter.allow_neutral else 0.0
    elif goal.kind == "MoveTo":
        self_vec[off + 5] = _clip_finite(goal.stop_radius / config.radius_scale, lo, hi)
    elif goal.kind == "FollowMember":
        self_vec[off + 5] = _clip_finite(goal.distance / config.radius_scale, lo, hi)
    elif goal.kind == "Rest":
        self_vec[off + 6] = _clip_finite(goal.target_hp_pct / 100.0, 0.0, hi)
    off += 8

    # Fixed 12-slot melee abilities (36)
    ab_by_name = {a.ability: a for a in self_s.abilities}
    for k, name in enumerate(ABILITY_SLOTS):
        state = ab_by_name.get(name)
        base = off + k * 3
        if state is not None:
            self_vec[base] = 1.0 if state.has_skill else 0.0
            self_vec[base + 1] = 1.0 if state.ready else 0.0
            self_vec[base + 2] = _clip_finite(
                state.remaining_ms / config.cooldown_scale_ms, 0.0, 1.0
            )
    off += len(ABILITY_SLOTS) * 3

    # Local nav hints (5 + 8 = 13)
    nav = obs.nav_hint
    self_vec[off] = 1.0 if nav.navmesh_ready else 0.0
    if nav.target_reachable is not None:
        self_vec[off + 1] = 1.0 if nav.target_reachable else 0.0
        self_vec[off + 2] = 1.0
    if nav.target_los is not None:
        self_vec[off + 3] = 1.0 if nav.target_los else 0.0
        self_vec[off + 4] = 1.0
    off += 5

    for i, ray in enumerate(nav.clearance_rays):
        self_vec[off + i] = _clip_finite(ray / config.ray_scale, 0.0, hi)
    off += 8

    # Rolling EventRing + outcomes (16)
    self_vec[off : off + len(event_feats)] = event_feats
    off += len(event_feats)

    # Self absolute level + causal combat recency memory (1 + 10 = 11)
    self_vec[off] = _clip_finite(self_s.level / 60.0, 0.0, hi)
    off += 1
    self_recency = ring.self_recency_features(now_ms)
    self_vec[off : off + len(self_recency)] = self_recency
    off += len(self_recency)
    assert off == SELF_DIM

    # --- B. Entity Set Tensor ---
    entities = np.zeros((MAX_NEARBY_ACTORS, ENTITY_DIM), dtype=np.float32)
    entity_mask = np.zeros(MAX_NEARBY_ACTORS, dtype=np.bool_)

    target_key = None if obs.target is None else (obs.target.spawn_id, obs.target.revision)
    goal_subject_key: tuple[int, int] | None = None
    if goal.kind == "EngageTarget" and goal.spawn_id is not None and goal.revision is not None:
        goal_subject_key = (goal.spawn_id, goal.revision)
    elif (
        goal.kind in ("AssistMember", "FollowMember")
        and goal.member_spawn_id is not None
        and goal.member_revision is not None
    ):
        goal_subject_key = (goal.member_spawn_id, goal.member_revision)

    group_hp_by_spawn: dict[int, float] = {}
    for member in ordered_group:
        if member.spawn_id is not None and member.hp_pct is not None:
            group_hp_by_spawn[member.spawn_id] = _clip_finite(member.hp_pct / 100.0, 0.0, hi)

    members_being_hit: set[int] = set()
    for j, actor in enumerate(ordered_entities):
        entity_mask[j] = True
        row = entities[j]
        c = 0

        # Identity & eligibility (4 + 4 + 5 = 13)
        k_idx = _ACTOR_KIND_INDEX.get(actor.kind)
        if k_idx is not None:
            row[c + k_idx] = 1.0
        c += len(ACTOR_KINDS)

        h_idx = _HOSTILITY_INDEX.get(actor.hostility)
        if h_idx is not None:
            row[c + h_idx] = 1.0
        c += len(HOSTILITY_KINDS)

        akey = (actor.spawn_id, actor.revision)
        row[c] = 1.0 if actor.attackable else 0.0
        row[c + 1] = 1.0 if actor.goal_authorized else 0.0
        row[c + 2] = 1.0 if akey == target_key else 0.0
        row[c + 3] = 1.0 if actor.is_group_member else 0.0
        row[c + 4] = 1.0 if akey == goal_subject_key else 0.0
        c += 5

        # Egocentric geometry (7)
        dist = actor.distance if math.isfinite(actor.distance) and actor.distance >= 0.0 else 0.0
        dz = actor.pos[2] - sz
        rel_b = actor.rel_bearing if math.isfinite(actor.rel_bearing) else 0.0
        tf_rel = actor.target_facing_rel if math.isfinite(actor.target_facing_rel) else 0.0
        row[c] = _clip_finite(dist / config.dist_scale, lo, hi)
        row[c + 1] = _clip_finite(math.log1p(dist) / 5.0, lo, hi)
        row[c + 2] = _clip_finite(dz / config.dz_scale, lo, hi)
        row[c + 3] = _clip_finite(math.sin(rel_b), -1.0, 1.0)
        row[c + 4] = _clip_finite(math.cos(rel_b), -1.0, 1.0)
        row[c + 5] = _clip_finite(math.sin(tf_rel), -1.0, 1.0)
        row[c + 6] = _clip_finite(math.cos(tf_rel), -1.0, 1.0)
        c += 7

        # Melee reach & relative motion (5)
        dx = actor.pos[0] - sx
        dy = actor.pos[1] - sy
        dist_xy = math.hypot(dx, dy)
        if dist_xy > 1e-6:
            ux = dx / dist_xy
            uy = dy / dist_xy
            rvx = actor.vel[0] - svx
            rvy = actor.vel[1] - svy
            rel_approach = -(rvx * ux + rvy * uy)
            # Right-of-LOS unit vector in EQ axes (X west, Y north) is (-uy, ux)
            rel_lateral = rvx * (-uy) + rvy * ux
            # Actor's own outward radial velocity (goal/chase.rs::fleeing uses actor.vel, not rel).
            actor_outward_vel = actor.vel[0] * ux + actor.vel[1] * uy
        else:
            rel_approach = 0.0
            rel_lateral = 0.0
            actor_outward_vel = 0.0

        row[c] = _clip_finite(actor.body_radius / config.body_radius_scale, lo, hi)
        row[c + 1] = 1.0 if actor.in_melee_range else 0.0
        row[c + 2] = _clip_finite(actor.melee_reach / config.melee_reach_scale, lo, hi)
        row[c + 3] = _clip_finite(rel_approach / config.vel_scale, lo, hi)
        row[c + 4] = _clip_finite(rel_lateral / config.vel_scale, lo, hi)
        c += 5

        # Combat state (2 + 2 + 1 + 8 + 5 = 18)
        if actor.hp_pct is not None:
            row[c] = _clip_finite(actor.hp_pct / 100.0, 0.0, hi)
            row[c + 1] = 1.0
        c += 2

        if actor.level is not None:
            row[c] = _clip_finite((actor.level - self_s.level) / 10.0, lo, hi)
            row[c + 1] = 1.0
        c += 2

        row[c] = 1.0 if actor.con_known else 0.0
        c += 1

        if actor.con_known and actor.con_color is not None:
            cc_idx = _CON_COLOR_INDEX.get(actor.con_color.kind)
            if cc_idx is not None:
                row[c + cc_idx] = 1.0
        c += len(CON_COLOR_SLOTS)

        ap_idx = _POSTURE_INDEX.get(actor.posture)
        if ap_idx is not None:
            row[c + ap_idx] = 1.0
        c += len(POSTURE_KINDS)

        # Latest-victim aggro (3)
        row[c] = 1.0 if actor.is_hitting_me else 0.0
        if actor.hitting_group_member is not None:
            row[c + 1] = 1.0
            row[c + 2] = group_hp_by_spawn.get(actor.hitting_group_member, 0.0)
            members_being_hit.add(actor.hitting_group_member)
        c += 3

        # Actor outward velocity + causal combat recency memory (1 + 7 = 8)
        row[c] = _clip_finite(actor_outward_vel / config.vel_scale, lo, hi)
        c += 1
        ent_recency = ring.entity_recency_features(
            (int(actor.spawn_id), int(actor.revision)), now_ms
        )
        row[c : c + len(ent_recency)] = ent_recency
        c += len(ent_recency)
        assert c == ENTITY_DIM

    # --- C. Group Roster Tensor ---
    group_arr = np.zeros((MAX_GROUP_MEMBERS, GROUP_DIM), dtype=np.float32)
    group_mask = np.zeros(MAX_GROUP_MEMBERS, dtype=np.bool_)

    assist_key: tuple[int, int] | None = None
    if (
        goal.kind == "AssistMember"
        and goal.member_spawn_id is not None
        and goal.member_revision is not None
    ):
        assist_key = (goal.member_spawn_id, goal.member_revision)

    for i, member in enumerate(ordered_group):
        group_mask[i] = True
        row = group_arr[i]
        in_zone = member.spawn_id is not None
        row[0] = 1.0 if in_zone else 0.0
        row[1] = 1.0 if member.is_leader else 0.0
        if member.hp_pct is not None:
            row[2] = _clip_finite(member.hp_pct / 100.0, 0.0, hi)
            row[3] = 1.0
        if member.distance is not None:
            row[4] = _clip_finite(member.distance / config.dist_scale, lo, hi)
        elif member.pos is not None:
            mdx, mdy, mdz = member.pos[0] - sx, member.pos[1] - sy, member.pos[2] - sz
            row[4] = _clip_finite(
                math.sqrt(mdx * mdx + mdy * mdy + mdz * mdz) / config.dist_scale, lo, hi
            )
        if member.pos is not None:
            _, _, msin, mcos = world_xy_to_egocentric(
                member.pos[0] - sx, member.pos[1] - sy, self_s.heading
            )
            row[5] = _clip_finite(msin, -1.0, 1.0)
            row[6] = _clip_finite(mcos, -1.0, 1.0)
        if member.spawn_id is not None and member.spawn_id in members_being_hit:
            row[7] = 1.0
        if (
            assist_key is not None
            and member.spawn_id is not None
            and member.revision is not None
            and (member.spawn_id, member.revision) == assist_key
        ):
            row[8] = 1.0

    masks = compute_action_masks(
        obs,
        ordered_entities,
        ordered_group,
        target_changed=target_changed,
        allow_steer=config.allow_steer,
    )
    return FeaturizedObservation(
        self_vec=self_vec,
        entities=entities,
        entity_mask=entity_mask,
        group=group_arr,
        group_mask=group_mask,
        ordered_entities=ordered_entities,
        ordered_group=ordered_group,
        masks=masks,
    )


# ---------------------------------------------------------------------------
# 1:1 Action <-> AgentIntent mapping helpers
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class ActionLabels:
    """Supervised action targets for one `TrajectoryFrame` (maps 1:1 to model heads)."""

    locomotion_mode: int  # 0..3
    steer: tuple[float, float, float]  # applied_steer in [-1, 1]^3
    target_ptr: int  # 0..31 (or -1 if unresolvable)
    auto_attack: int  # 0=NoOp, 1=AttackOn, 2=AttackOff
    ability: int  # 0=NoOp, 1..12=ABILITY_SLOTS (or -1 if non-Phase-1 ability)
    posture: int  # 0=NoOp, 1=Stand, 2=Sit
    target_changed: bool


def encode_frame_to_labels(
    frame: TrajectoryFrame,
    ordered_entities: tuple[ActorObs, ...],
    ordered_group: tuple[GroupMemberObs, ...],
) -> ActionLabels:
    """Convert a recorded `TrajectoryFrame`'s `intent` + `applied_steer` into head labels.

    `FaceHeading` from heuristics maps to `LocomotionMode::Steer` (index 1) supervised by
    `applied_steer` per Section 3 & 5 of `docs/agent-training-spec.md`.
    """
    loco = frame.intent.locomotion
    if loco.kind == "Idle":
        loco_mode = 0
    elif loco.kind in ("Steer", "FaceHeading"):
        loco_mode = 1
    elif loco.kind == "StickTarget":
        loco_mode = 2
    elif loco.kind == "NavigateTo":
        loco_mode = 3
    else:
        loco_mode = 0

    steer = tuple(_clip_finite(v, -1.0, 1.0) for v in frame.applied_steer)
    steer3 = (steer[0], steer[1], steer[2])

    combat = frame.intent.combat
    target_ptr = TARGET_PTR_NO_CHANGE
    target_changed = False
    if combat.target is not None:
        t = combat.target
        if t.kind == "Clear":
            target_ptr = TARGET_PTR_CLEAR
            target_changed = True
        elif t.kind == "Assist":
            target_changed = True
            target_ptr = -1
            for i, member in enumerate(ordered_group):
                if member.spawn_id == t.member_spawn_id and member.revision == t.member_revision:
                    target_ptr = TARGET_PTR_ASSIST_OFFSET + i
                    break
        elif t.kind == "Select":
            cur_target = frame.obs.target
            target_changed = cur_target is None or (t.spawn_id, t.revision) != (
                cur_target.spawn_id,
                cur_target.revision,
            )
            target_ptr = -1
            for j, actor in enumerate(ordered_entities):
                if actor.spawn_id == t.spawn_id and actor.revision == t.revision:
                    target_ptr = TARGET_PTR_ENTITY_OFFSET + j
                    break
        elif t.kind == "Consider":
            # Consider is run automatically by Rust host in Phase 1; does not change target.
            target_ptr = TARGET_PTR_NO_CHANGE
            target_changed = False

    if combat.auto_attack is None:
        auto_attack = 0
    elif combat.auto_attack:
        auto_attack = 1
    else:
        auto_attack = 2

    if combat.ability is None:
        ability = 0
    else:
        ab_idx = _ABILITY_INDEX.get(combat.ability)
        ability = -1 if ab_idx is None else 1 + ab_idx

    if combat.posture is None:
        posture = 0
    elif combat.posture == "Stand":
        posture = 1
    else:
        posture = 2

    return ActionLabels(
        locomotion_mode=loco_mode,
        steer=steer3,
        target_ptr=target_ptr,
        auto_attack=auto_attack,
        ability=ability,
        posture=posture,
        target_changed=target_changed,
    )


def decode_actions_to_intent(
    obs: AgentObservation,
    ordered_entities: tuple[ActorObs, ...],
    ordered_group: tuple[GroupMemberObs, ...],
    *,
    locomotion_mode: int,
    steer: tuple[float, float, float],
    target_ptr: int,
    auto_attack: int,
    ability: int,
    posture: int,
) -> AgentIntent:
    """Decode factored policy head outputs into a valid wire `AgentIntent`."""
    # Locomotion
    if locomotion_mode == 1:
        can_steer = (
            obs.self_state.posture not in ("Sitting", "Dead")
            and not obs.self_state.stunned
            and not obs.self_state.unconscious
        )
        if can_steer:
            loco = LocomotionIntent(
                kind="Steer",
                forward=_clip_finite(steer[0], -1.0, 1.0),
                strafe=_clip_finite(steer[1], -1.0, 1.0),
                turn=_clip_finite(steer[2], -1.0, 1.0),
            )
        else:
            loco = LocomotionIntent(kind="Idle")
    elif locomotion_mode == 2 and obs.target is not None:
        loco = LocomotionIntent(
            kind="StickTarget",
            spawn_id=obs.target.spawn_id,
            revision=obs.target.revision,
            desired_range=max(1.0, float(obs.target.melee_reach) * 0.8),
            behind=obs.goal.role == "MeleeDps",
        )
    elif locomotion_mode == 3:
        dest = resolve_goal_world_pos(obs, ordered_entities, ordered_group)
        if dest is None and obs.target is not None:
            dest = obs.target.pos
        if dest is not None:
            stop_radius = (
                obs.goal.stop_radius
                if obs.goal.kind == "MoveTo"
                else (obs.goal.distance if obs.goal.kind == "FollowMember" else 4.0)
            )
            loco = LocomotionIntent(
                kind="NavigateTo",
                x=dest[0],
                y=dest[1],
                z=dest[2],
                stop_radius=float(stop_radius),
            )
        else:
            loco = LocomotionIntent(kind="Idle")
    else:
        loco = LocomotionIntent(kind="Idle")

    # Target head
    target_action: TargetAction | None = None
    if target_ptr == TARGET_PTR_CLEAR:
        target_action = TargetAction(kind="Clear")
    elif TARGET_PTR_ASSIST_OFFSET <= target_ptr < TARGET_PTR_ENTITY_OFFSET:
        m_idx = target_ptr - TARGET_PTR_ASSIST_OFFSET
        if 0 <= m_idx < len(ordered_group):
            member = ordered_group[m_idx]
            if member.spawn_id is not None and member.revision is not None:
                target_action = TargetAction(
                    kind="Assist",
                    member_spawn_id=member.spawn_id,
                    member_revision=member.revision,
                )
    elif TARGET_PTR_ENTITY_OFFSET <= target_ptr < TARGET_PTR_DIM:
        e_idx = target_ptr - TARGET_PTR_ENTITY_OFFSET
        if 0 <= e_idx < len(ordered_entities):
            actor = ordered_entities[e_idx]
            target_action = TargetAction(
                kind="Select", spawn_id=actor.spawn_id, revision=actor.revision
            )

    # Auto-attack
    auto_attack_choice: bool | None = None
    if auto_attack == 1:
        auto_attack_choice = True
    elif auto_attack == 2:
        auto_attack_choice = False

    # Ability
    ability_choice: str | None = None
    if 1 <= ability <= len(ABILITY_SLOTS):
        ability_choice = ABILITY_SLOTS[ability - 1]

    # Posture
    posture_choice = None
    if posture == 1:
        posture_choice = "Stand"
    elif posture == 2:
        posture_choice = "Sit"

    return AgentIntent(
        locomotion=loco,
        combat=CombatIntent(
            target=target_action,
            auto_attack=auto_attack_choice,
            ability=ability_choice,
            posture=posture_choice,  # type: ignore[arg-type]
        ),
        social=(),
    )
