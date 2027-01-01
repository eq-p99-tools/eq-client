"""Tests for pre-play BC grading: role splits, 1 s events, loco changes, post-death masking."""

from __future__ import annotations

import dataclasses
import json
from pathlib import Path

import numpy as np
import pytest
from synthetic_fixtures import make_abilities, make_actor, make_group_obs

from eq_agent_trainer.bc_grading import (
    PrePlayQualityBars,
    compute_locomotion_change_metrics,
    compute_post_death_return_flags,
    compute_preplay_grading_report,
    evaluate_preplay_quality_bars,
    format_preplay_grading_comparison,
)
from eq_agent_trainer.constants import ABILITY_SLOTS, OBS_SCHEMA_VERSION, OBSERVATION_REVISION
from eq_agent_trainer.contract import (
    AgentEvent,
    AgentIntent,
    AgentObservation,
    CombatIntent,
    GoalDirective,
    LocomotionIntent,
    TargetAction,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.dataset import RecordingReport, write_eqtraj, write_recording_report
from eq_agent_trainer.featurizer import FeaturizerConfig
from eq_agent_trainer.grade_bc import grade_checkpoint_on_recordings, main as grade_bc_main
from eq_agent_trainer.model import TacticalPolicyNet, save_policy_weights
from eq_agent_trainer.train_bc import (
    BCTrainConfig,
    EpisodeActionPredictions,
    load_episodes_from_paths,
    prepare_episode,
)

TAUNT_IDX = 1 + ABILITY_SLOTS.index("Taunt")
KICK_IDX = 1 + ABILITY_SLOTS.index("Kick")


def _make_obs(
    *,
    tick_ms: int,
    role: str = "MainTank",
    goal_kind: str = "HoldCamp",
    posture: str = "Standing",
    events: tuple[AgentEvent, ...] = (),
    nearby: tuple = (),
    target=None,
    auto_attack_on: bool = False,
) -> AgentObservation:
    base = make_group_obs(tick_ms=tick_ms)
    if goal_kind == "HoldCamp":
        goal = GoalDirective(kind="HoldCamp", x=10.0, y=20.0, z=0.0, radius=25.0, role=role)
    elif goal_kind == "AssistMember":
        goal = GoalDirective(
            kind="AssistMember",
            member_spawn_id=101,
            member_revision=2,
            role=role,
        )
    elif goal_kind == "MoveTo":
        goal = GoalDirective(kind="MoveTo", x=10.0, y=20.0, z=0.0, stop_radius=5.0)
    elif goal_kind == "Idle":
        goal = GoalDirective(kind="Idle")
    else:
        goal = GoalDirective(kind="Rest", target_hp_pct=85)

    self_state = dataclasses.replace(
        base.self_state,
        posture=posture,  # type: ignore[arg-type]
        auto_attack_on=auto_attack_on,
        abilities=make_abilities(ready=("Kick", "Bash", "Taunt")),
    )
    return dataclasses.replace(
        base,
        goal=goal,
        self_state=self_state,
        nearby=nearby if nearby else base.nearby,
        target=target,
        events=events,
    )


def _make_frame(
    obs: AgentObservation,
    *,
    agent_id: int = 1,
    session_id: int = 1,
    admission_id: int = 1,
    episode_id: int = 1,
    tick_id: int = 1,
    loco_kind: str = "Idle",
    target_action: TargetAction | None = None,
    auto_attack: bool | None = None,
    ability: str | None = None,
    episode_reset: bool = False,
    recurrent_reset: bool = False,
) -> TrajectoryFrame:
    if loco_kind == "StickTarget":
        loco = LocomotionIntent(kind="StickTarget", desired_range=8.0)
    elif loco_kind == "NavigateToGoal":
        loco = LocomotionIntent(kind="NavigateToGoal")
    else:
        loco = LocomotionIntent(kind="Idle")
    intent = AgentIntent(
        locomotion=loco,
        combat=CombatIntent(
            target=target_action or TargetAction(kind="NoChange"),
            auto_attack=auto_attack,
            ability=ability,  # type: ignore[arg-type]
            posture=None,
        ),
        social=None,
    )
    return TrajectoryFrame(
        agent_id=agent_id,
        session_id=session_id,
        admission_id=admission_id,
        episode_id=episode_id,
        tick_id=tick_id,
        episode_reset=episode_reset,
        recurrent_reset=recurrent_reset,
        fallback_tick=False,
        source=TrajectorySource(kind="Heuristic"),
        obs=obs,
        intent=intent,
        applied_steer=None,
    )


def test_post_death_return_flags_exclude_walk_back_across_episode_and_reset_on_gap() -> None:
    """Post-death walk-back stays excluded across respawn/episode reset and clears at camp."""
    f0 = _make_frame(_make_obs(tick_ms=1000, goal_kind="HoldCamp"), episode_id=1, tick_id=1)
    f1 = _make_frame(
        _make_obs(
            tick_ms=1100,
            goal_kind="HoldCamp",
            posture="Dead",
            events=(AgentEvent(kind="SelfDied"),),
        ),
        episode_id=1,
        tick_id=2,
    )
    # Respawn opens a new admission & episode with MoveTo and Idle regroup before HoldCamp.
    f2 = _make_frame(
        _make_obs(
            tick_ms=5000,
            goal_kind="MoveTo",
            events=(AgentEvent(kind="SelfRespawned", zone="qeytoqrg"),),
        ),
        admission_id=2,
        episode_id=2,
        tick_id=3,
        episode_reset=True,
        recurrent_reset=True,
    )
    f3 = _make_frame(
        _make_obs(tick_ms=5100, goal_kind="Idle"),
        admission_id=2,
        episode_id=2,
        tick_id=4,
    )
    f4 = _make_frame(
        _make_obs(tick_ms=5200, goal_kind="HoldCamp"),
        admission_id=2,
        episode_id=2,
        tick_id=5,
    )

    flags = compute_post_death_return_flags([f0, f1, f2, f3, f4])
    assert flags == [False, True, True, True, False]

    # A recording gap between f2 and f3 resets post-death tracking cleanly.
    flags_with_gap = compute_post_death_return_flags([f0, f1, f2, f3, f4], gap_offsets=(3,))
    assert flags_with_gap == [False, True, True, False, False]


def test_preplay_grading_splits_roles_and_separates_5_vs_10_tick_windows() -> None:
    """±10-tick (1 s) matches 7-tick offsets missed by ±5-tick, with separate tank/helper slices."""
    mob_a = make_actor(spawn_id=501, revision=1, distance=8.0, hp_pct=80)
    mob_b = make_actor(spawn_id=502, revision=1, distance=12.0, hp_pct=90)
    cfg = BCTrainConfig(burn_in=0, train_len=16, device="cpu", use_bf16=False)

    # MainTank episode (20 ticks): Taunt at t=2, Kick at t=4, AttackOn at t=1.
    tank_frames = []
    for t in range(20):
        obs = _make_obs(
            tick_ms=1000 + t * 100,
            role="MainTank",
            goal_kind="HoldCamp",
            nearby=(mob_a, mob_b),
            target=mob_a,
            auto_attack_on=(t >= 2),
        )
        tank_frames.append(
            _make_frame(
                obs,
                agent_id=1,
                tick_id=t + 1,
                loco_kind="StickTarget" if t >= 1 else "Idle",
                auto_attack=True if t == 1 else None,
                ability="Taunt" if t == 2 else ("Kick" if t == 4 else None),
            )
        )
    tank_ep = prepare_episode((1, 1, 1), tank_frames, cfg, is_group=True)

    # Helper episode (20 ticks): Kick at t=5, AttackOn at t=2.
    helper_frames = []
    for t in range(20):
        obs = _make_obs(
            tick_ms=1000 + t * 100,
            role="MeleeDps",
            goal_kind="AssistMember",
            nearby=(mob_a, mob_b),
            target=mob_a,
            auto_attack_on=(t >= 3),
        )
        helper_frames.append(
            _make_frame(
                obs,
                agent_id=2,
                tick_id=t + 1,
                loco_kind="StickTarget" if t >= 2 else "Idle",
                auto_attack=True if t == 2 else None,
                ability="Kick" if t == 5 else None,
            )
        )
    helper_ep = prepare_episode((2, 1, 1), helper_frames, cfg, is_group=True)

    tank_pred = EpisodeActionPredictions.empty(20)
    tank_pred.mode_valid[:] = True
    tank_pred.ptr_valid[:] = True
    tank_pred.atk_valid[:] = True
    tank_pred.ab_valid[:] = True
    tank_pred.pos_valid[:] = True
    tank_pred.mode_pred[:] = tank_ep.locomotion_mode
    tank_pred.atk_pred[:] = tank_ep.auto_attack
    # Predict Tank Taunt 7 ticks late (t=9 -> misses ±5 ticks, matches ±10 ticks!)
    # and Tank Kick 7 ticks late (t=11).
    tank_pred.ab_pred[9] = TAUNT_IDX
    tank_pred.ab_pred[11] = KICK_IDX

    helper_pred = EpisodeActionPredictions.empty(20)
    helper_pred.mode_valid[:] = True
    helper_pred.ptr_valid[:] = True
    helper_pred.atk_valid[:] = True
    helper_pred.ab_valid[:] = True
    helper_pred.pos_valid[:] = True
    helper_pred.mode_pred[:] = helper_ep.locomotion_mode
    helper_pred.atk_pred[:] = helper_ep.auto_attack
    # Helper predicts exact Kick at t=5, plus 1 spurious extra Taunt at t=15.
    helper_pred.ab_pred[5] = KICK_IDX
    helper_pred.ab_pred[15] = TAUNT_IDX

    report = compute_preplay_grading_report([tank_ep, helper_ep], [tank_pred, helper_pred])

    # Tank Taunt: missed at ±5 ticks (0/1), matched at ±10 ticks (1/1), 0 extra on tank alone.
    assert report.main_tank.taunt_tol5.matched == 0
    assert report.main_tank.taunt_tol5.support == 1
    assert report.main_tank.taunt_1s.matched == 1
    assert report.main_tank.taunt_1s.support == 1
    assert report.main_tank.taunt_1s.extra == 0

    # Helper slice captures the spurious extra taunt (0 support, 1 predicted, 1 extra).
    assert report.helpers.taunt_1s.support == 0
    assert report.helpers.taunt_1s.predicted == 1
    assert report.helpers.taunt_1s.extra == 1
    assert report.helpers.kick_1s.matched == 1
    assert report.helpers.kick_1s.support == 1

    # Combined `all` Taunt has 1 matched / 1 support (100% recall) and 1 extra / 2 predicted (50%),
    # so `taunt_1s_recall` passes (>=85%) while `taunt_1s_extra` fails (>=20%)!
    assert report.all.taunt_1s.recall == pytest.approx(1.0)
    assert report.all.taunt_1s.extra_rate == pytest.approx(0.5)
    assert report.bars_passed["taunt_1s_recall"] is True
    assert report.bars_passed["taunt_1s_extra"] is False
    assert report.bars_passed["auto_attack"] is True
    assert report.bars_passed["passed_all"] is False


def test_taunt_extra_bar_strict_boundary_one_in_five() -> None:
    """`extra < 1 in 5` fails at 1/5 (20.0%) and passes at 1/6 (16.7%)."""
    from eq_agent_trainer.bc_grading import EventWindowSummary, RoleActionGrade
    from eq_agent_trainer.targeting import TargetGameplaySliceMetrics

    def _grade(taunt_matched: int, taunt_sup: int, taunt_pred: int) -> RoleActionGrade:
        extra = taunt_pred - taunt_matched
        return RoleActionGrade(
            exact={},
            tol5={},
            tol10={},
            loco_changes={},
            target_gameplay=TargetGameplaySliceMetrics(),
            target_choice_tp=9,
            target_choice_support=10,
            target_choice_recall=0.90,
            target_change_matched=4,
            target_change_support=5,
            target_change_recall=0.80,
            taunt_1s=EventWindowSummary(
                matched=taunt_matched,
                support=taunt_sup,
                predicted=taunt_pred,
                extra=extra,
                recall=taunt_matched / taunt_sup,
                extra_rate=extra / taunt_pred,
            ),
            auto_attack_tp=98,
            auto_attack_support=100,
            auto_attack_predicted=98,
            auto_attack_extra=0,
            auto_attack_recall=0.98,
            auto_attack_extra_rate=0.0,
        )

    at_fifth = _grade(taunt_matched=4, taunt_sup=4, taunt_pred=5)
    res_fail = evaluate_preplay_quality_bars(at_fifth, at_fifth, PrePlayQualityBars())
    assert res_fail["taunt_1s_extra"] is False
    assert res_fail["passed_all"] is False

    below_fifth = _grade(taunt_matched=5, taunt_sup=5, taunt_pred=6)
    res_pass = evaluate_preplay_quality_bars(below_fifth, below_fifth, PrePlayQualityBars())
    assert res_pass["taunt_1s_extra"] is True
    assert res_pass["passed_all"] is True


def test_locomotion_change_metrics_ignore_steady_holds_and_post_death() -> None:
    """Steady holds produce zero locomotion-change support; post-death walk-back is excluded."""
    cfg = BCTrainConfig(burn_in=0, train_len=16, device="cpu", use_bf16=False)
    # 0..3: Idle -> StickTarget (change at t=1), held t=2..3
    # 4: SelfDied, 5: SelfRespawned + MoveTo (NavigateToGoal), 6: HoldCamp (Idle)
    frames = [
        _make_frame(_make_obs(tick_ms=1000, goal_kind="HoldCamp"), tick_id=1, loco_kind="Idle"),
        _make_frame(
            _make_obs(tick_ms=1100, goal_kind="HoldCamp"), tick_id=2, loco_kind="StickTarget"
        ),
        _make_frame(
            _make_obs(tick_ms=1200, goal_kind="HoldCamp"), tick_id=3, loco_kind="StickTarget"
        ),
        _make_frame(
            _make_obs(tick_ms=1300, goal_kind="HoldCamp"), tick_id=4, loco_kind="StickTarget"
        ),
        _make_frame(
            _make_obs(
                tick_ms=1400,
                goal_kind="HoldCamp",
                posture="Dead",
                events=(AgentEvent(kind="SelfDied"),),
            ),
            tick_id=5,
            loco_kind="Idle",
        ),
        _make_frame(
            _make_obs(
                tick_ms=1500,
                goal_kind="MoveTo",
                events=(AgentEvent(kind="SelfRespawned", zone="qeytoqrg"),),
            ),
            tick_id=6,
            loco_kind="NavigateToGoal",
        ),
        _make_frame(_make_obs(tick_ms=1600, goal_kind="HoldCamp"), tick_id=7, loco_kind="Idle"),
    ]
    ep = prepare_episode((1, 1, 1), frames, cfg)
    pred = EpisodeActionPredictions.empty(len(frames))
    pred.mode_valid[:] = True
    pred.ptr_valid[:] = True
    pred.atk_valid[:] = True
    pred.ab_valid[:] = True
    pred.pos_valid[:] = True
    # Model matches steady holds (t=2..3) and gets t=1 wrong (predicts Idle instead of StickTarget)
    # and also gets post-death t=5 wrong.
    pred.mode_pred[:] = ep.locomotion_mode
    pred.mode_pred[1] = 0  # Idle instead of StickTarget
    pred.mode_pred[5] = 0  # Idle instead of NavigateToGoal (post-death -> must be excluded!)

    loco = compute_locomotion_change_metrics([ep], [pred])
    # Only the genuine combat transition at t=1 counts (t=5 and t=6 follow post-death return).
    assert loco["loco:StickTarget"].support == 1
    assert loco["loco:StickTarget"].true_positives == 0
    assert loco["loco:NavigateToGoal"].support == 0

    rep = compute_preplay_grading_report([ep], [pred])
    assert rep.excluded_post_death_return_ticks == 2


def test_grade_bc_cli_and_side_by_side_formatter(tmp_path: Path) -> None:
    """Standalone `grade_bc` evaluates a saved checkpoint on held-out + train without retraining."""
    mob_a = make_actor(spawn_id=601, revision=1, distance=8.0, hp_pct=80)
    mob_b = make_actor(spawn_id=602, revision=1, distance=8.0, hp_pct=80)

    def _write_run(path: Path, session_id: int) -> None:
        frames = []
        for t in range(8):
            obs = _make_obs(
                tick_ms=1000 + t * 100,
                role="MainTank",
                goal_kind="HoldCamp",
                nearby=(mob_a, mob_b),
                target=None if t == 0 else mob_a,
                auto_attack_on=(t >= 2),
            )
            frames.append(
                _make_frame(
                    obs,
                    agent_id=1,
                    session_id=session_id,
                    tick_id=t + 1,
                    loco_kind="StickTarget" if t >= 1 else "Idle",
                    target_action=(
                        TargetAction(kind="Select", spawn_id=601, revision=1) if t == 0 else None
                    ),
                    auto_attack=True if t == 1 else None,
                    ability="Taunt" if t == 2 else None,
                )
            )
        hdr = TrajectoryFileHeader(
            schema_version=OBS_SCHEMA_VERSION,
            created_unix_ms=1_766_800_000_000,
            zstd_compressed=False,
            debug_text_included=False,
            host_kind="Headless",
        )
        write_eqtraj(path, hdr, frames)
        write_recording_report(
            path,
            RecordingReport(
                frames=len(frames),
                bytes=path.stat().st_size,
                lost=0,
                error=None,
                observation_revision=OBSERVATION_REVISION,
                group_lines_spoken=False,
                target_tie_rule_version=3,
                assists_requested=0,
            ),
        )

    train_path = tmp_path / "train_run.eqtraj"
    heldout_path = tmp_path / "heldout_run.eqtraj"
    _write_run(train_path, session_id=1)
    _write_run(heldout_path, session_id=2)

    ckpt_path = tmp_path / "model_best.pt"
    fcfg = FeaturizerConfig(allow_steer=False)
    save_policy_weights(TacticalPolicyNet(), ckpt_path, policy_version=1, featurizer_config=fcfg)

    heldout_m, train_m = grade_checkpoint_on_recordings(
        ckpt_path,
        [heldout_path],
        train_paths=[train_path],
        device="cpu",
        burn_in=0,
        train_len=8,
    )
    assert train_m is not None
    assert heldout_m.preplay_grading is not None
    assert train_m.preplay_grading is not None
    assert "ability:Taunt" in heldout_m.action_metrics_tol5
    assert "ability:Taunt" in heldout_m.action_metrics_tol10

    table = format_preplay_grading_comparison(heldout_m.preplay_grading, train_m.preplay_grading)
    assert "main_tank:taunt_tol5 (0.5s)" in table
    assert "main_tank:taunt_tol10 (1.0s)" in table
    assert "train=" in table

    out_json = tmp_path / "grade.json"
    grade_bc_main(
        [
            "--checkpoint",
            str(ckpt_path),
            "--heldout",
            str(heldout_path),
            "--train",
            str(train_path),
            "--output",
            str(out_json),
            "--device",
            "cpu",
            "--burn-in",
            "0",
            "--train-len",
            "8",
        ]
    )
    loaded = json.loads(out_json.read_text(encoding="utf-8"))
    assert "preplay_grading" in loaded["heldout"]
    assert "action_metrics_tol5" in loaded["heldout"]
    assert "action_metrics_tol10" in loaded["heldout"]
    assert loaded["train"] is not None

    # Loading via load_episodes_from_paths populates `post_death_return`.
    loaded_eps = load_episodes_from_paths(
        [heldout_path],
        BCTrainConfig(burn_in=0, train_len=8, device="cpu", use_bf16=False),
        featurizer_config=fcfg,
    )
    assert len(loaded_eps) == 1
    assert loaded_eps[0].post_death_return is not None
    assert not bool(np.any(loaded_eps[0].post_death_return))
