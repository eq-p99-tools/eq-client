"""Async integration and unit tests for the loopback MessagePack IPC server."""

from __future__ import annotations

import asyncio
import dataclasses
import logging
import os
import socket
import struct
import time
from pathlib import Path

import pytest
import torch

from eq_agent_trainer.constants import OBS_SCHEMA_VERSION, PROTOCOL_VERSION
from eq_agent_trainer.contract import (
    AgentEvent,
    AgentStepInput,
    TickBatch,
    encode_msgpack,
    pack_length_prefixed,
)
from eq_agent_trainer.featurizer import FeaturizerConfig
from eq_agent_trainer.ipc_server import (
    AsyncIpcClient,
    AsyncIpcServer,
    FaultInjectionConfig,
    PolicyServerEngine,
    StepInferenceRecord,
    TerminalStepRecord,
    load_engine_from_checkpoint,
)
from eq_agent_trainer.model import TacticalPolicyNet, save_policy_weights
from tests.synthetic_fixtures import make_group_obs, make_solo_obs


def _make_batch(
    *,
    tick_id: int,
    agent_ids: tuple[int, ...] = (0, 1),
    session_id: int = 100,
    control_epoch: int = 3,
    episode_id: int = 1,
    episode_reset: bool = False,
    recurrent_reset: bool = False,
    prev_tick_fallback: bool = False,
    auto_attack_on: bool = False,
) -> TickBatch:
    steps = []
    for idx, aid in enumerate(agent_ids):
        obs = (
            make_solo_obs(tick_ms=1000 + tick_id * 100, auto_attack_on=auto_attack_on)
            if idx % 2 == 0
            else make_group_obs(tick_ms=1000 + tick_id * 100)
        )
        steps.append(
            AgentStepInput(
                agent_id=aid,
                session_id=session_id + aid,
                control_epoch=control_epoch,
                episode_id=episode_id,
                tick_id=tick_id,
                episode_reset=episode_reset,
                recurrent_reset=recurrent_reset,
                prev_tick_fallback=prev_tick_fallback,
                obs=obs,
            )
        )
    return TickBatch(
        protocol_version=PROTOCOL_VERSION,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=tick_id,
        steps=tuple(steps),
    )


def test_refuses_non_loopback_bind_by_default() -> None:
    """Server refuses binding non-loopback interfaces unless explicitly permitted."""
    engine = PolicyServerEngine(device="cpu", policy_version=1)
    with pytest.raises(ValueError, match="non-loopback"):
        AsyncIpcServer(engine, host="0.0.0.0", port=0)


def test_ipc_echo_recurrent_reset_and_multi_client_isolation() -> None:
    """Verify metadata echoing, per-agent GRU reset, and simultaneous multi-client isolation."""

    async def _run() -> None:
        torch.manual_seed(11)
        recorded: list[StepInferenceRecord] = []
        engine = PolicyServerEngine(
            TacticalPolicyNet(),
            device="cpu",
            deterministic=True,
            policy_version=7,
            step_callback=recorded.extend,
        )
        server = AsyncIpcServer(engine, host="127.0.0.1", port=0)
        await server.start()
        try:
            c1 = AsyncIpcClient("127.0.0.1", server.bound_port)
            c2 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await c1.connect()
            await c2.connect()

            # Tick 1 on c1 (graphical) and c2 (headless) using overlapping agent_id=0
            b1 = _make_batch(tick_id=1, agent_ids=(0,), session_id=500, control_epoch=9)
            b2 = _make_batch(tick_id=1, agent_ids=(0, 1), session_id=900, control_epoch=4)
            r1 = await c1.step(b1)
            r2 = await c2.step(b2)
            assert r1 is not None and r2 is not None

            assert r1.protocol_version == PROTOCOL_VERSION
            assert r1.schema_version == OBS_SCHEMA_VERSION
            assert r1.batch_tick_id == 1
            assert r1.actions[0].agent_id == 0
            assert r1.actions[0].session_id == 500
            assert r1.actions[0].control_epoch == 9
            assert r1.actions[0].tick_id == 1
            assert r1.actions[0].policy_version == 7

            assert [a.agent_id for a in r2.actions] == [0, 1]
            assert [a.session_id for a in r2.actions] == [900, 901]
            assert engine.active_agent_count == 3

            # Verify GRU state evolves across ticks when recurrent_reset=False
            h_after_1 = engine.get_agent_hidden(1, 0)
            assert h_after_1 is not None
            b1_t2 = _make_batch(tick_id=2, agent_ids=(0,), session_id=500, control_epoch=9)
            r1_t2 = await c1.step(b1_t2)
            assert r1_t2 is not None
            h_after_2 = engine.get_agent_hidden(1, 0)
            assert h_after_2 is not None
            assert not torch.allclose(h_after_1, h_after_2)

            # Verify recurrent_reset=True zeroes hidden state (matches fresh tick 1 hidden state!)
            b1_reset = _make_batch(
                tick_id=1,
                agent_ids=(0,),
                session_id=500,
                control_epoch=10,
                recurrent_reset=True,
            )
            r1_reset = await c1.step(b1_reset)
            assert r1_reset is not None
            h_after_reset = engine.get_agent_hidden(1, 0)
            assert h_after_reset is not None
            torch.testing.assert_close(h_after_reset, h_after_1, rtol=1e-5, atol=1e-5)
            # And the recorded h_in fed into the reset tick must be strictly zero
            assert torch.all(recorded[-1].h_in == 0.0)

            # Disconnecting c1 cleans up only c1's hidden state, keeping c2's intact
            await c1.close()
            await asyncio.sleep(0.05)
            assert engine.active_agent_count == 2
            await c2.close()
            await asyncio.sleep(0.05)
            assert engine.active_agent_count == 0
        finally:
            await server.stop()

    asyncio.run(_run())


def test_rollout_boundary_hot_swap_applies_to_all_agents_simultaneously(tmp_path: Path) -> None:
    """Staged weights do NOT apply mid-rollout; all agents swap together at `rollout_horizon`."""

    async def _run() -> None:
        torch.manual_seed(1)
        m1 = TacticalPolicyNet()
        torch.manual_seed(2)
        m2 = TacticalPolicyNet()
        # Bias m2 steer mean strongly positive so outputs clearly differ from m1
        with torch.no_grad():
            m1.locomotion_mode_head.bias.copy_(torch.tensor([0.0, 5.0, 0.0, 0.0]))
            m1.steer_mean_head.bias.copy_(torch.tensor([-3.0, 0.0, 0.0]))
            m2.locomotion_mode_head.bias.copy_(torch.tensor([0.0, 5.0, 0.0, 0.0]))
            m2.steer_mean_head.bias.copy_(torch.tensor([3.0, 0.0, 0.0]))

        ckpt_v2 = tmp_path / "policy_v2.pt"
        save_policy_weights(m2, ckpt_v2)

        engine = PolicyServerEngine(
            m1, device="cpu", deterministic=True, policy_version=1, rollout_horizon=3
        )
        server = AsyncIpcServer(engine, host="127.0.0.1", port=0)
        await server.start()
        try:
            client = AsyncIpcClient("127.0.0.1", server.bound_port)
            await client.connect()

            # Tick 1 (ticks_since_swap: 0 -> 1): policy_version == 1
            r1 = await client.step(_make_batch(tick_id=1, agent_ids=(0, 1)))
            assert r1 is not None
            assert [a.policy_version for a in r1.actions] == [1, 1]
            assert all(a.intent.locomotion.forward < -0.5 for a in r1.actions)

            # Stage v2 weights from disk via weights_only=True mid-rollout
            engine.stage_weights(ckpt_v2, new_version=2)

            # Ticks 2 & 3 (ticks_since_swap: 1->2, 2->3): still policy_version == 1!
            for tid in (2, 3):
                r = await client.step(_make_batch(tick_id=tid, agent_ids=(0, 1)))
                assert r is not None
                assert [a.policy_version for a in r.actions] == [1, 1]
                assert all(a.intent.locomotion.forward < -0.5 for a in r.actions)

            # Tick 4 hits rollout boundary (ticks_since_swap == 3): ALL agents swap to v2 together!
            r4 = await client.step(_make_batch(tick_id=4, agent_ids=(0, 1)))
            assert r4 is not None
            assert [a.policy_version for a in r4.actions] == [2, 2]
            assert all(a.intent.locomotion.forward > 0.5 for a in r4.actions)
            await client.close()
        finally:
            await server.stop()

    asyncio.run(_run())


def test_target_mutation_barrier_preserves_attack_off_during_serving() -> None:
    """When Head 2 switches/clears target, AttackOn/abilities are blocked while AttackOff works."""
    model = TacticalPolicyNet()
    with torch.no_grad():
        # Force TargetPointer -> ClearTarget (1), AutoAttack -> AttackOff (2), Ability -> Kick (1)
        model.target_fixed_head.bias.copy_(torch.tensor([-10.0, 20.0]))
        model.auto_attack_head.bias.copy_(torch.tensor([0.0, 10.0, 20.0]))
        model.ability_head.bias.fill_(0.0)
        model.ability_head.bias[1] = 20.0  # Kick

    engine = PolicyServerEngine(model, device="cpu", deterministic=True, policy_version=1)
    batch = _make_batch(tick_id=1, agent_ids=(0,), auto_attack_on=True)
    reply = engine.step_batch(1, batch)
    intent = reply.actions[0].intent
    assert intent.combat.target is not None and intent.combat.target.kind == "Clear"
    assert intent.combat.auto_attack is False  # AttackOff STILL allowed on target change!
    assert intent.combat.ability is None  # Kick blocked by target-mutation barrier!


def test_fault_injection_delay_drop_duplicate_stale_and_disconnect() -> None:
    """Verify every fault-injection mode behaves deterministically for host resilience tests."""

    async def _run() -> None:
        # 1. Artificial delay + duplicate + stale tick/epoch/session offsets
        fault_cfg = FaultInjectionConfig(
            delay_ms=50.0,
            duplicate_reply=True,
            stale_tick_offset=2,
            stale_epoch_offset=1,
            stale_session_offset=10,
        )
        engine = PolicyServerEngine(device="cpu", policy_version=3)
        server = AsyncIpcServer(engine, host="127.0.0.1", port=0, fault_config=fault_cfg)
        await server.start()
        try:
            cli = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli.connect()
            t0 = time.perf_counter()
            await cli.send_tick_batch(
                _make_batch(tick_id=10, agent_ids=(0,), session_id=100, control_epoch=5)
            )
            rep1 = await cli.recv_action_batch()
            elapsed_ms = (time.perf_counter() - t0) * 1000.0
            rep2 = await cli.recv_action_batch()

            assert elapsed_ms >= 40.0
            assert rep1 is not None and rep2 is not None
            assert rep1 == rep2  # duplicate reply delivered back-to-back
            assert rep1.actions[0].tick_id == 8  # stale_tick_offset=2
            assert rep1.actions[0].control_epoch == 4  # stale_epoch_offset=1
            assert rep1.actions[0].session_id == 90  # stale_session_offset=10
            await cli.close()
        finally:
            await server.stop()

        # 2. Dropped reply every 2nd batch + forced disconnect after 3 batches
        fault_drop = FaultInjectionConfig(drop_every_n=2, disconnect_after_n=3)
        server2 = AsyncIpcServer(
            PolicyServerEngine(device="cpu", policy_version=1),
            host="127.0.0.1",
            port=0,
            fault_config=fault_drop,
        )
        await server2.start()
        try:
            cli2 = AsyncIpcClient("127.0.0.1", server2.bound_port)
            await cli2.connect()
            # Batch 1 succeeds
            r1 = await cli2.step(_make_batch(tick_id=1, agent_ids=(0,)))
            assert r1 is not None and r1.batch_tick_id == 1

            # Batch 2 is dropped -> client times out waiting
            await cli2.send_tick_batch(_make_batch(tick_id=2, agent_ids=(0,)))
            with pytest.raises(asyncio.TimeoutError):
                await cli2.recv_action_batch(timeout_sec=0.1)

            # Batch 3 succeeds, then server forcibly disconnects
            r3 = await cli2.step(_make_batch(tick_id=3, agent_ids=(0,)))
            assert r3 is not None and r3.batch_tick_id == 3

            # Next read observes clean EOF from server disconnect
            eof_reply = await cli2.recv_action_batch(timeout_sec=0.5)
            assert eof_reply is None
            await cli2.close()
        finally:
            await server2.stop()

    asyncio.run(_run())


def test_bad_protocol_version_closes_only_offending_connection() -> None:
    """A malformed client connection closes cleanly without disrupting healthy clients."""

    async def _run() -> None:
        engine = PolicyServerEngine(device="cpu", policy_version=1)
        server = AsyncIpcServer(engine, host="127.0.0.1", port=0)
        await server.start()
        try:
            healthy = AsyncIpcClient("127.0.0.1", server.bound_port)
            await healthy.connect()

            # Send invalid protocol_version on a raw socket
            bad_reader, bad_writer = await asyncio.open_connection("127.0.0.1", server.bound_port)
            bad_wire = dataclasses.replace(
                _make_batch(tick_id=1, agent_ids=(0,)), protocol_version=99
            ).to_wire()
            bad_writer.write(pack_length_prefixed(encode_msgpack(bad_wire)))
            await bad_writer.drain()
            assert await asyncio.wait_for(bad_reader.read(16), timeout=1.0) == b""
            bad_writer.close()
            await bad_writer.wait_closed()

            # Healthy client continues unaffected
            rep = await healthy.step(_make_batch(tick_id=1, agent_ids=(0,)))
            assert rep is not None and rep.batch_tick_id == 1
            await healthy.close()
        finally:
            await server.stop()

    asyncio.run(_run())


def test_stochastic_mode_emits_finite_log_probs_and_serve_cli_parser() -> None:
    """Stochastic sampling produces finite log-probs/values and CLI parser parses fault flags."""
    from eq_agent_trainer.serve import build_arg_parser

    records: list[StepInferenceRecord] = []
    engine = PolicyServerEngine(
        TacticalPolicyNet(),
        device="cpu",
        deterministic=False,
        policy_version=2,
        seed=42,
        step_callback=records.extend,
    )
    reply = engine.step_batch(1, _make_batch(tick_id=1, agent_ids=(0, 1)))
    assert len(reply.actions) == 2
    assert len(records) == 2
    for rec in records:
        assert rec.policy_version == 2
        assert torch.isfinite(torch.tensor(rec.log_prob)).item()
        assert torch.isfinite(torch.tensor(rec.value)).item()

    args = build_arg_parser().parse_args(
        ["--port", "8888", "--rollout-horizon", "256", "--fault-delay-ms", "95", "--stochastic"]
    )
    assert args.port == 8888
    assert args.rollout_horizon == 256
    assert args.fault_delay_ms == 95.0
    assert args.stochastic is True


def test_refused_bad_checkpoint_leaves_weights_outputs_and_connection_untouched(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Wrong-shape or NaN checkpoints are refused whole; weights, outputs, and socket stay live."""

    async def _run() -> None:
        torch.manual_seed(10)
        m1 = TacticalPolicyNet()
        with torch.no_grad():
            m1.locomotion_mode_head.bias.copy_(torch.tensor([0.0, 5.0, 0.0, 0.0]))
            m1.steer_mean_head.bias.copy_(torch.tensor([-2.0, 0.5, 0.0]))

        engine = PolicyServerEngine(
            m1, device="cpu", deterministic=True, policy_version=1, rollout_horizon=2
        )
        before_sd = {k: v.detach().clone() for k, v in engine.model.state_dict().items()}

        # Build a checkpoint with different weights + ONE wrong value_head shape
        torch.manual_seed(99)
        bad_shape_sd = TacticalPolicyNet().state_dict()
        bad_shape_sd["value_head.2.weight"] = torch.zeros((2, 128))
        bad_shape_path = tmp_path / "bad_shape.pt"
        torch.save({"policy_version": 2, "state_dict": bad_shape_sd}, bad_shape_path)

        # Build a checkpoint with a NaN tensor
        bad_nan_sd = TacticalPolicyNet().state_dict()
        bad_nan_sd["value_head.2.bias"] = torch.tensor([float("nan")])
        bad_nan_path = tmp_path / "bad_nan.pt"
        torch.save({"policy_version": 3, "state_dict": bad_nan_sd}, bad_nan_path)

        server = AsyncIpcServer(engine, host="127.0.0.1", port=0)
        await server.start()
        try:
            cli = AsyncIpcClient("127.0.0.1", server.bound_port)
            await cli.connect()
            b = _make_batch(tick_id=1, agent_ids=(0,), recurrent_reset=True)
            ref_reply = await cli.step(b)
            assert ref_reply is not None
            assert ref_reply.actions[0].policy_version == 1

            with caplog.at_level(logging.WARNING):
                assert engine.stage_weights(bad_shape_path) is False
                assert engine.stage_weights(bad_nan_path) is False

            # Step across multiple rollout boundaries: connection stays open, weights & output equal
            for tid in (2, 3, 4):
                rep = await cli.step(_make_batch(tick_id=tid, agent_ids=(0,), recurrent_reset=True))
                assert rep is not None
                assert rep.actions[0].policy_version == 1
                assert rep.actions[0].intent == ref_reply.actions[0].intent

            for k, orig_v in before_sd.items():
                assert torch.equal(engine.model.state_dict()[k], orig_v), f"Tensor {k} mutated!"
            await cli.close()
        finally:
            await server.stop()

    asyncio.run(_run())


def test_watch_checkpoint_reads_explicit_policy_version_and_persists_across_restart(
    tmp_path: Path,
) -> None:
    """`--watch-checkpoint` uses the learner's stored `policy_version` and keeps it on restart."""
    torch.manual_seed(3)
    m1 = TacticalPolicyNet()
    ckpt = tmp_path / "latest.pt"
    save_policy_weights(m1, ckpt, policy_version=1)

    engine = load_engine_from_checkpoint(ckpt, device="cpu", rollout_horizon=2, watch=True)
    assert engine.policy_version == 1

    # Tick 1 & 2 on version 1
    r1 = engine.step_batch(1, _make_batch(tick_id=1, agent_ids=(0,)))
    assert r1.actions[0].policy_version == 1

    # Learner writes versions 2, 3, 4 rapidly before server polls once
    for ver in (2, 3, 4):
        m_next = TacticalPolicyNet()
        save_policy_weights(m_next, ckpt, policy_version=ver)
        # Ensure mtime advances reliably across coarse filesystem clocks
        bump_ns = ckpt.stat().st_mtime_ns + ver * 1_000_000
        os.utime(ckpt, ns=(bump_ns, bump_ns))

    r2 = engine.step_batch(1, _make_batch(tick_id=2, agent_ids=(0,)))
    assert r2.actions[0].policy_version == 1  # still inside rollout 1

    # Tick 3 crosses rollout boundary -> jumps straight to learner version 4 (not 2!)
    r3 = engine.step_batch(1, _make_batch(tick_id=3, agent_ids=(0,)))
    assert r3.actions[0].policy_version == 4

    # Restarting server from the same checkpoint starts at version 4 (not 1!)
    restarted = load_engine_from_checkpoint(ckpt, device="cpu", rollout_horizon=2, watch=True)
    assert restarted.policy_version == 4


def test_rollout_horizon_counts_per_agent_ticks_across_two_connections() -> None:
    """With two connections and horizon=4, each agent runs 4 ticks on v1 before swapping to v2."""

    async def _run() -> None:
        m1 = TacticalPolicyNet()
        m2 = TacticalPolicyNet()
        engine = PolicyServerEngine(m1, device="cpu", policy_version=1, rollout_horizon=4)
        server = AsyncIpcServer(engine, host="127.0.0.1", port=0)
        await server.start()
        try:
            c1 = AsyncIpcClient("127.0.0.1", server.bound_port)
            c2 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await c1.connect()
            await c2.connect()

            assert engine.stage_weights(m2.state_dict(), new_version=2) is True

            # 4 ticks on EACH connection (8 batches total): must stay on policy_version=1!
            for tid in (1, 2, 3, 4):
                r1 = await c1.step(_make_batch(tick_id=tid, agent_ids=(0,), session_id=100))
                r2 = await c2.step(_make_batch(tick_id=tid, agent_ids=(0,), session_id=200))
                assert r1 is not None and r2 is not None
                assert r1.actions[0].policy_version == 1
                assert r2.actions[0].policy_version == 1

            # Tick 5 hits horizon=4 -> BOTH connections switch to policy_version=2!
            r1_5 = await c1.step(_make_batch(tick_id=5, agent_ids=(0,), session_id=100))
            r2_5 = await c2.step(_make_batch(tick_id=5, agent_ids=(0,), session_id=200))
            assert r1_5 is not None and r2_5 is not None
            assert r1_5.actions[0].policy_version == 2
            assert r2_5.actions[0].policy_version == 2
            await c1.close()
            await c2.close()
        finally:
            await server.stop()

    asyncio.run(_run())


def test_null_steps_and_connection_reset_handled_cleanly() -> None:
    """`steps: null` and abrupt TCP RST close cleanly without disrupting healthy clients."""

    async def _run() -> None:
        engine = PolicyServerEngine(device="cpu", policy_version=1)
        server = AsyncIpcServer(engine, host="127.0.0.1", port=0)
        await server.start()
        try:
            healthy = AsyncIpcClient("127.0.0.1", server.bound_port)
            await healthy.connect()

            # 1. Send steps: None (null) -> server closes cleanly with protocol warning
            r_null, w_null = await asyncio.open_connection("127.0.0.1", server.bound_port)
            bad_msg = {
                "protocol_version": PROTOCOL_VERSION,
                "schema_version": OBS_SCHEMA_VERSION,
                "batch_tick_id": 1,
                "steps": None,
            }
            w_null.write(pack_length_prefixed(encode_msgpack(bad_msg)))
            await w_null.drain()
            assert await asyncio.wait_for(r_null.read(16), timeout=1.0) == b""
            w_null.close()
            await w_null.wait_closed()

            # 2. Abrupt TCP RST via SO_LINGER (1, 0)
            rst_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            rst_sock.connect(("127.0.0.1", server.bound_port))
            rst_sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
            rst_sock.close()
            await asyncio.sleep(0.05)

            # Healthy client continues unaffected
            rep = await healthy.step(_make_batch(tick_id=1, agent_ids=(0,)))
            assert rep is not None and rep.batch_tick_id == 1
            await healthy.close()
        finally:
            await server.stop()

    asyncio.run(_run())


def test_load_engine_warns_on_cuda_fallback_and_missing_checkpoint(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    """Fallback to CPU and random initial weights both emit clear warnings."""
    monkeypatch.setattr(torch.cuda, "is_available", lambda: False)
    with caplog.at_level(logging.WARNING):
        engine = load_engine_from_checkpoint(None, device="cuda")
    assert engine.device.type == "cpu"
    assert engine.policy_version == 0
    assert any("falling back to CPU" in rec.message for rec in caplog.records)
    assert any("randomly initialized weights" in rec.message for rec in caplog.records)


def test_engine_deep_copies_caller_model_without_in_place_mutation() -> None:
    """Passing a model to `PolicyServerEngine` never mutates its dtype or weights in place."""
    caller_model = TacticalPolicyNet()
    orig_sd = {k: v.detach().clone() for k, v in caller_model.state_dict().items()}
    target_device = "cuda" if torch.cuda.is_available() else "cpu"

    engine = PolicyServerEngine(caller_model, device=target_device, use_bf16=True, policy_version=1)
    assert engine.stage_weights(TacticalPolicyNet().state_dict(), new_version=2, immediate=True)

    for k, orig_v in orig_sd.items():
        p = caller_model.state_dict()[k]
        assert p.device.type == "cpu"
        assert p.dtype == torch.float32
        assert torch.equal(p, orig_v)


def test_self_died_row_is_terminal_with_no_reply_while_other_rows_answer() -> None:
    """`SelfDied` rows produce no action/reply, notify `terminal_callback`, and keep peers live."""
    step_records: list[StepInferenceRecord] = []
    terminal_records: list[TerminalStepRecord] = []
    engine = PolicyServerEngine(
        TacticalPolicyNet(),
        device="cpu",
        deterministic=True,
        policy_version=2,
        step_callback=step_records.extend,
        terminal_callback=terminal_records.extend,
    )

    # First tick: both agents alive so agent 1 builds a non-zero hidden state
    b1 = _make_batch(tick_id=1, agent_ids=(0, 1))
    r1 = engine.step_batch(1, b1)
    assert [a.agent_id for a in r1.actions] == [0, 1]
    assert len(step_records) == 2
    assert len(terminal_records) == 0

    # Second tick: agent 1 carries SelfDied; agent 0 stays alive
    dead_obs = dataclasses.replace(
        b1.steps[1].obs,
        events=(*b1.steps[1].obs.events, AgentEvent(kind="SelfDied")),
    )
    b2 = TickBatch(
        protocol_version=PROTOCOL_VERSION,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=2,
        steps=(
            dataclasses.replace(b1.steps[0], tick_id=2),
            dataclasses.replace(b1.steps[1], tick_id=2, obs=dead_obs),
        ),
    )
    step_records.clear()
    r2 = engine.step_batch(1, b2)

    # Agent 0 is answered normally; agent 1 gets NO reply and NO action rollout step
    assert [a.agent_id for a in r2.actions] == [0]
    assert [rec.agent_id for rec in step_records] == [0]
    # Terminal callback receives agent 1's closing observation for the learner
    assert len(terminal_records) == 1
    assert terminal_records[0].agent_id == 1
    assert terminal_records[0].tick_id == 2
    # Agent 1's hidden state is zeroed
    h1 = engine.get_agent_hidden(1, 1)
    assert h1 is not None and torch.all(h1 == 0.0)

    # Batch with ONLY a SelfDied row returns empty actions cleanly
    b3 = TickBatch(
        protocol_version=PROTOCOL_VERSION,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=3,
        steps=(dataclasses.replace(b1.steps[1], tick_id=3, obs=dead_obs),),
    )
    r3 = engine.step_batch(1, b3)
    assert r3.actions == ()
    assert len(terminal_records) == 2


def test_featurizer_config_persists_in_checkpoint_and_mismatched_swap_is_refused(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
) -> None:
    """Server loads checkpoint `FeaturizerConfig`, applies its scales, and refuses mismatches."""
    custom_cfg = FeaturizerConfig(vel_scale=25.0, dist_scale=50.0, dmg_log_scale=3.0)
    other_cfg = FeaturizerConfig(vel_scale=100.0)

    ckpt_v1 = tmp_path / "model.pt"
    save_policy_weights(
        TacticalPolicyNet(), ckpt_v1, policy_version=1, featurizer_config=custom_cfg
    )
    # Atomic save leaves no leftover .tmp files
    assert list(tmp_path.glob("*.tmp")) == []

    engine = load_engine_from_checkpoint(ckpt_v1, device="cpu", rollout_horizon=2, watch=True)
    assert engine.featurizer_config == custom_cfg

    # Verify engine passes custom_cfg into featurization (self velocity doubled vs default 50.0)
    captured: list[StepInferenceRecord] = []
    engine.step_callback = captured.extend
    engine.step_batch(1, _make_batch(tick_id=1, agent_ids=(0,)))
    default_engine = PolicyServerEngine(device="cpu", policy_version=1)
    captured_default: list[StepInferenceRecord] = []
    default_engine.step_callback = captured_default.extend
    default_engine.step_batch(1, _make_batch(tick_id=1, agent_ids=(0,)))
    torch.testing.assert_close(
        torch.from_numpy(captured[0].featurized.self_vec[7:10]),
        torch.from_numpy(captured_default[0].featurized.self_vec[7:10] * 2.0),
        rtol=1e-5,
        atol=1e-5,
    )

    # Staging a checkpoint with mismatched FeaturizerConfig is refused with a warning
    ckpt_bad_cfg = tmp_path / "mismatch.pt"
    save_policy_weights(
        TacticalPolicyNet(), ckpt_bad_cfg, policy_version=2, featurizer_config=other_cfg
    )
    with caplog.at_level(logging.WARNING):
        assert engine.stage_weights(ckpt_bad_cfg) is False
    assert any("featurizer_config" in rec.message for rec in caplog.records)

    # Refused in-memory dict logs version only, NOT the full tensor dictionary
    caplog.clear()
    bad_sd = TacticalPolicyNet().state_dict()
    bad_sd["value_head.2.weight"] = torch.zeros((9, 128))
    with caplog.at_level(logging.WARNING):
        assert engine.stage_weights(bad_sd, new_version=5) is False
    joined = " ".join(rec.message for rec in caplog.records)
    assert "version=5" in joined
    assert "tensor(" not in joined


def test_control_epoch_rising_resets_lower_is_stale_and_new_session_resets(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Rising `control_epoch` clears GRU/EventRing; lower epoch is stale; new session resets."""
    torch.manual_seed(17)
    recorded: list[StepInferenceRecord] = []
    engine = PolicyServerEngine(
        TacticalPolicyNet(),
        device="cpu",
        deterministic=True,
        policy_version=3,
        step_callback=recorded.extend,
    )

    def _step(
        *,
        aid: int,
        sid: int,
        epoch: int,
        tick: int,
        dmg: int = 0,
        recurrent_reset: bool = False,
        episode_reset: bool = False,
    ) -> AgentStepInput:
        obs = dataclasses.replace(
            make_solo_obs(tick_ms=1000 + tick * 100), events=(), action_outcomes=()
        )
        if dmg > 0:
            obs = dataclasses.replace(
                obs,
                events=(
                    AgentEvent(
                        kind="CombatHit",
                        attacker_id=obs.self_state.spawn_id,
                        defender_id=999,
                        damage=dmg,
                        is_melee=True,
                    ),
                ),
            )
        return AgentStepInput(
            agent_id=aid,
            session_id=sid,
            control_epoch=epoch,
            episode_id=1,
            tick_id=tick,
            episode_reset=episode_reset,
            recurrent_reset=recurrent_reset,
            prev_tick_fallback=False,
            obs=obs,
        )

    def _batch(tick_id: int, *steps: AgentStepInput) -> TickBatch:
        return TickBatch(
            protocol_version=PROTOCOL_VERSION,
            schema_version=OBS_SCHEMA_VERSION,
            batch_tick_id=tick_id,
            steps=steps,
        )

    # Tick 1: baseline epoch=3 with damage event so GRU and EventRing are non-zero
    r1 = engine.step_batch(1, _batch(1, _step(aid=0, sid=500, epoch=3, tick=1, dmg=50)))
    assert len(r1.actions) == 1
    h_after_t1 = engine.get_agent_hidden(1, 0)
    assert h_after_t1 is not None and not torch.all(h_after_t1 == 0.0)
    assert float(recorded[-1].featurized.self_vec[98:114].sum()) > 0.0

    # Tick 2: same epoch=3, no damage -> GRU evolves and EventRing still carries decayed damage
    engine.step_batch(1, _batch(2, _step(aid=0, sid=500, epoch=3, tick=2, dmg=0)))
    h_after_t2 = engine.get_agent_hidden(1, 0)
    assert h_after_t2 is not None and not torch.allclose(h_after_t1, h_after_t2)
    ring_tail_before_rise = recorded[-1].featurized.self_vec[98:114].copy()
    assert float(ring_tail_before_rise.sum()) > 0.0

    # Tick 3: rising control_epoch (3 -> 4) with recurrent_reset=False & episode_reset=False
    # MUST clear GRU (h_in == 0) AND clear EventRing, and record recurrent_reset=True!
    r3 = engine.step_batch(
        1,
        _batch(
            3,
            _step(
                aid=0, sid=500, epoch=4, tick=3, dmg=0, recurrent_reset=False, episode_reset=False
            ),
        ),
    )
    assert len(r3.actions) == 1
    assert r3.actions[0].control_epoch == 4
    assert torch.all(recorded[-1].h_in == 0.0)
    assert recorded[-1].recurrent_reset is True
    assert float(recorded[-1].featurized.self_vec[98:114].sum()) == 0.0
    h_after_rise = engine.get_agent_hidden(1, 0)
    assert h_after_rise is not None
    h_snapshot_before_stale = h_after_rise.clone()

    # Tick 4: lower control_epoch (3 < 4) for agent 0 alongside healthy peer agent 1
    # Even if recurrent_reset=True on the stale step, it MUST be ignored without resetting agent 0!
    recorded.clear()
    with caplog.at_level(logging.WARNING):
        caplog.clear()
        r4 = engine.step_batch(
            1,
            _batch(
                4,
                _step(aid=0, sid=500, epoch=3, tick=4, dmg=99, recurrent_reset=True),
                _step(aid=1, sid=600, epoch=1, tick=4, dmg=0),
            ),
        )
    assert [a.agent_id for a in r4.actions] == [1]
    assert [rec.agent_id for rec in recorded] == [1]
    assert any(
        "stale step" in rec.message and "control_epoch=3" in rec.message for rec in caplog.records
    )
    h_after_stale = engine.get_agent_hidden(1, 0)
    assert h_after_stale is not None
    torch.testing.assert_close(h_after_stale, h_snapshot_before_stale)

    # Tick 5: continuing at epoch=4 uses the intact hidden state from tick 3 (NOT zeroed)
    recorded.clear()
    r5 = engine.step_batch(1, _batch(5, _step(aid=0, sid=500, epoch=4, tick=5)))
    assert len(r5.actions) == 1
    torch.testing.assert_close(recorded[0].h_in, h_snapshot_before_stale)

    # Tick 6: new session_id=501 starting at lower control_epoch=0 is NOT stale — it resets cleanly
    recorded.clear()
    r6 = engine.step_batch(1, _batch(6, _step(aid=0, sid=501, epoch=0, tick=1)))
    assert len(r6.actions) == 1
    assert r6.actions[0].session_id == 501
    assert r6.actions[0].control_epoch == 0
    assert torch.all(recorded[0].h_in == 0.0)


def test_tcp_reconnect_clears_state_with_and_without_recurrent_reset() -> None:
    """TCP disconnect + reconnect clears GRU/EventRing even if `recurrent_reset` is False."""

    async def _run() -> None:
        torch.manual_seed(23)
        recorded: list[StepInferenceRecord] = []
        engine = PolicyServerEngine(
            TacticalPolicyNet(),
            device="cpu",
            deterministic=True,
            policy_version=1,
            step_callback=recorded.extend,
        )
        server = AsyncIpcServer(engine, host="127.0.0.1", port=0)
        await server.start()
        try:
            # First connection builds non-zero GRU state and EventRing
            c1 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await c1.connect()
            base_obs = make_solo_obs(tick_ms=1100)
            dmg_obs = dataclasses.replace(
                base_obs,
                events=(
                    *base_obs.events,
                    AgentEvent(
                        kind="CombatHit",
                        attacker_id=base_obs.self_state.spawn_id,
                        defender_id=999,
                        damage=40,
                        is_melee=True,
                    ),
                ),
            )
            b1 = TickBatch(
                protocol_version=PROTOCOL_VERSION,
                schema_version=OBS_SCHEMA_VERSION,
                batch_tick_id=1,
                steps=(
                    AgentStepInput(
                        agent_id=0,
                        session_id=700,
                        control_epoch=1,
                        episode_id=1,
                        tick_id=1,
                        episode_reset=True,
                        recurrent_reset=True,
                        prev_tick_fallback=False,
                        obs=dmg_obs,
                    ),
                ),
            )
            assert await c1.step(b1) is not None
            await c1.close()
            await asyncio.sleep(0.05)
            assert engine.active_agent_count == 0

            # Reconnect #1 (Rust DecisionTracker::reconnect() path: bumped epoch + resets)
            quiet_obs = dataclasses.replace(
                make_solo_obs(tick_ms=1200), events=(), action_outcomes=()
            )
            c2 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await c2.connect()
            recorded.clear()
            r_reconn_flag = await c2.step(
                TickBatch(
                    protocol_version=PROTOCOL_VERSION,
                    schema_version=OBS_SCHEMA_VERSION,
                    batch_tick_id=2,
                    steps=(
                        AgentStepInput(
                            agent_id=0,
                            session_id=700,
                            control_epoch=3,
                            episode_id=2,
                            tick_id=2,
                            episode_reset=True,
                            recurrent_reset=True,
                            prev_tick_fallback=False,
                            obs=quiet_obs,
                        ),
                    ),
                )
            )
            assert r_reconn_flag is not None
            assert torch.all(recorded[0].h_in == 0.0)
            assert float(recorded[0].featurized.self_vec[98:114].sum()) == 0.0
            await c2.close()
            await asyncio.sleep(0.05)

            # Reconnect #2 (defensive check: even if client reconnects with recurrent_reset=False)
            c3 = AsyncIpcClient("127.0.0.1", server.bound_port)
            await c3.connect()
            recorded.clear()
            r_reconn_no_flag = await c3.step(
                TickBatch(
                    protocol_version=PROTOCOL_VERSION,
                    schema_version=OBS_SCHEMA_VERSION,
                    batch_tick_id=3,
                    steps=(
                        AgentStepInput(
                            agent_id=0,
                            session_id=700,
                            control_epoch=5,
                            episode_id=3,
                            tick_id=3,
                            episode_reset=False,
                            recurrent_reset=False,
                            prev_tick_fallback=False,
                            obs=dataclasses.replace(quiet_obs, tick_ms=1300),
                        ),
                    ),
                )
            )
            assert r_reconn_no_flag is not None
            assert torch.all(recorded[0].h_in == 0.0)
            assert float(recorded[0].featurized.self_vec[98:114].sum()) == 0.0
            await c3.close()
        finally:
            await server.stop()

    asyncio.run(_run())


def test_server_warms_up_before_accepting_connections() -> None:
    """`AsyncIpcServer.start()` warms the engine before binding so first live tick pays no init."""

    async def _run() -> None:
        recorded: list[StepInferenceRecord] = []
        terminals: list[TerminalStepRecord] = []
        engine = PolicyServerEngine(
            TacticalPolicyNet(),
            device="cpu",
            deterministic=True,
            policy_version=3,
            step_callback=recorded.extend,
            terminal_callback=terminals.extend,
        )
        assert engine.is_warmed_up is False

        server = AsyncIpcServer(engine, host="127.0.0.1", port=0)
        assert server.warmup_on_start is True

        # Spy on model.forward_step to observe whether one-time cold init runs BEFORE the
        # listening socket is bound and whether the first real client tick sees a warm engine.
        cold_init_done = False
        calls: list[dict[str, bool]] = []
        orig_forward_step = engine.model.forward_step

        def _spied_forward_step(*args: object, **kwargs: object) -> object:
            nonlocal cold_init_done
            paid_cold_init = not cold_init_done
            cold_init_done = True
            calls.append(
                {
                    "paid_cold_init": paid_cold_init,
                    "socket_bound": server._server is not None,
                }
            )
            return orig_forward_step(*args, **kwargs)

        engine.model.forward_step = _spied_forward_step  # type: ignore[method-assign]

        await server.start()
        try:
            # Warmup ran exactly once BEFORE asyncio.start_server bound the socket,
            # leaving agent states, swap counters, and callbacks completely untouched.
            assert engine.is_warmed_up is True
            assert len(calls) == 1
            assert calls[0]["paid_cold_init"] is True
            assert calls[0]["socket_bound"] is False
            assert engine.active_agent_count == 0
            assert engine.ticks_since_swap == 0
            assert recorded == []
            assert terminals == []

            # First real client request arrives AFTER warmup and pays zero cold-start init!
            client = AsyncIpcClient("127.0.0.1", server.bound_port)
            await client.connect()
            reply = await client.step(_make_batch(tick_id=1, agent_ids=(0,)))
            assert reply is not None
            assert len(calls) == 2
            assert calls[1]["paid_cold_init"] is False
            assert calls[1]["socket_bound"] is True
            await client.close()
        finally:
            await server.stop()

        # Warmup must not perturb seeded stochastic sampling compared to an un-warmed engine.
        torch.manual_seed(77)
        base_model = TacticalPolicyNet()
        eng_warm = PolicyServerEngine(
            base_model, device="cpu", deterministic=False, policy_version=1, seed=1234
        )
        eng_cold = PolicyServerEngine(
            base_model, device="cpu", deterministic=False, policy_version=1, seed=1234
        )
        elapsed_ms = eng_warm.warmup(batch_size=2)
        assert elapsed_ms >= 0.0
        batch = _make_batch(tick_id=1, agent_ids=(0, 1))
        assert eng_warm.step_batch(1, batch) == eng_cold.step_batch(1, batch)

    asyncio.run(_run())


def test_sampling_temperature_sharpens_distribution_and_rejects_invalid() -> None:
    """`temperature < 1` sharpens categorical sampling & log-probs; non-positive/NaN rejected."""
    from eq_agent_trainer.ipc_server import _sample_categorical

    for bad in (0.0, -0.5, float("nan"), float("inf")):
        with pytest.raises(ValueError, match="temperature"):
            PolicyServerEngine(TacticalPolicyNet(), device="cpu", temperature=bad)

    logits = torch.tensor([[1.0, 0.2, -0.5]])
    mask = torch.tensor([[True, True, True]])
    # At very low temperature (0.05), softmax concentrates >99.9% on argmax index 0.
    gen_cold = torch.Generator().manual_seed(7)
    idx_cold, lp_cold = _sample_categorical(
        logits.repeat(200, 1),
        mask.repeat(200, 1),
        deterministic=False,
        generator=gen_cold,
        temperature=0.05,
    )
    gen_unit = torch.Generator().manual_seed(7)
    idx_unit, _ = _sample_categorical(
        logits.repeat(200, 1),
        mask.repeat(200, 1),
        deterministic=False,
        generator=gen_unit,
        temperature=1.0,
    )
    assert int((idx_cold == 0).sum()) > int((idx_unit == 0).sum())
    assert int((idx_cold == 0).sum()) >= 198
    expected_lp0 = torch.log_softmax(logits / 0.05, dim=-1)[0, 0].item()
    assert lp_cold[0].item() == pytest.approx(expected_lp0, abs=1e-5)


def test_serve_refuses_a_temperature_that_would_do_nothing(
    capsys: pytest.CaptureFixture[str],
) -> None:
    """Without `--stochastic` nothing is sampled, so a temperature would be ignored silently."""
    from eq_agent_trainer import serve

    with pytest.raises(SystemExit) as refused:
        serve.main(["--checkpoint", "unused", "--temperature", "0.5"])
    assert refused.value.code == 2
    assert "requires --stochastic" in capsys.readouterr().err


def test_training_and_live_play_featurizer_exact_tick_parity(tmp_path: Path) -> None:
    """Offline training and live PolicyServerEngine produce bit-identical features tick-for-tick.

    Covers:
    - same-tick helper swing + NPC-on-group hit in both event orders,
    - goal change (`episode_reset=True`, `recurrent_reset=True`) keeping combat memory alive,
    - pause/gap (`recurrent_reset=True`, `episode_reset=False`) resetting memory to `"never"`,
    - zoning (`admission_id` + `zone` change) resetting memory to `"never"`,
    - character death (`SelfDied`) resetting memory to `"never"`.
    """
    import numpy as np

    from eq_agent_trainer.constants import OBSERVATION_REVISION
    from eq_agent_trainer.contract import (
        ActionOutcome,
        ActionOutcomeStage,
        AgentIntent,
        CombatIntent,
        GoalDirective,
        LocomotionIntent,
        TrajectoryFileHeader,
        TrajectoryFrame,
        TrajectorySource,
    )
    from eq_agent_trainer.dataset import RecordingReport, write_eqtraj, write_recording_report
    from eq_agent_trainer.train_bc import BCTrainConfig, load_episodes_from_paths
    from tests.synthetic_fixtures import make_actor, make_group_obs

    base = make_group_obs(tick_ms=1000)
    helper_m = next(m for m in base.group if m.spawn_id is not None and m.revision is not None)
    helper_id = int(helper_m.spawn_id)
    helper_rev = int(helper_m.revision)
    mob_a = make_actor(spawn_id=601, revision=1, distance=8.0, hp_pct=90, is_hitting_me=True)
    mob_b = make_actor(spawn_id=602, revision=1, distance=10.0, hp_pct=70, is_hitting_me=True)
    g_hold = GoalDirective(kind="HoldCamp", x=0.0, y=0.0, z=0.0, role="MainTank")
    g_assist = GoalDirective(
        kind="AssistMember", member_spawn_id=helper_id, member_revision=helper_rev, role="MeleeDps"
    )
    ev_swing = AgentEvent(
        kind="CombatHit", attacker_id=helper_id, defender_id=602, damage=0, is_melee=True
    )
    ev_hit_grp = AgentEvent(
        kind="CombatHit", attacker_id=601, defender_id=helper_id, damage=12, is_melee=True
    )
    ev_dead = AgentEvent(kind="SelfDied")
    out_conf = ActionOutcome(
        origin_tick_id=1,
        head="Target",
        stage=ActionOutcomeStage(kind="Confirmed", confirmation="TargetChanged"),
    )

    def _mk_obs(
        tick_ms: int,
        *,
        goal: GoalDirective = g_hold,
        events: tuple[AgentEvent, ...] = (),
        outcomes: tuple[ActionOutcome, ...] = (),
        zone: str = "ecommons",
        admission_id: int = 1,
    ):
        return dataclasses.replace(
            base,
            tick_ms=tick_ms,
            zone=zone,
            admission_id=admission_id,
            goal=goal,
            target=mob_a,
            nearby=(mob_a, mob_b),
            events=events,
            action_outcomes=outcomes,
        )

    specs = [
        # (ep_id, tick_id, ep_reset, rec_reset, obs)
        (1, 1, True, True, _mk_obs(1000)),
        # Same-tick hits in order A
        (1, 2, False, False, _mk_obs(1100, events=(ev_swing, ev_hit_grp))),
        # Goal change (ep 1 -> 2): combat memory MUST NOT reset!
        (2, 3, True, True, _mk_obs(1200, goal=g_assist, outcomes=(out_conf,))),
        # Same-tick hits in reverse order B
        (2, 4, False, False, _mk_obs(1300, goal=g_assist, events=(ev_hit_grp, ev_swing))),
        # Pause/gap (recurrent_reset=True, episode_reset=False): MUST reset to "never"
        (2, 5, False, True, _mk_obs(1400, goal=g_assist)),
        # Re-establish memory, then zone change: MUST reset to "never"
        (2, 6, False, False, _mk_obs(1500, goal=g_assist, events=(ev_swing, ev_hit_grp))),
        (3, 7, True, True, _mk_obs(1600, goal=g_hold, zone="nro", admission_id=2)),
        # Re-establish memory, then SelfDied + respawn tick: MUST reset to "never"
        (
            3,
            8,
            False,
            False,
            _mk_obs(1700, goal=g_hold, zone="nro", admission_id=2, events=(ev_swing,)),
        ),
        (
            3,
            9,
            False,
            False,
            _mk_obs(1800, goal=g_hold, zone="nro", admission_id=2, events=(ev_dead,)),
        ),
        (4, 10, True, True, _mk_obs(1900, goal=g_hold, zone="nro", admission_id=2)),
    ]
    frames = [
        TrajectoryFrame(
            schema_version=OBS_SCHEMA_VERSION,
            agent_id=1,
            session_id=99,
            control_epoch=1,
            episode_id=ep_id,
            tick_id=tick_id,
            episode_reset=ep_rst,
            recurrent_reset=rec_rst,
            fallback_tick=False,
            obs=obs,
            intent=AgentIntent(locomotion=LocomotionIntent(kind="Idle"), combat=CombatIntent()),
            source=TrajectorySource(kind="Heuristic"),
        )
        for ep_id, tick_id, ep_rst, rec_rst, obs in specs
    ]

    path = tmp_path / "parity.eqtraj"
    header = TrajectoryFileHeader(
        schema_version=OBS_SCHEMA_VERSION,
        created_unix_ms=1_766_800_000_000,
        zstd_compressed=False,
        debug_text_included=False,
        host_kind="Headless",
    )
    n_written = write_eqtraj(path, header, frames)
    write_recording_report(
        path,
        RecordingReport(
            frames=n_written,
            bytes=path.stat().st_size,
            lost=0,
            observation_revision=OBSERVATION_REVISION,
        ),
    )

    # 1. Offline training loader
    cfg = BCTrainConfig(burn_in=0, train_len=4, device="cpu", use_bf16=False)
    prepared = load_episodes_from_paths([path], cfg)
    train_by_tick: dict[int, tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray, np.ndarray]] = {}
    ep_frames_map: dict[tuple[int, int, int], list[int]] = {}
    for ep_id, tick_id, *_ in specs:
        ep_frames_map.setdefault((1, 99, ep_id), []).append(tick_id)
    for ep in prepared:
        tids = ep_frames_map[ep.key]
        for idx, tid in enumerate(tids):
            train_by_tick[tid] = (
                ep.self_vec[idx],
                ep.entities[idx],
                ep.entity_mask[idx],
                ep.group[idx],
                ep.group_mask[idx],
            )

    # 2. Live PolicyServerEngine stream of the exact same run
    live_by_tick: dict[int, tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray, np.ndarray]] = {}

    def _on_step(recs: list[StepInferenceRecord]) -> None:
        for r in recs:
            f = r.featurized
            live_by_tick[r.tick_id] = (
                f.self_vec.copy(),
                f.entities.copy(),
                f.entity_mask.copy(),
                f.group.copy(),
                f.group_mask.copy(),
            )

    def _on_term(recs: list[TerminalStepRecord]) -> None:
        for r in recs:
            f = r.featurized
            live_by_tick[r.tick_id] = (
                f.self_vec.copy(),
                f.entities.copy(),
                f.entity_mask.copy(),
                f.group.copy(),
                f.group_mask.copy(),
            )

    engine = PolicyServerEngine(
        TacticalPolicyNet(),
        device="cpu",
        deterministic=True,
        policy_version=1,
        step_callback=_on_step,
        terminal_callback=_on_term,
    )
    for ep_id, tick_id, ep_rst, rec_rst, obs in specs:
        engine.step_batch(
            1,
            TickBatch(
                protocol_version=PROTOCOL_VERSION,
                schema_version=OBS_SCHEMA_VERSION,
                batch_tick_id=tick_id,
                steps=(
                    AgentStepInput(
                        agent_id=1,
                        session_id=99,
                        control_epoch=1,
                        episode_id=ep_id,
                        tick_id=tick_id,
                        episode_reset=ep_rst,
                        recurrent_reset=rec_rst,
                        prev_tick_fallback=False,
                        obs=obs,
                    ),
                ),
            ),
        )

    assert sorted(train_by_tick) == sorted(live_by_tick) == [t for _, t, *_ in specs]
    for tid in sorted(train_by_tick):
        for arr_i in range(5):
            np.testing.assert_array_equal(
                train_by_tick[tid][arr_i],
                live_by_tick[tid][arr_i],
                err_msg=f"Mismatch at tick_id={tid} array={arr_i}",
            )
    # Explicitly verify key semantic transitions on BOTH streams:
    # Tick 3 (after goal change): combat memory persisted AND goal_changed_seen=1, age=0
    assert train_by_tick[3][0][115] == 1.0  # npc_hit_group_seen persisted across goal change
    assert train_by_tick[3][0][123] == 1.0 and train_by_tick[3][0][124] == 0.0  # goal_changed
    # Tick 5 (after gap), Tick 7 (after zone), Tick 10 (after death): reset to "never"
    for rst_tid in (5, 7, 10):
        assert tuple(train_by_tick[rst_tid][0][115:118]) == (0.0, 0.0, 0.0), rst_tid
        assert tuple(train_by_tick[rst_tid][1][1, 47:50]) == (0.0, 0.0, 0.0), rst_tid
