"""Canonical targeting priority ranks, narrowed tie sets, and gameplay acceptance bars.

Mirrors the Rust heuristic priority and target-selection rules in
`crates/eq-client-agent/src/heuristic.rs` and `crates/eq-client-agent/src/goal/chase.rs`
as plain-value functions so BC training loss and offline evaluation share one source of truth.
"""

from __future__ import annotations

import bisect
import math
from collections.abc import Mapping, Sequence
from dataclasses import asdict, dataclass
from typing import TYPE_CHECKING, Any

import numpy as np

from eq_agent_trainer.contract import ActorObs, AgentObservation, GroupMemberObs, TrajectoryFrame
from eq_agent_trainer.featurizer import (
    TARGET_PTR_ASSIST_OFFSET,
    TARGET_PTR_CLEAR,
    TARGET_PTR_DIM,
    TARGET_PTR_ENTITY_OFFSET,
    TARGET_PTR_NO_CHANGE,
)

if TYPE_CHECKING:
    from eq_agent_trainer.train_bc import EpisodeActionPredictions, PreparedEpisode

# Inclusive thresholds used during sequential narrowing when choosing a new best-rank target:
# 1) tank's creature, 2) in_melee_range, 3) within +5 HP of lowest known HP, 4) within +2.0u
# of nearest distance, 5) lowest (spawn_id, revision). Right set = all candidates before step 5.
TARGET_TIE_DISTANCE_EPS: float = 2.0
TARGET_TIE_HP_EPS: int = 5
DEFAULT_TARGET_SWITCH_TOLERANCE_TICKS: int = 5
MIN_NEEDLESS_SWITCH_FIGHTING_SECONDS: float = 1800.0

# Versions 2 and 3 tank-focus windows, mirroring `crates/eq-client-agent/src/heuristic/focus.rs`.
TANK_FOCUS_QUIET_MS: int = 2_000
TANK_FOCUS_SWING_MS: int = 5_000
SUPPORTED_TARGET_TIE_RULE_VERSIONS: frozenset[int] = frozenset({1, 2, 3})

# Maximum shared-clock skew (ms) when pairing a helper frame with the simultaneous MainTank target.
TANK_TARGET_SYNC_MAX_DELTA_MS: int = 150

ROLE_CODE_OTHER: int = 0
ROLE_CODE_SOLO: int = 1
ROLE_CODE_MAIN_TANK: int = 2
ROLE_CODE_MELEE_DPS: int = 3

_ROLE_TO_CODE: dict[str | None, int] = {
    "Solo": ROLE_CODE_SOLO,
    "MainTank": ROLE_CODE_MAIN_TANK,
    "MeleeDps": ROLE_CODE_MELEE_DPS,
}


@dataclass(frozen=True, slots=True)
class TargetQualityBars:
    """Pre-registered acceptance bars for gameplay-graded targeting evaluation."""

    max_wrong_rank: int = 0
    min_clear_choice_recall: float = 0.95
    min_helpers_on_tank_target: float = 0.90
    max_missed_switches_over_rules: int = 0
    max_needless_switches_per_fighting_hour: float = 2.0
    min_fighting_seconds_for_needless_switches: float = MIN_NEEDLESS_SWITCH_FIGHTING_SECONDS

    def to_dict(self) -> dict[str, int | float]:
        return asdict(self)


DEFAULT_TARGET_QUALITY_BARS = TargetQualityBars()


@dataclass(frozen=True, slots=True)
class TargetTieSet:
    """Order-independent narrowed tie set for choosing a new target at the best priority rank."""

    role: str | None
    best_rank: int | None
    anchor_slot: int | None
    tie_slots: tuple[int, ...]
    current_target_slot: int | None
    present_target_keeps: bool
    eligible_ranks: dict[int, int]


@dataclass(frozen=True, slots=True)
class TargetSupervision:
    """Per-tick multi-positive target supervision mask, suppression flags, and stay diagnostics."""

    positive_mask: np.ndarray  # bool[TARGET_PTR_DIM]
    suppress_target_loss: bool
    flipped_between_equals: bool
    legacy_switch_from_kept: bool
    outside_tie_set: bool
    outside_entity_list: bool
    stay_best_rank_outside_tie: bool
    stay_worse_rank: bool
    tie_set: TargetTieSet
    post_gap_focus_uncertain: bool = False


@dataclass(frozen=True, slots=True)
class TargetGameplaySliceMetrics:
    """Gameplay-graded targeting counts for one role slice (`all`, `main_tank`, or `helpers`)."""

    wrong_rank_count: int = 0
    wrong_rank_graded: int = 0
    clear_choice_tp: int = 0
    clear_choice_support: int = 0
    clear_choice_recall: float | None = None
    tie_choice_tp: int = 0
    tie_choice_support: int = 0
    tie_choice_recall: float | None = None
    missed_switches: int = 0
    graded_switches: int = 0
    needless_switches: int = 0
    fighting_ticks: int = 0
    fighting_seconds: float = 0.0
    needless_switches_per_fighting_hour: float | None = None
    suppressed_equal_flips: int = 0
    suppressed_legacy_kept_switches: int = 0
    suppressed_outside_tie_choices: int = 0
    unobservable_target_ticks: int = 0
    stay_best_rank_outside_tie_steps: int = 0
    stay_worse_rank_steps: int = 0
    helpers_on_tank_target_hits: int = 0
    helpers_on_tank_target_total: int = 0
    helpers_on_tank_target_rate: float | None = None
    helpers_on_tank_stay_hits: int = 0
    helpers_on_tank_stay_total: int = 0
    assist_or_tank_direct_tp: int = 0
    assist_or_tank_direct_support: int = 0
    assist_or_tank_direct_rate: float | None = None

    def to_dict(self) -> dict[str, int | float | None]:
        return asdict(self)


@dataclass(frozen=True, slots=True)
class TargetGameplayReport:
    """Gameplay-graded targeting metrics split by role alongside acceptance bar checks."""

    all: TargetGameplaySliceMetrics
    main_tank: TargetGameplaySliceMetrics
    helpers: TargetGameplaySliceMetrics
    bars: TargetQualityBars = DEFAULT_TARGET_QUALITY_BARS
    bars_passed: dict[str, bool | None] | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "all": self.all.to_dict(),
            "main_tank": self.main_tank.to_dict(),
            "helpers": self.helpers.to_dict(),
            "bars": self.bars.to_dict(),
            "bars_passed": None if self.bars_passed is None else dict(self.bars_passed),
        }


def validate_target_tie_rule_version(
    version: int | None,
    *,
    source: str | None = None,
) -> int:
    """Validate an optional recording `target_tie_rule_version` (`None` defaults to `1`).

    Refuses any unknown version with a clear `ValueError` so recordings generated under a
    newer heuristic rule are never silently graded with an older rule.
    """
    if version is None:
        return 1
    if (
        isinstance(version, bool)
        or not isinstance(version, int)
        or version not in SUPPORTED_TARGET_TIE_RULE_VERSIONS
    ):
        where = "" if source is None else f" in {source}"
        supported = sorted(SUPPORTED_TARGET_TIE_RULE_VERSIONS)
        raise ValueError(
            f"Unsupported target_tie_rule_version={version!r}{where}; "
            f"supported versions are {supported}"
        )
    return int(version)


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


class TankFocus:
    """Recent helper swings and helper-attack history seen by the main tank.

    Mirrors `crates/eq-client-agent/src/heuristic/focus.rs::TankFocus` for target rules 2 and 3.
    Keep shield returns separate so each rule can grade the same snapshot.
    """

    __slots__ = ("attacks", "shield_returns", "swings", "uncertain_until_ms")

    def __init__(
        self,
        *,
        swings: dict[tuple[int, int], tuple[tuple[int, int], int]] | None = None,
        attacks: dict[tuple[int, int], int] | None = None,
        shield_returns: dict[tuple[int, int], int] | None = None,
        uncertain_until_ms: int | None = None,
    ) -> None:
        self.swings: dict[tuple[int, int], tuple[tuple[int, int], int]] = (
            {} if swings is None else dict(swings)
        )
        self.attacks: dict[tuple[int, int], int] = {} if attacks is None else dict(attacks)
        self.shield_returns = {} if shield_returns is None else dict(shield_returns)
        self.uncertain_until_ms: int | None = uncertain_until_ms

    def reset(self) -> None:
        """Clear remembered helper swings, recent attacks on group members, and gap warmup."""
        self.swings.clear()
        self.attacks.clear()
        self.shield_returns.clear()
        self.uncertain_until_ms = None

    def copy(self) -> TankFocus:
        """Return an independent snapshot of the current focus history."""
        return TankFocus(
            swings=self.swings,
            attacks=self.attacks,
            shield_returns=self.shield_returns,
            uncertain_until_ms=self.uncertain_until_ms,
        )

    def mark_post_gap_uncertain(self, tick_ms: int) -> None:
        """Mark tank focus memory incomplete for `TANK_FOCUS_SWING_MS` (5 s) after a gap."""
        self.uncertain_until_ms = int(tick_ms) + TANK_FOCUS_SWING_MS

    def is_post_gap_uncertain(self, obs: AgentObservation) -> bool:
        """Return True while post-gap `MainTank` focus history is still within the 5 s warmup."""
        return (
            self.uncertain_until_ms is not None
            and current_role(obs) == "MainTank"
            and int(obs.tick_ms) < self.uncertain_until_ms
        )

    def observe(self, obs: AgentObservation) -> None:
        """Advance focus memory with one observation, matching `focus.rs::TankFocus::observe`."""
        if current_role(obs) != "MainTank":
            self.reset()
            return
        now = int(obs.tick_ms)
        if self.uncertain_until_ms is not None and now >= self.uncertain_until_ms:
            self.uncertain_until_ms = None
        all_actors = _iter_actors(obs)

        def _npc(spawn_id: int) -> tuple[int, int] | None:
            for actor in all_actors:
                if actor.spawn_id == spawn_id and actor.kind == "Npc" and _is_living(actor):
                    return (int(actor.spawn_id), int(actor.revision))
            return None

        def _helper(spawn_id: int) -> tuple[int, int] | None:
            for entry in obs.group:
                if entry.spawn_id == spawn_id:
                    if entry.revision is None:
                        return None
                    who = (int(spawn_id), int(entry.revision))
                    return who if _is_valid_group_member(obs, who) else None
            return None

        self.swings = {
            who: (target, at)
            for who, (target, at) in self.swings.items()
            if max(0, now - at) < TANK_FOCUS_SWING_MS
            and _helper(who[0]) == who
            and _npc(target[0]) == target
        }

        for history in (self.attacks, self.shield_returns):
            for enemy, at in list(history.items()):
                if now - at >= TANK_FOCUS_QUIET_MS or _npc(enemy[0]) != enemy:
                    del history[enemy]

        for ev in obs.events:
            if ev.kind != "CombatHit" or ev.attacker_id is None:
                continue
            attacker_id = int(ev.attacker_id)
            defender_id = None if ev.defender_id is None else int(ev.defender_id)
            if ev.is_melee:
                who = _helper(attacker_id)
                if who is not None:
                    target = None if defender_id is None else _npc(defender_id)
                    if target is not None:
                        self.swings[who] = (target, now)
                    else:
                        self.swings.pop(who, None)
            if ev.damage > 0 and defender_id is not None and _helper(defender_id) is not None:
                enemy = _npc(attacker_id)
                if enemy is not None:
                    history = self.shield_returns if ev.is_damage_shield else self.attacks
                    history[enemy] = now

    def helped(self, target: tuple[int, int]) -> bool:
        """Return True if any remembered helper melee swing targeted `target`."""
        return any(enemy == target for enemy, _ in self.swings.values())

    def can_rejoin(
        self, obs: AgentObservation, current: tuple[int, int], *, count_shields: bool = True
    ) -> bool:
        """Return True when the tank is fighting alone after 2 s without a helper being hit."""
        return (
            bool(self.swings)
            and not self.helped(current)
            and not self.attacks
            and not (count_shields and self.shield_returns)
            and not any(
                _is_living(actor) and actor.hitting_group_member is not None
                for actor in _iter_actors(obs)
            )
        )


def build_tank_focus_snapshots(
    frames: Sequence[TrajectoryFrame],
    gap_offsets: tuple[int, ...] = (),
) -> list[TankFocus]:
    """Compute per-frame `TankFocus` snapshots respecting gaps, scopes, and reset boundaries.

    Mirrors `HeuristicMeleePolicy::decide` (`crates/eq-client-agent/src/heuristic.rs`): each
    agent's focus history resets on gaps, scope changes `(agent_id, session_id, admission_id,
    episode_id, control_epoch)`, or `episode_reset`/`recurrent_reset`, and ignores non-increasing
    `tick_id` within an active scope. After a recording gap, `MainTank` focus memory is marked
    uncertain for `TANK_FOCUS_SWING_MS` (5 s) unless the frame itself carries an explicit
    `episode_reset` or `recurrent_reset`.
    """
    snapshots: list[TankFocus] = []
    start = 0
    for end in (*gap_offsets, len(frames)):
        after_gap = start > 0
        by_agent: dict[int, tuple[tuple[int, int, int, int, int], int, TankFocus]] = {}
        for frame in frames[start:end]:
            scope = (
                int(frame.agent_id),
                int(frame.session_id),
                int(frame.obs.admission_id),
                int(frame.episode_id),
                int(frame.control_epoch),
            )
            prev = by_agent.get(frame.agent_id)
            if prev is not None and prev[0] == scope and int(frame.tick_id) <= prev[1]:
                snapshots.append(prev[2].copy())
                continue
            if prev is None or prev[0] != scope or frame.episode_reset or frame.recurrent_reset:
                focus = TankFocus()
                if (
                    after_gap
                    and prev is None
                    and not (frame.episode_reset or frame.recurrent_reset)
                    and current_role(frame.obs) == "MainTank"
                ):
                    focus.mark_post_gap_uncertain(int(frame.obs.tick_ms))
            else:
                focus = prev[2]
            focus.observe(frame.obs)
            by_agent[frame.agent_id] = (scope, int(frame.tick_id), focus)
            snapshots.append(focus.copy())
        start = end
    return snapshots


def current_role(obs: AgentObservation) -> str | None:
    """Return the active combat role for `obs`, matching `heuristic.rs::current_role`."""
    goal = obs.goal
    if goal.kind == "AssistMember":
        if goal.member_spawn_id is None or goal.member_revision is None:
            return None
        if not _is_valid_group_member(obs, (goal.member_spawn_id, goal.member_revision)):
            return None
        return goal.role
    if goal.kind == "FollowMember":
        if goal.member_spawn_id is None or goal.member_revision is None:
            return None
        if not _is_valid_group_member(obs, (goal.member_spawn_id, goal.member_revision)):
            return None
        return "Solo"
    if goal.kind in ("HoldCamp", "EngageTarget"):
        return goal.role
    return "Solo"


def role_to_code(role: str | None) -> int:
    """Encode a combat role string to a compact integer code."""
    return _ROLE_TO_CODE.get(role, ROLE_CODE_OTHER)


def is_fleeing_opponent(actor: ActorObs, self_pos: tuple[float, float, float]) -> bool:
    """Return True if `actor` matches `goal/chase.rs::fleeing` (<=25% HP moving away)."""
    if (
        actor.kind != "Npc"
        or actor.posture == "Dead"
        or actor.hp_pct is None
        or actor.hp_pct > 25
        or actor.is_hitting_me
        or actor.hitting_group_member is not None
    ):
        return False
    dx = actor.pos[0] - self_pos[0]
    dy = actor.pos[1] - self_pos[1]
    return (dx * actor.vel[0] + dy * actor.vel[1]) > 0.0


def is_eligible_opponent(obs: AgentObservation, actor: ActorObs) -> bool:
    """Return True if `actor` is eligible for targeting, matching `heuristic.rs::eligible`."""
    if not (
        actor.attackable
        and actor.goal_authorized
        and actor.kind == "Npc"
        and actor.posture != "Dead"
    ):
        return False
    goal = obs.goal
    if goal.kind == "EngageTarget":
        return (actor.spawn_id, actor.revision) == (goal.spawn_id, goal.revision)
    if goal.kind in ("HoldCamp", "AssistMember"):
        return True
    return actor.is_hitting_me or actor.hitting_group_member is not None


def opponent_priority_rank(
    actor: ActorObs,
    role: str,
    self_pos: tuple[float, float, float],
    *,
    solo_committed: bool = False,
) -> int:
    """Return pure tactical urgency rank (`0` = highest), matching `heuristic.rs::opponent`."""
    fleeing = is_fleeing_opponent(actor, self_pos)
    threatened = actor.is_hitting_me or actor.hitting_group_member is not None
    if role == "MainTank":
        if actor.hitting_group_member is not None:
            return 0
        if actor.is_hitting_me:
            return 1
        if fleeing:
            return 2
        return 3
    if fleeing:
        return 0
    if role == "MeleeDps":
        return 1
    if solo_committed:
        return 1
    return 2 if threatened else 3


def tank_choice_from_obs(
    obs: AgentObservation,
    ordered_entities: Sequence[ActorObs],
) -> int | None:
    """Identify the tank's opponent from `obs` alone, matching `heuristic.rs::tank_choice`.

    Applies only to `AssistMember` with role `MeleeDps` when the assisted member is present:
    1. Latest melee `CombatHit` where `attacker_id == member_spawn_id` against a living NPC.
    2. Otherwise, lowest `(spawn_id, revision)` living NPC with `hitting_group_member == tank`.
    """
    goal = obs.goal
    if (
        goal.kind != "AssistMember"
        or goal.role != "MeleeDps"
        or goal.member_spawn_id is None
        or goal.member_revision is None
    ):
        return None
    tank_key = (goal.member_spawn_id, goal.member_revision)
    if not _is_valid_group_member(obs, tank_key):
        return None
    tank_id = goal.member_spawn_id
    living_npcs = [a for a in ordered_entities if a.kind == "Npc" and a.posture != "Dead"]
    for ev in reversed(obs.events):
        if (
            ev.kind == "CombatHit"
            and ev.is_melee
            and ev.attacker_id == tank_id
            and ev.defender_id is not None
        ):
            for actor in living_npcs:
                if actor.spawn_id == ev.defender_id:
                    return int(actor.spawn_id)
    attackers = [a for a in living_npcs if a.hitting_group_member == tank_id]
    if attackers:
        chosen = min(attackers, key=lambda a: (a.spawn_id, a.revision))
        return int(chosen.spawn_id)
    return None


def hp_within_tie(
    anchor_hp: int | None,
    candidate_hp: int | None,
    *,
    hp_eps: int = TARGET_TIE_HP_EPS,
) -> bool:
    """Compare HP percentages for tie-set membership (unknown==unknown, unknown!=known)."""
    if anchor_hp is None and candidate_hp is None:
        return True
    if anchor_hp is None or candidate_hp is None:
        return False
    return abs(int(candidate_hp) - int(anchor_hp)) <= hp_eps


def distance_within_tie(
    anchor_dist: float,
    candidate_dist: float,
    *,
    dist_eps: float = TARGET_TIE_DISTANCE_EPS,
) -> bool:
    """Compare 3D distances directly against the anchor (inclusive at `dist_eps`)."""
    if not (math.isfinite(anchor_dist) and math.isfinite(candidate_dist)):
        return False
    return abs(float(candidate_dist) - float(anchor_dist)) <= dist_eps


def _narrow_by_health_and_distance(
    ordered_entities: Sequence[ActorObs],
    cands: list[int],
    *,
    hp_eps: int,
    dist_eps: float,
    require_finite_distance: bool = False,
) -> tuple[int, tuple[int, ...]] | None:
    """Apply HP (+hp_eps), finite distance (+dist_eps), and lowest `(spawn_id, revision)`."""
    if not cands:
        return None
    known_hps = [
        int(ordered_entities[j].hp_pct) for j in cands if ordered_entities[j].hp_pct is not None
    ]
    if known_hps:
        min_hp = min(known_hps)
        cands = [
            j
            for j in cands
            if ordered_entities[j].hp_pct is not None
            and int(ordered_entities[j].hp_pct) <= min_hp + hp_eps
        ]
    finite_dists = [
        float(ordered_entities[j].distance)
        for j in cands
        if math.isfinite(ordered_entities[j].distance)
    ]
    if finite_dists:
        min_dist = min(finite_dists)
        cands = [
            j
            for j in cands
            if math.isfinite(ordered_entities[j].distance)
            and float(ordered_entities[j].distance) <= min_dist + dist_eps
        ]
    elif require_finite_distance:
        return None
    anchor_slot = min(
        cands,
        key=lambda j: (ordered_entities[j].spawn_id, ordered_entities[j].revision),
    )
    return anchor_slot, tuple(cands)


def compute_target_tie_set(
    obs: AgentObservation,
    ordered_entities: Sequence[ActorObs],
    *,
    tank_target_spawn_id: int | None = None,
    dist_eps: float = TARGET_TIE_DISTANCE_EPS,
    hp_eps: int = TARGET_TIE_HP_EPS,
    target_tie_rule_version: int | None = None,
    tank_focus: TankFocus | None = None,
) -> TargetTieSet:
    """Build the order-independent tie set for choosing a new target at `best_rank`.

    Under Version 1 (and `None` for legacy recordings), any permitted present target at
    `best_rank` sets `present_target_keeps=True` (keeping it is the only right answer
    regardless of distance or health).

    Under versions 2 and 3 (`crates/eq-client-agent/src/heuristic.rs::opponent` and `focus.rs`),
    the `MainTank` makes one exception when `tank_focus` is supplied: if no other group member
    is being hit (2 s quiet, ignoring shield returns only in version 3), no helper hits the current
    target, and one or more eligible `best_rank` opponents with remembered helper swings (< 5 s)
    have known HP more than `hp_eps` points below the tank's current target's known HP, then
    `present_target_keeps=False` and those helper opponents are narrowed by HP (+hp_eps),
    distance (+dist_eps), and lowest `(spawn_id, revision)` (without the melee-reach filter).

    For choosing a new target among `best_rank` candidates, narrow sequentially so list order
    never matters:
      1. Tank's creature (`tank_target_spawn_id`, if present among `best_rank`, else keep all).
      2. Creatures in melee reach (`in_melee_range == True`, if any, else keep all).
      3. Lowest known `hp_pct`: keep all within `min_hp + hp_eps` inclusive (unknown drops if
         any known exists; if all unknown, keep all).
      4. Nearest finite distance: keep all within `min_dist + dist_eps` inclusive.
      5. Lowest `(spawn_id, revision)` picks `anchor_slot`; `tie_slots` is all candidates left
         before step 5.
    """
    rule_ver = validate_target_tie_rule_version(target_tie_rule_version)
    # Note: `heuristic.rs`'s `Rank::Committed` branch for a confirmed assist (`AssistSelection`)
    # is intentionally not modeled in Python because no camp plan produces a confirmed assist
    # so far.
    role = current_role(obs)
    cur_key = None if obs.target is None else (obs.target.spawn_id, obs.target.revision)
    cur_slot: int | None = None
    for j, actor in enumerate(ordered_entities):
        if cur_key is not None and (actor.spawn_id, actor.revision) == cur_key:
            cur_slot = j
            break

    if role is None:
        return TargetTieSet(
            role=None,
            best_rank=None,
            anchor_slot=None,
            tie_slots=(),
            current_target_slot=cur_slot,
            present_target_keeps=False,
            eligible_ranks={},
        )

    self_pos = obs.self_state.pos
    solo_fight = role == "Solo" and obs.goal.kind == "HoldCamp" and obs.self_state.auto_attack_on
    eligible_ranks: dict[int, int] = {}
    for j, actor in enumerate(ordered_entities):
        if is_eligible_opponent(obs, actor):
            committed = solo_fight and cur_slot == j and actor.in_melee_range
            eligible_ranks[j] = opponent_priority_rank(
                actor, role, self_pos, solo_committed=committed
            )

    if not eligible_ranks:
        return TargetTieSet(
            role=role,
            best_rank=None,
            anchor_slot=None,
            tie_slots=(),
            current_target_slot=cur_slot,
            present_target_keeps=False,
            eligible_ranks={},
        )

    best_rank = min(eligible_ranks.values())
    present_keeps = cur_slot is not None and eligible_ranks.get(cur_slot) == best_rank
    cands = [j for j, rank in eligible_ranks.items() if rank == best_rank]

    # MainTank rejoin: leave a kept best-rank target when fighting alone and a helper's
    # same-rank opponent has known health strictly more than `hp_eps` points lower.
    if (
        rule_ver >= 2
        and role == "MainTank"
        and tank_focus is not None
        and present_keeps
        and cur_slot is not None
    ):
        cur_actor = ordered_entities[cur_slot]
        cur_hp = cur_actor.hp_pct
        if cur_hp is not None and tank_focus.can_rejoin(
            obs, (int(cur_actor.spawn_id), int(cur_actor.revision)), count_shields=rule_ver == 2
        ):
            rejoin_cands = [
                j
                for j in cands
                if tank_focus.helped(
                    (int(ordered_entities[j].spawn_id), int(ordered_entities[j].revision))
                )
                and ordered_entities[j].hp_pct is not None
                and int(ordered_entities[j].hp_pct) + hp_eps < int(cur_hp)
            ]
            narrowed_rejoin = _narrow_by_health_and_distance(
                ordered_entities,
                rejoin_cands,
                hp_eps=hp_eps,
                dist_eps=dist_eps,
                require_finite_distance=True,
            )
            if narrowed_rejoin is not None:
                anchor_slot, tie_slots = narrowed_rejoin
                return TargetTieSet(
                    role=role,
                    best_rank=best_rank,
                    anchor_slot=anchor_slot,
                    tie_slots=tie_slots,
                    current_target_slot=cur_slot,
                    present_target_keeps=False,
                    eligible_ranks=eligible_ranks,
                )

    # Step 1: Tank's creature (explicit override or helper-observable `tank_choice_from_obs`).
    eff_tank_id = (
        tank_target_spawn_id
        if tank_target_spawn_id is not None
        else tank_choice_from_obs(obs, ordered_entities)
    )
    if eff_tank_id is not None:
        tank_cands = [j for j in cands if ordered_entities[j].spawn_id == eff_tank_id]
        if tank_cands:
            cands = tank_cands

    # Step 2: Creatures in melee reach before those out of reach.
    in_reach = [j for j in cands if ordered_entities[j].in_melee_range]
    if in_reach:
        cands = in_reach

    # Steps 3–5: Lowest known HP (+hp_eps), nearest finite distance (+dist_eps), lowest ID.
    narrowed = _narrow_by_health_and_distance(
        ordered_entities,
        cands,
        hp_eps=hp_eps,
        dist_eps=dist_eps,
        require_finite_distance=False,
    )
    assert narrowed is not None
    anchor_slot, tie_slots = narrowed
    return TargetTieSet(
        role=role,
        best_rank=best_rank,
        anchor_slot=anchor_slot,
        tie_slots=tie_slots,
        current_target_slot=cur_slot,
        present_target_keeps=present_keeps,
        eligible_ranks=eligible_ranks,
    )


def predict_rule_target_ptr(
    tie_set: TargetTieSet,
    target_ptr_mask: np.ndarray | None = None,
    *,
    assist_slot: int = -1,
) -> int:
    """Return the single-tick target pointer prescribed by `heuristic.rs`.

    Mirrors `heuristic.rs::opponent` (`compute_target_tie_set`) and its `AssistMember` fallback
    (`Target::Assist` when no eligible opponent is visible yet).
    """
    if tie_set.present_target_keeps:
        return TARGET_PTR_NO_CHANGE
    if tie_set.best_rank is None or tie_set.anchor_slot is None:
        if assist_slot >= 0:
            ptr = TARGET_PTR_ASSIST_OFFSET + assist_slot
            if target_ptr_mask is None or (
                ptr < len(target_ptr_mask) and bool(target_ptr_mask[ptr])
            ):
                return ptr
        return TARGET_PTR_NO_CHANGE
    ptr = TARGET_PTR_ENTITY_OFFSET + tie_set.anchor_slot
    if target_ptr_mask is not None and (
        ptr >= len(target_ptr_mask) or not bool(target_ptr_mask[ptr])
    ):
        return TARGET_PTR_NO_CHANGE
    return ptr


def rule_picks_outside_entities(
    obs: AgentObservation,
    ordered_entities: Sequence[ActorObs],
    *,
    visible_tie_set: TargetTieSet | None = None,
    tank_target_spawn_id: int | None = None,
    dist_eps: float = TARGET_TIE_DISTANCE_EPS,
    hp_eps: int = TARGET_TIE_HP_EPS,
    target_tie_rule_version: int | None = None,
    tank_focus: TankFocus | None = None,
) -> bool:
    """Return True if `heuristic.rs` over full `obs.nearby` picks beyond `ordered_entities`.

    Observations with more creatures than the model's `MAX_NEARBY_ACTORS` (24) entity list can
    cause `heuristic.rs::opponent` to select an opponent the model cannot observe. Such ticks
    must be omitted from target loss and targeting grading.
    """
    rule_ver = validate_target_tie_rule_version(target_tie_rule_version)
    visible_keys = {(a.spawn_id, a.revision) for a in ordered_entities}
    seen = set(visible_keys)
    extras: list[ActorObs] = []
    for actor in obs.nearby:
        key = (actor.spawn_id, actor.revision)
        if key not in seen:
            seen.add(key)
            extras.append(actor)
    if obs.target is not None:
        tkey = (obs.target.spawn_id, obs.target.revision)
        if tkey not in seen:
            seen.add(tkey)
            extras.append(obs.target)
    if not extras:
        return False

    vis_count = len(ordered_entities)
    vis_tie = (
        visible_tie_set
        if visible_tie_set is not None
        else compute_target_tie_set(
            obs,
            ordered_entities,
            tank_target_spawn_id=tank_target_spawn_id,
            dist_eps=dist_eps,
            hp_eps=hp_eps,
            target_tie_rule_version=rule_ver,
            tank_focus=tank_focus,
        )
    )
    full_actors = [*ordered_entities, *extras]
    full_tie = compute_target_tie_set(
        obs,
        full_actors,
        tank_target_spawn_id=tank_target_spawn_id,
        dist_eps=dist_eps,
        hp_eps=hp_eps,
        target_tie_rule_version=rule_ver,
        tank_focus=tank_focus,
    )
    if full_tie.present_target_keeps:
        return full_tie.current_target_slot is None or full_tie.current_target_slot >= vis_count
    if vis_tie.present_target_keeps or full_tie.best_rank != vis_tie.best_rank:
        return True
    if full_tie.anchor_slot is None:
        return False
    return full_tie.anchor_slot >= vis_count or full_tie.anchor_slot != vis_tie.anchor_slot


def is_in_fight(obs: AgentObservation, ordered_entities: Sequence[ActorObs]) -> bool:
    """Return True while auto-attack is on or any living NPC is hitting the agent or its group."""
    if obs.self_state.auto_attack_on:
        return True
    return any(
        a.kind == "Npc"
        and a.posture != "Dead"
        and (a.is_hitting_me or a.hitting_group_member is not None)
        for a in ordered_entities
    )


def helper_sees_fight(obs: AgentObservation, ordered_entities: Sequence[ActorObs]) -> bool:
    """Return True once a helper can observe the fight from blows or aggro on itself/group."""
    if any(
        a.kind == "Npc"
        and a.posture != "Dead"
        and (a.is_hitting_me or a.hitting_group_member is not None)
        for a in ordered_entities
    ):
        return True
    goal = obs.goal
    if goal.kind == "AssistMember" and goal.member_spawn_id is not None:
        tank_id = goal.member_spawn_id
        return any(
            ev.kind == "CombatHit"
            and ev.is_melee
            and ev.attacker_id == tank_id
            and ev.defender_id is not None
            for ev in obs.events
        )
    return False


def build_target_training_supervision(
    obs: AgentObservation,
    ordered_entities: Sequence[ActorObs],
    gt_ptr: int,
    *,
    tank_target_spawn_id: int | None = None,
    dist_eps: float = TARGET_TIE_DISTANCE_EPS,
    hp_eps: int = TARGET_TIE_HP_EPS,
    target_tie_rule_version: int | None = None,
    tank_focus: TankFocus | None = None,
) -> TargetSupervision:
    """Compute multi-positive target supervision mask, suppression flags, and stay diagnostics.

    - Recorded labels are never rewritten: `gt_ptr` is always preserved inside `positive_mask`
      when valid.
    - Keeping a permitted present target of `best_rank` (`NoChange`) is supervised and graded
      normally as the only right answer regardless of distance or HP (except under versions 2 and 3
      when `TankFocus` allows the `MainTank` to rejoin a helper on a weaker same-rank target).
    - When choosing a new target (`gt_ptr` selects an opponent in `tie_set.tie_slots` while no
      present target of `best_rank` is kept), every opponent in `tie_slots` is marked positive
      so training never forces memorization of arbitrary lowest-ID tie-breaks.
    - On older recordings where `present_target_keeps` is True yet `gt_ptr` selects another
      creature or requests an `Assist`, target loss is suppressed while keeping other heads
      intact (`Clear` stays supervised): switches between two members of `tie_slots` set
      `flipped_between_equals=True`, and all other switches/`Assist` away from a kept target
      set `legacy_switch_from_kept=True`.
    - On older recordings where a recorded `Select` chooses an opponent outside `tie_slots`
      (`outside_tie_set=True`), target loss is suppressed so the old rule is never taught.
    - When `obs.nearby` overflows the model's entity list and the rule picks an unobserved
      creature (`outside_entity_list=True`), target loss is suppressed and the tick is omitted
      from grading.
    """
    rule_ver = validate_target_tie_rule_version(target_tie_rule_version)
    tie_set = compute_target_tie_set(
        obs,
        ordered_entities,
        tank_target_spawn_id=tank_target_spawn_id,
        dist_eps=dist_eps,
        hp_eps=hp_eps,
        target_tie_rule_version=rule_ver,
        tank_focus=tank_focus,
    )
    outside_list = rule_picks_outside_entities(
        obs,
        ordered_entities,
        visible_tie_set=tie_set,
        tank_target_spawn_id=tank_target_spawn_id,
        dist_eps=dist_eps,
        hp_eps=hp_eps,
        target_tie_rule_version=rule_ver,
        tank_focus=tank_focus,
    )
    post_gap_uncertain = (
        rule_ver >= 2 and tank_focus is not None and tank_focus.is_post_gap_uncertain(obs)
    )
    ungradable = outside_list or post_gap_uncertain
    pos = np.zeros(TARGET_PTR_DIM, dtype=np.bool_)
    if gt_ptr < 0 or gt_ptr >= TARGET_PTR_DIM:
        return TargetSupervision(
            positive_mask=pos,
            suppress_target_loss=ungradable,
            flipped_between_equals=False,
            legacy_switch_from_kept=False,
            outside_tie_set=False,
            outside_entity_list=outside_list,
            stay_best_rank_outside_tie=False,
            stay_worse_rank=False,
            tie_set=tie_set,
            post_gap_focus_uncertain=post_gap_uncertain,
        )

    if gt_ptr < TARGET_PTR_ENTITY_OFFSET:
        pos[gt_ptr] = True
        cur_slot = tie_set.current_target_slot
        cur_rank = None if cur_slot is None else tie_set.eligible_ranks.get(cur_slot)
        is_assist = TARGET_PTR_ASSIST_OFFSET <= gt_ptr < TARGET_PTR_ENTITY_OFFSET
        legacy_assist_from_kept = (not ungradable) and is_assist and tie_set.present_target_keeps
        stay_best_outside = (
            (not ungradable)
            and gt_ptr == TARGET_PTR_NO_CHANGE
            and cur_slot is not None
            and tie_set.best_rank is not None
            and cur_rank == tie_set.best_rank
            and cur_slot not in tie_set.tie_slots
        )
        stay_worse = (
            (not ungradable)
            and gt_ptr == TARGET_PTR_NO_CHANGE
            and cur_slot is not None
            and tie_set.best_rank is not None
            and (cur_rank is None or cur_rank > tie_set.best_rank)
        )
        return TargetSupervision(
            positive_mask=pos,
            suppress_target_loss=ungradable or legacy_assist_from_kept,
            flipped_between_equals=False,
            legacy_switch_from_kept=legacy_assist_from_kept,
            outside_tie_set=False,
            outside_entity_list=outside_list,
            stay_best_rank_outside_tie=stay_best_outside,
            stay_worse_rank=stay_worse,
            tie_set=tie_set,
            post_gap_focus_uncertain=post_gap_uncertain,
        )

    gt_slot = gt_ptr - TARGET_PTR_ENTITY_OFFSET
    switching_from_kept = (
        tie_set.present_target_keeps
        and tie_set.current_target_slot is not None
        and tie_set.current_target_slot != gt_slot
    )
    if gt_slot in tie_set.tie_slots:
        for slot in tie_set.tie_slots:
            pos[TARGET_PTR_ENTITY_OFFSET + slot] = True
        flipped_between_equals = (
            (not ungradable)
            and switching_from_kept
            and tie_set.current_target_slot in tie_set.tie_slots
        )
        legacy_switch_from_kept = (
            (not ungradable) and switching_from_kept and not flipped_between_equals
        )
        return TargetSupervision(
            positive_mask=pos,
            suppress_target_loss=ungradable or switching_from_kept,
            flipped_between_equals=flipped_between_equals,
            legacy_switch_from_kept=legacy_switch_from_kept,
            outside_tie_set=False,
            outside_entity_list=outside_list,
            stay_best_rank_outside_tie=False,
            stay_worse_rank=False,
            tie_set=tie_set,
            post_gap_focus_uncertain=post_gap_uncertain,
        )

    pos[gt_ptr] = True
    outside_tie = (not ungradable) and (not switching_from_kept)
    legacy_kept = (not ungradable) and switching_from_kept
    return TargetSupervision(
        positive_mask=pos,
        suppress_target_loss=True,
        flipped_between_equals=False,
        legacy_switch_from_kept=legacy_kept,
        outside_tie_set=outside_tie,
        outside_entity_list=outside_list,
        stay_best_rank_outside_tie=False,
        stay_worse_rank=False,
        tie_set=tie_set,
        post_gap_focus_uncertain=post_gap_uncertain,
    )


def assist_goal_group_slot(obs: AgentObservation, ordered_group: Sequence[GroupMemberObs]) -> int:
    """Return the `ordered_group` index (`0..5`) of an `AssistMember` goal, or `-1`."""
    if (
        obs.goal.kind != "AssistMember"
        or obs.goal.member_spawn_id is None
        or obs.goal.member_revision is None
    ):
        return -1
    for i, member in enumerate(ordered_group):
        if (
            member.spawn_id == obs.goal.member_spawn_id
            and member.revision == obs.goal.member_revision
        ):
            return i
    return -1


def resolve_tank_entity_slot(
    ordered_entities: Sequence[ActorObs],
    tank_target_spawn_id: int | None,
) -> int:
    """Find the `ordered_entities` slot of the tank's live target by `spawn_id`, or `-1`.

    Matching by `spawn_id` (across living NPCs) handles per-client spawn revision counters
    in multi-character group recordings.
    """
    if tank_target_spawn_id is None:
        return -1
    for j, actor in enumerate(ordered_entities):
        if (
            actor.kind == "Npc"
            and actor.posture != "Dead"
            and actor.spawn_id == tank_target_spawn_id
        ):
            return j
    return -1


def build_tank_target_timeline(
    frames: Sequence[TrajectoryFrame],
    shared_clock_ms: Mapping[int, int],
) -> tuple[list[int], list[int | None]]:
    """Extract sorted `(times_ms, spawn_ids)` of live `MainTank` targets on the shared clock."""
    samples: list[tuple[int, int | None]] = []
    for idx, frame in enumerate(frames):
        if current_role(frame.obs) != "MainTank":
            continue
        clk = shared_clock_ms.get(idx)
        if clk is None:
            continue
        tgt = frame.obs.target
        spawn_id = (
            int(tgt.spawn_id)
            if tgt is not None and tgt.kind == "Npc" and tgt.posture != "Dead"
            else None
        )
        samples.append((int(clk), spawn_id))
    samples.sort(key=lambda item: item[0])
    return ([s[0] for s in samples], [s[1] for s in samples])


def lookup_tank_target_spawn_id(
    tank_times_ms: Sequence[int],
    tank_spawn_ids: Sequence[int | None],
    clk_ms: int,
    *,
    max_delta_ms: int = TANK_TARGET_SYNC_MAX_DELTA_MS,
) -> int | None:
    """Return the `MainTank`'s live target `spawn_id` nearest `clk_ms` within `max_delta_ms`."""
    if not tank_times_ms:
        return None
    pos = bisect.bisect_left(tank_times_ms, clk_ms)
    best_idx: int | None = None
    best_delta: int | None = None
    # Prefer the earlier sample on exact tie so lookup never peeks ahead unnecessarily.
    for cand in (pos - 1, pos):
        if 0 <= cand < len(tank_times_ms):
            delta = abs(tank_times_ms[cand] - clk_ms)
            if delta <= max_delta_ms and (best_delta is None or delta < best_delta):
                best_delta = delta
                best_idx = cand
    if best_idx is None:
        return None
    return tank_spawn_ids[best_idx]


def _match_switch_ticks(
    gt_ticks: Sequence[int],
    pred_ticks: Sequence[int],
    *,
    tolerance_ticks: int = DEFAULT_TARGET_SWITCH_TOLERANCE_TICKS,
) -> int:
    """Maximum-cardinality 1-to-1 matching of target switch ticks within `±tolerance_ticks`."""
    gt = sorted(gt_ticks)
    pr = sorted(pred_ticks)
    i = 0
    j = 0
    matched = 0
    while i < len(gt) and j < len(pr):
        diff = pr[j] - gt[i]
        if diff < -tolerance_ticks:
            j += 1
        elif diff > tolerance_ticks:
            i += 1
        else:
            matched += 1
            i += 1
            j += 1
    return matched


def _is_real_switch_away_from_kept(pr_ptr: int, cur_slot: int, tank_slot: int) -> bool:
    """Return True if `pr_ptr` genuinely leaves a kept present target `cur_slot`.

    Re-selecting `cur_slot` is not a switch away. For `Assist`, only counts as a change away
    when the tank's creature is known (`tank_slot >= 0`) and differs from `cur_slot`.
    """
    if pr_ptr == TARGET_PTR_NO_CHANGE:
        return False
    if pr_ptr == TARGET_PTR_CLEAR:
        return True
    if pr_ptr >= TARGET_PTR_ENTITY_OFFSET:
        return (pr_ptr - TARGET_PTR_ENTITY_OFFSET) != cur_slot
    return tank_slot >= 0 and tank_slot != cur_slot


def _is_real_target_switch(pr_ptr: int, cur_slot: int) -> bool:
    """Return True if `pr_ptr` changes the target (ignoring `NoChange` and re-selecting self)."""
    if pr_ptr == TARGET_PTR_NO_CHANGE:
        return False
    if pr_ptr >= TARGET_PTR_ENTITY_OFFSET:
        return (pr_ptr - TARGET_PTR_ENTITY_OFFSET) != cur_slot
    return True


def build_rule_target_predictions(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
) -> list[EpisodeActionPredictions] | None:
    """Build tick-by-tick `compute_target_tie_set` rule predictions aligned to `ep_preds`."""
    if not episodes or all(ep.target_rule_ptr is None for ep in episodes):
        return None
    from eq_agent_trainer.train_bc import EpisodeActionPredictions as PredsCls

    out: list[EpisodeActionPredictions] = []
    for ep, m_pred in zip(episodes, ep_preds, strict=True):
        dst = PredsCls.empty(ep.length)
        dst.filled[:] = m_pred.filled
        dst.ptr_valid[:] = m_pred.ptr_valid
        if ep.target_rule_ptr is not None:
            dst.ptr_pred[:] = ep.target_rule_ptr
        out.append(dst)
    return out


def _compute_slice_metrics(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
    *,
    role_filter: set[int] | None,
    switch_tolerance_ticks: int = DEFAULT_TARGET_SWITCH_TOLERANCE_TICKS,
    min_fighting_seconds: float = MIN_NEEDLESS_SWITCH_FIGHTING_SECONDS,
) -> TargetGameplaySliceMetrics:
    wrong_rank = 0
    wrong_rank_graded = 0
    clear_tp = 0
    clear_sup = 0
    tie_tp = 0
    tie_sup = 0
    missed = 0
    graded_switches = 0
    needless = 0
    fighting_ticks = 0
    fighting_ms = 0
    suppressed_flips = 0
    suppressed_legacy_kept = 0
    suppressed_outside_tie = 0
    unobservable_ticks = 0
    stay_best_outside = 0
    stay_worse = 0
    helper_hits = 0
    helper_total = 0
    helper_stay_hits = 0
    helper_stay_total = 0
    assist_direct_tp = 0
    assist_direct_sup = 0

    for ep, pred in zip(episodes, ep_preds, strict=True):
        if (
            ep.target_positive_mask is None
            or ep.target_loss_suppressed is None
            or ep.target_entity_rank is None
            or ep.target_best_rank is None
            or ep.target_tie_size is None
            or ep.target_role_code is None
            or ep.target_current_entity_slot is None
            or ep.target_tank_entity_slot is None
            or ep.target_tank_assist_slot is None
        ):
            continue

        # Split at internal recurrent_reset ticks so ±5-tick switch matching never crosses resets.
        boundaries = [0]
        for t in range(1, ep.length):
            if bool(ep.recurrent_reset[t]):
                boundaries.append(t)
        boundaries.append(ep.length)

        for seg_start, seg_end in zip(boundaries, boundaries[1:], strict=False):
            gt_switch_ticks: list[int] = []
            pr_switch_ticks: list[int] = []

            for t in range(seg_start, seg_end):
                if not pred.ptr_valid[t]:
                    continue
                rc = int(ep.target_role_code[t])
                if role_filter is not None and rc not in role_filter:
                    continue
                if ep.target_outside_entity_list is not None and bool(
                    ep.target_outside_entity_list[t]
                ):
                    unobservable_ticks += 1
                    continue
                if ep.target_post_gap_focus_uncertain is not None and bool(
                    ep.target_post_gap_focus_uncertain[t]
                ):
                    continue

                if ep.target_stay_best_outside_tie is not None and bool(
                    ep.target_stay_best_outside_tie[t]
                ):
                    stay_best_outside += 1
                if ep.target_stay_worse_rank is not None and bool(ep.target_stay_worse_rank[t]):
                    stay_worse += 1

                gt_ptr = int(ep.target_ptr[t])
                pr_ptr = int(pred.ptr_pred[t])
                best_rank = int(ep.target_best_rank[t])
                cur_slot = int(ep.target_current_entity_slot[t])
                tank_slot = int(ep.target_tank_entity_slot[t])
                assist_slot = int(ep.target_tank_assist_slot[t])
                rule_anchor_slot = (
                    int(ep.target_rule_anchor_slot[t])
                    if ep.target_rule_anchor_slot is not None
                    else -1
                )

                in_fight = ep.target_in_fight is not None and bool(ep.target_in_fight[t])
                if in_fight:
                    fighting_ticks += 1
                    if ep.target_tick_dt_ms is not None:
                        fighting_ms += int(ep.target_tick_dt_ms[t])

                is_equal_flip = (
                    bool(ep.target_equal_flip[t]) if ep.target_equal_flip is not None else False
                )
                is_legacy_kept = (
                    bool(ep.target_legacy_kept_switch[t])
                    if ep.target_legacy_kept_switch is not None
                    else False
                )
                is_outside_tie = (
                    bool(ep.target_outside_tie_set[t])
                    if ep.target_outside_tie_set is not None
                    else False
                )
                is_kept_suppressed = is_equal_flip or is_legacy_kept
                is_switch_suppressed = (
                    is_kept_suppressed or is_outside_tie or bool(ep.target_loss_suppressed[t])
                )
                if is_equal_flip:
                    suppressed_flips += 1
                elif is_legacy_kept:
                    suppressed_legacy_kept += 1
                elif is_outside_tie:
                    suppressed_outside_tie += 1

                present_keeps = (
                    bool(ep.target_present_keeps[t])
                    if ep.target_present_keeps is not None
                    else (
                        cur_slot >= 0
                        and best_rank >= 0
                        and int(ep.target_entity_rank[t, cur_slot]) == best_rank
                    )
                )

                # 1. Wrong priority rank (strictly worse rank or ineligible entity pick).
                if pr_ptr >= TARGET_PTR_ENTITY_OFFSET and best_rank >= 0:
                    wrong_rank_graded += 1
                    slot = pr_ptr - TARGET_PTR_ENTITY_OFFSET
                    pr_rank = int(ep.target_entity_rank[t, slot])
                    if pr_rank < 0 or pr_rank > best_rank:
                        wrong_rank += 1

                # 2. Clear vs tied multi-target new-target Select choices, graded against the
                # rule's anchor/tie set (not against an old-rule recording).
                is_multi = ep.multi_target_choice is not None and bool(ep.multi_target_choice[t])
                if (
                    is_multi
                    and not present_keeps
                    and rule_anchor_slot >= 0
                    and gt_ptr >= TARGET_PTR_ENTITY_OFFSET
                ):
                    tie_sz = int(ep.target_tie_size[t])
                    if tie_sz <= 1:
                        clear_sup += 1
                        if pr_ptr == TARGET_PTR_ENTITY_OFFSET + rule_anchor_slot:
                            clear_tp += 1
                    else:
                        tie_sup += 1
                        tie_mask = (
                            ep.target_rule_tie_mask
                            if ep.target_rule_tie_mask is not None
                            else ep.target_positive_mask
                        )
                        if bool(tie_mask[t, pr_ptr]):
                            tie_tp += 1

                # 3. Missed switches (±tolerance_ticks): recorded Select/Assist switch events
                # (excluding kept-target switches and recorded switches outside the tie set),
                # matched against real predicted switches and compared against the tick-by-tick
                # `compute_target_tie_set` rule baseline.
                if gt_ptr > TARGET_PTR_CLEAR and not is_switch_suppressed:
                    gt_switch_ticks.append(t)

                # Only a switch the rule itself allows on that tick answers a recorded one:
                # a member of the tie set, or `Assist` while no runner is there. `Clear`,
                # `Assist` instead of a runner, or a worse creature leaves it missed.
                if _is_real_target_switch(pr_ptr, cur_slot) and (
                    bool(ep.target_rule_tie_mask[t, pr_ptr])
                    if ep.target_rule_tie_mask is not None and pr_ptr >= TARGET_PTR_ENTITY_OFFSET
                    else pr_ptr != TARGET_PTR_CLEAR and best_rank != 0
                ):
                    pr_switch_ticks.append(t)

                if (
                    in_fight
                    and gt_ptr != TARGET_PTR_CLEAR
                    and present_keeps
                    and _is_real_switch_away_from_kept(pr_ptr, cur_slot, tank_slot)
                ):
                    needless += 1

                # 4. Helpers on tank's creature: count a new choice only when the helper's own
                # rule puts it on the tank's creature (`rule_anchor_slot == tank_slot`), keeping
                # stay ticks separate so a model that never acts cannot pass by staying.
                if (
                    rc == ROLE_CODE_MELEE_DPS
                    and assist_slot >= 0
                    and gt_ptr == TARGET_PTR_ASSIST_OFFSET + assist_slot
                    and not is_kept_suppressed
                ):
                    assist_direct_sup += 1
                    if pr_ptr == gt_ptr or (
                        tank_slot >= 0 and pr_ptr == TARGET_PTR_ENTITY_OFFSET + tank_slot
                    ):
                        assist_direct_tp += 1

                sees_fight = (
                    bool(ep.target_helper_sees_fight[t])
                    if ep.target_helper_sees_fight is not None
                    else True
                )
                tank_at_best_rank = (
                    tank_slot >= 0
                    and best_rank >= 0
                    and int(ep.target_entity_rank[t, tank_slot]) == best_rank
                )
                if rc == ROLE_CODE_MELEE_DPS and tank_at_best_rank and sees_fight:
                    if (
                        not present_keeps
                        and rule_anchor_slot == tank_slot
                        and gt_ptr > TARGET_PTR_NO_CHANGE
                        and gt_ptr != TARGET_PTR_CLEAR
                    ):
                        helper_total += 1
                        on_tank = pr_ptr == TARGET_PTR_ENTITY_OFFSET + tank_slot or (
                            assist_slot >= 0 and pr_ptr == TARGET_PTR_ASSIST_OFFSET + assist_slot
                        )
                        if on_tank:
                            helper_hits += 1
                    elif present_keeps and cur_slot == tank_slot:
                        helper_stay_total += 1
                        if (
                            pr_ptr == TARGET_PTR_NO_CHANGE
                            or pr_ptr == TARGET_PTR_ENTITY_OFFSET + tank_slot
                            or (
                                assist_slot >= 0
                                and pr_ptr == TARGET_PTR_ASSIST_OFFSET + assist_slot
                            )
                        ):
                            helper_stay_hits += 1

            graded_switches += len(gt_switch_ticks)
            matched_switches = _match_switch_ticks(
                gt_switch_ticks, pr_switch_ticks, tolerance_ticks=switch_tolerance_ticks
            )
            missed += len(gt_switch_ticks) - matched_switches

    fighting_seconds = fighting_ms / 1000.0
    needless_per_hr = (
        needless / (fighting_seconds / 3600.0)
        if fighting_seconds >= min_fighting_seconds and fighting_seconds > 0.0
        else None
    )
    return TargetGameplaySliceMetrics(
        wrong_rank_count=wrong_rank,
        wrong_rank_graded=wrong_rank_graded,
        clear_choice_tp=clear_tp,
        clear_choice_support=clear_sup,
        clear_choice_recall=(clear_tp / clear_sup if clear_sup > 0 else None),
        tie_choice_tp=tie_tp,
        tie_choice_support=tie_sup,
        tie_choice_recall=(tie_tp / tie_sup if tie_sup > 0 else None),
        missed_switches=missed,
        graded_switches=graded_switches,
        needless_switches=needless,
        fighting_ticks=fighting_ticks,
        fighting_seconds=round(fighting_seconds, 2),
        needless_switches_per_fighting_hour=needless_per_hr,
        suppressed_equal_flips=suppressed_flips,
        suppressed_legacy_kept_switches=suppressed_legacy_kept,
        suppressed_outside_tie_choices=suppressed_outside_tie,
        unobservable_target_ticks=unobservable_ticks,
        stay_best_rank_outside_tie_steps=stay_best_outside,
        stay_worse_rank_steps=stay_worse,
        helpers_on_tank_target_hits=helper_hits,
        helpers_on_tank_target_total=helper_total,
        helpers_on_tank_target_rate=(helper_hits / helper_total if helper_total > 0 else None),
        helpers_on_tank_stay_hits=helper_stay_hits,
        helpers_on_tank_stay_total=helper_stay_total,
        assist_or_tank_direct_tp=assist_direct_tp,
        assist_or_tank_direct_support=assist_direct_sup,
        assist_or_tank_direct_rate=(
            assist_direct_tp / assist_direct_sup if assist_direct_sup > 0 else None
        ),
    )


def evaluate_target_quality_bars(
    candidate: TargetGameplaySliceMetrics,
    *,
    helpers: TargetGameplaySliceMetrics,
    baseline: TargetGameplaySliceMetrics | None = None,
    bars: TargetQualityBars = DEFAULT_TARGET_QUALITY_BARS,
) -> dict[str, bool | None]:
    """Evaluate all pre-registered targeting acceptance bars (`None` if no support).

    `passed_all` is `True` only when every single bar has a result and passes, `False` if any
    evaluated bar fails, and `None` when no bar failed yet at least one bar lacks data.
    """
    wrong_rank_ok = (
        None
        if candidate.wrong_rank_graded == 0
        else (candidate.wrong_rank_count <= bars.max_wrong_rank)
    )
    clear_ok = (
        None
        if candidate.clear_choice_recall is None
        else (candidate.clear_choice_recall >= bars.min_clear_choice_recall)
    )
    helpers_ok = (
        None
        if helpers.helpers_on_tank_target_rate is None
        else (helpers.helpers_on_tank_target_rate >= bars.min_helpers_on_tank_target)
    )
    missed_ok = (
        None
        if baseline is None or candidate.graded_switches == 0
        else (
            candidate.missed_switches
            <= baseline.missed_switches + bars.max_missed_switches_over_rules
        )
    )
    needless_ok = (
        None
        if (
            candidate.fighting_seconds < bars.min_fighting_seconds_for_needless_switches
            or candidate.needless_switches_per_fighting_hour is None
        )
        else (
            candidate.needless_switches_per_fighting_hour
            <= bars.max_needless_switches_per_fighting_hour
        )
    )
    checks: dict[str, bool | None] = {
        "wrong_rank": wrong_rank_ok,
        "clear_choices": clear_ok,
        "helpers_on_tank_target": helpers_ok,
        "missed_switches": missed_ok,
        "needless_switches": needless_ok,
    }
    vals = tuple(checks.values())
    if any(v is False for v in vals):
        checks["passed_all"] = False
    elif all(v is True for v in vals):
        checks["passed_all"] = True
    else:
        checks["passed_all"] = None
    return checks


def compute_gameplay_target_metrics(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
    *,
    baseline_preds: Sequence[EpisodeActionPredictions] | None = None,
    bars: TargetQualityBars = DEFAULT_TARGET_QUALITY_BARS,
) -> TargetGameplayReport:
    """Compute gameplay-graded targeting metrics split by role and check acceptance bars.

    When `baseline_preds` is omitted, missed switches are compared against the tick-by-tick
    `compute_target_tie_set` rule (`ep.target_rule_ptr`).
    """
    if len(episodes) != len(ep_preds):
        raise ValueError("episodes and ep_preds must have identical lengths")
    min_fight = bars.min_fighting_seconds_for_needless_switches
    all_slice = _compute_slice_metrics(
        episodes, ep_preds, role_filter=None, min_fighting_seconds=min_fight
    )
    tank_slice = _compute_slice_metrics(
        episodes, ep_preds, role_filter={ROLE_CODE_MAIN_TANK}, min_fighting_seconds=min_fight
    )
    helper_slice = _compute_slice_metrics(
        episodes, ep_preds, role_filter={ROLE_CODE_MELEE_DPS}, min_fighting_seconds=min_fight
    )

    eff_baseline = (
        baseline_preds
        if baseline_preds is not None
        else build_rule_target_predictions(episodes, ep_preds)
    )
    base_all: TargetGameplaySliceMetrics | None = None
    if eff_baseline is not None:
        base_all = _compute_slice_metrics(
            episodes, eff_baseline, role_filter=None, min_fighting_seconds=min_fight
        )

    bars_passed = evaluate_target_quality_bars(
        all_slice, helpers=helper_slice, baseline=base_all, bars=bars
    )
    return TargetGameplayReport(
        all=all_slice,
        main_tank=tank_slice,
        helpers=helper_slice,
        bars=bars,
        bars_passed=bars_passed,
    )
