"""Async integration and unit tests for the loopback MessagePack IPC server."""

from __future__ import annotations

import asyncio
import dataclasses
import time
from pathlib import Path

import pytest
import torch

from eq_agent_trainer.constants import OBS_SCHEMA_VERSION, PROTOCOL_VERSION
from eq_agent_trainer.contract import (
    AgentStepInput,
    TickBatch,
    encode_msgpack,
    pack_length_prefixed,
)
from eq_agent_trainer.ipc_server import (
    AsyncIpcClient,
    AsyncIpcServer,
    FaultInjectionConfig,
    PolicyServerEngine,
    StepInferenceRecord,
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
