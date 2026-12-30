"""Canonical targeting priority ranks, non-transitive anchor tie sets, and gameplay bars.

Mirrors the Rust heuristic priority rules in `crates/eq-client-agent/src/heuristic.rs`
and `crates/eq-client-agent/src/goal/chase.rs` as plain-value functions so BC training
loss and offline evaluation share one source of truth.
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
    TARGET_PTR_DIM,
    TARGET_PTR_ENTITY_OFFSET,
    TARGET_PTR_NO_CHANGE,
)

if TYPE_CHECKING:
    from eq_agent_trainer.train_bc import EpisodeActionPredictions, PreparedEpisode

# Inclusive non-transitive tie thresholds measured directly against the anchor
# (the nearest eligible opponent at the best priority rank, breaking equal nearest
# distances by lowest `(spawn_id, revision)`).
TARGET_TIE_DISTANCE_EPS: float = 2.0
TARGET_TIE_HP_EPS: int = 5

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
    max_needless_switches_over_rules: int = 0

    def to_dict(self) -> dict[str, int | float]:
        return asdict(self)


DEFAULT_TARGET_QUALITY_BARS = TargetQualityBars()


@dataclass(frozen=True, slots=True)
class TargetTieSet:
    """Anchor-based non-transitive tie set at the best tactical priority rank for one tick."""

    role: str | None
    best_rank: int | None
    anchor_slot: int | None
    tie_slots: tuple[int, ...]
    current_target_slot: int | None
    eligible_ranks: dict[int, int]


@dataclass(frozen=True, slots=True)
class TargetSupervision:
    """Per-tick multi-positive target supervision mask, equal-flip flag, and stay diagnostics."""

    positive_mask: np.ndarray  # bool[TARGET_PTR_DIM]
    suppress_target_loss: bool
    flipped_between_equals: bool
    stay_best_rank_outside_tie: bool
    stay_worse_rank: bool
    tie_set: TargetTieSet


@dataclass(frozen=True, slots=True)
class TargetGameplaySliceMetrics:
    """Gameplay-graded targeting counts for one role slice (`all`, `main_tank`, or `helpers`)."""

    wrong_rank_count: int = 0
    clear_choice_tp: int = 0
    clear_choice_support: int = 0
    clear_choice_recall: float | None = None
    tie_choice_tp: int = 0
    tie_choice_support: int = 0
    tie_choice_recall: float | None = None
    missed_switches: int = 0
    needless_switches: int = 0
    suppressed_equal_flips: int = 0
    stay_best_rank_outside_tie_steps: int = 0
    stay_worse_rank_steps: int = 0
    helpers_on_tank_target_hits: int = 0
    helpers_on_tank_target_total: int = 0
    helpers_on_tank_target_rate: float | None = None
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


def _group_member_present(obs: AgentObservation, member_key: tuple[int, int]) -> bool:
    return any(
        m.spawn_id == member_key[0] and m.revision == member_key[1] for m in obs.group
    )


def current_role(obs: AgentObservation) -> str | None:
    """Return the active combat role for `obs`, matching `heuristic.rs::current_role`."""
    goal = obs.goal
    if goal.kind == "AssistMember":
        if goal.member_spawn_id is None or goal.member_revision is None:
            return None
        if not _group_member_present(obs, (goal.member_spawn_id, goal.member_revision)):
            return None
        return goal.role
    if goal.kind == "FollowMember":
        if goal.member_spawn_id is None or goal.member_revision is None:
            return None
        if not _group_member_present(obs, (goal.member_spawn_id, goal.member_revision)):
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
) -> int:
    """Return pure tactical urgency rank (`0` = highest), excluding tie-breakers."""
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
    return 1 if threatened else 2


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


def compute_target_tie_set(
    obs: AgentObservation,
    ordered_entities: Sequence[ActorObs],
    *,
    dist_eps: float = TARGET_TIE_DISTANCE_EPS,
    hp_eps: int = TARGET_TIE_HP_EPS,
) -> TargetTieSet:
    """Build the non-transitive tie set anchored to the nearest eligible opponent at best rank.

    Every candidate is compared directly to the anchor (inclusive at `dist_eps` units and
    `hp_eps` HP percentage points) so ties never chain across a crowd. Equal nearest
    distances choose the lowest `(spawn_id, revision)` as the anchor reference.
    """
    role = current_role(obs)
    cur_key = (
        None if obs.target is None else (obs.target.spawn_id, obs.target.revision)
    )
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
            eligible_ranks={},
        )

    self_pos = obs.self_state.pos
    eligible_ranks: dict[int, int] = {}
    for j, actor in enumerate(ordered_entities):
        if is_eligible_opponent(obs, actor):
            eligible_ranks[j] = opponent_priority_rank(actor, role, self_pos)

    if not eligible_ranks:
        return TargetTieSet(
            role=role,
            best_rank=None,
            anchor_slot=None,
            tie_slots=(),
            current_target_slot=cur_slot,
            eligible_ranks={},
        )

    best_rank = min(eligible_ranks.values())
    at_best = [j for j, rank in eligible_ranks.items() if rank == best_rank]
    anchor_slot = min(
        at_best,
        key=lambda j: (
            ordered_entities[j].distance
            if math.isfinite(ordered_entities[j].distance)
            else float("inf"),
            ordered_entities[j].spawn_id,
            ordered_entities[j].revision,
        ),
    )
    anchor = ordered_entities[anchor_slot]
    tie_slots = tuple(
        j
        for j in at_best
        if j == anchor_slot
        or (
            distance_within_tie(anchor.distance, ordered_entities[j].distance, dist_eps=dist_eps)
            and hp_within_tie(anchor.hp_pct, ordered_entities[j].hp_pct, hp_eps=hp_eps)
        )
    )
    return TargetTieSet(
        role=role,
        best_rank=best_rank,
        anchor_slot=anchor_slot,
        tie_slots=tie_slots,
        current_target_slot=cur_slot,
        eligible_ranks=eligible_ranks,
    )


def build_target_training_supervision(
    obs: AgentObservation,
    ordered_entities: Sequence[ActorObs],
    gt_ptr: int,
    *,
    dist_eps: float = TARGET_TIE_DISTANCE_EPS,
    hp_eps: int = TARGET_TIE_HP_EPS,
) -> TargetSupervision:
    """Compute multi-positive target supervision mask, equal-flip flag, and stay diagnostics.

    - Recorded labels are never rewritten: `gt_ptr` is always preserved inside `positive_mask`
      when valid.
    - When `gt_ptr` selects an opponent in `tie_set.tie_slots`, every opponent in `tie_slots`
      is marked positive so training never forces memorization of arbitrary tie-breaks.
    - When the current target is already in `tie_set.tie_slots` and `gt_ptr` flips to a
      different member of the same tie set, `flipped_between_equals=True` and
      `suppress_target_loss=True` zero target loss on that tick while keeping locomotion and
      combat losses intact.
    - Staying (`gt_ptr == TARGET_PTR_NO_CHANGE`) on a permitted present target at `best_rank`
      is supervised and graded normally as right regardless of distance or HP; leaving it is a
      needless switch. Diagnostic flags `stay_best_rank_outside_tie` and `stay_worse_rank`
      are recorded for auditing without suppressing loss or grading.
    """
    tie_set = compute_target_tie_set(
        obs, ordered_entities, dist_eps=dist_eps, hp_eps=hp_eps
    )
    pos = np.zeros(TARGET_PTR_DIM, dtype=np.bool_)
    if gt_ptr < 0 or gt_ptr >= TARGET_PTR_DIM:
        return TargetSupervision(
            positive_mask=pos,
            suppress_target_loss=False,
            flipped_between_equals=False,
            stay_best_rank_outside_tie=False,
            stay_worse_rank=False,
            tie_set=tie_set,
        )

    if gt_ptr < TARGET_PTR_ENTITY_OFFSET:
        pos[gt_ptr] = True
        cur_slot = tie_set.current_target_slot
        cur_rank = None if cur_slot is None else tie_set.eligible_ranks.get(cur_slot)
        stay_best_outside = (
            gt_ptr == TARGET_PTR_NO_CHANGE
            and cur_slot is not None
            and tie_set.best_rank is not None
            and cur_rank == tie_set.best_rank
            and cur_slot not in tie_set.tie_slots
        )
        stay_worse = (
            gt_ptr == TARGET_PTR_NO_CHANGE
            and cur_slot is not None
            and tie_set.best_rank is not None
            and (cur_rank is None or cur_rank > tie_set.best_rank)
        )
        return TargetSupervision(
            positive_mask=pos,
            suppress_target_loss=False,
            flipped_between_equals=False,
            stay_best_rank_outside_tie=stay_best_outside,
            stay_worse_rank=stay_worse,
            tie_set=tie_set,
        )

    gt_slot = gt_ptr - TARGET_PTR_ENTITY_OFFSET
    if gt_slot in tie_set.tie_slots:
        for slot in tie_set.tie_slots:
            pos[TARGET_PTR_ENTITY_OFFSET + slot] = True
        flipped_between_equals = (
            tie_set.current_target_slot is not None
            and tie_set.current_target_slot != gt_slot
            and tie_set.current_target_slot in tie_set.tie_slots
        )
        return TargetSupervision(
            positive_mask=pos,
            suppress_target_loss=flipped_between_equals,
            flipped_between_equals=flipped_between_equals,
            stay_best_rank_outside_tie=False,
            stay_worse_rank=False,
            tie_set=tie_set,
        )

    pos[gt_ptr] = True
    return TargetSupervision(
        positive_mask=pos,
        suppress_target_loss=False,
        flipped_between_equals=False,
        stay_best_rank_outside_tie=False,
        stay_worse_rank=False,
        tie_set=tie_set,
    )


def assist_goal_group_slot(
    obs: AgentObservation, ordered_group: Sequence[GroupMemberObs]
) -> int:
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


def _compute_slice_metrics(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
    *,
    role_filter: set[int] | None,
) -> TargetGameplaySliceMetrics:
    wrong_rank = 0
    clear_tp = 0
    clear_sup = 0
    tie_tp = 0
    tie_sup = 0
    missed = 0
    needless = 0
    suppressed_flips = 0
    stay_best_outside = 0
    stay_worse = 0
    helper_hits = 0
    helper_total = 0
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
        for t in range(ep.length):
            if not pred.ptr_valid[t]:
                continue
            rc = int(ep.target_role_code[t])
            if role_filter is not None and rc not in role_filter:
                continue

            if (
                ep.target_stay_best_outside_tie is not None
                and bool(ep.target_stay_best_outside_tie[t])
            ):
                stay_best_outside += 1
            if ep.target_stay_worse_rank is not None and bool(ep.target_stay_worse_rank[t]):
                stay_worse += 1

            gt_ptr = int(ep.target_ptr[t])
            pr_ptr = int(pred.ptr_pred[t])
            best_rank = int(ep.target_best_rank[t])
            is_equal_flip = (
                bool(ep.target_equal_flip[t])
                if ep.target_equal_flip is not None
                else bool(ep.target_loss_suppressed[t])
            )
            if is_equal_flip:
                suppressed_flips += 1

            # 1. Wrong priority rank (strictly worse rank or ineligible entity pick).
            if pr_ptr >= TARGET_PTR_ENTITY_OFFSET and best_rank >= 0:
                slot = pr_ptr - TARGET_PTR_ENTITY_OFFSET
                pr_rank = int(ep.target_entity_rank[t, slot])
                if pr_rank < 0 or pr_rank > best_rank:
                    wrong_rank += 1

            # 2. Clear vs tied multi-target Select choices.
            is_multi = ep.multi_target_choice is not None and bool(ep.multi_target_choice[t])
            if is_multi and gt_ptr >= TARGET_PTR_ENTITY_OFFSET and not is_equal_flip:
                tie_sz = int(ep.target_tie_size[t])
                if tie_sz <= 1:
                    clear_sup += 1
                    if pr_ptr == gt_ptr:
                        clear_tp += 1
                else:
                    tie_sup += 1
                    if bool(ep.target_positive_mask[t, pr_ptr]):
                        tie_tp += 1

            # 3. Missed and needless switches.
            if gt_ptr > TARGET_PTR_NO_CHANGE and not is_equal_flip:
                if pr_ptr == TARGET_PTR_NO_CHANGE:
                    missed += 1
            elif gt_ptr == TARGET_PTR_NO_CHANGE and pr_ptr != TARGET_PTR_NO_CHANGE:
                needless += 1

            # 4. Helpers on tank's creature (picking tank's target directly counts like Assist).
            tank_slot = int(ep.target_tank_entity_slot[t])
            assist_slot = int(ep.target_tank_assist_slot[t])
            cur_slot = int(ep.target_current_entity_slot[t])

            if (
                rc == ROLE_CODE_MELEE_DPS
                and assist_slot >= 0
                and gt_ptr == TARGET_PTR_ASSIST_OFFSET + assist_slot
            ):
                assist_direct_sup += 1
                if pr_ptr == gt_ptr or (
                    tank_slot >= 0 and pr_ptr == TARGET_PTR_ENTITY_OFFSET + tank_slot
                ):
                    assist_direct_tp += 1

            # Skip higher-priority runner ticks (`best_rank == 0` for MeleeDps) and ticks where
            # the tank's creature is ineligible for this helper when judging tank-target adherence.
            tank_eligible = tank_slot >= 0 and int(ep.target_entity_rank[t, tank_slot]) >= 0
            if rc == ROLE_CODE_MELEE_DPS and tank_eligible and best_rank != 0:
                helper_total += 1
                on_tank = (
                    pr_ptr == TARGET_PTR_ENTITY_OFFSET + tank_slot
                    or (assist_slot >= 0 and pr_ptr == TARGET_PTR_ASSIST_OFFSET + assist_slot)
                    or (pr_ptr == TARGET_PTR_NO_CHANGE and cur_slot == tank_slot)
                )
                if on_tank:
                    helper_hits += 1

    return TargetGameplaySliceMetrics(
        wrong_rank_count=wrong_rank,
        clear_choice_tp=clear_tp,
        clear_choice_support=clear_sup,
        clear_choice_recall=(clear_tp / clear_sup if clear_sup > 0 else None),
        tie_choice_tp=tie_tp,
        tie_choice_support=tie_sup,
        tie_choice_recall=(tie_tp / tie_sup if tie_sup > 0 else None),
        missed_switches=missed,
        needless_switches=needless,
        suppressed_equal_flips=suppressed_flips,
        stay_best_rank_outside_tie_steps=stay_best_outside,
        stay_worse_rank_steps=stay_worse,
        helpers_on_tank_target_hits=helper_hits,
        helpers_on_tank_target_total=helper_total,
        helpers_on_tank_target_rate=(helper_hits / helper_total if helper_total > 0 else None),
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
    """Evaluate all pre-registered targeting acceptance bars (`None` if no support)."""
    wrong_rank_ok = candidate.wrong_rank_count <= bars.max_wrong_rank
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
        if baseline is None
        else (
            candidate.missed_switches
            <= baseline.missed_switches + bars.max_missed_switches_over_rules
        )
    )
    needless_ok = (
        None
        if baseline is None
        else (
            candidate.needless_switches
            <= baseline.needless_switches + bars.max_needless_switches_over_rules
        )
    )
    checks = {
        "wrong_rank": wrong_rank_ok,
        "clear_choices": clear_ok,
        "helpers_on_tank_target": helpers_ok,
        "missed_switches": missed_ok,
        "needless_switches": needless_ok,
    }
    evaluated = [v for v in checks.values() if v is not None]
    checks["passed_all"] = all(evaluated) if evaluated else None
    return checks


def compute_gameplay_target_metrics(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
    *,
    baseline_preds: Sequence[EpisodeActionPredictions] | None = None,
    bars: TargetQualityBars = DEFAULT_TARGET_QUALITY_BARS,
) -> TargetGameplayReport:
    """Compute gameplay-graded targeting metrics split by role and check acceptance bars."""
    if len(episodes) != len(ep_preds):
        raise ValueError("episodes and ep_preds must have identical lengths")
    all_slice = _compute_slice_metrics(episodes, ep_preds, role_filter=None)
    tank_slice = _compute_slice_metrics(episodes, ep_preds, role_filter={ROLE_CODE_MAIN_TANK})
    helper_slice = _compute_slice_metrics(episodes, ep_preds, role_filter={ROLE_CODE_MELEE_DPS})

    base_all: TargetGameplaySliceMetrics | None = None
    if baseline_preds is not None:
        base_all = _compute_slice_metrics(episodes, baseline_preds, role_filter=None)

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
