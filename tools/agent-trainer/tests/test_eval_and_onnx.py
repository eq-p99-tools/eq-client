"""Unit tests for multi-run arena evaluation and ONNX export."""

from __future__ import annotations

import dataclasses
import json
from pathlib import Path

import pytest
import torch

from eq_agent_trainer.constants import OBS_SCHEMA_VERSION, OBSERVATION_REVISION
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
from eq_agent_trainer.dataset import RecordingReport, write_eqtraj, write_recording_report
from eq_agent_trainer.eval_arena import (
    BENCHMARKS_BY_NAME,
    PHASE1_BENCHMARKS,
    build_arg_parser,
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
        nc = write_eqtraj(cp, header, _make_trial_frames(kills=10 + (i % 2)))
        write_recording_report(
            cp,
            RecordingReport(
                frames=nc,
                bytes=cp.stat().st_size,
                lost=0,
                error=None,
                observation_revision=OBSERVATION_REVISION,
            ),
        )
        nb = write_eqtraj(bp, header, _make_trial_frames(kills=4 + (i % 2)))
        write_recording_report(
            bp,
            RecordingReport(
                frames=nb,
                bytes=bp.stat().st_size,
                lost=0,
                error=None,
                observation_revision=OBSERVATION_REVISION,
            ),
        )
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


def test_eval_arena_empty_trials_and_observation_revision_gate(tmp_path: Path) -> None:
    """Empty trials do not crash, and `evaluate_trial_files` refuses incompatible revisions."""
    # 1. Empty candidate or baseline list returns insufficient-trials result without IndexError
    sample = compute_trial_kpis(_make_trial_frames(kills=5))
    empty_cand = compare_candidate_vs_baseline("solo_flat_melee", [], [sample] * 5)
    assert empty_cand.candidate_significantly_better is False
    assert "got 0 vs 5" in empty_cand.reason
    assert empty_cand.candidate["kills_per_hour"] is None

    empty_both = compare_candidate_vs_baseline("solo_flat_melee", [], [])
    assert empty_both.candidate_significantly_better is False
    assert "got 0 vs 0" in empty_both.reason

    # 2. File-based evaluation revision & sidecar checks
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )

    def _write_trial(
        name: str,
        *,
        kills: int,
        revision: int | None = OBSERVATION_REVISION,
        write_report: bool = True,
        lost: int = 0,
    ) -> Path:
        p = tmp_path / name
        n = write_eqtraj(p, header, _make_trial_frames(kills=kills))
        if write_report:
            write_recording_report(
                p,
                RecordingReport(
                    frames=n,
                    bytes=p.stat().st_size,
                    lost=lost,
                    error="full" if lost > 0 else None,
                    observation_revision=revision,
                ),
            )
        return p

    ok_cand = _write_trial("ok_cand.eqtraj", kills=10)
    ok_base = _write_trial("ok_base.eqtraj", kills=4)
    rev4_cand = _write_trial("rev4_cand.eqtraj", kills=10, revision=4)
    rev4_base = _write_trial("rev4_base.eqtraj", kills=4, revision=4)
    rev1_base = _write_trial("rev1_base.eqtraj", kills=4, revision=1)
    rev3_cand = _write_trial("rev3_cand.eqtraj", kills=10, revision=OBSERVATION_REVISION + 1)
    unmarked_base = _write_trial("unmarked_base.eqtraj", kills=4, revision=None)
    missing_cand = _write_trial("missing_cand.eqtraj", kills=10, write_report=False)
    lossy_base = _write_trial("lossy_base.eqtraj", kills=4, lost=1)

    # Homogeneous revision 4 and homogeneous revision 5 comparisons are both accepted
    assert evaluate_trial_files("solo_flat_melee", [ok_cand], [ok_base]).benchmark == (
        "solo_flat_melee"
    )
    assert evaluate_trial_files("solo_flat_melee", [rev4_cand], [rev4_base]).benchmark == (
        "solo_flat_melee"
    )

    # Mixing revision 4 and revision 5 inside one evaluation comparison is refused by default
    with pytest.raises(ValueError, match=r"mixed observation_revision.*\[4, 5\]"):
        evaluate_trial_files("solo_flat_melee", [ok_cand], [rev4_base])

    # Pre-rev-2 baseline vs current candidate -> refused
    with pytest.raises(ValueError, match=r"for evaluation.*observation_revision=1"):
        evaluate_trial_files("solo_flat_melee", [ok_cand], [rev1_base])

    # Newer revision candidate -> refused
    with pytest.raises(
        ValueError, match=rf"for evaluation.*observation_revision={OBSERVATION_REVISION + 1}"
    ):
        evaluate_trial_files("solo_flat_melee", [rev3_cand], [ok_base])

    # Report missing observation_revision -> refused
    with pytest.raises(
        ValueError, match=r"for evaluation.*missing required 'observation_revision'"
    ):
        evaluate_trial_files("solo_flat_melee", [ok_cand], [unmarked_base])

    # Missing report sidecar -> refused
    with pytest.raises(ValueError, match=r"for evaluation.*missing report sidecar"):
        evaluate_trial_files("solo_flat_melee", [missing_cand], [ok_base])

    # Incomplete/lossy trial even with the current revision -> refused
    with pytest.raises(ValueError, match=r"incomplete trial recording.*lost=1"):
        evaluate_trial_files("solo_flat_melee", [ok_cand], [lossy_base])

    # Explicit opt-in switch allows legacy/test pairs
    allowed = evaluate_trial_files(
        "solo_flat_melee",
        [missing_cand],
        [rev1_base],
        allow_legacy_recordings=True,
    )
    assert allowed.candidate_significantly_better is False  # < 5 trials

    # CLI defaults to strict (False); --allow-legacy-recordings sets True
    cli_default = build_arg_parser().parse_args(
        [
            "--benchmark",
            "solo_flat_melee",
            "--candidate",
            "c.eqtraj",
            "--baseline",
            "b.eqtraj",
            "--output",
            "out.json",
        ]
    )
    assert cli_default.allow_legacy_recordings is False
    cli_opt_in = build_arg_parser().parse_args(
        [
            "--benchmark",
            "solo_flat_melee",
            "--candidate",
            "c.eqtraj",
            "--baseline",
            "b.eqtraj",
            "--output",
            "out.json",
            "--allow-legacy-recordings",
        ]
    )
    assert cli_opt_in.allow_legacy_recordings is True
