"""Unit tests for multi-run arena evaluation and ONNX export."""

from __future__ import annotations

import dataclasses
import json
from pathlib import Path

import pytest
import torch

from eq_agent_trainer.constants import OBS_SCHEMA_VERSION
from eq_agent_trainer.contract import (
    ActionOutcome,
    ActionOutcomeStage,
    AgentEvent,
    AgentIntent,
    CombatIntent,
    GoalDirective,
    LocomotionIntent,
    TargetAction,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.dataset import write_eqtraj
from eq_agent_trainer.eval_arena import (
    BENCHMARKS_BY_NAME,
    PHASE1_BENCHMARKS,
    compare_candidate_vs_baseline,
    compute_trial_kpis,
    evaluate_trial_files,
)
from eq_agent_trainer.export_onnx import export_policy_to_onnx
from eq_agent_trainer.model import TacticalPolicyNet
from tests.synthetic_fixtures import make_solo_obs


def _make_trial_frames(*, kills: int, total_ticks: int = 100) -> list[TrajectoryFrame]:
    base = make_solo_obs(tick_ms=1000)
    frames: list[TrajectoryFrame] = []
    kill_ticks = set(range(10, 10 + kills * 5, 5)) if kills > 0 else set()
    for t in range(total_ticks):
        events: list[AgentEvent] = [
            AgentEvent(kind="CombatHit", attacker_id=100, defender_id=201, damage=20, is_melee=True)
        ]
        if t in kill_ticks:
            events.append(AgentEvent(kind="ActorDied", spawn_id=201, was_target=True))
        obs = dataclasses.replace(
            base,
            tick_ms=1000 + t * 100,
            events=tuple(events),
            action_outcomes=(),
        )
        frames.append(
            TrajectoryFrame(
                schema_version=OBS_SCHEMA_VERSION,
                agent_id=0,
                session_id=1,
                control_epoch=1,
                episode_id=1,
                tick_id=t,
                episode_reset=(t == 0),
                recurrent_reset=(t == 0),
                fallback_tick=False,
                source=TrajectorySource(kind="Model", model_id="cand"),
                obs=obs,
                intent=AgentIntent(
                    locomotion=LocomotionIntent(kind="Steer", forward=0.5, strafe=0.0, turn=0.0),
                    combat=CombatIntent(ability=("Kick" if t % 3 == 0 else None)),
                ),
                applied_steer=(0.5 if t % 2 == 0 else 0.4, 0.0, 0.0),
            )
        )
    return frames


def test_eval_arena_covers_all_5_benchmarks_and_enforces_5_trial_bootstrap_ci(
    tmp_path: Path,
) -> None:
    """Covers all 5 benchmarks (incl. `nav_follow_and_moveto`) and >=5-run non-overlapping CI."""
    names = {b.name for b in PHASE1_BENCHMARKS}
    assert names == {
        "solo_flat_melee",
        "solo_fleeing_and_obstacles",
        "solo_adds_and_rest",
        "group_tank_2dps",
        "nav_follow_and_moveto",
    }
    assert BENCHMARKS_BY_NAME["nav_follow_and_moveto"].primary_kpi == "goal_compliance_pct"

    # Compute KPIs on synthetic trials
    cand_kpis = [compute_trial_kpis(_make_trial_frames(kills=10 + (i % 2))) for i in range(5)]
    base_kpis = [compute_trial_kpis(_make_trial_frames(kills=4 + (i % 2))) for i in range(5)]

    # Fewer than 5 trials MUST NOT declare candidate significantly better
    too_few = compare_candidate_vs_baseline("solo_flat_melee", cand_kpis[:4], base_kpis[:4])
    assert too_few.candidate_significantly_better is False

    # >= 5 trials with clearly disjoint 95% bootstrap CIs -> significantly better
    good = compare_candidate_vs_baseline("solo_flat_melee", cand_kpis, base_kpis)
    assert good.candidate_significantly_better is True
    assert good.candidate["kills_per_hour"].ci95_low > good.baseline["kills_per_hour"].ci95_high
    assert good.candidate["steer_jerk_l2"].mean > 0.0

    # Overlapping distributions -> NOT declared better
    tied = compare_candidate_vs_baseline("solo_flat_melee", cand_kpis, cand_kpis)
    assert tied.candidate_significantly_better is False

    # File-based evaluation writes eval_report.json
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    cand_files: list[Path] = []
    base_files: list[Path] = []
    for i in range(5):
        cp = tmp_path / f"cand_{i}.eqtraj"
        bp = tmp_path / f"base_{i}.eqtraj"
        write_eqtraj(cp, header, _make_trial_frames(kills=10 + (i % 2)))
        write_eqtraj(bp, header, _make_trial_frames(kills=4 + (i % 2)))
        cand_files.append(cp)
        base_files.append(bp)

    report_path = tmp_path / "eval_report.json"
    comp = evaluate_trial_files("solo_flat_melee", cand_files, base_files, output_json=report_path)
    assert comp.candidate_significantly_better is True
    loaded = json.loads(report_path.read_text(encoding="utf-8"))
    assert loaded["benchmark"] == "solo_flat_melee"
    assert loaded["candidate_significantly_better"] is True


def test_onnx_export_parity_under_1e_4_and_single_agent_cpu_latency(tmp_path: Path) -> None:
    """Export single-step ONNX graph and assert `max_abs_diff < 1e-4` against PyTorch."""
    torch.manual_seed(123)
    model = TacticalPolicyNet().eval()
    out_onnx = tmp_path / "model_best.onnx"

    report = export_policy_to_onnx(model, out_onnx, parity_atol=1e-4, bench_iters=25)
    assert out_onnx.is_file()
    assert report.parity_passed is True
    assert report.max_abs_diff < 1e-4
    assert report.cpu_b1_p50_ms > 0.0
    assert report.cpu_b1_p99_ms >= report.cpu_b1_p50_ms


def test_eval_arena_unseen_leader_assist_latency_from_first_and_empty_ttk() -> None:
    """Unseen FollowMember leader is non-compliant; assist from 1st req; 0 kills -> None."""
    base = make_solo_obs(tick_ms=0)
    follow_goal = GoalDirective(
        kind="FollowMember", member_spawn_id=501, member_revision=1, distance=15.0
    )
    frames: list[TrajectoryFrame] = []
    # Ticks 0..9: leader unseen, DPS repeatedly requests Assist every tick (0..900 ms)
    for t in range(10):
        obs = dataclasses.replace(
            base,
            tick_ms=t * 100,
            goal=follow_goal,
            goal_has_live_target=False,
            target=None,
            nearby=(),
            group=(),
            events=(),
            action_outcomes=(),
        )
        frames.append(
            TrajectoryFrame(
                schema_version=OBS_SCHEMA_VERSION,
                agent_id=0,
                session_id=1,
                control_epoch=1,
                episode_id=1,
                tick_id=t,
                episode_reset=(t == 0),
                recurrent_reset=(t == 0),
                fallback_tick=False,
                source=TrajectorySource(kind="Model", model_id="cand"),
                obs=obs,
                intent=AgentIntent(
                    locomotion=LocomotionIntent(kind="Idle"),
                    combat=CombatIntent(
                        target=TargetAction(kind="Assist", spawn_id=501, revision=1)
                    ),
                ),
                applied_steer=(0.0, 0.0, 0.0),
            )
        )
    # Tick 10 (1000 ms): TargetChanged confirms; still 0 kills and leader unseen
    confirm_obs = dataclasses.replace(
        frames[-1].obs,
        tick_ms=1000,
        action_outcomes=(
            ActionOutcome(
                origin_tick_id=0,
                head="Target",
                stage=ActionOutcomeStage(kind="Confirmed", confirmation="TargetChanged"),
            ),
        ),
    )
    frames.append(
        dataclasses.replace(
            frames[-1],
            tick_id=10,
            episode_reset=False,
            recurrent_reset=False,
            obs=confirm_obs,
            intent=AgentIntent(
                locomotion=LocomotionIntent(kind="Idle"),
                combat=CombatIntent(),
            ),
            action_outcomes=confirm_obs.action_outcomes,
        )
    )

    kpis = compute_trial_kpis(frames)
    assert kpis.goal_compliance_pct == pytest.approx(0.0)
    assert kpis.dps_assist_latency_ms == pytest.approx(1000.0)
    assert kpis.mean_ttk_sec is None

    # Comparing trials with 0 kills (mean_ttk_sec=None) serializes cleanly without claiming 0.0 TTK
    comp = compare_candidate_vs_baseline("nav_follow_and_moveto", [kpis] * 5, [kpis] * 5)
    assert comp.candidate["mean_ttk_sec"] is None
    assert comp.to_dict()["candidate"]["mean_ttk_sec"] is None
