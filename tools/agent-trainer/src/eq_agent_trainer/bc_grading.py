"""Pre-play Behavior Cloning grading: choice-only, role-split, 1-second events, and bar checks.

Complements `train_bc.py` and `targeting.py` with the pre-play gating views:
- Grades only moments with an actual choice (multi-target choices where rule ties count as
  right either way, target changes, sparse combat/ability events, and locomotion change ticks).
- Reports every action kind split by role (`all`, `main_tank`, `helpers`).
- Keeps existing ±5-tick (±0.5 s) event metrics beside new ±10-tick (±1.0 s) event metrics for
  Taunt, Kick, and other sparse events, with explicit extra share (`FP / predicted`).
- Excludes the host-driven walk back after a death (`MoveTo` / `Idle` / `Rest` until the agent
  holds its own camp again) from all grading counts.
- Reports a bar as not measurable when the run has too few events to judge it.
- Evaluates the four pre-play bars and formats side-by-side held-out vs. training-set tables.
"""

from __future__ import annotations

import math
from collections.abc import Sequence
from dataclasses import asdict, dataclass
from typing import TYPE_CHECKING, Any

import numpy as np

from eq_agent_trainer.constants import LOCOMOTION_MODES
from eq_agent_trainer.targeting import (
    ROLE_CODE_MAIN_TANK,
    ROLE_CODE_MELEE_DPS,
    TargetGameplaySliceMetrics,
    build_rule_target_predictions,
    compute_gameplay_target_metrics,
)

if TYPE_CHECKING:
    from eq_agent_trainer.train_bc import (
        ActionClassMetrics,
        EpisodeActionPredictions,
        PreparedEpisode,
    )

# Existing ±0.5 s (5-tick at 10 Hz) and pre-play ±1.0 s (10-tick at 10 Hz) event windows.
EVENT_TOLERANCE_5_TICKS: int = 5
EVENT_TOLERANCE_1S_TICKS: int = 10

# Goals under which the policy decides, also on the way back from a death.
POLICY_GOALS: frozenset[str] = frozenset(
    {"HoldCamp", "EngageTarget", "AssistMember", "FollowMember"}
)
# The host copies the camp's center from the plan, so this only absorbs float rounding.
CAMP_CENTER_EPS: float = 0.5


@dataclass(frozen=True, slots=True)
class PrePlayQualityBars:
    """Pre-play grading bars for a freshly copied BC melee model before live play."""

    min_target_choice_recall: float = 0.90
    min_tank_target_change_recall: float = 0.80
    min_taunt_1s_recall: float = 0.85
    # Strictly fewer than one extra taunt in five predictions (`FP / predicted < 0.20`).
    max_taunt_1s_extra_rate: float = 0.20
    min_auto_attack_recall: float = 0.98
    # At most one extra hitting switch in five predicted switches (`FP / predicted <= 0.20`).
    max_auto_attack_extra_rate: float = 0.20
    # Per-bar minimum event counts; below these a bar is reported as not measurable.
    min_target_choice_events: int = 30
    min_tank_target_change_events: int = 15
    min_taunt_events: int = 20
    min_auto_attack_events: int = 150

    def to_dict(self) -> dict[str, float]:
        return asdict(self)


DEFAULT_PREPLAY_QUALITY_BARS = PrePlayQualityBars()


@dataclass(frozen=True, slots=True)
class EventWindowSummary:
    """Event-level matched recall and extra share (`FP / predicted`) at one tick window."""

    matched: int = 0
    support: int = 0
    predicted: int = 0
    extra: int = 0
    recall: float | None = None
    extra_rate: float | None = None

    def to_dict(self) -> dict[str, int | float | None]:
        return asdict(self)


@dataclass(frozen=True, slots=True)
class RoleActionGrade:
    """Choice-only pre-play grading slice for one role group (`all`, `main_tank`, or `helpers`)."""

    exact: dict[str, ActionClassMetrics]
    tol5: dict[str, ActionClassMetrics]
    tol10: dict[str, ActionClassMetrics]
    loco_changes: dict[str, ActionClassMetrics]
    target_gameplay: TargetGameplaySliceMetrics

    # Tie-aware multi-target choice (`clear_choice + tie_choice`; ties count right either way).
    target_choice_tp: int = 0
    target_choice_support: int = 0
    target_choice_recall: float | None = None

    # Target switch events matched vs. graded (`(graded - missed) / graded`).
    target_change_matched: int = 0
    target_change_support: int = 0
    target_change_recall: float | None = None

    # Taunt and Kick as events at both ±0.5 s (5 ticks) and ±1.0 s (10 ticks).
    taunt_tol5: EventWindowSummary = EventWindowSummary()
    taunt_1s: EventWindowSummary = EventWindowSummary()
    kick_tol5: EventWindowSummary = EventWindowSummary()
    kick_1s: EventWindowSummary = EventWindowSummary()

    # Auto-attack toggle events (`AttackOn` + `AttackOff` combined, exact tick).
    auto_attack_tp: int = 0
    auto_attack_support: int = 0
    auto_attack_predicted: int = 0
    auto_attack_extra: int = 0
    auto_attack_recall: float | None = None
    auto_attack_extra_rate: float | None = None
    # Informational only (no bar): longest stretch of consecutive ticks alternating AttackOn/Off.
    auto_attack_max_flip_streak: int = 0

    def to_dict(self) -> dict[str, Any]:
        return {
            "exact": {k: v.to_dict() for k, v in self.exact.items()},
            "tol5": {k: v.to_dict() for k, v in self.tol5.items()},
            "tol10": {k: v.to_dict() for k, v in self.tol10.items()},
            "loco_changes": {k: v.to_dict() for k, v in self.loco_changes.items()},
            "target_gameplay": self.target_gameplay.to_dict(),
            "target_choice_tp": self.target_choice_tp,
            "target_choice_support": self.target_choice_support,
            "target_choice_recall": self.target_choice_recall,
            "target_change_matched": self.target_change_matched,
            "target_change_support": self.target_change_support,
            "target_change_recall": self.target_change_recall,
            "taunt_tol5": self.taunt_tol5.to_dict(),
            "taunt_1s": self.taunt_1s.to_dict(),
            "kick_tol5": self.kick_tol5.to_dict(),
            "kick_1s": self.kick_1s.to_dict(),
            "auto_attack_tp": self.auto_attack_tp,
            "auto_attack_support": self.auto_attack_support,
            "auto_attack_predicted": self.auto_attack_predicted,
            "auto_attack_extra": self.auto_attack_extra,
            "auto_attack_recall": self.auto_attack_recall,
            "auto_attack_extra_rate": self.auto_attack_extra_rate,
            "auto_attack_max_flip_streak": self.auto_attack_max_flip_streak,
        }


@dataclass(frozen=True, slots=True)
class BCPrePlayReport:
    """Full role-split pre-play BC grading report and bar verdict."""

    all: RoleActionGrade
    main_tank: RoleActionGrade
    helpers: RoleActionGrade
    excluded_post_death_return_ticks: int
    bars: PrePlayQualityBars
    bars_passed: dict[str, bool | None]
    # "Not measurable" does not stop the copy from playing; only a failed bar does.
    may_play: bool = True

    def to_dict(self) -> dict[str, Any]:
        return {
            "all": self.all.to_dict(),
            "main_tank": self.main_tank.to_dict(),
            "helpers": self.helpers.to_dict(),
            "excluded_post_death_return_ticks": self.excluded_post_death_return_ticks,
            "bars": self.bars.to_dict(),
            "bars_passed": dict(self.bars_passed),
            "may_play": self.may_play,
        }


def not_measurable_bars(report: BCPrePlayReport) -> tuple[str, ...]:
    """Return individual bar names whose verdict is `None` (fewer than `min_events` events)."""
    return tuple(k for k, v in report.bars_passed.items() if k != "passed_all" and v is None)


def _camp_center(goal: Any) -> tuple[float, float, float] | None:
    return (goal.x, goal.y, goal.z) if goal.kind == "HoldCamp" else None


def _back_at_camp(obs: Any, camp: tuple[float, float, float] | None) -> bool:
    center = _camp_center(obs.goal)
    if camp is None:
        return True
    return (
        center is not None
        and math.dist(camp, center) <= CAMP_CENTER_EPS
        and math.dist(camp[:2], obs.self_state.pos[:2]) <= obs.goal.radius
    )


def compute_post_death_return_flags(
    frames: Sequence[Any],
    gap_offsets: Sequence[int] = (),
) -> list[bool]:
    """Flag the host-driven walk back after a death, per `(agent_id, session_id)`.

    The walk back has several legs — including two `ZoneChanged` transitions with changing
    `spawn_id`, `admission_id`, and `episode_id` in instanced zone copies. On the way the host
    may hold the agent at a watching spot until the group has gathered, or let it defend itself
    (`retreat/bind.rs`, `Phase::Defend`). Both are a `HoldCamp` around that spot. The policy
    decides there, so those ticks count, but the walk goes on afterwards. It ends only inside
    the agent's own camp, the one of its first `HoldCamp` in the recording, once it holds that
    again. Without a known camp any policy goal ends it. Recording gaps reset the walk.
    """
    camps: dict[int, tuple[float, float, float]] = {}
    for frame in frames:
        center = _camp_center(frame.obs.goal)
        if center is not None:
            camps.setdefault(int(frame.agent_id), center)

    n = len(frames)
    flags = [False] * n
    start = 0
    for end in (*gap_offsets, n):
        in_return: dict[tuple[int, int], bool] = {}
        for i in range(start, end):
            frame = frames[i]
            agent = int(frame.agent_id)
            skey = (agent, int(frame.session_id))
            obs = frame.obs
            died = obs.self_state.posture == "Dead" or any(
                ev.kind in ("SelfDied", "SelfRespawned") for ev in obs.events
            )
            returning = died or in_return.get(skey, False)
            flags[i] = died or (returning and obs.goal.kind not in POLICY_GOALS)
            if returning and not flags[i]:
                returning = not _back_at_camp(obs, camps.get(agent))
            in_return[skey] = returning
        start = end
    return flags


def _copy_preds_with_mask(
    ep_preds: Sequence[EpisodeActionPredictions],
    keep_masks: Sequence[np.ndarray],
) -> list[EpisodeActionPredictions]:
    from eq_agent_trainer.train_bc import EpisodeActionPredictions

    out: list[EpisodeActionPredictions] = []
    for pred, keep in zip(ep_preds, keep_masks, strict=True):
        out.append(
            EpisodeActionPredictions(
                length=pred.length,
                filled=pred.filled.copy(),
                mode_valid=pred.mode_valid & keep,
                ptr_valid=pred.ptr_valid & keep,
                atk_valid=pred.atk_valid & keep,
                ab_valid=pred.ab_valid & keep,
                pos_valid=pred.pos_valid & keep,
                mode_pred=pred.mode_pred.copy(),
                ptr_pred=pred.ptr_pred.copy(),
                atk_pred=pred.atk_pred.copy(),
                ab_pred=pred.ab_pred.copy(),
                pos_pred=pred.pos_pred.copy(),
            )
        )
    return out


def mask_post_death_return(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
) -> tuple[list[EpisodeActionPredictions], int]:
    """Mask out post-death return ticks from all prediction validity arrays."""
    if len(episodes) != len(ep_preds):
        raise ValueError("episodes and ep_preds must have identical lengths")
    keep_masks: list[np.ndarray] = []
    excluded = 0
    for ep, pred in zip(episodes, ep_preds, strict=True):
        if ep.post_death_return is None:
            keep_masks.append(np.ones(ep.length, dtype=np.bool_))
            continue
        ret = ep.post_death_return.astype(np.bool_, copy=False)
        any_valid = (
            pred.mode_valid | pred.ptr_valid | pred.atk_valid | pred.ab_valid | pred.pos_valid
        )
        excluded += int((ret & any_valid).sum())
        keep_masks.append(~ret)
    return _copy_preds_with_mask(ep_preds, keep_masks), excluded


def filter_preds_by_role(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
    role_codes: set[int] | None,
) -> list[EpisodeActionPredictions]:
    """Mask predictions to ticks whose `target_role_code` belongs to `role_codes`."""
    if len(episodes) != len(ep_preds):
        raise ValueError("episodes and ep_preds must have identical lengths")
    if role_codes is None:
        return list(ep_preds)
    keep_masks: list[np.ndarray] = []
    for ep in episodes:
        if ep.target_role_code is None:
            keep_masks.append(np.zeros(ep.length, dtype=np.bool_))
            continue
        keep = np.zeros(ep.length, dtype=np.bool_)
        for code in role_codes:
            keep |= ep.target_role_code == code
        keep_masks.append(keep)
    return _copy_preds_with_mask(ep_preds, keep_masks)


def compute_locomotion_change_metrics(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
) -> dict[str, ActionClassMetrics]:
    """Grade `loco:*` strictly on ticks where the recorded locomotion mode just changed.

    Skips tick 0, any `recurrent_reset` boundary, and any tick immediately following a
    post-death return tick so steady holds never inflate locomotion accuracy.
    """
    from eq_agent_trainer.train_bc import ActionClassMetrics

    if len(episodes) != len(ep_preds):
        raise ValueError("episodes and ep_preds must have identical lengths")

    totals: dict[str, dict[str, int]] = {
        f"loco:{name}": {"support": 0, "predicted": 0, "tp": 0, "fp": 0, "valid": 0}
        for name in LOCOMOTION_MODES
    }
    for ep, pred in zip(episodes, ep_preds, strict=True):
        if ep.length <= 1:
            continue
        change = np.zeros(ep.length, dtype=np.bool_)
        change[1:] = (
            (ep.locomotion_mode[1:] != ep.locomotion_mode[:-1])
            & (~ep.recurrent_reset[1:])
            & pred.mode_valid[1:]
        )
        if ep.post_death_return is not None:
            change[1:] &= (~ep.post_death_return[1:]) & (~ep.post_death_return[:-1])
        valid_chg = change
        if not bool(valid_chg.any()):
            continue
        for idx, name in enumerate(LOCOMOTION_MODES):
            key = f"loco:{name}"
            sup = valid_chg & (ep.locomotion_mode == idx)
            prd = valid_chg & (pred.mode_pred == idx)
            tp_m = sup & prd
            fp_m = prd & (~tp_m)
            dst = totals[key]
            dst["support"] += int(sup.sum())
            dst["predicted"] += int(prd.sum())
            dst["tp"] += int(tp_m.sum())
            dst["fp"] += int(fp_m.sum())
            dst["valid"] += int(valid_chg.sum())

    out: dict[str, ActionClassMetrics] = {}
    for key, t in totals.items():
        sup_n = t["support"]
        prd_n = t["predicted"]
        tp_n = t["tp"]
        fp_n = t["fp"]
        neg_n = max(0, t["valid"] - sup_n)
        out[key] = ActionClassMetrics(
            support=sup_n,
            predicted=prd_n,
            true_positives=tp_n,
            false_positives=fp_n,
            recall=(tp_n / sup_n if sup_n > 0 else None),
            precision=(tp_n / prd_n if prd_n > 0 else None),
            fp_rate=(fp_n / neg_n if neg_n > 0 else 0.0),
        )
    return out


def compute_auto_attack_max_flip_streak(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
) -> int:
    """Return the longest stretch of consecutive valid ticks alternating `AttackOn`/`AttackOff`.

    An isolated single switch has length 1; switching `AttackOn -> AttackOff -> AttackOn` across
    three consecutive ticks has length 3. Resets on `NoOp`, repeated same command,
    `recurrent_reset`, masked/excluded ticks, or episode boundaries.
    """
    if len(episodes) != len(ep_preds):
        raise ValueError("episodes and ep_preds must have identical lengths")

    best = 0
    for ep, pred in zip(episodes, ep_preds, strict=True):
        streak = 0
        prev_cmd = 0
        for t in range(ep.length):
            if bool(ep.recurrent_reset[t]):
                streak = 0
                prev_cmd = 0
            if not bool(pred.atk_valid[t]):
                streak = 0
                prev_cmd = 0
                continue
            cmd = int(pred.atk_pred[t])
            if cmd in (1, 2):
                streak = streak + 1 if (prev_cmd in (1, 2) and cmd != prev_cmd) else 1
                prev_cmd = cmd
                if streak > best:
                    best = streak
            else:
                streak = 0
                prev_cmd = 0
    return best


def _event_window_summary(metric: ActionClassMetrics | None) -> EventWindowSummary:
    if metric is None:
        return EventWindowSummary()
    extra_rate = (metric.false_positives / metric.predicted) if metric.predicted > 0 else None
    return EventWindowSummary(
        matched=metric.true_positives,
        support=metric.support,
        predicted=metric.predicted,
        extra=metric.false_positives,
        recall=metric.recall,
        extra_rate=extra_rate,
    )


def _build_role_grade(
    episodes: Sequence[PreparedEpisode],
    role_preds: Sequence[EpisodeActionPredictions],
    target_slice: TargetGameplaySliceMetrics,
) -> RoleActionGrade:
    from eq_agent_trainer.train_bc import (
        compute_exact_action_metrics,
        compute_tolerant_action_metrics,
    )

    exact = compute_exact_action_metrics(episodes, role_preds)
    tol5 = compute_tolerant_action_metrics(
        episodes, role_preds, tolerance_ticks=EVENT_TOLERANCE_5_TICKS
    )
    tol10 = compute_tolerant_action_metrics(
        episodes, role_preds, tolerance_ticks=EVENT_TOLERANCE_1S_TICKS
    )
    loco_changes = compute_locomotion_change_metrics(episodes, role_preds)

    choice_tp = target_slice.clear_choice_tp + target_slice.tie_choice_tp
    choice_sup = target_slice.clear_choice_support + target_slice.tie_choice_support
    choice_rec = (choice_tp / choice_sup) if choice_sup > 0 else None

    sw_sup = target_slice.graded_switches
    sw_matched = max(0, sw_sup - target_slice.missed_switches)
    sw_rec = (sw_matched / sw_sup) if sw_sup > 0 else None

    atk_on = exact.get("auto_attack:AttackOn")
    atk_off = exact.get("auto_attack:AttackOff")
    atk_tp = (atk_on.true_positives if atk_on else 0) + (atk_off.true_positives if atk_off else 0)
    atk_sup = (atk_on.support if atk_on else 0) + (atk_off.support if atk_off else 0)
    atk_prd = (atk_on.predicted if atk_on else 0) + (atk_off.predicted if atk_off else 0)
    atk_fp = (atk_on.false_positives if atk_on else 0) + (atk_off.false_positives if atk_off else 0)
    atk_rec = (atk_tp / atk_sup) if atk_sup > 0 else None
    atk_extra_rate = (atk_fp / atk_prd) if atk_prd > 0 else None
    atk_flip_streak = compute_auto_attack_max_flip_streak(episodes, role_preds)

    return RoleActionGrade(
        exact=exact,
        tol5=tol5,
        tol10=tol10,
        loco_changes=loco_changes,
        target_gameplay=target_slice,
        target_choice_tp=choice_tp,
        target_choice_support=choice_sup,
        target_choice_recall=choice_rec,
        target_change_matched=sw_matched,
        target_change_support=sw_sup,
        target_change_recall=sw_rec,
        taunt_tol5=_event_window_summary(tol5.get("ability:Taunt")),
        taunt_1s=_event_window_summary(tol10.get("ability:Taunt")),
        kick_tol5=_event_window_summary(tol5.get("ability:Kick")),
        kick_1s=_event_window_summary(tol10.get("ability:Kick")),
        auto_attack_tp=atk_tp,
        auto_attack_support=atk_sup,
        auto_attack_predicted=atk_prd,
        auto_attack_extra=atk_fp,
        auto_attack_recall=atk_rec,
        auto_attack_extra_rate=atk_extra_rate,
        auto_attack_max_flip_streak=atk_flip_streak,
    )


def _share_ok(share: float | None, events: int, bar: float, min_events: int) -> bool | None:
    return None if share is None or events < min_events else share >= bar


def _all_roles_ok(whole: bool | None, *roles: bool | None) -> bool | None:
    """Fail when one measurable role fails, so that the other can't make up for it."""
    return False if False in roles else whole


def evaluate_preplay_quality_bars(
    all_grade: RoleActionGrade,
    main_tank_grade: RoleActionGrade,
    bars: PrePlayQualityBars = DEFAULT_PREPLAY_QUALITY_BARS,
    *,
    helpers_grade: RoleActionGrade | None = None,
) -> dict[str, bool | None]:
    """Check all four pre-play grading bars (`None` below each bar's minimum event count)."""
    roles = [main_tank_grade] if helpers_grade is None else [main_tank_grade, helpers_grade]

    def choice_ok(grade: RoleActionGrade) -> bool | None:
        return _share_ok(
            grade.target_choice_recall,
            grade.target_choice_support,
            bars.min_target_choice_recall,
            bars.min_target_choice_events,
        )

    def attack_ok(grade: RoleActionGrade) -> bool | None:
        return _share_ok(
            grade.auto_attack_recall,
            grade.auto_attack_support,
            bars.min_auto_attack_recall,
            bars.min_auto_attack_events,
        )

    def attack_extra_ok(grade: RoleActionGrade) -> bool | None:
        if (
            max(grade.auto_attack_support, grade.auto_attack_predicted)
            < bars.min_auto_attack_events
        ):
            return None
        # At most one extra switch in five predicted switches (`FP / predicted <= 0.20`).
        return (
            grade.auto_attack_extra_rate is None
            or grade.auto_attack_extra_rate <= bars.max_auto_attack_extra_rate
        )

    taunt = all_grade.taunt_1s
    extra_ok: bool | None = None
    if max(taunt.support, taunt.predicted) >= bars.min_taunt_events:
        # Strictly fewer than one extra in five (`FP / predicted < 0.20`).
        extra_ok = taunt.extra_rate is None or taunt.extra_rate < bars.max_taunt_1s_extra_rate

    checks: dict[str, bool | None] = {
        "target_choice": _all_roles_ok(choice_ok(all_grade), *map(choice_ok, roles)),
        "tank_target_change": _share_ok(
            main_tank_grade.target_change_recall,
            main_tank_grade.target_change_support,
            bars.min_tank_target_change_recall,
            bars.min_tank_target_change_events,
        ),
        "taunt_1s_recall": _share_ok(
            taunt.recall, taunt.support, bars.min_taunt_1s_recall, bars.min_taunt_events
        ),
        "taunt_1s_extra": extra_ok,
        "auto_attack": _all_roles_ok(attack_ok(all_grade), *map(attack_ok, roles)),
        "auto_attack_extra": _all_roles_ok(
            attack_extra_ok(all_grade), *map(attack_extra_ok, roles)
        ),
    }
    vals = tuple(checks.values())
    checks["passed_all"] = False if False in vals else None if None in vals else True
    return checks


def _may_play_from_bars(bars_passed: dict[str, bool | None]) -> bool:
    """Allow play when at least one bar was measured and no measurable bar failed."""
    individual = [v for k, v in bars_passed.items() if k != "passed_all"]
    return any(v is True for v in individual) and all(v is not False for v in individual)


def compute_preplay_grading_report(
    episodes: Sequence[PreparedEpisode],
    ep_preds: Sequence[EpisodeActionPredictions],
    *,
    bars: PrePlayQualityBars = DEFAULT_PREPLAY_QUALITY_BARS,
) -> BCPrePlayReport:
    """Compute the full choice-only, role-split pre-play grading report."""
    masked_preds, excluded_ticks = mask_post_death_return(episodes, ep_preds)
    rule_preds = build_rule_target_predictions(episodes, masked_preds)
    gtm = compute_gameplay_target_metrics(episodes, masked_preds, baseline_preds=rule_preds)

    tank_preds = filter_preds_by_role(episodes, masked_preds, {ROLE_CODE_MAIN_TANK})
    helper_preds = filter_preds_by_role(episodes, masked_preds, {ROLE_CODE_MELEE_DPS})

    all_grade = _build_role_grade(episodes, masked_preds, gtm.all)
    tank_grade = _build_role_grade(episodes, tank_preds, gtm.main_tank)
    helper_grade = _build_role_grade(episodes, helper_preds, gtm.helpers)

    bars_passed = evaluate_preplay_quality_bars(
        all_grade, tank_grade, bars, helpers_grade=helper_grade
    )
    return BCPrePlayReport(
        all=all_grade,
        main_tank=tank_grade,
        helpers=helper_grade,
        excluded_post_death_return_ticks=excluded_ticks,
        bars=bars,
        bars_passed=bars_passed,
        may_play=_may_play_from_bars(bars_passed),
    )


def _fmt_ratio(tp: int, sup: int, extra: int | None = None, pred: int | None = None) -> str:
    if sup == 0:
        if extra is not None and pred is not None and pred > 0:
            return f"- (extra={extra}/{pred})"
        return "-"
    pct = 100.0 * tp / sup
    base = f"{tp}/{sup} ({pct:.1f}%)"
    if extra is not None and pred is not None:
        er = (100.0 * extra / pred) if pred > 0 else 0.0
        return f"{base} extra={extra}/{pred} ({er:.1f}%)"
    return base


def _fmt_ev(ev: EventWindowSummary) -> str:
    return _fmt_ratio(ev.matched, ev.support, extra=ev.extra, pred=ev.predicted)


def format_preplay_grading_comparison(
    heldout: BCPrePlayReport,
    train: BCPrePlayReport | None = None,
    *,
    combined: BCPrePlayReport | None = None,
) -> str:
    """Format a compact side-by-side table of held-out vs. training-set pre-play grading.

    When `combined` (verdict + epoch-picking run together) is provided and any bar on `heldout`
    is not measurable, appends those combined shares marked "not a clean measure".
    """
    lines: list[str] = []
    if train is not None:
        lines.append(
            f"Pre-play BC grading (excluded post-death return ticks: "
            f"heldout={heldout.excluded_post_death_return_ticks}, "
            f"train={train.excluded_post_death_return_ticks}):"
        )
    else:
        lines.append(
            f"Pre-play BC grading (excluded post-death return ticks: "
            f"heldout={heldout.excluded_post_death_return_ticks}):"
        )

    def _row(label: str, h_str: str, t_str: str | None = None, bar_str: str = "") -> None:
        bar_col = f"  [bar: {bar_str}]" if bar_str else ""
        if t_str is not None:
            lines.append(f"  {label:30s} heldout={h_str:34s} | train={t_str}{bar_col}")
        else:
            lines.append(f"  {label:30s} heldout={h_str}{bar_col}")

    slices: list[tuple[str, RoleActionGrade, RoleActionGrade | None]] = [
        ("all", heldout.all, None if train is None else train.all),
        ("main_tank", heldout.main_tank, None if train is None else train.main_tank),
        ("helpers", heldout.helpers, None if train is None else train.helpers),
    ]
    for name, hg, tg in slices:
        _row(
            f"{name}:target_choice",
            _fmt_ratio(hg.target_choice_tp, hg.target_choice_support),
            None if tg is None else _fmt_ratio(tg.target_choice_tp, tg.target_choice_support),
            ">=90%" if name == "all" else "",
        )
        _row(
            f"{name}:target_change",
            _fmt_ratio(hg.target_change_matched, hg.target_change_support),
            None if tg is None else _fmt_ratio(tg.target_change_matched, tg.target_change_support),
            ">=80%" if name == "main_tank" else "",
        )
        _row(
            f"{name}:taunt_tol5 (0.5s)",
            _fmt_ev(hg.taunt_tol5),
            None if tg is None else _fmt_ev(tg.taunt_tol5),
        )
        _row(
            f"{name}:taunt_tol10 (1.0s)",
            _fmt_ev(hg.taunt_1s),
            None if tg is None else _fmt_ev(tg.taunt_1s),
            ">=85%, extra<20%" if name == "all" else "",
        )
        _row(
            f"{name}:kick_tol5 (0.5s)",
            _fmt_ev(hg.kick_tol5),
            None if tg is None else _fmt_ev(tg.kick_tol5),
        )
        _row(
            f"{name}:kick_tol10 (1.0s)",
            _fmt_ev(hg.kick_1s),
            None if tg is None else _fmt_ev(tg.kick_1s),
        )
        _row(
            f"{name}:auto_attack (on/off)",
            _fmt_ratio(
                hg.auto_attack_tp,
                hg.auto_attack_support,
                extra=hg.auto_attack_extra,
                pred=hg.auto_attack_predicted,
            ),
            None
            if tg is None
            else _fmt_ratio(
                tg.auto_attack_tp,
                tg.auto_attack_support,
                extra=tg.auto_attack_extra,
                pred=tg.auto_attack_predicted,
            ),
            ">=98%, extra<=20%" if name == "all" else "",
        )
        _row(
            f"{name}:auto_attack_flip_streak",
            f"{hg.auto_attack_max_flip_streak} ticks",
            None if tg is None else f"{tg.auto_attack_max_flip_streak} ticks",
        )
        for mode in LOCOMOTION_MODES:
            key = f"loco:{mode}"
            hm = hg.loco_changes.get(key)
            tm = None if tg is None else tg.loco_changes.get(key)
            if (hm is None or (hm.support == 0 and hm.predicted == 0)) and (
                tm is None or (tm.support == 0 and tm.predicted == 0)
            ):
                continue
            h_s = (
                "-"
                if hm is None
                else _fmt_ratio(
                    hm.true_positives, hm.support, extra=hm.false_positives, pred=hm.predicted
                )
            )
            t_s = (
                None
                if tg is None
                else (
                    "-"
                    if tm is None
                    else _fmt_ratio(
                        tm.true_positives, tm.support, extra=tm.false_positives, pred=tm.predicted
                    )
                )
            )
            _row(f"{name}:loco_change:{mode}", h_s, t_s)

    words = {True: "passed", False: "FAILED", None: "not measurable"}
    b = heldout.bars
    lines.append(
        "  Bars on the held-out runs "
        f"(min events: choice={b.min_target_choice_events}, "
        f"tank_change={b.min_tank_target_change_events}, "
        f"taunt={b.min_taunt_events}, attack={b.min_auto_attack_events}):"
    )

    def _recall_fail_misses(n: int, min_recall: float) -> int:
        return math.floor(n * (1.0 - min_recall) + 1e-12) + 1

    def _extra_fail_count(pred: int, max_rate: float, *, strict: bool) -> int:
        if strict:
            return math.ceil(pred * max_rate - 1e-12)
        return math.floor(pred * max_rate + 1e-12) + 1

    def _bar_detail(bar_name: str, ok: bool | None) -> str:
        if bar_name == "target_choice":
            n = heldout.all.target_choice_support
            if ok is None:
                return f" (n={n} < {b.min_target_choice_events})"
            misses = _recall_fail_misses(n, b.min_target_choice_recall)
            return f" (n={n}, fails at >={misses} misses)"
        if bar_name == "tank_target_change":
            n = heldout.main_tank.target_change_support
            if ok is None:
                return f" (n={n} < {b.min_tank_target_change_events})"
            return (
                f" (n={n}, fails at "
                f">={_recall_fail_misses(n, b.min_tank_target_change_recall)} misses)"
            )
        if bar_name == "taunt_1s_recall":
            n = heldout.all.taunt_1s.support
            if ok is None:
                return f" (n={n} < {b.min_taunt_events})"
            return f" (n={n}, fails at >={_recall_fail_misses(n, b.min_taunt_1s_recall)} misses)"
        if bar_name == "taunt_1s_extra":
            pred = heldout.all.taunt_1s.predicted
            n_eff = max(heldout.all.taunt_1s.support, pred)
            if ok is None:
                return f" (n={n_eff} < {b.min_taunt_events})"
            return (
                f" (pred={pred}, fails at "
                f">={_extra_fail_count(pred, b.max_taunt_1s_extra_rate, strict=True)} extras)"
            )
        if bar_name == "auto_attack":
            n = heldout.all.auto_attack_support
            if ok is None:
                return f" (n={n} < {b.min_auto_attack_events})"
            return f" (n={n}, fails at >={_recall_fail_misses(n, b.min_auto_attack_recall)} misses)"
        if bar_name == "auto_attack_extra":
            pred = heldout.all.auto_attack_predicted
            n_eff = max(heldout.all.auto_attack_support, pred)
            if ok is None:
                return f" (n={n_eff} < {b.min_auto_attack_events})"
            return (
                f" (pred={pred}, fails at "
                f">={_extra_fail_count(pred, b.max_auto_attack_extra_rate, strict=False)} extras)"
            )
        return ""

    lines.extend(
        f"    {name:28s} {words[ok]}{_bar_detail(name, ok)}"
        for name, ok in heldout.bars_passed.items()
    )
    unmeasurable = not_measurable_bars(heldout)
    has_failure = any(v is False for k, v in heldout.bars_passed.items() if k != "passed_all")
    if heldout.may_play:
        play_note = "YES (some bars not measurable; does not stop play)" if unmeasurable else "YES"
    elif has_failure:
        play_note = "NO (at least one measurable bar FAILED)"
    else:
        play_note = "NO (no bar could be measured)"
    lines.append(f"    {'may_play':28s} {play_note}")

    if combined is not None and unmeasurable:
        lines.append(
            "  Combined verdict + epoch-pick runs for not-measurable bars (not a clean measure):"
        )
        for bar_name in unmeasurable:
            if bar_name == "target_choice":
                for role_lbl, g in (
                    ("all", combined.all),
                    ("main_tank", combined.main_tank),
                    ("helpers", combined.helpers),
                ):
                    lines.append(
                        f"    {role_lbl + ':target_choice':28s} "
                        f"{_fmt_ratio(g.target_choice_tp, g.target_choice_support)}"
                    )
            elif bar_name == "tank_target_change":
                g = combined.main_tank
                lines.append(
                    f"    {'main_tank:target_change':28s} "
                    f"{_fmt_ratio(g.target_change_matched, g.target_change_support)}"
                )
            elif bar_name in ("taunt_1s_recall", "taunt_1s_extra"):
                lbl = f"all:taunt_tol10 ({bar_name})"
                lines.append(f"    {lbl:28s} {_fmt_ev(combined.all.taunt_1s)}")
            elif bar_name in ("auto_attack", "auto_attack_extra"):
                for role_lbl, g in (
                    ("all", combined.all),
                    ("main_tank", combined.main_tank),
                    ("helpers", combined.helpers),
                ):
                    lbl = f"{role_lbl}:{bar_name}"
                    val = _fmt_ratio(
                        g.auto_attack_tp,
                        g.auto_attack_support,
                        extra=g.auto_attack_extra,
                        pred=g.auto_attack_predicted,
                    )
                    lines.append(f"    {lbl:28s} {val}")
    return "\n".join(lines)
