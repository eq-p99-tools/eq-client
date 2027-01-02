"""Tests for pre-play BC grading: role splits, 1 s events, loco changes, post-death masking."""

from __future__ import annotations

import dataclasses
import json
from pathlib import Path

import numpy as np
import pytest

from eq_agent_trainer.bc_grading import (
    PrePlayQualityBars,
    compute_auto_attack_max_flip_streak,
    compute_auto_attack_misses_on_target_change_tick,
    compute_dead_or_unconscious_flags,
    compute_locomotion_change_metrics,
    compute_post_death_return_flags,
    compute_preplay_grading_report,
    compute_wrong_place_flags,
    count_recording_deaths,
    evaluate_preplay_quality_bars,
    format_preplay_grading_comparison,
    not_measurable_bars,
)
from eq_agent_trainer.constants import ABILITY_SLOTS, OBS_SCHEMA_VERSION, OBSERVATION_REVISION
from eq_agent_trainer.contract import (
    AgentEvent,
    AgentIntent,
    AgentObservation,
    CombatIntent,
    GoalDirective,
    GroupMemberObs,
    LocomotionIntent,
    TargetAction,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.dataset import (
    RecordingReport,
    file_sha256,
    write_eqtraj,
    write_recording_report,
)
from eq_agent_trainer.featurizer import FeaturizerConfig
from eq_agent_trainer.grade_bc import (
    grade_checkpoint_on_recordings,
    grade_checkpoint_verdict,
)
from eq_agent_trainer.grade_bc import main as grade_bc_main
from eq_agent_trainer.model import TacticalPolicyNet, save_policy_weights
from eq_agent_trainer.train_bc import (
    BCTrainConfig,
    EpisodeActionPredictions,
    PreparedEpisode,
    collate_windows,
    compute_bc_chunk_loss,
    load_episodes_from_paths,
    match_events_within_tolerance,
    prepare_episode,
)
from tests.synthetic_fixtures import make_abilities, make_actor, make_group_obs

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
        loco = LocomotionIntent(kind="StickTarget", spawn_id=501, revision=1, desired_range=8.0)
    elif loco_kind == "NavigateToGoal":
        loco = LocomotionIntent(kind="NavigateTo", x=10.0, y=20.0, stop_radius=5.0)
    else:
        loco = LocomotionIntent(kind="Idle")
    intent = AgentIntent(
        locomotion=loco,
        combat=CombatIntent(
            target=target_action,
            auto_attack=auto_attack,
            ability=ability,  # type: ignore[arg-type]
            posture=None,
        ),
        social=(),
    )
    return TrajectoryFrame(
        schema_version=OBS_SCHEMA_VERSION,
        control_epoch=1,
        agent_id=agent_id,
        session_id=session_id,
        episode_id=episode_id,
        tick_id=tick_id,
        episode_reset=episode_reset,
        recurrent_reset=recurrent_reset,
        fallback_tick=False,
        source=TrajectorySource(kind="Heuristic"),
        obs=obs,
        intent=intent,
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
        episode_id=2,
        tick_id=3,
        episode_reset=True,
        recurrent_reset=True,
    )
    f3 = _make_frame(
        _make_obs(tick_ms=5100, goal_kind="Idle"),
        episode_id=2,
        tick_id=4,
    )
    f4 = _make_frame(
        _make_obs(tick_ms=5200, goal_kind="HoldCamp"),
        episode_id=2,
        tick_id=5,
    )

    flags = compute_post_death_return_flags([f0, f1, f2, f3, f4])
    assert flags == [False, True, True, True, False]

    # A recording gap between f2 and f3 resets post-death tracking cleanly.
    flags_with_gap = compute_post_death_return_flags([f0, f1, f2, f3, f4], gap_offsets=(3,))
    assert flags_with_gap == [False, True, True, False, False]


def test_post_death_return_spans_double_zone_change_and_spawn_id_change() -> None:
    """Two ZoneChanged hops with changing spawn/admission/episode IDs stay one walk-back."""
    camp_pos = (10.0, 20.0, 0.0)
    bind_pos = (-250.0, 20.0, 0.0)
    watch_pos = (-160.0, 20.0, 0.0)

    def _obs_at(
        tick_ms: int,
        *,
        spawn_id: int,
        admission_id: int,
        pos: tuple[float, float, float],
        goal_kind: str,
        camp_center: tuple[float, float, float] = camp_pos,
        posture: str = "Standing",
        events: tuple[AgentEvent, ...] = (),
    ):
        base = _make_obs(
            tick_ms=tick_ms,
            goal_kind=goal_kind,
            posture=posture,
            events=events,
        )
        goal = (
            dataclasses.replace(base.goal, x=camp_center[0], y=camp_center[1], z=camp_center[2])
            if goal_kind == "HoldCamp"
            else base.goal
        )
        return dataclasses.replace(
            base,
            admission_id=admission_id,
            goal=goal,
            self_state=dataclasses.replace(base.self_state, spawn_id=spawn_id, pos=pos),
        )

    frames = [
        # 0: Normal camp hold at (10, 20), spawn_id=234, admission_id=100.
        _make_frame(
            _obs_at(1000, spawn_id=234, admission_id=100, pos=camp_pos, goal_kind="HoldCamp"),
            episode_id=1,
            tick_id=1,
        ),
        # 1: SelfDied at camp.
        _make_frame(
            _obs_at(
                1100,
                spawn_id=234,
                admission_id=100,
                pos=camp_pos,
                goal_kind="AssistMember",
                posture="Dead",
                events=(AgentEvent(kind="SelfDied"),),
            ),
            episode_id=1,
            tick_id=2,
        ),
        # 2: First ZoneChanged + SelfRespawned in public bind zone (spawn_id=1005, admission=200).
        _make_frame(
            _obs_at(
                1500,
                spawn_id=1005,
                admission_id=200,
                pos=bind_pos,
                goal_kind="MoveTo",
                events=(
                    AgentEvent(kind="ZoneChanged", zone="qeytoqrg", admission_id=200),
                    AgentEvent(kind="SelfRespawned", zone="qeytoqrg"),
                ),
            ),
            episode_id=2,
            tick_id=3,
            episode_reset=True,
            recurrent_reset=True,
        ),
        # 3: Second ZoneChanged hopping into the instanced zone copy (spawn_id=245, admission=300).
        _make_frame(
            _obs_at(
                5000,
                spawn_id=245,
                admission_id=300,
                pos=bind_pos,
                goal_kind="MoveTo",
                events=(AgentEvent(kind="ZoneChanged", zone="qeytoqrg", admission_id=300),),
            ),
            episode_id=3,
            tick_id=4,
            episode_reset=True,
            recurrent_reset=True,
        ),
        # 4: Watch spot HoldCamp outside own camp -> graded (False), walk-back continues.
        _make_frame(
            _obs_at(
                8000,
                spawn_id=245,
                admission_id=300,
                pos=watch_pos,
                goal_kind="HoldCamp",
                camp_center=watch_pos,
            ),
            episode_id=4,
            tick_id=5,
            episode_reset=True,
        ),
        # 5: Second MoveTo leg back to own camp -> still excluded (True).
        _make_frame(
            _obs_at(12000, spawn_id=245, admission_id=300, pos=watch_pos, goal_kind="MoveTo"),
            episode_id=5,
            tick_id=6,
            episode_reset=True,
        ),
        # 6: Arrives back inside own camp under HoldCamp -> graded (False) & ends walk!
        _make_frame(
            _obs_at(
                16000,
                spawn_id=245,
                admission_id=300,
                pos=(18.0, 20.0, 0.0),
                goal_kind="HoldCamp",
                camp_center=camp_pos,
            ),
            episode_id=6,
            tick_id=7,
            episode_reset=True,
        ),
        # 7: Later normal pull MoveTo after returning to camp -> NOT excluded (False)!
        _make_frame(
            _obs_at(
                20000,
                spawn_id=245,
                admission_id=300,
                pos=(18.0, 20.0, 0.0),
                goal_kind="MoveTo",
            ),
            episode_id=7,
            tick_id=8,
            episode_reset=True,
        ),
    ]

    assert compute_post_death_return_flags(frames) == [
        False,
        True,
        True,
        True,
        False,
        True,
        False,
        False,
    ]


def test_walk_back_goes_on_after_the_watching_spot_and_self_defense() -> None:
    """Waiting and fighting at the watching spot count, the second leg to camp does not."""

    def frame(tick: int, goal_kind: str, *, spot: bool = False, died: bool = False):
        obs = _make_obs(
            tick_ms=tick * 100,
            goal_kind=goal_kind,
            events=(AgentEvent(kind="SelfDied"),) if died else (),
        )
        if spot:
            obs = dataclasses.replace(obs, goal=dataclasses.replace(obs.goal, x=400.0))
        return _make_frame(obs, tick_id=tick)

    frames = [
        frame(1, "HoldCamp"),
        frame(2, "HoldCamp", died=True),
        frame(3, "MoveTo"),
        frame(4, "HoldCamp", spot=True),
        frame(5, "AssistMember"),
        frame(6, "MoveTo"),
        frame(7, "HoldCamp"),
        # A later walk to camp, such as after a pull, is not a walk back from a death.
        frame(8, "MoveTo"),
    ]
    camp = frames[0].obs
    assert camp.goal.radius >= np.hypot(
        camp.self_state.pos[0] - camp.goal.x, camp.self_state.pos[1] - camp.goal.y
    )
    flags = compute_post_death_return_flags(frames)
    assert flags == [False, True, True, False, False, True, False, False]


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

    one_event_bars = PrePlayQualityBars(
        min_target_choice_events=1,
        min_tank_target_change_events=1,
        min_taunt_events=1,
        min_auto_attack_events=1,
    )
    report = compute_preplay_grading_report(
        [tank_ep, helper_ep], [tank_pred, helper_pred], bars=one_event_bars
    )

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

    one_event_bars = PrePlayQualityBars(
        min_target_choice_events=1,
        min_tank_target_change_events=1,
        min_taunt_events=1,
        min_auto_attack_events=1,
    )
    at_fifth = _grade(taunt_matched=4, taunt_sup=4, taunt_pred=5)
    res_fail = evaluate_preplay_quality_bars(at_fifth, at_fifth, one_event_bars)
    assert res_fail["taunt_1s_extra"] is False
    assert res_fail["passed_all"] is False

    below_fifth = _grade(taunt_matched=5, taunt_sup=5, taunt_pred=6)
    res_pass = evaluate_preplay_quality_bars(below_fifth, below_fifth, one_event_bars)
    assert res_pass["taunt_1s_extra"] is True
    assert res_pass["passed_all"] is True


def test_bars_need_enough_events_and_hold_for_each_role() -> None:
    """Per-bar minimums (30/15/20/150) mark small samples not measurable; roles hold separately."""
    from eq_agent_trainer.bc_grading import EventWindowSummary, RoleActionGrade
    from eq_agent_trainer.targeting import TargetGameplaySliceMetrics

    def grade(
        *,
        choice: tuple[int, int] = (0, 0),
        change: tuple[int, int] = (0, 0),
        taunt: tuple[int, int] = (0, 0),
        attack: tuple[int, int] = (0, 0),
    ) -> RoleActionGrade:
        c_tp, c_sup = choice
        sw_tp, sw_sup = change
        t_tp, t_sup = taunt
        a_tp, a_sup = attack
        return RoleActionGrade(
            exact={},
            tol5={},
            tol10={},
            loco_changes={},
            target_gameplay=TargetGameplaySliceMetrics(),
            target_choice_tp=c_tp,
            target_choice_support=c_sup,
            target_choice_recall=(c_tp / c_sup) if c_sup else None,
            target_change_matched=sw_tp,
            target_change_support=sw_sup,
            target_change_recall=(sw_tp / sw_sup) if sw_sup else None,
            taunt_1s=EventWindowSummary(
                t_tp, t_sup, t_tp, 0, (t_tp / t_sup) if t_sup else None, 0.0 if t_tp else None
            ),
            auto_attack_tp=a_tp,
            auto_attack_support=a_sup,
            auto_attack_predicted=a_tp,
            auto_attack_extra=0,
            auto_attack_recall=(a_tp / a_sup) if a_sup else None,
            auto_attack_extra_rate=0.0 if a_tp else None,
        )

    # Just below every bar's default minimum (29, 14, 19, 149) -> all not measurable!
    below_all = grade(choice=(29, 29), change=(14, 14), taunt=(19, 19), attack=(149, 149))
    checks_below = evaluate_preplay_quality_bars(below_all, below_all, helpers_grade=below_all)
    assert set(checks_below.values()) == {None}

    # Exactly at every bar's default minimum (30, 15, 20, 150) -> all measurable and pass!
    at_min = grade(choice=(30, 30), change=(15, 15), taunt=(20, 20), attack=(150, 150))
    checks_at = evaluate_preplay_quality_bars(at_min, at_min, helpers_grade=at_min)
    assert set(checks_at.values()) == {True}

    # Strong helpers cannot mask a weak tank once tank meets the per-bar minimum.
    whole = grade(choice=(198, 200), change=(30, 30), taunt=(25, 25), attack=(345, 350))
    weak_tank = grade(choice=(26, 30), change=(15, 15), taunt=(25, 25), attack=(145, 150))
    strong_helpers = grade(choice=(170, 170), change=(15, 15), taunt=(0, 0), attack=(200, 200))
    assert evaluate_preplay_quality_bars(whole, whole)["target_choice"] is True
    checks_role = evaluate_preplay_quality_bars(whole, weak_tank, helpers_grade=strong_helpers)
    assert checks_role["target_choice"] is False
    assert checks_role["auto_attack"] is False


def test_one_recorded_taunt_matches_only_one_of_two_predictions() -> None:
    assert match_events_within_tolerance([20], [15, 25], tolerance_ticks=10) == 1
    assert match_events_within_tolerance([15, 25], [20], tolerance_ticks=10) == 1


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


def test_auto_attack_extra_bar_at_most_one_in_five_and_per_role() -> None:
    """Hitting extra bar allows at most 1/5 (`<= 20%`), fails above 20%, and holds per role."""
    from eq_agent_trainer.bc_grading import EventWindowSummary, RoleActionGrade
    from eq_agent_trainer.targeting import TargetGameplaySliceMetrics

    def _grade(atk_tp: int, atk_sup: int, atk_pred: int) -> RoleActionGrade:
        atk_extra = atk_pred - atk_tp
        return RoleActionGrade(
            exact={},
            tol5={},
            tol10={},
            loco_changes={},
            target_gameplay=TargetGameplaySliceMetrics(),
            target_choice_tp=10,
            target_choice_support=10,
            target_choice_recall=1.0,
            target_change_matched=10,
            target_change_support=10,
            target_change_recall=1.0,
            taunt_1s=EventWindowSummary(10, 10, 10, 0, 1.0, 0.0),
            auto_attack_tp=atk_tp,
            auto_attack_support=atk_sup,
            auto_attack_predicted=atk_pred,
            auto_attack_extra=atk_extra,
            auto_attack_recall=atk_tp / atk_sup,
            auto_attack_extra_rate=atk_extra / atk_pred if atk_pred else None,
        )

    ten_event_bars = PrePlayQualityBars(
        min_target_choice_events=10,
        min_tank_target_change_events=10,
        min_taunt_events=10,
        min_auto_attack_events=10,
    )
    # Exactly 1 extra in 5 switches (2/10 = 20.0%) passes (`<= 0.20`).
    at_fifth = _grade(atk_tp=8, atk_sup=8, atk_pred=10)
    res_pass = evaluate_preplay_quality_bars(at_fifth, at_fifth, ten_event_bars)
    assert res_pass["auto_attack_extra"] is True

    # Above 1 in 5 switches (3/14 = 21.4%) fails (`> 0.20`).
    above_fifth = _grade(atk_tp=11, atk_sup=11, atk_pred=14)
    res_fail = evaluate_preplay_quality_bars(above_fifth, above_fifth, ten_event_bars)
    assert res_fail["auto_attack_extra"] is False
    assert res_fail["passed_all"] is False

    # Helpers passing cannot hide a tank failing `auto_attack_extra`.
    clean = _grade(atk_tp=50, atk_sup=50, atk_pred=50)
    whole = _grade(atk_tp=61, atk_sup=61, atk_pred=64)  # 3/64 = 4.7% overall
    res_role = evaluate_preplay_quality_bars(
        whole, above_fifth, ten_event_bars, helpers_grade=clean
    )
    assert res_role["auto_attack_extra"] is False


def test_auto_attack_max_flip_streak_counts_alternating_chatter_and_resets() -> None:
    """Longest flip streak counts consecutive alternating AttackOn/Off ticks and respects resets."""
    cfg = BCTrainConfig(burn_in=0, train_len=16, device="cpu", use_bf16=False)
    frames = [
        _make_frame(
            _make_obs(tick_ms=1000 + t * 100, goal_kind="HoldCamp"),
            tick_id=t + 1,
            recurrent_reset=(t == 8),
        )
        for t in range(14)
    ]
    ep = prepare_episode((1, 1, 1), frames, cfg)
    pred = EpisodeActionPredictions.empty(len(frames))
    pred.atk_valid[:] = True

    # No switches -> 0.
    assert compute_auto_attack_max_flip_streak([ep], [pred]) == 0

    # Isolated switches -> 1.
    pred.atk_pred[1] = 1
    pred.atk_pred[4] = 2
    assert compute_auto_attack_max_flip_streak([ep], [pred]) == 1

    # Repeated same command (1, 1, 1) is NOT changing its mind -> still 1.
    pred.atk_pred[:] = 0
    pred.atk_pred[1:4] = [1, 1, 1]
    assert compute_auto_attack_max_flip_streak([ep], [pred]) == 1

    # Alternating chatter across t=1..4 (1, 2, 1, 2) -> streak 4; a 5-tick chatter t=6..10 is
    # broken by `recurrent_reset` at t=8 into [6, 7] (len 2) and [8, 9, 10] (len 3), so max is 4!
    pred.atk_pred[:] = 0
    pred.atk_pred[1:5] = [1, 2, 1, 2]
    pred.atk_pred[6:11] = [1, 2, 1, 2, 1]
    assert compute_auto_attack_max_flip_streak([ep], [pred]) == 4

    # Masking t=3 splits t=1..4 into [1, 2] (len 2) and [4] (len 1) -> [8, 9, 10] (len 3) wins!
    pred.atk_valid[3] = False
    assert compute_auto_attack_max_flip_streak([ep], [pred]) == 3


def test_not_measurable_does_not_stop_play_and_shows_combined_not_a_clean_measure(
    tmp_path: Path,
) -> None:
    """Not-measurable verdict bars keep `may_play=True` and show verdict+select as not clean."""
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

    train_path = tmp_path / "train.eqtraj"
    select_path = tmp_path / "select.eqtraj"
    verdict_path = tmp_path / "verdict.eqtraj"
    _write_run(train_path, session_id=1)
    _write_run(select_path, session_id=2)
    _write_run(verdict_path, session_id=3)

    ckpt_path = tmp_path / "model_best.pt"
    fcfg = FeaturizerConfig(allow_steer=False)
    save_policy_weights(TacticalPolicyNet(), ckpt_path, policy_version=1, featurizer_config=fcfg)
    # `train_bc` lists both train and select in config.json's dataset_files; verdict must still be
    # refused if it matches either, while `--select` is allowed when listed in config.json!
    (tmp_path / "config.json").write_text(
        json.dumps(
            {
                "dataset_files": [
                    {"file": train_path.name, "sha256": file_sha256(train_path)},
                    {"file": select_path.name, "sha256": file_sha256(select_path)},
                ]
            }
        ),
        encoding="utf-8",
    )

    # Verdict matching select is refused.
    with pytest.raises(ValueError, match="part of the training"):
        grade_checkpoint_verdict(
            ckpt_path, [select_path], train_paths=[train_path], select_paths=[select_path]
        )

    run = grade_checkpoint_verdict(
        ckpt_path,
        [verdict_path],
        train_paths=[train_path],
        select_paths=[select_path],
        device="cpu",
        burn_in=0,
        train_len=8,
    )
    assert run.heldout.preplay_grading is not None
    assert run.train is not None and run.train.preplay_grading is not None
    assert not_measurable_bars(run.heldout.preplay_grading)
    assert run.heldout.preplay_grading.bars_passed["passed_all"] is None
    # On this tiny 8-tick run NO bar reached its minimum event count, so `may_play` must be False!
    assert run.heldout.preplay_grading.may_play is False
    assert run.verdict_plus_select_not_a_clean_measure is not None
    combined_grade = run.verdict_plus_select_not_a_clean_measure.preplay_grading
    assert combined_grade is not None
    # Combined verdict + select doubles the event support (2 vs 1).
    assert combined_grade.all.taunt_1s.support == 2
    assert combined_grade.all.auto_attack_support == 2

    table = format_preplay_grading_comparison(
        run.heldout.preplay_grading, run.train.preplay_grading, combined=combined_grade
    )
    assert "not a clean measure" in table
    assert "NO (no bar could be measured)" in table
    assert "auto_attack_flip_streak" in table

    out_json = tmp_path / "grade_with_select.json"
    grade_bc_main(
        [
            "--checkpoint",
            str(ckpt_path),
            "--heldout",
            str(verdict_path),
            "--select",
            str(select_path),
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
    assert loaded["heldout"]["preplay_grading"]["may_play"] is False
    assert loaded["verdict_plus_select_not_a_clean_measure"] is not None


def test_may_play_false_when_no_bar_measurable_and_true_when_partial_bars_pass() -> None:
    """`may_play` is False if zero bars are measurable, True if >=1 bar passes and none fail."""
    mob_a = make_actor(spawn_id=701, revision=1, distance=8.0, hp_pct=80)
    cfg = BCTrainConfig(burn_in=0, train_len=24, device="cpu", use_bf16=False)

    # 1) Empty / unmeasurable recording (all Idle, zero combat events): every bar None -> False!
    empty_frames = [
        _make_frame(_make_obs(tick_ms=1000 + t * 100, goal_kind="HoldCamp"), tick_id=t + 1)
        for t in range(4)
    ]
    empty_ep = prepare_episode((1, 1, 1), empty_frames, cfg, is_group=True)
    empty_pred = EpisodeActionPredictions.empty(len(empty_frames))
    empty_pred.mode_valid[:] = True
    empty_pred.ptr_valid[:] = True
    empty_pred.atk_valid[:] = True
    empty_pred.ab_valid[:] = True
    empty_pred.pos_valid[:] = True
    rep_empty = compute_preplay_grading_report([empty_ep], [empty_pred])
    assert all(v is None for v in rep_empty.bars_passed.values())
    assert rep_empty.may_play is False
    assert "NO (no bar could be measured)" in format_preplay_grading_comparison(rep_empty)

    # 2) Recording with 20 matched Taunts (meets default min_taunt_events=20) and zero
    # multi-target choices / <150 attack toggles -> partial pass allows play and prints counts!
    frames = []
    for t in range(40):
        do_taunt = t % 2 == 0
        obs = _make_obs(
            tick_ms=1000 + t * 100,
            role="MainTank",
            goal_kind="HoldCamp",
            nearby=(mob_a,),
            target=mob_a,
            auto_attack_on=True,
        )
        frames.append(
            _make_frame(
                obs,
                agent_id=1,
                tick_id=t + 1,
                ability="Taunt" if do_taunt else None,
            )
        )
    ep = prepare_episode((1, 1, 1), frames, cfg, is_group=True)
    pred = EpisodeActionPredictions.empty(len(frames))
    pred.mode_valid[:] = True
    pred.ptr_valid[:] = True
    pred.atk_valid[:] = True
    pred.ab_valid[:] = True
    pred.pos_valid[:] = True
    pred.ab_pred[:] = ep.ability
    rep_partial = compute_preplay_grading_report([ep], [pred])
    assert rep_partial.bars_passed["taunt_1s_recall"] is True
    assert rep_partial.bars_passed["taunt_1s_extra"] is True
    assert rep_partial.bars_passed["target_choice"] is None
    assert rep_partial.bars_passed["auto_attack"] is None
    assert rep_partial.bars_passed["passed_all"] is None
    assert rep_partial.may_play is True
    rendered = format_preplay_grading_comparison(rep_partial)
    assert "does not stop play" in rendered
    assert "n=20, fails at >=4 misses, has 0" in rendered
    assert "pred=20, fails at >=4 extras" in rendered
    assert "n=0 < 30" in rendered

    # 3) The whole run passes its choices, but the tank alone fails: the line says so.
    whole = dataclasses.replace(
        rep_partial.all,
        target_choice_tp=196,
        target_choice_support=200,
        target_choice_recall=0.98,
    )
    weak_tank = dataclasses.replace(
        rep_partial.main_tank,
        target_choice_tp=26,
        target_choice_support=30,
        target_choice_recall=26 / 30,
    )
    checks = evaluate_preplay_quality_bars(whole, weak_tank, helpers_grade=rep_partial.helpers)
    assert checks["target_choice"] is False
    rendered = format_preplay_grading_comparison(
        dataclasses.replace(rep_partial, all=whole, main_tank=weak_tank, bars_passed=checks)
    )
    assert (
        "FAILED (n=200, fails at >=21 misses, has 4; tank: n=30, fails at >=4 misses, has 4; "
        "helpers: n=0 < 30)"
    ) in rendered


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

    # The same run under another name is refused, whether it was given as a training run ...
    renamed = tmp_path / "renamed.eqtraj"
    renamed.write_bytes(train_path.read_bytes())
    with pytest.raises(ValueError, match="part of the training"):
        grade_checkpoint_on_recordings(ckpt_path, [renamed], train_paths=[train_path])
    # ... or stands in the configuration beside the checkpoint.
    config = tmp_path / "config.json"
    entry = {"file": train_path.name, "sha256": file_sha256(train_path)}
    config.write_text(json.dumps({"dataset_files": [entry]}), encoding="utf-8")
    with pytest.raises(ValueError, match="part of the training"):
        grade_checkpoint_on_recordings(ckpt_path, [renamed])
    # The second verdict run is checked as well.
    with pytest.raises(ValueError, match="part of the training"):
        grade_checkpoint_on_recordings(ckpt_path, [heldout_path, renamed])

    table = format_preplay_grading_comparison(heldout_m.preplay_grading, train_m.preplay_grading)
    assert "main_tank:taunt_tol5 (0.5s)" in table
    assert "main_tank:taunt_tol10 (1.0s)" in table
    assert "train=" in table
    assert "taunt_1s_recall              not measurable" in table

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


def test_dead_or_unconscious_flags_and_counterexample_tick_before_death() -> None:
    """Dead/unconscious flags only ticks whose observation shows dead or unconscious."""
    obs_alive = _make_obs(tick_ms=1000, posture="Standing")
    obs_just_before = dataclasses.replace(
        _make_obs(tick_ms=1100, posture="Standing"),
        self_state=dataclasses.replace(obs_alive.self_state, hp_pct=1, unconscious=False),
    )
    obs_unconscious = dataclasses.replace(
        _make_obs(tick_ms=1200, posture="Standing"),
        self_state=dataclasses.replace(obs_alive.self_state, hp_pct=0, unconscious=True),
    )
    obs_dead = _make_obs(
        tick_ms=1300,
        posture="Dead",
        events=(AgentEvent(kind="SelfDied"),),
    )
    obs_after = _make_obs(tick_ms=1400, posture="Standing")
    frames = [
        _make_frame(obs_alive, tick_id=1),
        _make_frame(obs_just_before, tick_id=2),
        _make_frame(obs_unconscious, tick_id=3),
        _make_frame(obs_dead, tick_id=4),
        _make_frame(obs_after, tick_id=5),
    ]

    # Tick immediately before death (1% HP, alive & conscious) MUST count (False).
    assert compute_dead_or_unconscious_flags(frames) == [False, False, True, True, False]
    assert count_recording_deaths(frames) == 1


def test_wrong_place_flags_viewer_only_boundary_and_gap_reset() -> None:
    """Wrong-place flags only the misperceiving viewer, keeps others & outside ticks in."""

    def _slot_obs(
        *,
        tick_ms: int,
        self_sid: int,
        self_pos: tuple[float, float, float],
        seen_members: tuple[tuple[int, tuple[float, float, float] | None], ...],
        nearby_members: tuple[tuple[int, tuple[float, float, float]], ...] = (),
    ) -> AgentObservation:
        base = _make_obs(tick_ms=tick_ms, goal_kind="HoldCamp")
        group = tuple(
            GroupMemberObs(
                roster_index=i,
                name="",
                spawn_id=sid,
                revision=1,
                class_id=1,
                hp_pct=100,
                pos=pos,
                distance=(
                    None if pos is None else float(np.linalg.norm(np.subtract(pos, self_pos)))
                ),
                is_leader=(i == 0),
            )
            for i, (sid, pos) in enumerate(seen_members)
        )
        nearby = tuple(
            dataclasses.replace(
                make_actor(spawn_id=sid, revision=1, distance=10.0, hp_pct=100),
                kind="Player",
                hostility="Friendly",
                attackable=False,
                goal_authorized=False,
                pos=pos,
                is_group_member=True,
            )
            for sid, pos in nearby_members
        )
        return dataclasses.replace(
            base,
            self_state=dataclasses.replace(base.self_state, spawn_id=self_sid, pos=self_pos),
            group=group,
            nearby=nearby if nearby else base.nearby,
        )

    p_camp = (10.0, 20.0, 0.0)
    p_near = (15.0, 20.0, 0.0)
    p_far = (500.0, 20.0, 0.0)

    frames: list[TrajectoryFrame] = []
    # t=0 (just outside stretch): all 3 see each other accurately -> none flagged.
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1000,
                self_sid=101,
                self_pos=p_camp,
                seen_members=((102, p_near), (103, p_camp)),
            ),
            agent_id=1,
            tick_id=1,
        )
    )
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1000,
                self_sid=102,
                self_pos=p_near,
                seen_members=((101, p_camp), (103, p_camp)),
            ),
            agent_id=2,
            tick_id=1,
        )
    )
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1000,
                self_sid=103,
                self_pos=p_camp,
                seen_members=((101, p_camp), (102, p_near)),
            ),
            agent_id=3,
            tick_id=1,
        )
    )

    # t=1 (inside stretch via obs.group): slot 2 is at p_far, slot 1 still sees slot 2 at p_camp
    # (490u off), while slot 3 sees slot 2 accurately at p_far. Only slot 1 is flagged!
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1100,
                self_sid=101,
                self_pos=p_camp,
                seen_members=((102, p_camp), (103, p_camp)),
            ),
            agent_id=1,
            tick_id=2,
        )
    )
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1100,
                self_sid=102,
                self_pos=p_far,
                seen_members=((101, p_camp), (103, p_camp)),
            ),
            agent_id=2,
            tick_id=2,
        )
    )
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1100,
                self_sid=103,
                self_pos=p_camp,
                seen_members=((101, p_camp), (102, p_far)),
            ),
            agent_id=3,
            tick_id=2,
        )
    )

    # t=2 (inside stretch via obs.nearby when obs.group pos is None): still flags only slot 1!
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1200,
                self_sid=101,
                self_pos=p_camp,
                seen_members=((102, None), (103, p_camp)),
                nearby_members=((102, p_camp),),
            ),
            agent_id=1,
            tick_id=3,
        )
    )
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1200,
                self_sid=102,
                self_pos=p_far,
                seen_members=((101, p_camp), (103, p_camp)),
            ),
            agent_id=2,
            tick_id=3,
        )
    )
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1200,
                self_sid=103,
                self_pos=p_camp,
                seen_members=((101, p_camp), (102, p_far)),
            ),
            agent_id=3,
            tick_id=3,
        )
    )

    # t=3 (just after stretch ends): slot 1 catches up to p_far -> none flagged!
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1300,
                self_sid=101,
                self_pos=p_camp,
                seen_members=((102, p_far), (103, p_camp)),
            ),
            agent_id=1,
            tick_id=4,
        )
    )
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1300,
                self_sid=102,
                self_pos=p_far,
                seen_members=((101, p_camp), (103, p_camp)),
            ),
            agent_id=2,
            tick_id=4,
        )
    )
    frames.append(
        _make_frame(
            _slot_obs(
                tick_ms=1300,
                self_sid=103,
                self_pos=p_camp,
                seen_members=((101, p_camp), (102, p_far)),
            ),
            agent_id=3,
            tick_id=4,
        )
    )

    flags = compute_wrong_place_flags(frames, min_duration_ms=0)
    assert flags == [
        False,
        False,
        False,  # t=0 outside stretch
        True,
        False,
        False,  # t=1 only viewer slot 1 flagged; slots 2 & 3 stay in
        True,
        False,
        False,  # t=2 only viewer slot 1 flagged via nearby; slots 2 & 3 stay in
        False,
        False,
        False,  # t=3 outside stretch
    ]

    # A recording gap separating slot 1's frame at index 3 from slot 2's frame at index 4 prevents
    # cross-gap matching at index 3.
    flags_gap = compute_wrong_place_flags(frames, gap_offsets=(4,), min_duration_ms=0)
    assert flags_gap[3] is False
    assert flags_gap[6] is True


def test_learning_loss_masks_excluded_ticks_without_resetting_gru() -> None:
    """Wrong-place and dead/unconscious ticks contribute zero loss while GRU state steps through."""
    import torch

    torch.manual_seed(7)
    mob_a = make_actor(spawn_id=801, revision=1, distance=8.0, hp_pct=80)
    mob_b = make_actor(spawn_id=802, revision=1, distance=10.0, hp_pct=90)
    cfg = BCTrainConfig(burn_in=0, train_len=12, device="cpu", use_bf16=False)

    frames = []
    for t in range(12):
        obs = _make_obs(
            tick_ms=1000 + t * 100,
            role="MainTank",
            goal_kind="HoldCamp",
            nearby=(mob_a, mob_b),
            target=mob_a,
            auto_attack_on=False,
        )
        if t == 7:
            obs = dataclasses.replace(
                obs, self_state=dataclasses.replace(obs.self_state, unconscious=True)
            )
        frames.append(
            _make_frame(
                obs,
                agent_id=1,
                tick_id=t + 1,
                loco_kind="Idle",
                auto_attack=(True if t in (3, 5, 8) else None),
            )
        )

    wrong_flags = [t in (4, 5, 6) for t in range(12)]
    ep = prepare_episode((1, 1, 1), frames, cfg, wrong_place_flags=wrong_flags)
    assert list(ep.dead_or_unconscious) == [t == 7 for t in range(12)]
    assert list(ep.wrong_place) == wrong_flags
    assert not bool(np.any(ep.recurrent_reset))

    model = TacticalPolicyNet()
    model.eval()

    batch_base = collate_windows([ep], [(0, 0)], burn_in=0, train_len=12, device="cpu")
    assert batch_base.exclude_from_loss is not None
    assert batch_base.exclude_from_loss[0].tolist() == [t in (4, 5, 6, 7) for t in range(12)]
    assert not bool(batch_base.recurrent_reset.any().item())

    loss_base, stats_base = compute_bc_chunk_loss(model, batch_base, cfg, collect_preds=True)
    # 12 ticks total - 4 excluded (t=4,5,6 wrong_place + t=7 unconscious) = 8 supervised steps.
    assert stats_base["supervised_steps"] == 8
    # Predictions remain valid on all 12 ticks so downstream grading can show with vs without.
    assert int(stats_base["_batch_preds"]["atk_valid"].sum()) == 12

    # 1) Changing labels INSIDE the excluded stretch (t=4..7) must leave loss identical!
    batch_mut_excl = collate_windows([ep], [(0, 0)], burn_in=0, train_len=12, device="cpu")
    batch_mut_excl.auto_attack[0, 5] = 0
    batch_mut_excl.locomotion_mode[0, 4:8] = 2
    loss_mut_excl, _ = compute_bc_chunk_loss(model, batch_mut_excl, cfg)
    assert torch.allclose(loss_base, loss_mut_excl, atol=1e-7)

    # 2) Counter-example: changing a label at t=3 (just BEFORE the stretch) MUST change loss!
    batch_mut_before = collate_windows([ep], [(0, 0)], burn_in=0, train_len=12, device="cpu")
    batch_mut_before.auto_attack[0, 3] = 0
    loss_mut_before, _ = compute_bc_chunk_loss(model, batch_mut_before, cfg)
    assert not torch.allclose(loss_base, loss_mut_before, atol=1e-6)

    # 3) GRU memory continuity: perturbing inputs at t=5 (inside masked stretch) MUST change
    # post-stretch logits at t=8 (proving recurrent state stepped through without resetting).
    h0 = model.initial_hidden(1, device=torch.device("cpu"))
    out_orig, _ = model.forward_sequence(
        batch_base.self_vec,
        batch_base.entities,
        batch_base.entity_mask,
        batch_base.group,
        batch_base.group_mask,
        h0,
        batch_base.recurrent_reset,
    )
    perturbed_self = batch_base.self_vec.clone()
    perturbed_self[0, 5] += 5.0
    out_pert, _ = model.forward_sequence(
        perturbed_self,
        batch_base.entities,
        batch_base.entity_mask,
        batch_base.group,
        batch_base.group_mask,
        h0,
        batch_base.recurrent_reset,
    )
    assert not torch.allclose(out_orig.auto_attack_logits[0, 8], out_pert.auto_attack_logits[0, 8])


@pytest.mark.parametrize("kind", ["wrong_place", "dead_or_unconscious", "post_death_return"])
def test_every_head_skips_every_kind_of_left_out_tick(kind: str) -> None:
    """No label of any head on a left-out tick reaches the loss, for each of the three kinds."""
    import torch

    torch.manual_seed(7)
    mob_a = make_actor(spawn_id=801, revision=1, distance=8.0, hp_pct=80)
    mob_b = make_actor(spawn_id=802, revision=1, distance=10.0, hp_pct=90)
    cfg = BCTrainConfig(burn_in=0, train_len=8, device="cpu", use_bf16=False)
    frames = [
        _make_frame(
            _make_obs(
                tick_ms=1000 + t * 100,
                role="MainTank",
                goal_kind="HoldCamp",
                nearby=(mob_a, mob_b),
                target=mob_a,
            ),
            tick_id=t + 1,
        )
        for t in range(8)
    ]
    ep = prepare_episode((1, 1, 1), frames, cfg, **{f"{kind}_flags": [t == 4 for t in range(8)]})
    model = TacticalPolicyNet()
    # Actor heads start at gain=0.01 (near-uniform logits); break symmetry on biases so a
    # single-tick label flip produces a clear float32 loss change well above rounding noise.
    with torch.no_grad():
        for head_lin in (
            model.locomotion_mode_head,
            model.auto_attack_head,
            model.ability_head,
            model.posture_head,
        ):
            head_lin.bias[1] += 0.5
    model.eval()

    def _loss_change(head: str, tick: int) -> float:
        batch = collate_windows([ep], [(0, 0)], burn_in=0, train_len=8, device="cpu")
        # Allow every label, so that only the left-out tick can keep a changed one away.
        for mask in (batch.target_ptr_mask, batch.ability_mask, batch.posture_mask):
            mask[:] = True
        if head == "steer":
            batch.locomotion_mode[0, :] = 1
            batch.steer_active[0, :] = True
            base, _ = compute_bc_chunk_loss(model, batch, cfg)
            batch.steer[0, tick] += 0.5
            return float((compute_bc_chunk_loss(model, batch, cfg)[0] - base).item())
        base, _ = compute_bc_chunk_loss(model, batch, cfg)
        labels = getattr(batch, head)
        labels[0, tick] = 1 if int(labels[0, tick]) != 1 else 2
        if head == "target_ptr" and batch.target_positive_mask is not None:
            batch.target_positive_mask[0, tick] = False
            batch.target_positive_mask[0, tick, int(labels[0, tick])] = True
        return float((compute_bc_chunk_loss(model, batch, cfg)[0] - base).item())

    for head in ("locomotion_mode", "target_ptr", "auto_attack", "ability", "posture", "steer"):
        assert _loss_change(head, 4) == pytest.approx(0.0, abs=1e-7), head
        assert abs(_loss_change(head, 3)) > 1e-6, head


def test_one_unusable_run_stops_play_although_the_total_is_usable() -> None:
    """Every answer is right and the total stays under 10 %: one unusable run still says no."""
    mob = make_actor(spawn_id=901, revision=1, distance=8.0, hp_pct=80)
    cfg = BCTrainConfig(burn_in=0, train_len=24, device="cpu", use_bf16=False)
    bars = PrePlayQualityBars(min_auto_attack_events=10)

    def _run(name: str, ticks: int, wrong: int) -> tuple[PreparedEpisode, EpisodeActionPredictions]:
        frames = [
            _make_frame(
                _make_obs(
                    tick_ms=1000 + t * 100,
                    role="MainTank",
                    goal_kind="HoldCamp",
                    nearby=(mob,),
                    target=mob,
                ),
                session_id=ticks,
                tick_id=t + 1,
                auto_attack=True,
            )
            for t in range(ticks)
        ]
        ep = prepare_episode(
            (1, ticks, 1),
            frames,
            cfg,
            is_group=True,
            wrong_place_flags=[t < wrong for t in range(ticks)],
            recording_name=name,
        )
        pred = EpisodeActionPredictions.empty(ticks)
        for valid in (
            pred.mode_valid,
            pred.ptr_valid,
            pred.atk_valid,
            pred.ab_valid,
            pred.pos_valid,
        ):
            valid[:] = True
        pred.mode_pred[:] = ep.locomotion_mode
        pred.atk_pred[:] = ep.auto_attack
        return ep, pred

    clean, clean_pred = _run("T1121", 40, 0)
    spoiled, spoiled_pred = _run("T1122", 20, 3)
    good = compute_preplay_grading_report([clean], [clean_pred], bars=bars)
    assert good.may_play is True
    both = compute_preplay_grading_report([clean, spoiled], [clean_pred, spoiled_pred], bars=bars)
    assert both.excluded_playing_fraction == pytest.approx(0.05)
    assert both.bars_passed["passed_all"] is good.bars_passed["passed_all"]
    assert [r.unusable for r in both.per_run] == [False, True]
    assert both.unusable is True
    assert both.may_play is False


def test_unusable_threshold_without_decides_per_run_and_coupled_attack_misses() -> None:
    """`>10%` excluded marks unusable, `<=10%` usable, without decides, per-run + deaths print."""
    mob_a = make_actor(spawn_id=901, revision=1, distance=8.0, hp_pct=80)
    mob_b = make_actor(spawn_id=902, revision=1, distance=12.0, hp_pct=90)
    cfg = BCTrainConfig(burn_in=0, train_len=24, device="cpu", use_bf16=False)

    def _build_ep(
        run_name: str,
        n_ticks: int,
        *,
        wrong_idxs: set[int],
        unconscious_idxs: set[int],
        deaths: int,
        atk_ticks: set[int],
        select_ticks: set[int],
        session_id: int,
    ) -> tuple[PreparedEpisode, EpisodeActionPredictions]:
        frames = []
        for t in range(n_ticks):
            obs = _make_obs(
                tick_ms=1000 + t * 100,
                role="MainTank",
                goal_kind="HoldCamp",
                nearby=(mob_a, mob_b),
                target=None if t in select_ticks else mob_a,
                auto_attack_on=False,
            )
            if t in unconscious_idxs:
                obs = dataclasses.replace(
                    obs, self_state=dataclasses.replace(obs.self_state, unconscious=True)
                )
            frames.append(
                _make_frame(
                    obs,
                    agent_id=1,
                    session_id=session_id,
                    tick_id=t + 1,
                    target_action=(
                        TargetAction(kind="Select", spawn_id=901, revision=1)
                        if t in select_ticks
                        else None
                    ),
                    auto_attack=(True if t in atk_ticks else None),
                )
            )
        ep = prepare_episode(
            (1, session_id, 1),
            frames,
            cfg,
            is_group=True,
            wrong_place_flags=[t in wrong_idxs for t in range(n_ticks)],
            recording_name=run_name,
            recording_deaths=deaths,
        )
        pred = EpisodeActionPredictions.empty(n_ticks)
        pred.mode_valid[:] = True
        pred.ptr_valid[:] = True
        pred.atk_valid[:] = True
        pred.ab_valid[:] = True
        pred.pos_valid[:] = True
        pred.mode_pred[:] = ep.locomotion_mode
        pred.ptr_pred[:] = ep.target_ptr
        pred.atk_pred[:] = ep.auto_attack
        return ep, pred

    ten_bars = PrePlayQualityBars(
        min_target_choice_events=100,
        min_tank_target_change_events=100,
        min_taunt_events=100,
        min_auto_attack_events=10,
    )

    # 1) Exactly 10.0% excluded (2 / 20 playing ticks) -> USABLE (`unusable=False`).
    # Deliberately miss BOTH auto-attack toggles on the 2 excluded ticks while getting all 10
    # remaining toggles right -> WITHOUT passes (`may_play=True`), WITH fails (`10/12 = 83.3%`).
    ep_ok, pred_ok = _build_ep(
        "T1107",
        20,
        wrong_idxs={18},
        unconscious_idxs={19},
        deaths=0,
        atk_ticks=set(range(10)) | {18, 19},
        select_ticks=set(),
        session_id=1,
    )
    pred_ok.atk_pred[18] = 0
    pred_ok.atk_pred[19] = 0
    rep_ok = compute_preplay_grading_report([ep_ok], [pred_ok], bars=ten_bars)
    assert rep_ok.unusable is False
    assert rep_ok.excluded_playing_fraction == pytest.approx(0.10)
    assert rep_ok.bars_passed["auto_attack"] is True
    assert rep_ok.may_play is True
    assert rep_ok.with_excluded is not None
    assert rep_ok.with_excluded.bars_passed["auto_attack"] is False
    assert rep_ok.with_excluded.may_play is False

    # 2) Minimum bar event counts count what is LEFT: 11 toggles total minus 2 excluded -> 9 left
    # (< min_auto_attack_events=10) -> WITHOUT is not measurable (`None`), WITH is measurable!
    ep_short, pred_short = _build_ep(
        "T1107",
        20,
        wrong_idxs={18},
        unconscious_idxs={19},
        deaths=0,
        atk_ticks=set(range(9)) | {18, 19},
        select_ticks=set(),
        session_id=2,
    )
    rep_short = compute_preplay_grading_report([ep_short], [pred_short], bars=ten_bars)
    assert rep_short.bars_passed["auto_attack"] is None
    assert rep_short.with_excluded is not None
    assert rep_short.with_excluded.bars_passed["auto_attack"] is True

    # 3) Strictly > 10% excluded (2 / 19 = 10.53%) -> UNUSABLE (`unusable=True`, `may_play=False`)!
    ep_bad, pred_bad = _build_ep(
        "T1108",
        19,
        wrong_idxs={17, 18},
        unconscious_idxs=set(),
        deaths=2,
        atk_ticks=set(range(10)),
        select_ticks={4},
        session_id=3,
    )
    # One attack miss coupled with a missed target change at t=4, plus one uncoupled miss at t=6.
    pred_bad.ptr_pred[4] = 0
    pred_bad.atk_pred[4] = 0
    pred_bad.atk_pred[6] = 0
    assert compute_auto_attack_misses_on_target_change_tick([ep_bad], [pred_bad]) == 1

    rep_both = compute_preplay_grading_report([ep_ok, ep_bad], [pred_ok, pred_bad], bars=ten_bars)
    assert rep_both.unusable is True
    assert rep_both.may_play is False
    assert rep_both.deaths == 2
    assert len(rep_both.per_run) == 2
    assert rep_both.per_run[0].name == "T1107"
    assert rep_both.per_run[0].unusable is False
    assert rep_both.per_run[0].deaths == 0
    assert rep_both.per_run[1].name == "T1108"
    assert rep_both.per_run[1].unusable is True
    assert rep_both.per_run[1].deaths == 2
    assert rep_both.per_run[1].without_excluded.all.auto_attack_misses_on_target_change_tick == 1

    rendered = format_preplay_grading_comparison(rep_both)
    assert "UNUSABLE (>10%)" in rendered
    assert "T1107 [deaths=0, usable" in rendered
    assert "T1108 [deaths=2, UNUSABLE (>10%)" in rendered
    assert "Together WITH left-out wrong-place & dead/unconscious ticks" in rendered
    assert "all:atk_miss_on_tgt_change" in rendered


def test_load_episodes_populates_wrong_place_dead_and_run_label_from_eqtraj(
    tmp_path: Path,
) -> None:
    """`load_episodes_from_paths` derives run label (`T9999`), deaths, wrong-place & dead flags."""
    p_camp = (10.0, 20.0, 0.0)
    p_far = (500.0, 20.0, 0.0)

    def _slot_obs(
        tick_ms: int,
        self_sid: int,
        self_pos: tuple[float, float, float],
        other_sid: int,
        other_pos: tuple[float, float, float],
        *,
        unconscious: bool = False,
        events: tuple[AgentEvent, ...] = (),
    ) -> AgentObservation:
        base = _make_obs(tick_ms=tick_ms, goal_kind="HoldCamp", events=events)
        gm = GroupMemberObs(
            roster_index=0,
            name="",
            spawn_id=other_sid,
            revision=1,
            class_id=1,
            hp_pct=100,
            pos=other_pos,
            distance=float(np.linalg.norm(np.subtract(other_pos, self_pos))),
            is_leader=False,
        )
        return dataclasses.replace(
            base,
            self_state=dataclasses.replace(
                base.self_state, spawn_id=self_sid, pos=self_pos, unconscious=unconscious
            ),
            group=(gm,),
        )

    frames: list[TrajectoryFrame] = []
    # t=0: normal agreement; t=1..11 (11 ticks = 1,000 ms span): slot 1 sees slot 2 at p_camp
    # while slot 2 is at p_far -> only slot 1 wrong_place!; t=12: slot 2 dies & slot 1 catches up.
    for t in range(13):
        ms = 1000 + t * 100
        s2_pos = p_camp if t == 0 else p_far
        s1_sees_s2 = p_camp if t <= 11 else p_far
        frames.append(
            _make_frame(
                _slot_obs(ms, 101, p_camp, 102, s1_sees_s2),
                agent_id=1,
                session_id=1,
                tick_id=t + 1,
            )
        )
        frames.append(
            _make_frame(
                _slot_obs(
                    ms,
                    102,
                    s2_pos,
                    101,
                    p_camp,
                    unconscious=(t == 5),
                    events=(AgentEvent(kind="SelfDied"),) if t == 12 else (),
                ),
                agent_id=2,
                session_id=2,
                tick_id=t + 1,
            )
        )
    run_path = tmp_path / "T9999" / "out" / "run.eqtraj"
    run_path.parent.mkdir(parents=True)
    hdr = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    write_eqtraj(run_path, hdr, frames)
    write_recording_report(
        run_path,
        RecordingReport(
            frames=len(frames),
            bytes=run_path.stat().st_size,
            lost=0,
            error=None,
            observation_revision=OBSERVATION_REVISION,
            group_lines_spoken=False,
            target_tie_rule_version=3,
            assists_requested=0,
        ),
    )

    eps = load_episodes_from_paths(
        [run_path],
        BCTrainConfig(burn_in=0, train_len=16, device="cpu", use_bf16=False),
        featurizer_config=FeaturizerConfig(allow_steer=False),
    )
    by_slot = {int(ep.key[0]): ep for ep in eps}
    assert set(by_slot.keys()) == {1, 2}
    assert by_slot[1].recording_name == "T9999"
    assert by_slot[2].recording_name == "T9999"
    assert by_slot[1].recording_deaths == 1
    assert by_slot[2].recording_deaths == 1
    assert by_slot[1].wrong_place is not None and list(by_slot[1].wrong_place) == [
        t in range(1, 12) for t in range(13)
    ]
    assert by_slot[2].wrong_place is not None and list(by_slot[2].wrong_place) == [False] * 13
    assert by_slot[2].dead_or_unconscious is not None and list(by_slot[2].dead_or_unconscious) == [
        t == 5 for t in range(13)
    ]


def test_wrong_place_sustained_clock_rule_and_per_member_breaks() -> None:
    """Clock-based 1.0 s rule: 0.9 s stays in, 1.0 s falls out, per-member/gap/unseen/zone break."""
    p_camp = (10.0, 20.0, 0.0)
    p_fast = (75.0, 20.0, 0.0)  # 65 units off
    p_drift = (96.0, 20.0, 0.0)  # 86 units off

    def _triple(
        t: int,
        *,
        s2_pos: tuple[float, float, float] = p_camp,
        s3_pos: tuple[float, float, float] = p_camp,
        s1_sees_s2: tuple[float, float, float] | None = p_camp,
        s1_sees_s3: tuple[float, float, float] | None = p_camp,
        zone: str = "qeytoqrg",
    ) -> list[TrajectoryFrame]:
        ms = 1000 + t * 100
        b1 = _make_obs(tick_ms=ms, goal_kind="HoldCamp")
        b2 = _make_obs(tick_ms=ms, goal_kind="HoldCamp")
        b3 = _make_obs(tick_ms=ms, goal_kind="HoldCamp")

        def _gm(
            ridx: int,
            sid: int,
            pos: tuple[float, float, float] | None,
            ref: tuple[float, float, float],
        ) -> GroupMemberObs:
            return GroupMemberObs(
                roster_index=ridx,
                name="",
                spawn_id=None if pos is None else sid,
                revision=None if pos is None else 1,
                class_id=1,
                hp_pct=100,
                pos=pos,
                distance=(None if pos is None else float(np.linalg.norm(np.subtract(pos, ref)))),
                is_leader=(sid == 101),
            )

        obs1 = dataclasses.replace(
            b1,
            zone=zone,
            self_state=dataclasses.replace(b1.self_state, spawn_id=101, pos=p_camp),
            group=(_gm(0, 102, s1_sees_s2, p_camp), _gm(1, 103, s1_sees_s3, p_camp)),
        )
        obs2 = dataclasses.replace(
            b2,
            zone=zone,
            self_state=dataclasses.replace(b2.self_state, spawn_id=102, pos=s2_pos),
            group=(_gm(0, 101, p_camp, s2_pos), _gm(1, 103, s3_pos, s2_pos)),
        )
        obs3 = dataclasses.replace(
            b3,
            zone=zone,
            self_state=dataclasses.replace(b3.self_state, spawn_id=103, pos=s3_pos),
            group=(_gm(0, 101, p_camp, s3_pos), _gm(1, 102, s2_pos, s3_pos)),
        )
        return [
            _make_frame(obs1, agent_id=1, session_id=1, tick_id=t + 1),
            _make_frame(obs2, agent_id=2, session_id=2, tick_id=t + 1),
            _make_frame(obs3, agent_id=3, session_id=3, tick_id=t + 1),
        ]

    # 1) 0.9 s (ticks 1..10 -> 10 ticks, clock span 900 ms < 1,000 ms) stays in!
    f_0p9: list[TrajectoryFrame] = []
    for t in range(12):
        off = 1 <= t <= 10
        f_0p9.extend(_triple(t, s2_pos=(p_drift if off else p_camp), s1_sees_s2=p_camp))
    assert compute_wrong_place_flags(f_0p9) == [False] * len(f_0p9)

    # 2) 1.0 s (ticks 1..11 -> 11 ticks, clock span 1,000 ms) falls out whole from tick 1!
    f_1p0: list[TrajectoryFrame] = []
    for t in range(13):
        off = 1 <= t <= 11
        f_1p0.extend(_triple(t, s2_pos=(p_drift if off else p_camp), s1_sees_s2=p_camp))
    fl_1p0 = compute_wrong_place_flags(f_1p0)
    assert fl_1p0[0::3] == [1 <= t <= 11 for t in range(13)]
    assert fl_1p0[1::3] == [False] * 13
    assert fl_1p0[2::3] == [False] * 13

    # 3) Fast runner (6 ticks = 500 ms at 65 u) stays in; 13 ticks at 86 u falls out whole.
    f_fast: list[TrajectoryFrame] = []
    for t in range(9):
        off = 1 <= t <= 6
        f_fast.extend(_triple(t, s2_pos=(p_fast if off else p_camp), s1_sees_s2=p_camp))
    assert compute_wrong_place_flags(f_fast) == [False] * len(f_fast)

    f_13: list[TrajectoryFrame] = []
    for t in range(15):
        off = 1 <= t <= 13
        f_13.extend(_triple(t, s2_pos=(p_drift if off else p_camp), s1_sees_s2=p_camp))
    assert compute_wrong_place_flags(f_13)[0::3] == [1 <= t <= 13 for t in range(15)]

    # 4) Two members with 0.6 s each in a row (t=0..6 member 2 [600 ms], t=7..13 member 3 [600 ms]):
    # 1.3 s combined for viewer 1, but tracked per member -> BOTH stay in!
    f_two_members: list[TrajectoryFrame] = []
    for t in range(14):
        s2_off = t <= 6
        s3_off = t >= 7
        f_two_members.extend(
            _triple(
                t,
                s2_pos=(p_drift if s2_off else p_camp),
                s3_pos=(p_drift if s3_off else p_camp),
                s1_sees_s2=p_camp,
                s1_sees_s3=p_camp,
            )
        )
    assert compute_wrong_place_flags(f_two_members) == [False] * len(f_two_members)

    # 5) Recording gap in the middle of 1.6 s (17 ticks, 0..1600 ms): split at tick 8 (frame 24)
    # -> first half 700 ms, second half 800 ms -> BOTH halves stay in! Without gap all 17 fall out.
    f_1p6: list[TrajectoryFrame] = []
    for t in range(17):
        f_1p6.extend(_triple(t, s2_pos=p_drift, s1_sees_s2=p_camp))
    assert compute_wrong_place_flags(f_1p6)[0::3] == [True] * 17
    assert compute_wrong_place_flags(f_1p6, gap_offsets=(8 * 3,)) == [False] * len(f_1p6)

    # 6) Unseen member at t=8 breaks a 1.6 s stretch into 700 ms + 700 ms -> both halves stay in!
    f_unseen: list[TrajectoryFrame] = []
    for t in range(17):
        f_unseen.extend(_triple(t, s2_pos=p_drift, s1_sees_s2=(None if t == 8 else p_camp)))
    assert compute_wrong_place_flags(f_unseen) == [False] * len(f_unseen)

    # 7) Zone change at t=8 breaks a 1.6 s stretch into 700 ms + 800 ms -> both halves stay in!
    f_zone: list[TrajectoryFrame] = []
    for t in range(17):
        f_zone.extend(
            _triple(t, s2_pos=p_drift, s1_sees_s2=p_camp, zone=("qeytoqrg" if t < 8 else "qeynos2"))
        )
    assert compute_wrong_place_flags(f_zone) == [False] * len(f_zone)
