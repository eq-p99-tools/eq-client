"""Pre-play Behavior Cloning grading: choice-only, role-split, 1-second events, and bar checks.

Complements `train_bc.py` and `targeting.py` with the pre-play gating views:
- Grades only moments with an actual choice (multi-target choices where rule ties count as
  right either way, target changes, sparse combat/ability events, and locomotion change ticks).
- Reports every action kind split by role (`all`, `main_tank`, `helpers`).
- Keeps existing ±5-tick (±0.5 s) event metrics beside new ±10-tick (±1.0 s) event metrics for
  Taunt, Kick, and other sparse events, with explicit extra share (`FP / predicted`).
- Excludes post-death return-to-camp stretches (`SelfDied` / `SelfRespawned` through `MoveTo` /
  regroup until back on a camp/combat goal) from all grading counts.
- Evaluates the four pre-play bars and formats side-by-side held-out vs. training-set tables.
"""

from __future__ import annotations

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

# Goals that end a post-death return-to-camp stretch once the character is alive again.
CAMP_RETURN_END_GOALS: frozenset[str] = frozenset(
    {"HoldCamp", "EngageTarget", "AssistMember", "FollowMember"}
)


@dataclass(frozen=True, slots=True)
class PrePlayQualityBars:
    """Pre-play grading bars for a freshly copied BC melee model before live play."""

    min_target_choice_recall: float = 0.90
    min_tank_target_change_recall: float = 0.80
    min_taunt_1s_recall: float = 0.85
    # Strictly fewer than one extra taunt in five predictions (`FP / predicted < 0.20`).
    max_taunt_1s_extra_rate: float = 0.20
    min_auto_attack_recall: float = 0.98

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

    def to_dict(self) -> dict[str, Any]:
        return {
            "all": self.all.to_dict(),
            "main_tank": self.main_tank.to_dict(),
            "helpers": self.helpers.to_dict(),
            "excluded_post_death_return_ticks": self.excluded_post_death_return_ticks,
            "bars": self.bars.to_dict(),
            "bars_passed": dict(self.bars_passed),
        }


def compute_post_death_return_flags(
    frames: Sequence[Any],
    gap_offsets: Sequence[int] = (),
) -> list[bool]:
    """Flag post-death return-to-camp ticks per `(agent_id, session_id)` across a recording.

    Based on `apps/ma-headless/src/run/camp.rs::Phase::goal` and `retreat/bind.rs`: after a
    `SelfDied` / `SelfRespawned` event or `Dead` posture, the host drives the walk back and
    regroup (`MoveTo` / `Idle` / `Rest`) until the character is alive again on a camp or combat
    goal (`HoldCamp`, `EngageTarget`, `AssistMember`, `FollowMember`). Those stretches are not
    policy decisions and are excluded from pre-play grading. State resets across recording gaps.
    """
    n = len(frames)
    flags = [False] * n
    start = 0
    for end in (*gap_offsets, n):
        in_return: dict[tuple[int, int], bool] = {}
        for i in range(start, end):
            frame = frames[i]
            skey = (int(frame.agent_id), int(frame.session_id))
            obs = frame.obs
            is_dead = obs.self_state.posture == "Dead"
            has_death_or_respawn = any(
                ev.kind in ("SelfDied", "SelfRespawned") for ev in obs.events
            )
            returning = in_return.get(skey, False)
            if is_dead or has_death_or_respawn:
                returning = True
            elif returning and obs.goal.kind in CAMP_RETURN_END_GOALS:
                returning = False
            in_return[skey] = returning
            flags[i] = returning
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
    atk_fp = (atk_on.false_positives if atk_on else 0) + (
        atk_off.false_positives if atk_off else 0
    )
    atk_rec = (atk_tp / atk_sup) if atk_sup > 0 else None
    atk_extra_rate = (atk_fp / atk_prd) if atk_prd > 0 else None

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
    )


def evaluate_preplay_quality_bars(
    all_grade: RoleActionGrade,
    main_tank_grade: RoleActionGrade,
    bars: PrePlayQualityBars = DEFAULT_PREPLAY_QUALITY_BARS,
) -> dict[str, bool | None]:
    """Check all four pre-play grading bars (`None` where support is zero)."""
    choice_ok = (
        None
        if all_grade.target_choice_recall is None
        else (all_grade.target_choice_recall >= bars.min_target_choice_recall)
    )
    tank_change_ok = (
        None
        if main_tank_grade.target_change_recall is None
        else (main_tank_grade.target_change_recall >= bars.min_tank_target_change_recall)
    )
    taunt_rec_ok = (
        None
        if all_grade.taunt_1s.recall is None
        else (all_grade.taunt_1s.recall >= bars.min_taunt_1s_recall)
    )
    if all_grade.taunt_1s.predicted == 0:
        taunt_extra_ok: bool | None = None if all_grade.taunt_1s.support == 0 else True
    else:
        assert all_grade.taunt_1s.extra_rate is not None
        # Strictly fewer than one extra in five (`FP / predicted < 0.20`).
        taunt_extra_ok = all_grade.taunt_1s.extra_rate < bars.max_taunt_1s_extra_rate
    auto_attack_ok = (
        None
        if all_grade.auto_attack_recall is None
        else (all_grade.auto_attack_recall >= bars.min_auto_attack_recall)
    )

    checks: dict[str, bool | None] = {
        "target_choice": choice_ok,
        "tank_target_change": tank_change_ok,
        "taunt_1s_recall": taunt_rec_ok,
        "taunt_1s_extra": taunt_extra_ok,
        "auto_attack": auto_attack_ok,
    }
    vals = tuple(checks.values())
    if any(v is False for v in vals):
        checks["passed_all"] = False
    elif all(v is True for v in vals):
        checks["passed_all"] = True
    else:
        checks["passed_all"] = None
    return checks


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

    bars_passed = evaluate_preplay_quality_bars(all_grade, tank_grade, bars=bars)
    return BCPrePlayReport(
        all=all_grade,
        main_tank=tank_grade,
        helpers=helper_grade,
        excluded_post_death_return_ticks=excluded_ticks,
        bars=bars,
        bars_passed=bars_passed,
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
) -> str:
    """Format a compact side-by-side table of held-out vs. training-set pre-play grading."""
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
            ">=98%" if name == "all" else "",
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

    lines.append(f"  {'bars_passed':30s} {heldout.bars_passed}")
    return "\n".join(lines)
