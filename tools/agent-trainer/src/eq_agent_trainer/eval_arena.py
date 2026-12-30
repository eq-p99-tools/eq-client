"""Multi-run evaluation arena KPI calculator and bootstrap statistical comparator (`eval_arena.py`).

Matches `docs/agent-training-spec.md` Section 6:
- Standardizes all 5 Phase 1 benchmarks:
  `solo_flat_melee`, `solo_fleeing_and_obstacles`, `solo_adds_and_rest`,
  `group_tank_2dps`, and `nav_follow_and_moveto`.
- Computes all tracked KPIs from `.eqtraj` trial recordings (combat effectiveness,
  goal obedience, execution hygiene, group play, and player-likeness `steer_jerk_l2`).
- Aggregates across `>= 5` independent trials reporting mean ± std, median / IQR, and
  95% bootstrap confidence intervals, calling a candidate better ONLY when `>= 5` trials
  are present and the 95% bootstrap CIs do not overlap.
"""

from __future__ import annotations

import argparse
import json
import math
from collections.abc import Sequence
from dataclasses import asdict, dataclass, fields
from pathlib import Path
from typing import Any

import numpy as np

from eq_agent_trainer.contract import TrajectoryFrame
from eq_agent_trainer.dataset import (
    check_recording_integrity,
    read_eqtraj_checked,
    validate_recording_observation_revision,
)
from eq_agent_trainer.rewards import REAR_ARC_RAD_THRESHOLD, _dist_to_goal


@dataclass(frozen=True, slots=True)
class BenchmarkSpec:
    """Fixed fixture specification for one standardized eval arena benchmark."""

    name: str
    roster: str
    duration_minutes: int
    min_trials: int = 5
    primary_kpi: str = "kills_per_hour"
    higher_is_better: bool = True


PHASE1_BENCHMARKS: tuple[BenchmarkSpec, ...] = (
    BenchmarkSpec(
        name="solo_flat_melee",
        roster="1 melee fighter (fixed level/gear)",
        duration_minutes=10,
        min_trials=5,
        primary_kpi="kills_per_hour",
    ),
    BenchmarkSpec(
        name="solo_fleeing_and_obstacles",
        roster="1 melee fighter",
        duration_minutes=10,
        min_trials=5,
        primary_kpi="kills_per_hour",
    ),
    BenchmarkSpec(
        name="solo_adds_and_rest",
        roster="1 melee fighter (HoldCamp <-> Rest)",
        duration_minutes=15,
        min_trials=5,
        primary_kpi="kills_per_hour",
    ),
    BenchmarkSpec(
        name="group_tank_2dps",
        roster="1 MainTank + 2 MeleeDps (pre-formed group)",
        duration_minutes=15,
        min_trials=5,
        primary_kpi="kills_per_hour",
    ),
    BenchmarkSpec(
        name="nav_follow_and_moveto",
        roster="1 leader + 1 follower (FollowMember) + sequential MoveTo waypoints",
        duration_minutes=5,
        min_trials=5,
        primary_kpi="goal_compliance_pct",
    ),
)

BENCHMARKS_BY_NAME: dict[str, BenchmarkSpec] = {b.name: b for b in PHASE1_BENCHMARKS}


@dataclass(frozen=True, slots=True)
class TrialKpis:
    """Tracked KPIs computed for a single arena trial recording."""

    duration_sec: float
    kills_per_hour: float
    mean_ttk_sec: float | None
    deaths_per_hour: float
    dmg_taken_per_kill: float
    goal_compliance_pct: float
    pct_ticks_too_far_or_cannot_see: float
    ability_utilization_pct: float
    stuck_ticks_pct: float
    fallback_ticks_pct: float
    rejected_actions_pct: float
    tank_aggro_share_pct: float
    dps_assist_latency_ms: float
    dps_rear_arc_pct: float
    steer_jerk_l2: float

    def to_dict(self) -> dict[str, float | None]:
        return asdict(self)


def _is_goal_compliant(frame: TrajectoryFrame) -> bool:
    obs = frame.obs
    goal = obs.goal
    if goal.kind == "HoldCamp":
        dist = _dist_to_goal(obs, goal)
        return dist is None or dist <= goal.radius
    if goal.kind == "MoveTo":
        dist = _dist_to_goal(obs, goal)
        return dist is None or dist <= goal.stop_radius
    if goal.kind == "FollowMember":
        dist = _dist_to_goal(obs, goal)
        return dist is not None and dist <= goal.distance + 10.0
    if goal.kind == "Rest":
        return obs.self_state.hp_pct >= goal.target_hp_pct or obs.self_state.posture == "Sitting"
    if goal.kind == "EngageTarget":
        return (
            obs.target is not None
            and obs.target.spawn_id == goal.spawn_id
            and obs.target.revision == goal.revision
        )
    if goal.kind == "AssistMember":
        return obs.target is None or obs.target.goal_authorized
    return True  # Idle


def compute_trial_kpis(frames: Sequence[TrajectoryFrame]) -> TrialKpis:
    """Compute all Section 6 KPIs from one trial's ordered `TrajectoryFrame` sequence."""
    if not frames:
        raise ValueError("Cannot compute KPIs for an empty trial")

    n = len(frames)
    duration_ms = max(100, frames[-1].obs.tick_ms - frames[0].obs.tick_ms + 100)
    duration_sec = duration_ms / 1000.0
    duration_hours = duration_sec / 3600.0

    kills = 0
    deaths = 0
    total_dmg_taken = 0.0
    ttk_samples_sec: list[float] = []
    engage_start_ms: dict[int, int] = {}

    compliant_ticks = 0
    err_ticks = 0
    ability_ready_ticks = 0
    ability_used_ticks = 0
    stuck_ticks = 0
    fallback_ticks = 0
    total_outcomes = 0
    rejected_outcomes = 0

    tank_combat_ticks = 0
    tank_holding_ticks = 0
    dps_hits = 0
    dps_rear_hits = 0
    assist_latencies_ms: list[float] = []
    pending_assist_ms: int | None = None

    steer_jerks: list[float] = []
    prev_steer: tuple[float, float, float] | None = None

    for frame in frames:
        obs = frame.obs
        self_id = obs.self_state.spawn_id
        role = obs.goal.role

        if _is_goal_compliant(frame):
            compliant_ticks += 1
        if obs.self_state.stuck:
            stuck_ticks += 1
        if frame.fallback_tick:
            fallback_ticks += 1

        if any(a.has_skill and a.ready for a in obs.self_state.abilities):
            ability_ready_ticks += 1
            if frame.intent.combat.ability is not None:
                ability_used_ticks += 1

        had_range_or_los_err = False
        for ev in obs.events:
            if ev.kind == "CombatHit" and ev.damage > 0:
                if ev.defender_id == self_id:
                    total_dmg_taken += float(ev.damage)
                if ev.attacker_id == self_id and ev.defender_id is not None:
                    engage_start_ms.setdefault(ev.defender_id, obs.tick_ms)
                    if role == "MeleeDps":
                        dps_hits += 1
                        if (
                            obs.target is not None
                            and obs.target.spawn_id == ev.defender_id
                            and abs(obs.target.target_facing_rel) > REAR_ARC_RAD_THRESHOLD
                        ):
                            dps_rear_hits += 1
            elif ev.kind == "ActorDied" and ev.was_target and ev.spawn_id is not None:
                kills += 1
                start_ms = engage_start_ms.pop(ev.spawn_id, None)
                if start_ms is not None and obs.tick_ms >= start_ms:
                    ttk_samples_sec.append((obs.tick_ms - start_ms) / 1000.0)
            elif ev.kind == "SelfDied":
                deaths += 1
            elif ev.kind == "ActionFeedback" and ev.feedback in ("TooFarAway", "CannotSeeTarget"):
                had_range_or_los_err = True

        if had_range_or_los_err:
            err_ticks += 1

        for oc in frame.action_outcomes:
            total_outcomes += 1
            if oc.stage.kind == "Rejected":
                rejected_outcomes += 1
            elif (
                oc.stage.kind == "Confirmed"
                and oc.stage.confirmation == "TargetChanged"
                and pending_assist_ms is not None
                and obs.tick_ms >= pending_assist_ms
            ):
                assist_latencies_ms.append(float(obs.tick_ms - pending_assist_ms))
                pending_assist_ms = None

        if (
            frame.intent.combat.target is not None
            and frame.intent.combat.target.kind == "Assist"
            and pending_assist_ms is None
        ):
            pending_assist_ms = obs.tick_ms

        if role == "MainTank":
            engaged_hostiles = [
                a for a in obs.nearby if a.is_hitting_me or a.hitting_group_member is not None
            ]
            if engaged_hostiles:
                tank_combat_ticks += 1
                if all(a.hitting_group_member is None for a in engaged_hostiles):
                    tank_holding_ticks += 1

        s = frame.applied_steer
        if prev_steer is not None:
            jerk = math.sqrt(
                (s[0] - prev_steer[0]) ** 2
                + (s[1] - prev_steer[1]) ** 2
                + (s[2] - prev_steer[2]) ** 2
            )
            steer_jerks.append(jerk)
        prev_steer = s

    return TrialKpis(
        duration_sec=duration_sec,
        kills_per_hour=kills / duration_hours,
        mean_ttk_sec=float(np.mean(ttk_samples_sec)) if ttk_samples_sec else None,
        deaths_per_hour=deaths / duration_hours,
        dmg_taken_per_kill=(total_dmg_taken / kills) if kills > 0 else total_dmg_taken,
        goal_compliance_pct=100.0 * compliant_ticks / n,
        pct_ticks_too_far_or_cannot_see=100.0 * err_ticks / n,
        ability_utilization_pct=(
            100.0 * ability_used_ticks / ability_ready_ticks if ability_ready_ticks > 0 else 0.0
        ),
        stuck_ticks_pct=100.0 * stuck_ticks / n,
        fallback_ticks_pct=100.0 * fallback_ticks / n,
        rejected_actions_pct=(
            100.0 * rejected_outcomes / total_outcomes if total_outcomes > 0 else 0.0
        ),
        tank_aggro_share_pct=(
            100.0 * tank_holding_ticks / tank_combat_ticks if tank_combat_ticks > 0 else 100.0
        ),
        dps_assist_latency_ms=float(np.mean(assist_latencies_ms)) if assist_latencies_ms else 0.0,
        dps_rear_arc_pct=(100.0 * dps_rear_hits / dps_hits) if dps_hits > 0 else 0.0,
        steer_jerk_l2=float(np.mean(steer_jerks)) if steer_jerks else 0.0,
    )


@dataclass(frozen=True, slots=True)
class MetricSummary:
    """Multi-run statistical summary (mean ± std, median/IQR, 95% bootstrap CI)."""

    n_trials: int
    mean: float
    std: float
    median: float
    iqr: float
    ci95_low: float
    ci95_high: float

    def to_dict(self) -> dict[str, float | int]:
        return asdict(self)


def summarize_metric(
    values: Sequence[float],
    *,
    n_bootstrap: int = 2000,
    seed: int = 0,
) -> MetricSummary:
    """Compute mean, sample std, median, IQR, and 95% bootstrap CI over trial values."""
    arr = np.asarray(values, dtype=np.float64)
    if arr.size == 0:
        raise ValueError("Cannot summarize an empty sequence of trials")
    mean = float(arr.mean())
    std = float(arr.std(ddof=1)) if arr.size > 1 else 0.0
    q25, med, q75 = np.percentile(arr, [25.0, 50.0, 75.0])
    if arr.size == 1:
        ci_lo, ci_hi = mean, mean
    else:
        rng = np.random.default_rng(seed)
        boot_idx = rng.integers(0, arr.size, size=(n_bootstrap, arr.size))
        boot_means = arr[boot_idx].mean(axis=1)
        ci_lo, ci_hi = np.percentile(boot_means, [2.5, 97.5])
    return MetricSummary(
        n_trials=int(arr.size),
        mean=round(mean, 4),
        std=round(std, 4),
        median=round(float(med), 4),
        iqr=round(float(q75 - q25), 4),
        ci95_low=round(float(ci_lo), 4),
        ci95_high=round(float(ci_hi), 4),
    )


@dataclass(frozen=True, slots=True)
class BenchmarkComparison:
    """Result of comparing candidate vs baseline across `>= 5` independent trials."""

    benchmark: str
    primary_kpi: str
    candidate: dict[str, MetricSummary | None]
    baseline: dict[str, MetricSummary | None]
    candidate_significantly_better: bool
    reason: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "benchmark": self.benchmark,
            "primary_kpi": self.primary_kpi,
            "candidate": {k: None if v is None else v.to_dict() for k, v in self.candidate.items()},
            "baseline": {k: None if v is None else v.to_dict() for k, v in self.baseline.items()},
            "candidate_significantly_better": self.candidate_significantly_better,
            "reason": self.reason,
        }


def _summarize_optional(values: Sequence[float | None], *, seed: int) -> MetricSummary | None:
    present = [v for v in values if v is not None]
    if not present:
        return None
    return summarize_metric(present, seed=seed)


def compare_candidate_vs_baseline(
    benchmark_name: str,
    candidate_trials: Sequence[TrialKpis],
    baseline_trials: Sequence[TrialKpis],
    *,
    min_trials: int = 5,
    seed: int = 0,
) -> BenchmarkComparison:
    """Compare candidate vs baseline; declare better ONLY with `>= min_trials` & disjoint 95% CI."""
    spec = BENCHMARKS_BY_NAME.get(benchmark_name)
    primary_kpi = spec.primary_kpi if spec is not None else "kills_per_hour"
    higher_is_better = spec.higher_is_better if spec is not None else True

    kpi_keys = [f.name for f in fields(TrialKpis)]
    cand_summary = {
        k: _summarize_optional([getattr(t, k) for t in candidate_trials], seed=seed)
        for k in kpi_keys
    }
    base_summary = {
        k: _summarize_optional([getattr(t, k) for t in baseline_trials], seed=seed + 1)
        for k in kpi_keys
    }

    if len(candidate_trials) < min_trials or len(baseline_trials) < min_trials:
        return BenchmarkComparison(
            benchmark=benchmark_name,
            primary_kpi=primary_kpi,
            candidate=cand_summary,
            baseline=base_summary,
            candidate_significantly_better=False,
            reason=(
                f"Requires >= {min_trials} trials each "
                f"(got {len(candidate_trials)} vs {len(baseline_trials)})"
            ),
        )

    c_stat = cand_summary[primary_kpi]
    b_stat = base_summary[primary_kpi]
    if c_stat is None or b_stat is None:
        return BenchmarkComparison(
            benchmark=benchmark_name,
            primary_kpi=primary_kpi,
            candidate=cand_summary,
            baseline=base_summary,
            candidate_significantly_better=False,
            reason=f"Insufficient valid samples for primary KPI {primary_kpi}",
        )
    if higher_is_better:
        better = c_stat.ci95_low > b_stat.ci95_high
    else:
        better = c_stat.ci95_high < b_stat.ci95_low

    reason = (
        f"Non-overlapping 95% bootstrap CI on {primary_kpi}: "
        f"candidate=[{c_stat.ci95_low}, {c_stat.ci95_high}] vs "
        f"baseline=[{b_stat.ci95_low}, {b_stat.ci95_high}]"
        if better
        else f"Overlapping or inferior 95% bootstrap CI on {primary_kpi}: "
        f"candidate=[{c_stat.ci95_low}, {c_stat.ci95_high}] vs "
        f"baseline=[{b_stat.ci95_low}, {b_stat.ci95_high}]"
    )
    return BenchmarkComparison(
        benchmark=benchmark_name,
        primary_kpi=primary_kpi,
        candidate=cand_summary,
        baseline=base_summary,
        candidate_significantly_better=better,
        reason=reason,
    )


def _load_trial_kpis(
    path: Path | str, *, allow_legacy_recordings: bool = False
) -> tuple[TrialKpis, int | None]:
    file_path = Path(path)
    res = read_eqtraj_checked(file_path)
    revision: int | None = None
    integrity = check_recording_integrity(file_path, res)
    if integrity.gap_offsets:
        raise ValueError("Refusing a trial with recording gaps for whole-trial evaluation")
    if not allow_legacy_recordings:
        validate_recording_observation_revision(
            integrity, source=file_path.name, purpose="evaluation"
        )
        if not integrity.clean:
            raise ValueError(
                f"Refusing incomplete trial recording {file_path.name!r} for evaluation: "
                f"{integrity.reason}"
            )
        revision = None if integrity.report is None else integrity.report.observation_revision
    return compute_trial_kpis(res.frames), revision


def evaluate_trial_files(
    benchmark_name: str,
    candidate_paths: Sequence[Path | str],
    baseline_paths: Sequence[Path | str],
    *,
    output_json: Path | str | None = None,
    allow_legacy_recordings: bool = False,
) -> BenchmarkComparison:
    """Load `.eqtraj` trial recordings for candidate & baseline and write `eval_report.json`.

    By default, requires every candidate and baseline file to have a clean companion
    `.report.json` with an accepted `observation_revision` (4 or 5) AND requires all files
    in one comparison to share the same `observation_revision`, so runs recorded under
    different observation semantics cannot be compared silently.
    """
    cand_loaded = [
        _load_trial_kpis(p, allow_legacy_recordings=allow_legacy_recordings)
        for p in candidate_paths
    ]
    base_loaded = [
        _load_trial_kpis(p, allow_legacy_recordings=allow_legacy_recordings) for p in baseline_paths
    ]
    if not allow_legacy_recordings:
        seen_revisions = {rev for _, rev in cand_loaded + base_loaded if rev is not None}
        if len(seen_revisions) > 1:
            raise ValueError(
                "Refusing mixed observation_revision values "
                f"{sorted(seen_revisions)} in a single evaluation comparison; candidate and "
                "baseline trials must share one observation_revision "
                "(pass --allow-legacy-recordings to override)"
            )
    cand_kpis = [kpi for kpi, _ in cand_loaded]
    base_kpis = [kpi for kpi, _ in base_loaded]
    comp = compare_candidate_vs_baseline(benchmark_name, cand_kpis, base_kpis)
    if output_json is not None:
        out = Path(output_json)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(comp.to_dict(), indent=2) + "\n", encoding="utf-8")
    return comp


def build_arg_parser() -> argparse.ArgumentParser:
    """Create CLI argument parser for `python -m eq_agent_trainer.eval_arena`."""
    parser = argparse.ArgumentParser(
        description="Evaluate >=5-run arena trials and emit JSON KPIs."
    )
    parser.add_argument("--benchmark", choices=sorted(BENCHMARKS_BY_NAME.keys()), required=True)
    parser.add_argument("--candidate", nargs="+", required=True, help="Candidate .eqtraj files.")
    parser.add_argument("--baseline", nargs="+", required=True, help="Baseline .eqtraj files.")
    parser.add_argument("--output", required=True, help="Output eval_report.json path.")
    parser.add_argument(
        "--allow-legacy-recordings",
        action="store_true",
        help=(
            "Allow trial recordings without a clean report sidecar or with another "
            "observation_revision (for tests only; never enabled by default)."
        ),
    )
    return parser


def main(argv: list[str] | None = None) -> None:
    args = build_arg_parser().parse_args(argv)
    comp = evaluate_trial_files(
        args.benchmark,
        args.candidate,
        args.baseline,
        output_json=args.output,
        allow_legacy_recordings=args.allow_legacy_recordings,
    )
    print(json.dumps(comp.to_dict(), indent=2))


if __name__ == "__main__":
    main()
