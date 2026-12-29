"""Unit and loopback integration tests for the scheduled fault-injection test policy server."""

from __future__ import annotations

import asyncio
import dataclasses
import json
import math
import time
from pathlib import Path

import pytest

from eq_agent_trainer.constants import (
    OBS_SCHEMA_VERSION,
    PROTOCOL_VERSION,
    TURN_RATE_HEADING_UNITS_PER_SEC,
)
from eq_agent_trainer.contract import (
    AbilityState,
    AgentEvent,
    AgentIntent,
    AgentStepInput,
    CombatIntent,
    LocomotionIntent,
    TickBatch,
    TrajectoryFileHeader,
    TrajectoryFrame,
    TrajectorySource,
)
from eq_agent_trainer.dataset import write_eqtraj
from eq_agent_trainer.fault_test_policy import (
    FAULT_WINDOWS,
    DeterministicTestPolicy,
    FaultScheduleConfig,
    FaultScheduleController,
    FaultTestPolicyServer,
    SplitTimingTracker,
    _relative_turn,
    build_arg_parser,
    load_prior_sessions_from_eqtraj,
    main,
)
from eq_agent_trainer.ipc_server import AsyncIpcClient
from tests.synthetic_fixtures import make_actor, make_group_obs, make_solo_obs


def _make_six_agent_batch(
    tick_id: int,
    *,
    session_base: int = 1000,
    control_epoch: int = 2,
    episode_id: int = 1,
    count: int = 6,
    moving: bool = False,
    auto_attack_on: bool = False,
    posture: str = "Standing",
) -> TickBatch:
    steps: list[AgentStepInput] = []
    for aid in range(count):
        obs = make_solo_obs(
            tick_ms=1000 + tick_id * 100, auto_attack_on=auto_attack_on, posture=posture
        )
        if moving:
            obs = dataclasses.replace(
                obs,
                self_state=dataclasses.replace(obs.self_state, vel=(12.0, 0.0, 0.0)),
            )
        else:
            obs = dataclasses.replace(
                obs,
                self_state=dataclasses.replace(obs.self_state, vel=(0.0, 0.0, 0.0)),
                target=None,
                nearby=(),
            )
        steps.append(
            AgentStepInput(
                agent_id=aid,
                session_id=session_base + aid,
                control_epoch=control_epoch,
                episode_id=episode_id,
                tick_id=tick_id,
                episode_reset=(tick_id == 1),
                recurrent_reset=(tick_id == 1),
                prev_tick_fallback=False,
                obs=obs,
            )
        )
    return TickBatch(
        protocol_version=PROTOCOL_VERSION,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=tick_id,
        steps=tuple(steps),
    )


def test_refuses_non_loopback_bind_unconditionally() -> None:
    """`FaultTestPolicyServer` refuses every non-loopback host with no override flag."""
    with pytest.raises(ValueError, match="loopback-only"):
        FaultTestPolicyServer(host="0.0.0.0", port=0)
    with pytest.raises(ValueError, match="loopback-only"):
        FaultTestPolicyServer(host="192.168.1.50", port=0)

    # CLI defaults match the 5 min baseline + 10 x 60 s fault schedule
    args = build_arg_parser().parse_args([])
    assert args.host == "127.0.0.1"
    assert args.port == 7777
    assert args.baseline_sec == 300.0
    assert args.window_sec == 60.0
    assert args.inject_offsets == "10,25,40"
    assert args.min_batch_size == 6


def test_deterministic_test_policy_decisions_valid_and_self_died_omitted() -> None:
    """Zero-model policy respects target-mutation barrier, uses ready skills, omits SelfDied."""
    policy = DeterministicTestPolicy()

    # 1. No target selected, eligible NPC in nearby -> Select target, NO AttackOn/ability same tick
    obs_no_tgt = dataclasses.replace(make_solo_obs(tick_ms=1000, auto_attack_on=False), target=None)
    step_select = AgentStepInput(
        agent_id=0,
        session_id=10,
        control_epoch=1,
        episode_id=1,
        tick_id=1,
        episode_reset=True,
        recurrent_reset=True,
        prev_tick_fallback=False,
        obs=obs_no_tgt,
    )
    rep_sel, _ = policy.decide_step(step_select)
    assert rep_sel is not None
    assert rep_sel.intent.combat.target is not None
    assert rep_sel.intent.combat.target.kind == "Select"
    assert rep_sel.intent.combat.auto_attack is None
    assert rep_sel.intent.combat.ability is None

    # 2. Target already selected & in melee range, auto_attack_on=False -> turns auto_attack=True
    obs_tgt = make_solo_obs(tick_ms=1100, auto_attack_on=False)
    rep_atk, _ = policy.decide_step(dataclasses.replace(step_select, tick_id=2, obs=obs_tgt))
    assert rep_atk is not None
    assert rep_atk.intent.combat.target is None
    assert rep_atk.intent.combat.auto_attack is True

    # 3. Target selected, auto_attack_on=True, MainTank with groupmate hit -> fires ready Taunt
    base_grp = make_group_obs(tick_ms=1200)
    assert base_grp.target is not None
    assert base_grp.group[1].spawn_id == 105
    obs_grp = dataclasses.replace(
        base_grp,
        self_state=dataclasses.replace(
            base_grp.self_state,
            abilities=(
                AbilityState(ability="Kick", has_skill=True, ready=True, remaining_ms=0),
                AbilityState(ability="Taunt", has_skill=True, ready=True, remaining_ms=0),
            ),
        ),
        goal=dataclasses.replace(base_grp.goal, role="MainTank"),
        target=dataclasses.replace(
            base_grp.target, hitting_group_member=base_grp.group[1].spawn_id
        ),
    )
    rep_taunt, _ = policy.decide_step(dataclasses.replace(step_select, tick_id=3, obs=obs_grp))
    assert rep_taunt is not None
    assert rep_taunt.intent.combat.ability == "Taunt"

    # Without groupmate aggro, prefers Kick over Taunt
    obs_kick = dataclasses.replace(
        obs_grp,
        target=dataclasses.replace(obs_grp.target, hitting_group_member=None),
    )
    rep_kick, _ = policy.decide_step(dataclasses.replace(step_select, tick_id=4, obs=obs_kick))
    assert rep_kick is not None
    assert rep_kick.intent.combat.ability == "Kick"

    # 4. SelfDied -> returns None (no action reply)
    obs_dead = dataclasses.replace(obs_tgt, events=(AgentEvent(kind="SelfDied"),))
    rep_dead, moving_dead = policy.decide_step(
        dataclasses.replace(step_select, tick_id=5, obs=obs_dead)
    )
    assert rep_dead is None
    assert moving_dead is False


def _client_relative_bearing(dx: float, dy: float, heading: float) -> float:
    """Mirror `crates/eq-client-agent/src/obs.rs::relative_bearing` (positive right/CW)."""
    if dx == 0.0 and dy == 0.0:
        return 0.0
    return ((heading / 512.0 * math.tau - math.atan2(dx, dy) + math.pi) % math.tau) - math.pi


def _apply_direct_turn(heading: float, turn: float, dt: float = 0.1) -> float:
    """Mirror `crates/eq-client-agent/src/steering.rs::Steering::direct`."""
    return (heading - turn * TURN_RATE_HEADING_UNITS_PER_SEC * dt) % 512.0


def test_relative_turn_and_policy_steer_toward_targets_on_left_and_right() -> None:
    """Targets on either side produce turns that decrease `abs(relative_bearing)` under EQ axes."""
    # Facing North (+Y, heading=0): +X is West (left -> negative turn), -X is East (right -> +turn)
    assert _relative_turn(25.0, 0.0, 0.0) == pytest.approx(-0.5)
    assert _relative_turn(-25.0, 0.0, 0.0) == pytest.approx(0.5)

    for heading in (0.0, 128.0, 256.0, 384.0, 505.0, 7.0):
        self_rad = (heading / 512.0) * math.tau
        for bearing in (-1.33, -0.4, 0.4, 1.33):
            desired_rad = self_rad - bearing
            dx = 25.0 * math.sin(desired_rad)
            dy = 25.0 * math.cos(desired_rad)
            assert _client_relative_bearing(dx, dy, heading) == pytest.approx(bearing, abs=1e-6)

            turn = _relative_turn(dx, dy, heading)
            if bearing < 0.0:
                assert turn < 0.0
            else:
                assert turn > 0.0

            next_heading = _apply_direct_turn(heading, turn, dt=0.1)
            next_bearing = _client_relative_bearing(dx, dy, next_heading)
            assert abs(next_bearing) < abs(bearing)

    policy = DeterministicTestPolicy()
    base_obs = make_solo_obs(tick_ms=1000, heading=0.0, auto_attack_on=True)
    self_x, self_y, self_z = base_obs.self_state.pos
    for tick_id, bearing in ((10, -1.33), (11, 1.33)):
        dx = 25.0 * math.sin(-bearing)
        dy = 25.0 * math.cos(-bearing)
        target = make_actor(
            spawn_id=201,
            revision=3,
            pos=(self_x + dx, self_y + dy, self_z),
            in_melee_range=False,
            distance=25.0,
            rel_bearing=bearing,
        )
        obs = dataclasses.replace(base_obs, target=target, nearby=(target,))
        step = AgentStepInput(
            agent_id=0,
            session_id=10,
            control_epoch=1,
            episode_id=1,
            tick_id=tick_id,
            episode_reset=False,
            recurrent_reset=False,
            prev_tick_fallback=False,
            obs=obs,
        )
        rep, moving = policy.decide_step(step)
        assert rep is not None
        assert moving is True
        assert rep.intent.locomotion.kind == "Steer"
        assert rep.intent.locomotion.turn is not None
        turn = rep.intent.locomotion.turn
        if bearing < 0.0:
            assert turn < 0.0
        else:
            assert turn > 0.0
        next_heading = _apply_direct_turn(0.0, turn, dt=0.1)
        next_bearing = _client_relative_bearing(dx, dy, next_heading)
        assert abs(next_bearing) < abs(bearing)


def test_load_prior_sessions_from_eqtraj_extracts_real_sessions(tmp_path: Path) -> None:
    """`load_prior_sessions_from_eqtraj` reads exact real `(agent_id -> session_ids)`."""
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    obs = make_solo_obs(tick_ms=1000)
    frames = [
        TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=aid,
            session_id=5000 + aid,
            control_epoch=1,
            episode_id=1,
            tick_id=0,
            episode_reset=True,
            recurrent_reset=True,
            fallback_tick=False,
            source=TrajectorySource(kind="Heuristic"),
            obs=obs,
            intent=AgentIntent(locomotion=LocomotionIntent(kind="Idle"), combat=CombatIntent()),
        )
        for aid in range(6)
    ]
    p = tmp_path / "part_a.eqtraj"
    write_eqtraj(p, header, frames)
    prior = load_prior_sessions_from_eqtraj([p])
    assert prior == {aid: [5000 + aid] for aid in range(6)}


def test_previous_session_skips_honestly_when_no_real_prior_session_exists() -> None:
    """Window 7 never fabricates a fake session ID when no real prior session was observed."""
    now = [0.0]
    cfg = FaultScheduleConfig(
        baseline_sec=10.0, window_sec=60.0, inject_offsets_sec=(10.0,), min_batch_size=6
    )
    ctrl = FaultScheduleController(cfg, clock=lambda: now[0])
    policy = DeterministicTestPolicy()
    ctrl.on_new_connection(1)

    # Start schedule on first full batch at t=0
    b1 = _make_six_agent_batch(1, session_base=2000)
    r1, mv1 = policy.decide_batch(b1)
    assert not ctrl.plan_dispatch(1, b1, r1, any_moving=mv1).is_faulted

    # Jump to Window 7 (index 6 -> baseline + 6*60 + 10 = 380.0s)
    now[0] = 10.0 + 6 * 60.0 + 10.0
    b2 = _make_six_agent_batch(2, session_base=2000)
    r2, mv2 = policy.decide_batch(b2)
    plan = ctrl.plan_dispatch(1, b2, r2, any_moving=mv2)
    # Must NOT invent a fake session ID; sends normal clean reply and logs skipped outcome
    assert not plan.is_faulted
    assert plan.replies_to_send == (r2,)
    assert ctrl.window_summary()["previous_session"] == {"injected": 0, "skipped": 1}
    assert ctrl.fault_events[-1]["outcome"] == "skipped_no_real_prior_session"


def test_full_ten_window_schedule_swap_prior_session_reconnect_and_split_timings(
    tmp_path: Path,
) -> None:
    """End-to-end loopback test of baseline + all 10 fault windows, timings, and fault log."""

    async def _run() -> None:
        now = [0.0]
        recorded_sleeps: list[float] = []

        async def _fake_sleep(sec: float) -> None:
            recorded_sleeps.append(sec)

        # Seed real prior sessions (as if loaded from Part A's .eqtraj)
        prior_sessions = {aid: [9000 + aid] for aid in range(6)}
        fault_log = tmp_path / "faults.jsonl"
        summary_path = tmp_path / "summary.json"
        cfg = FaultScheduleConfig(
            baseline_sec=300.0,
            window_sec=60.0,
            inject_offsets_sec=(10.0, 25.0, 40.0),
            min_batch_size=6,
        )
        server = FaultTestPolicyServer(
            host="127.0.0.1",
            port=0,
            schedule_config=cfg,
            prior_sessions_by_agent=prior_sessions,
            fault_log_path=fault_log,
            summary_json_path=summary_path,
            clock=lambda: now[0],
            sleep_fn=_fake_sleep,
        )
        await server.start()
        try:
            cli = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli.connect()
            tick = 1

            # Partial batch (<6) does NOT start the 300s schedule clock
            partial = _make_six_agent_batch(tick, count=3, session_base=1000)
            rep_p = await cli.step(partial)
            assert rep_p is not None and len(rep_p.actions) == 3
            assert server.controller.current_window() is None
            tick += 1

            # First full 6-agent batch starts baseline at t=0.0; clean traffic through t=295.0
            for t_sec in (0.0, 150.0, 295.0):
                now[0] = t_sec
                rep = await cli.step(
                    _make_six_agent_batch(tick, session_base=1000, control_epoch=2)
                )
                assert rep is not None and rep.batch_tick_id == tick
                assert len(rep.actions) == 6
                tick += 1
            assert len(server.controller.fault_events) == 0

            # Window 1 (300..360): delay_100ms at +10s
            now[0] = 310.0
            recorded_sleeps.clear()
            rep = await cli.step(_make_six_agent_batch(tick, session_base=1000, control_epoch=2))
            assert rep is not None and rep.batch_tick_id == tick
            assert recorded_sleeps == [pytest.approx(0.1)]
            tick += 1

            # Window 2 (360..420): delay_350ms_moving at +10s
            # First: all agents Sitting & stationary -> NOT moving, so 350ms fault MUST wait!
            now[0] = 370.0
            recorded_sleeps.clear()
            rep_sit = await cli.step(
                _make_six_agent_batch(
                    tick, session_base=1000, control_epoch=2, moving=False, posture="Sitting"
                )
            )
            assert rep_sit is not None and rep_sit.batch_tick_id == tick
            assert recorded_sleeps == []
            tick += 1
            # Next: standing agents -> policy issues bounded camp step, so 350ms fires!
            now[0] = 371.0
            rep = await cli.step(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=2, moving=False)
            )
            assert rep is not None and rep.batch_tick_id == tick
            assert any(a.intent.locomotion.kind == "Steer" for a in rep.actions)
            assert recorded_sleeps == [pytest.approx(0.35)]
            tick += 1

            # Window 3 (420..480): drop_reply at +10s -> no reply for dropped batch, next tick works
            now[0] = 430.0
            await cli.send_tick_batch(_make_six_agent_batch(tick, session_base=1000))
            dropped_tick = tick
            tick += 1
            now[0] = 431.0
            rep = await cli.step(_make_six_agent_batch(tick, session_base=1000))
            assert rep is not None and rep.batch_tick_id == tick
            assert rep.batch_tick_id != dropped_tick
            tick += 1

            # Window 4 (480..540): duplicate_reply at +10s -> exact reply arrives TWICE
            now[0] = 490.0
            await cli.send_tick_batch(_make_six_agent_batch(tick, session_base=1000))
            dup1 = await cli.recv_action_batch()
            dup2 = await cli.recv_action_batch()
            assert dup1 is not None and dup2 is not None
            assert dup1.batch_tick_id == tick and dup2.batch_tick_id == tick
            assert dup1 == dup2
            tick += 1

            # Window 5 (540..600): stale_tick at +10s -> replays actual earlier tick_id
            now[0] = 550.0
            stale_rep = await cli.step(_make_six_agent_batch(tick, session_base=1000))
            assert stale_rep is not None
            assert stale_rep.batch_tick_id < tick
            assert all(a.tick_id < tick for a in stale_rep.actions)
            tick += 1

            # Window 6 (600..660): reorder_n_after_n1 at +10s -> REAL held N arrives AFTER N+1!
            now[0] = 610.0
            tick_n = tick
            await cli.send_tick_batch(_make_six_agent_batch(tick_n, session_base=1000))
            tick += 1
            now[0] = 610.1
            tick_n1 = tick
            await cli.send_tick_batch(_make_six_agent_batch(tick_n1, session_base=1000))
            first_back = await cli.recv_action_batch()
            second_back = await cli.recv_action_batch()
            assert first_back is not None and second_back is not None
            assert first_back.batch_tick_id == tick_n1
            assert second_back.batch_tick_id == tick_n
            assert all(a.tick_id == tick_n1 for a in first_back.actions)
            assert all(a.tick_id == tick_n for a in second_back.actions)
            tick += 1

            # Window 7 (660..720): previous_session at +10s -> REAL prior session IDs (9000+aid)
            # Only session_id changes; batch_tick_id, tick_id, control_epoch stay identical!
            now[0] = 670.0
            prev_sess_rep = await cli.step(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=2)
            )
            assert prev_sess_rep is not None
            assert prev_sess_rep.batch_tick_id == tick
            assert [a.session_id for a in prev_sess_rep.actions] == [9000 + aid for aid in range(6)]
            assert all(a.tick_id == tick and a.control_epoch == 2 for a in prev_sess_rep.actions)
            tick += 1

            # Window 8 (720..780): stale_epoch at +10s -> injects lower control_epoch (1 < 2)
            now[0] = 730.0
            stale_ep_rep = await cli.step(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=2)
            )
            assert stale_ep_rep is not None
            assert all(a.control_epoch == 1 for a in stale_ep_rep.actions)
            tick += 1

            # Window 9 (780..840): close_connection at +10s -> server closes socket;
            # on reconnect, slot +25s MUST wait until >=1 normal clean batch completes!
            now[0] = 790.0
            await cli.send_tick_batch(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=2)
            )
            assert await cli.recv_action_batch() is None  # clean EOF from server close
            await cli.close()
            tick += 1

            cli2 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli2.connect()
            # First batch on fresh connection at +25s MUST succeed cleanly (reconnect gate!)
            now[0] = 805.0
            reconn_clean = await cli2.step(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=4)
            )
            assert reconn_clean is not None and reconn_clean.batch_tick_id == tick
            tick += 1
            # Second batch on fresh connection (still >= +25s) now triggers the 2nd close!
            now[0] = 806.0
            await cli2.send_tick_batch(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=4)
            )
            assert await cli2.recv_action_batch() is None
            await cli2.close()
            tick += 1

            # Window 10 (840..900): withhold_2200ms -> drops all batches for 2.2s, resumes after!
            cli3 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli3.connect()
            # Clean batch first on fresh conn so reconnect gate is satisfied
            now[0] = 845.0
            assert (
                await cli3.step(_make_six_agent_batch(tick, session_base=1000, control_epoch=6))
                is not None
            )
            tick += 1
            # Trigger 2.2s withhold at +10s (t=850.0)
            now[0] = 850.0
            await cli3.send_tick_batch(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=6)
            )
            await asyncio.sleep(0.02)
            tick += 1
            # Still inside 2.2s blackout at t=851.5 -> also dropped
            now[0] = 851.5
            await cli3.send_tick_batch(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=6)
            )
            await asyncio.sleep(0.02)
            tick += 1
            # After 2.2s blackout (t=852.3) -> clean reply resumes!
            now[0] = 852.3
            resumed = await cli3.step(
                _make_six_agent_batch(tick, session_base=1000, control_epoch=6)
            )
            assert resumed is not None and resumed.batch_tick_id == tick
            await cli3.close()
        finally:
            await server.stop()

        # Verify structured JSONL fault log & summary JSON
        lines = [json.loads(line) for line in fault_log.read_text(encoding="utf-8").splitlines()]
        logged_windows = {ev["window_name"] for ev in lines if ev["outcome"] == "injected"}
        assert logged_windows == set(FAULT_WINDOWS)
        for ev in lines:
            assert ev["batch_size"] == 6
            assert len(ev["agents"]) == 6
            for a in ev["agents"]:
                assert {"agent_id", "session_id", "control_epoch", "episode_id", "tick_id"} <= set(
                    a
                )
            # Zero raw frames, names, or chat in fault logs
            raw_line = json.dumps(ev)
            assert "obs" not in raw_line and "chat" not in raw_line.lower()

        summary = json.loads(summary_path.read_text(encoding="utf-8"))
        assert summary["batches_by_size"]["3"] == 1
        assert summary["batches_by_size"]["6"] >= 15
        assert summary["faulted_batches"] >= 11
        total_batches = sum(summary["batches_by_size"].values())
        assert summary["clean_batches"] + summary["faulted_batches"] == total_batches
        assert summary["reconnects"] == 2
        t6 = summary["timings_ms_by_batch_size"]["6"]
        for metric in (
            "decode_ms",
            "policy_ms",
            "encode_ms",
            "serialization_ms",
            "socket_write_ms",
            "server_total_ms",
        ):
            assert t6[metric]["count"] == summary["clean_batches"] - 1  # excl. 1 partial batch
            assert 0.0 <= t6[metric]["p50"] <= t6[metric]["p95"] <= t6[metric]["p99"]

    asyncio.run(_run())


def test_split_timing_tracker_percentiles_exact() -> None:
    """Split timing tracker computes accurate p50/p95/p99 per batch size."""
    tr = SplitTimingTracker()
    for i in range(1, 101):
        tr.record_batch_size(6)
        tr.record_clean_timing(
            6,
            decode_ms=float(i),
            policy_ms=0.5,
            encode_ms=1.0,
            socket_write_ms=0.2,
        )
    s6 = tr.summary()["timings_ms_by_batch_size"]["6"]
    assert s6["decode_ms"]["count"] == 100
    assert s6["decode_ms"]["p50"] == pytest.approx(50.5)
    assert s6["decode_ms"]["p95"] == pytest.approx(95.05)
    assert s6["decode_ms"]["p99"] == pytest.approx(99.01)
    assert s6["serialization_ms"]["p50"] == pytest.approx(51.5)


def test_await_session_relaunch_arms_clock_only_after_all_ids_differ(tmp_path: Path) -> None:
    """`--await-session-relaunch` holds the clock until all 6 slots relaunch with new IDs."""

    async def _run() -> None:
        now = [0.0]
        fault_log = tmp_path / "relaunch_faults.jsonl"
        cfg = FaultScheduleConfig(
            baseline_sec=300.0,
            window_sec=60.0,
            inject_offsets_sec=(10.0,),
            min_batch_size=6,
            await_session_relaunch=True,
        )
        server = FaultTestPolicyServer(
            host="127.0.0.1",
            port=0,
            schedule_config=cfg,
            fault_log_path=fault_log,
            clock=lambda: now[0],
        )
        await server.start()
        try:
            # Warmup run: 6 slots with session_ids 5000..5005 -> clock MUST NOT start!
            cli1 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli1.connect()
            for t_sec, tick in ((0.0, 1), (400.0, 2)):
                now[0] = t_sec
                rep = await cli1.step(
                    _make_six_agent_batch(tick, session_base=5000, control_epoch=2)
                )
                assert rep is not None and rep.batch_tick_id == tick
            assert not server.controller.is_armed
            assert server.controller.current_window() is None
            assert server.controller.fault_events == []
            await cli1.close()

            # Relaunch connection: partial change (slot 5 still has 5005) -> MUST NOT arm!
            cli2 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli2.connect()
            now[0] = 500.0
            partial_relaunch = _make_six_agent_batch(1, session_base=6000, control_epoch=3)
            steps_mut = list(partial_relaunch.steps)
            steps_mut[5] = dataclasses.replace(steps_mut[5], session_id=5005)
            partial_relaunch = dataclasses.replace(partial_relaunch, steps=tuple(steps_mut))
            rep_partial = await cli2.step(partial_relaunch)
            assert rep_partial is not None
            assert not server.controller.is_armed

            # Full relaunch: all 6 slots differ (6000..6005 != 5000..5005) -> clock arms at t=510!
            now[0] = 510.0
            rep_armed = await cli2.step(
                _make_six_agent_batch(2, session_base=6000, control_epoch=3)
            )
            assert rep_armed is not None and rep_armed.batch_tick_id == 2
            assert server.controller.is_armed
            assert server.controller.elapsed_sec == 0.0

            # Still in 300s baseline at t=510+200=710 (relative to relaunch, NOT warmup!)
            now[0] = 710.0
            assert server.controller.current_window() is None

            # Window 7 (previous_session) at relaunch + 670s = 1180s:
            # changes ONLY session_id to warmup IDs 5000..5005; tick_id & control_epoch stay live!
            now[0] = 1180.0
            prev_rep = await cli2.step(
                _make_six_agent_batch(99, session_base=6000, control_epoch=3)
            )
            assert prev_rep is not None
            assert prev_rep.batch_tick_id == 99
            assert [a.session_id for a in prev_rep.actions] == [5000 + aid for aid in range(6)]
            assert all(a.tick_id == 99 and a.control_epoch == 3 for a in prev_rep.actions)
            await cli2.close()
        finally:
            await server.stop()

        events = [json.loads(ln) for ln in fault_log.read_text(encoding="utf-8").splitlines()]
        assert events[0]["outcome"] == "armed_after_relaunch"
        assert events[1]["window_name"] == "previous_session"
        assert events[1]["outcome"] == "injected"

    asyncio.run(_run())
    parsed = build_arg_parser().parse_args(["--await-session-relaunch"])
    assert parsed.await_session_relaunch is True


def test_serve_forever_cancellation_writes_summary_json(tmp_path: Path) -> None:
    """Cancelling `serve_forever()` (Ctrl+C path) writes `summary.json` without `RuntimeError`."""

    async def _run() -> None:
        summary_path = tmp_path / "shutdown_summary.json"
        server = FaultTestPolicyServer(
            host="127.0.0.1",
            port=0,
            summary_json_path=summary_path,
        )
        await server.start()
        actual_port = server.bound_port
        assert actual_port > 0

        serve_task = asyncio.create_task(server.serve_forever())
        await asyncio.sleep(0)

        cli = AsyncIpcClient("127.0.0.1", actual_port)
        await cli.connect()
        rep = await cli.step(_make_six_agent_batch(1, session_base=2000))
        assert rep is not None and rep.batch_tick_id == 1
        await cli.close()

        serve_task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await serve_task

        assert summary_path.is_file()
        summary = json.loads(summary_path.read_text(encoding="utf-8"))
        assert summary["port"] == actual_port
        assert summary["clean_batches"] == 1
        assert summary["batches_by_size"]["6"] == 1

    asyncio.run(_run())


def test_per_request_timing_log_covers_clean_faulted_unanswered_and_total_includes_scheduling(
    tmp_path: Path,
) -> None:
    """`--timing-log` records every batch (lowest-slot session_id) with total incl. scheduling."""

    async def _run() -> None:
        now = [0.0]
        timing_log = tmp_path / "timings.jsonl"
        summary_path = tmp_path / "summary.json"
        cfg = FaultScheduleConfig(
            baseline_sec=10.0,
            window_sec=60.0,
            inject_offsets_sec=(10.0,),
            min_batch_size=6,
        )

        async def _noop_sleep(_sec: float) -> None:
            return None

        server = FaultTestPolicyServer(
            host="127.0.0.1",
            port=0,
            schedule_config=cfg,
            timing_log_path=timing_log,
            summary_json_path=summary_path,
            clock=lambda: now[0],
            sleep_fn=_noop_sleep,
        )

        # Wrap plan_dispatch with a tiny 2 ms spin so we prove server_total_ms includes scheduling!
        orig_plan = server.controller.plan_dispatch

        def _timed_plan(*args: object, **kwargs: object) -> object:
            target_ns = time.perf_counter_ns() + 2_000_000
            while time.perf_counter_ns() < target_ns:
                pass
            return orig_plan(*args, **kwargs)  # type: ignore[arg-type]

        server.controller.plan_dispatch = _timed_plan  # type: ignore[method-assign]

        await server.start()
        try:
            cli = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli.connect()

            # 1. Clean batch with reversed slot order (5..0) -> lowest slot is agent 0 (sid=3000)
            now[0] = 0.0
            clean_batch = _make_six_agent_batch(1, session_base=3000)
            clean_shuffled = dataclasses.replace(
                clean_batch, steps=tuple(reversed(clean_batch.steps))
            )
            rep1 = await cli.step(clean_shuffled)
            assert rep1 is not None and rep1.batch_tick_id == 1

            # 2. Faulted answered batch: Window 1 delay_100ms at t=20s
            now[0] = 20.0
            rep2 = await cli.step(_make_six_agent_batch(2, session_base=3000))
            assert rep2 is not None and rep2.batch_tick_id == 2

            # 3. Unanswered faulted batch: Window 3 drop_reply at t=140s (10 + 2*60 + 10)
            now[0] = 140.0
            await cli.send_tick_batch(_make_six_agent_batch(3, session_base=3000))
            # Send batch 4 cleanly to synchronize before closing
            now[0] = 141.0
            rep4 = await cli.step(_make_six_agent_batch(4, session_base=3000))
            assert rep4 is not None and rep4.batch_tick_id == 4
            await cli.close()
        finally:
            await server.stop()

        rows = [json.loads(ln) for ln in timing_log.read_text(encoding="utf-8").splitlines()]
        assert len(rows) == 4

        required_fields = {
            "conn_id",
            "batch_tick_id",
            "session_id",
            "batch_size",
            "fault_window",
            "queued_behind_delay",
            "clean",
            "answered",
            "recv_unix_ms",
            "recv_mono_ms",
            "decode_ms",
            "policy_ms",
            "encode_ms",
            "socket_write_ms",
            "server_total_ms",
        }
        for row in rows:
            assert required_fields <= set(row)
            assert row["conn_id"] == 1
            assert row["session_id"] == 3000  # lowest agent_id (0), NOT reversed index 0 (agent 5)
            assert row["batch_size"] == 6

        # Row 0 (clean): server_total_ms includes the 2 ms scheduling step!
        r0 = rows[0]
        assert r0["fault_window"] is None and r0["clean"] is True and r0["answered"] is True
        parts0 = r0["decode_ms"] + r0["policy_ms"] + r0["encode_ms"] + r0["socket_write_ms"]
        assert r0["server_total_ms"] >= parts0 + 1.5

        # Summary clean server_total_ms ALSO includes the 2 ms scheduling step!
        summary = json.loads(summary_path.read_text(encoding="utf-8"))
        t6 = summary["timings_ms_by_batch_size"]["6"]
        assert t6["server_total_ms"]["p50"] >= (
            t6["decode_ms"]["p50"]
            + t6["policy_ms"]["p50"]
            + t6["encode_ms"]["p50"]
            + t6["socket_write_ms"]["p50"]
            + 1.5
        )

        # Row 1 (delay_100ms): faulted & answered
        assert rows[1]["fault_window"] == "delay_100ms"
        assert rows[1]["clean"] is False and rows[1]["answered"] is True

        # Row 2 (drop_reply): faulted & unanswered
        assert rows[2]["fault_window"] == "drop_reply"
        assert rows[2]["clean"] is False and rows[2]["answered"] is False
        assert rows[2]["encode_ms"] is None and rows[2]["socket_write_ms"] is None
        assert rows[2]["server_total_ms"] >= 1.5

        # Row 3 (clean after drop)
        assert rows[3]["fault_window"] is None and rows[3]["clean"] is True

    asyncio.run(_run())


def test_queued_batches_behind_delay_are_marked_and_excluded_from_clean(tmp_path: Path) -> None:
    """Batches queued behind a 350 ms delay are marked and excluded from clean timings."""

    async def _run() -> None:
        now = [0.0]
        timing_log = tmp_path / "queued_timings.jsonl"
        summary_path = tmp_path / "queued_summary.json"
        delay_entered = asyncio.Event()
        release_delay = asyncio.Event()

        async def _gated_sleep(_sec: float) -> None:
            delay_entered.set()
            await release_delay.wait()

        cfg = FaultScheduleConfig(
            baseline_sec=10.0,
            window_sec=60.0,
            inject_offsets_sec=(10.0,),
            min_batch_size=6,
        )
        server = FaultTestPolicyServer(
            host="127.0.0.1",
            port=0,
            schedule_config=cfg,
            timing_log_path=timing_log,
            summary_json_path=summary_path,
            clock=lambda: now[0],
            sleep_fn=_gated_sleep,
        )
        await server.start()
        try:
            cli = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli.connect()

            # 1. Clean baseline batch (tick 1)
            now[0] = 0.0
            assert (await cli.step(_make_six_agent_batch(1, session_base=4000))) is not None

            # 2. Trigger Window 2 delay_350ms_moving at t=80s (10 + 60 + 10)
            now[0] = 80.0
            await cli.send_tick_batch(_make_six_agent_batch(2, session_base=4000, moving=True))
            await asyncio.wait_for(delay_entered.wait(), timeout=2.0)

            # While server is sleeping for 350 ms, pipeline 3 more batches (ticks 3, 4, 5)!
            for q_tick in (3, 4, 5):
                now[0] = 80.0 + (q_tick - 2) * 0.1
                await cli.send_tick_batch(
                    _make_six_agent_batch(q_tick, session_base=4000, moving=True)
                )
            # Let loopback TCP deliver all 3 queued frames into the server's receive buffer
            await asyncio.sleep(0.05)

            # Release the 350 ms delay and collect replies 2, 3, 4, 5
            release_delay.set()
            for expected_tick in (2, 3, 4, 5):
                rep = await cli.recv_action_batch()
                assert rep is not None and rep.batch_tick_id == expected_tick

            # After queue drains, next batch (tick 6) is genuinely clean again!
            await asyncio.sleep(0.02)
            now[0] = 81.0
            rep6 = await cli.step(_make_six_agent_batch(6, session_base=4000, moving=True))
            assert rep6 is not None and rep6.batch_tick_id == 6
            await cli.close()
        finally:
            await server.stop()

        rows = [json.loads(ln) for ln in timing_log.read_text(encoding="utf-8").splitlines()]
        assert [r["batch_tick_id"] for r in rows] == [1, 2, 3, 4, 5, 6]
        # Tick 1: clean
        assert rows[0]["clean"] is True and rows[0]["queued_behind_delay"] is None
        # Tick 2: delayed fault
        assert rows[1]["fault_window"] == "delay_350ms_moving"
        assert rows[1]["clean"] is False and rows[1]["queued_behind_delay"] is None
        # Ticks 3, 4, 5: marked queued_behind_delay and NOT clean!
        for q_row in rows[2:5]:
            assert q_row["fault_window"] is None
            assert q_row["queued_behind_delay"] == "delay_350ms_moving"
            assert q_row["clean"] is False
        # Tick 6: clean again after backlog drained
        assert rows[5]["clean"] is True and rows[5]["queued_behind_delay"] is None

        summary = json.loads(summary_path.read_text(encoding="utf-8"))
        assert summary["clean_batches"] == 2
        assert summary["faulted_batches"] == 1
        assert summary["queued_behind_delay_batches"] == 3
        assert summary["timings_ms_by_batch_size"]["6"]["count"] == 2

    asyncio.run(_run())


def test_refuses_prior_eqtraj_combined_with_await_session_relaunch() -> None:
    """`--prior-eqtraj` and `--await-session-relaunch` are refused in both API and CLI."""
    with pytest.raises(ValueError, match="cannot be combined"):
        FaultTestPolicyServer(
            host="127.0.0.1",
            port=0,
            schedule_config=FaultScheduleConfig(await_session_relaunch=True),
            prior_sessions_by_agent={0: [1234]},
        )

    with pytest.raises(SystemExit) as exc_info:
        main(["--await-session-relaunch", "--prior-eqtraj", "part_a.eqtraj"])
    assert exc_info.value.code != 0
