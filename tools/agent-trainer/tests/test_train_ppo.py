"""Unit tests for Stage 3 Asynchronous Vectorized PPO (`train_ppo.py`)."""

from __future__ import annotations

import asyncio
import dataclasses
import json
import logging
import math
import queue
import threading
from pathlib import Path

import numpy as np
import pytest
import torch

from eq_agent_trainer.constants import (
    MAX_GROUP_MEMBERS,
    MAX_NEARBY_ACTORS,
    OBS_SCHEMA_VERSION,
    PROTOCOL_VERSION,
)
from eq_agent_trainer.contract import AgentEvent, AgentStepInput, GoalDirective, TickBatch
from eq_agent_trainer.featurizer import (
    ABILITY_DIM,
    AUTO_ATTACK_DIM,
    ENTITY_DIM,
    GROUP_DIM,
    LOCOMOTION_MODE_DIM,
    POSTURE_DIM,
    SELF_DIM,
    STEER_DIM,
    TARGET_PTR_DIM,
    featurize_observation,
)
from eq_agent_trainer.ipc_server import (
    AsyncIpcServer,
    PolicyServerEngine,
    StepInferenceRecord,
    TerminalStepRecord,
)
from eq_agent_trainer.model import TacticalPolicyNet, save_policy_weights, unpack_policy_checkpoint
from eq_agent_trainer.train_ppo import (
    AsyncPPOLearner,
    PPOConfig,
    RolloutCollector,
    RolloutSegment,
    compute_gae_with_fallback_mask,
    drain_rollout_batch,
    run_ppo_server_and_learner,
)
from tests.synthetic_fixtures import make_solo_obs


def _make_synthetic_segment(
    *,
    length: int = 12,
    policy_version: int = 1,
    fallback_at_index: int | None = None,
    terminal_at_end: bool = False,
    seed: int = 0,
) -> RolloutSegment:
    rng = np.random.default_rng(seed)
    prev_fb = np.zeros(length, dtype=np.bool_)
    if fallback_at_index is not None:
        prev_fb[fallback_at_index] = True

    done_term = np.zeros(length, dtype=np.bool_)
    done_trunc = np.zeros(length, dtype=np.bool_)
    if terminal_at_end:
        done_term[-1] = True
    else:
        done_trunc[-1] = True

    loco_m = np.ones((length, LOCOMOTION_MODE_DIM), dtype=np.bool_)
    ptr_m = np.zeros((length, TARGET_PTR_DIM), dtype=np.bool_)
    ptr_m[:, 0] = True
    atk_m = np.ones((length, AUTO_ATTACK_DIM), dtype=np.bool_)
    ab_m = np.zeros((length, ABILITY_DIM), dtype=np.bool_)
    ab_m[:, 0] = True
    pos_m = np.ones((length, POSTURE_DIM), dtype=np.bool_)

    return RolloutSegment(
        policy_version=policy_version,
        h_start=np.zeros((1, 1, 256), dtype=np.float32),
        self_vec=rng.standard_normal((length, SELF_DIM)).astype(np.float32),
        entities=rng.standard_normal((length, MAX_NEARBY_ACTORS, ENTITY_DIM)).astype(np.float32),
        entity_mask=np.ones((length, MAX_NEARBY_ACTORS), dtype=np.bool_),
        group=rng.standard_normal((length, MAX_GROUP_MEMBERS, GROUP_DIM)).astype(np.float32),
        group_mask=np.ones((length, MAX_GROUP_MEMBERS), dtype=np.bool_),
        recurrent_reset=np.zeros(length, dtype=np.bool_),
        locomotion_mode=np.ones(length, dtype=np.int64),
        steer=np.clip(rng.standard_normal((length, STEER_DIM)) * 0.2, -0.9, 0.9).astype(np.float32),
        target_ptr=np.zeros(length, dtype=np.int64),
        auto_attack=np.zeros(length, dtype=np.int64),
        ability=np.zeros(length, dtype=np.int64),
        posture=np.zeros(length, dtype=np.int64),
        locomotion_mask=loco_m,
        target_ptr_mask=ptr_m,
        auto_attack_mask=atk_m,
        ability_mask=ab_m,
        posture_mask=pos_m,
        old_log_probs=np.full(length, -2.0, dtype=np.float32),
        rewards=rng.standard_normal(length).astype(np.float32) * 0.1,
        values=rng.standard_normal(length).astype(np.float32) * 0.1,
        prev_tick_fallback=prev_fb,
        done_terminal=done_term,
        done_truncated=done_trunc,
        bootstrap_value=(0.0 if terminal_at_end else 0.5),
    )


def test_single_prev_tick_fallback_in_middle_masks_transition_t_minus_1_not_t() -> None:
    """`prev_tick_fallback[t]=True` masks transition `t-1` (NOT `t`) and breaks GAE across gap."""
    t_len = 10
    mid = 5
    rewards = np.ones(t_len, dtype=np.float32)
    values = np.zeros(t_len, dtype=np.float32)
    prev_fb = np.zeros(t_len, dtype=np.bool_)
    prev_fb[mid] = True
    done_term = np.zeros(t_len, dtype=np.bool_)
    done_trunc = np.zeros(t_len, dtype=np.bool_)
    done_trunc[-1] = True

    adv, ret, mask = compute_gae_with_fallback_mask(
        rewards=rewards,
        values=values,
        prev_tick_fallback=prev_fb,
        done_terminal=done_term,
        done_truncated=done_trunc,
        bootstrap_value=0.0,
    )

    # Mandatory off-by-one rule: transition (t-1) = 4 is masked out; step t = 5 retains full weight!
    assert bool(mask[mid - 1]) is False
    assert bool(mask[mid]) is True
    assert int(mask.sum()) == t_len - 1
    assert adv[mid - 1] == 0.0
    assert adv[mid] > 0.0

    # Changing reward at index mid (5) must NOT bleed back across the masked gap at index 4!
    rewards_alt = rewards.copy()
    rewards_alt[mid] += 100.0
    adv_alt, _, _ = compute_gae_with_fallback_mask(
        rewards=rewards_alt,
        values=values,
        prev_tick_fallback=prev_fb,
        done_terminal=done_term,
        done_truncated=done_trunc,
        bootstrap_value=0.0,
    )
    np.testing.assert_allclose(adv_alt[:mid], adv[:mid], atol=1e-6)
    assert adv_alt[mid] > adv[mid] + 99.0

    # Also prove PPO learner gives transition t-1 zero loss weight while t keeps full weight
    cfg = PPOConfig(
        chunk_len=10, ppo_epochs=1, device="cpu", use_bf16=False, enable_tensorboard=False
    )
    torch.manual_seed(7)
    base_model = TacticalPolicyNet()
    seg_a = _make_synthetic_segment(length=10, fallback_at_index=5, seed=1)
    seg_b = dataclasses.replace(seg_a, old_log_probs=seg_a.old_log_probs.copy())
    # Corrupting old_log_probs at masked index t-1 (4) must produce IDENTICAL PPO loss!
    seg_b.old_log_probs[4] = -9999.0

    learner_a = AsyncPPOLearner(base_model, cfg, initial_policy_version=1)
    learner_b = AsyncPPOLearner(base_model, cfg, initial_policy_version=1)
    st_a = learner_a.update_from_rollouts([seg_a])
    st_b = learner_b.update_from_rollouts([seg_b])
    assert st_a is not None and st_b is not None
    assert st_a.valid_transitions == 9
    assert st_a.masked_fallback_transitions == 1
    assert st_a.total_loss == pytest.approx(st_b.total_loss, abs=1e-6)


def test_self_died_is_only_true_terminal_while_truncations_bootstrap_value() -> None:
    """True terminal (`SelfDied`) forces `V_next = 0`; truncation bootstraps `gamma * V_next`."""
    rewards = np.array([1.0, 2.0], dtype=np.float32)
    values = np.array([0.5, 0.5], dtype=np.float32)
    no_fb = np.zeros(2, dtype=np.bool_)

    # True terminal on last tick ignores bootstrap_value = 50.0
    adv_term, _, _ = compute_gae_with_fallback_mask(
        rewards=rewards,
        values=values,
        prev_tick_fallback=no_fb,
        done_terminal=np.array([False, True]),
        done_truncated=np.array([False, False]),
        bootstrap_value=50.0,
        gamma=0.998,
    )
    assert adv_term[1] == pytest.approx(2.0 - 0.5, rel=1e-5)

    # Truncation (rollout boundary / ZoneChanged) bootstraps gamma * 50.0
    adv_trunc, _, _ = compute_gae_with_fallback_mask(
        rewards=rewards,
        values=values,
        prev_tick_fallback=no_fb,
        done_terminal=np.array([False, False]),
        done_truncated=np.array([False, True]),
        bootstrap_value=50.0,
        gamma=0.998,
    )
    assert adv_trunc[1] == pytest.approx(2.0 + 0.998 * 50.0 - 0.5, rel=1e-5)


def test_async_ppo_staleness_rejection_steer_std_init_and_atomic_checkpoint(
    tmp_path: Path,
) -> None:
    """Drop stale rollouts (>1 version), reset steer_log_std=log(0.25), save atomically."""
    model = TacticalPolicyNet()
    with torch.no_grad():
        model.steer_log_std.fill_(0.0)  # simulate untrained BC log_std

    ckpt_path = tmp_path / "live_ppo.pt"
    cfg = PPOConfig(
        chunk_len=8,
        ppo_epochs=2,
        device="cuda" if torch.cuda.is_available() else "cpu",
        enable_tensorboard=False,
    )
    learner = AsyncPPOLearner(
        model,
        cfg,
        initial_policy_version=5,
        checkpoint_path=ckpt_path,
        run_dir=tmp_path / "run",
    )

    # Both policy and frozen BC anchor must start with steer_log_std = log(0.25)
    expected_ls = [math.log(0.25)] * 3
    assert learner.policy.steer_log_std.detach().cpu().tolist() == pytest.approx(
        expected_ls, rel=1e-5
    )
    assert learner.bc_anchor.steer_log_std.detach().cpu().tolist() == pytest.approx(
        expected_ls, rel=1e-5
    )

    # Version 3 rollout (lag = 5 - 3 = 2 > 1) MUST be discarded
    stale_seg = _make_synthetic_segment(length=8, policy_version=3)
    assert learner.update_from_rollouts([stale_seg]) is None
    assert learner.policy_version == 5
    assert learner.dropped_stale_rollouts == 1
    assert learner.counts.summary(1)["dropped_by_reason"]["stale"] == 1

    # Version 4 rollout (lag = 5 - 4 = 1 <= 1) MUST be accepted, incrementing version -> 6
    fresh_seg = _make_synthetic_segment(length=8, policy_version=4)
    st = learner.update_from_rollouts([stale_seg, fresh_seg])
    assert st is not None
    assert st.accepted_rollouts == 1
    assert st.dropped_stale_rollouts == 1
    assert st.policy_version == 6
    assert math.isfinite(st.total_loss)
    assert ckpt_path.is_file()

    raw = torch.load(ckpt_path, map_location="cpu", weights_only=True)
    _, ver = unpack_policy_checkpoint(raw)
    assert ver == 6


def test_rollout_collector_emits_true_terminal_on_self_died_and_truncation_on_zone_change() -> None:
    """`RolloutCollector` closes with `V_next=0` on `SelfDied` and bootstraps on `ZoneChanged`."""
    q: queue.Queue[RolloutSegment] = queue.Queue()
    collector = RolloutCollector(q, rollout_horizon=16)
    obs0 = make_solo_obs(tick_ms=1000)
    obs1 = make_solo_obs(tick_ms=1100)
    obs_died = dataclasses.replace(obs1, tick_ms=1200, events=(AgentEvent(kind="SelfDied"),))

    def _rec(tid: int, obs, val: float) -> StepInferenceRecord:
        return StepInferenceRecord(
            conn_id=1,
            agent_id=0,
            session_id=10,
            control_epoch=1,
            episode_id=1,
            tick_id=tid,
            episode_reset=(tid == 0),
            recurrent_reset=(tid == 0),
            prev_tick_fallback=False,
            policy_version=2,
            obs=obs,
            featurized=featurize_observation(obs),
            h_in=torch.zeros(1, 1, 256),
            locomotion_mode=0,
            steer=(0.0, 0.0, 0.0),
            target_ptr=0,
            auto_attack=0,
            ability=0,
            posture=0,
            log_prob=-1.0,
            value=val,
        )

    collector.on_steps([_rec(0, obs0, 1.2)])
    collector.on_steps([_rec(1, obs1, 1.4)])
    collector.on_terminal(
        [
            TerminalStepRecord(
                conn_id=1,
                agent_id=0,
                session_id=10,
                control_epoch=1,
                episode_id=1,
                tick_id=2,
                prev_tick_fallback=False,
                policy_version=2,
                obs=obs_died,
                featurized=featurize_observation(obs_died),
            )
        ]
    )

    seg = q.get_nowait()
    assert len(seg.rewards) == 2
    assert bool(seg.done_terminal[-1]) is True
    assert bool(seg.done_truncated[-1]) is False
    assert seg.bootstrap_value == 0.0

    # ZoneChanged emits a truncation segment with V(s_next) bootstrap
    obs_zone = dataclasses.replace(
        obs1,
        tick_ms=2100,
        events=(AgentEvent(kind="ZoneChanged", zone="ecommons", admission_id=9),),
    )
    collector.on_steps([_rec(0, obs0, 2.0)])
    collector.on_steps([_rec(1, obs_zone, 3.5)])
    seg_z = q.get_nowait()
    assert len(seg_z.rewards) == 1
    assert bool(seg_z.done_terminal[-1]) is False
    assert bool(seg_z.done_truncated[-1]) is True
    assert seg_z.bootstrap_value == pytest.approx(3.5)

    # Episode reset (e.g. arena timeout) flushes prior episode cleanly using prior episode's
    # last value for bootstrap instead of computing cross-episode rewards with the new episode.
    collector.on_steps([_rec(0, obs0, 4.0)])
    collector.on_steps([_rec(1, obs1, 4.5)])
    # New episode starts with episode_reset=True and a wildly different value (99.0)
    collector.on_steps([_rec(0, obs0, 99.0)])
    seg_reset = q.get_nowait()
    assert len(seg_reset.rewards) == 1
    assert bool(seg_reset.done_terminal[-1]) is False
    assert bool(seg_reset.done_truncated[-1]) is True
    assert seg_reset.bootstrap_value == pytest.approx(4.5)
    assert seg_reset.h_states is not None
    assert seg_reset.h_states.shape == (1, 256)


def test_slice_into_chunks_preserves_saved_hidden_state_per_chunk() -> None:
    """Chunk boundaries > 0 carry the recorded per-step `h_states[start]`, not zeros."""
    model = TacticalPolicyNet()
    learner = AsyncPPOLearner(
        model,
        PPOConfig(chunk_len=4, device="cpu", enable_tensorboard=False),
        initial_policy_version=1,
    )
    seg = _make_synthetic_segment(length=8, policy_version=1)
    h_states = np.zeros((8, 256), dtype=np.float32)
    h_states[0] = 0.25
    h_states[4] = -0.75
    seg.h_states = h_states

    stacked, valid_total, _ = learner._slice_into_chunks([seg])
    assert valid_total == 8
    assert stacked["h_start"].shape == (2, 256)
    assert np.allclose(stacked["h_start"][0], 0.25)
    assert np.allclose(stacked["h_start"][1], -0.75)


def test_12_characters_over_6_rollout_boundaries_drop_zero_segments(tmp_path: Path) -> None:
    """With 12 characters finishing simultaneously, all 72 segments across 6 boundaries are used."""
    n_chars = 12
    horizon = 4
    n_boundaries = 6
    ckpt_path = tmp_path / "live_ppo.pt"

    base_model = TacticalPolicyNet()
    cfg = PPOConfig(
        rollout_horizon=horizon,
        chunk_len=4,
        ppo_epochs=1,
        minibatch_chunks=16,
        device="cpu",
        enable_tensorboard=False,
    )
    learner = AsyncPPOLearner(
        base_model,
        cfg,
        initial_policy_version=1,
        checkpoint_path=ckpt_path,
        run_dir=tmp_path / "run",
    )
    save_policy_weights(learner.policy, ckpt_path, policy_version=learner.policy_version)

    rollout_q: queue.Queue[RolloutSegment] = queue.Queue()
    collector = RolloutCollector(rollout_q, rollout_horizon=horizon)
    engine = PolicyServerEngine(
        learner.policy,
        device="cpu",
        deterministic=False,
        policy_version=learner.policy_version,
        rollout_horizon=horizon,
        watch_checkpoint=ckpt_path,
        step_callback=collector.on_steps,
        terminal_callback=collector.on_terminal,
        disconnect_callback=collector.on_disconnect,
    )

    stop_event = threading.Event()
    total_accepted = 0
    total_updates = 0
    obs_template = make_solo_obs(tick_ms=1000)

    # Step 12 characters through 6 rollout boundaries (+1 tick per boundary to close transition)
    total_ticks = n_boundaries * horizon + 1
    for t in range(total_ticks):
        steps = tuple(
            AgentStepInput(
                agent_id=aid,
                session_id=100 + aid,
                control_epoch=1,
                episode_id=1,
                tick_id=t,
                episode_reset=(t == 0),
                recurrent_reset=(t == 0),
                prev_tick_fallback=False,
                obs=dataclasses.replace(obs_template, tick_ms=1000 + t * 100),
            )
            for aid in range(n_chars)
        )
        batch_msg = TickBatch(
            protocol_version=PROTOCOL_VERSION,
            schema_version=OBS_SCHEMA_VERSION,
            batch_tick_id=t,
            steps=steps,
        )
        engine.step_batch(conn_id=1, tick_batch=batch_msg)

        if not rollout_q.empty():
            drained = drain_rollout_batch(
                rollout_q,
                min_rollouts=4,
                stop_event=stop_event,
                poll_timeout_s=0.05,
                coalesce_s=0.0,
            )
            assert len(drained) == n_chars
            stats = learner.update_from_rollouts(drained)
            assert stats is not None
            assert stats.accepted_rollouts == n_chars
            assert stats.dropped_stale_rollouts == 0
            total_accepted += stats.accepted_rollouts
            total_updates += 1

    assert total_updates == n_boundaries
    assert total_accepted == n_chars * n_boundaries
    assert learner.dropped_stale_rollouts == 0
    assert learner.policy_version == 1 + n_boundaries


def test_human_takeover_and_discontinuities_do_not_reward_policy_across_gap() -> None:
    """Takeover, session/epoch/episode change, recurrent_reset, or tick gap split cleanly."""
    q: queue.Queue[RolloutSegment] = queue.Queue()
    collector = RolloutCollector(q, rollout_horizon=64)
    obs_base = make_solo_obs(tick_ms=1000)
    obs_base = dataclasses.replace(
        obs_base,
        self_state=dataclasses.replace(obs_base.self_state, pos=(0.0, 0.0, 0.0)),
        goal=GoalDirective(kind="HoldCamp", x=0.0, y=0.0, z=0.0, radius=30.0),
    )

    def _rec(
        tid: int,
        obs,
        val: float,
        *,
        session_id: int = 10,
        control_epoch: int = 1,
        episode_id: int = 1,
        episode_reset: bool = False,
        recurrent_reset: bool = False,
        steer: tuple[float, float, float] = (0.0, 0.0, 0.0),
    ) -> StepInferenceRecord:
        return StepInferenceRecord(
            conn_id=1,
            agent_id=0,
            session_id=session_id,
            control_epoch=control_epoch,
            episode_id=episode_id,
            tick_id=tid,
            episode_reset=episode_reset,
            recurrent_reset=recurrent_reset,
            prev_tick_fallback=False,
            policy_version=1,
            obs=obs,
            featurized=featurize_observation(obs),
            h_in=torch.zeros(1, 1, 256),
            locomotion_mode=1,
            steer=steer,
            target_ptr=0,
            auto_attack=0,
            ability=0,
            posture=0,
            log_prob=-1.0,
            value=val,
        )

    # Policy drives ticks 0..3 with strong forward steer=(1,0,0)
    for t in range(4):
        collector.on_steps(
            [
                _rec(
                    t,
                    dataclasses.replace(obs_base, tick_ms=1000 + t * 100),
                    val=1.0 + 0.5 * t,  # tick 3 value = 2.5
                    episode_reset=(t == 0),
                    recurrent_reset=(t == 0),
                    steer=(1.0, 0.0, 0.0),
                )
            ]
        )

    # Human takes over for 60 s, kills the target (ActorDied), and hands back in SAME episode_id=1
    # with new control_epoch=2, recurrent_reset=True, and tick_id=604.
    obs_handback = dataclasses.replace(
        obs_base,
        tick_ms=61400,
        events=(AgentEvent(kind="ActorDied", spawn_id=201, was_target=True),),
        goal_has_live_target=False,
    )
    collector.on_steps(
        [
            _rec(
                604,
                obs_handback,
                val=99.0,
                control_epoch=2,
                episode_id=1,
                episode_reset=False,
                recurrent_reset=True,
                steer=(-1.0, 0.0, 0.0),
            )
        ]
    )

    seg = q.get_nowait()
    # Segment ended at transitions 0->1, 1->2, 2->3 and bootstrapped with tick 3's own value (2.5)
    assert len(seg.rewards) == 3
    assert bool(seg.done_terminal[-1]) is False
    assert bool(seg.done_truncated[-1]) is True
    assert seg.bootstrap_value == pytest.approx(2.5)
    # Policy must NOT receive the human's +2.0 kill reward
    assert float(seg.rewards.max()) < 0.1

    # Reward engine's _prev_steer must have been reset across the takeover boundary:
    # next post-handback tick with steer=(-1,0,0) must not incur smoothness jerk from (1,0,0).
    obs_post_idle = dataclasses.replace(obs_handback, tick_ms=61400, events=())
    collector.on_steps(
        [
            _rec(
                605,
                dataclasses.replace(obs_post_idle, tick_ms=61500),
                val=3.0,
                control_epoch=2,
                episode_id=1,
                steer=(-1.0, 0.0, 0.0),
            )
        ]
    )
    # Also verify a tick_id gap alone (605 -> 608) closes the segment cleanly
    collector.on_steps(
        [
            _rec(
                608,
                dataclasses.replace(obs_post_idle, tick_ms=61800),
                val=7.0,
                control_epoch=2,
                episode_id=1,
                steer=(0.0, 0.0, 0.0),
            )
        ]
    )
    seg_gap = q.get_nowait()
    assert len(seg_gap.rewards) == 1
    assert seg_gap.bootstrap_value == pytest.approx(3.0)
    # First post-handback step had _prev_steer reset to None, so smoothness_penalty == 0.0!
    assert float(seg_gap.rewards[0]) == pytest.approx(0.0, abs=1e-6)

    # Verify session_id change, episode_id change, and recurrent_reset alone each split segments
    for label, overrides in (
        ("session_id", {"session_id": 11}),
        ("episode_id", {"episode_id": 2}),
        ("recurrent_reset", {"recurrent_reset": True}),
    ):
        q2: queue.Queue[RolloutSegment] = queue.Queue()
        c2 = RolloutCollector(q2, rollout_horizon=64)
        c2.on_steps([_rec(0, obs_post_idle, val=1.0, episode_reset=True, recurrent_reset=True)])
        c2.on_steps([_rec(1, dataclasses.replace(obs_post_idle, tick_ms=61500), val=4.2)])
        c2.on_steps(
            [
                _rec(
                    2,
                    dataclasses.replace(
                        obs_post_idle,
                        tick_ms=61600,
                        events=(AgentEvent(kind="ActorDied", spawn_id=201, was_target=True),),
                    ),
                    val=88.0,
                    **overrides,
                )
            ]
        )
        s_split = q2.get_nowait()
        assert len(s_split.rewards) == 1, label
        assert s_split.bootstrap_value == pytest.approx(4.2), label
        assert float(s_split.rewards[0]) == pytest.approx(0.0, abs=1e-6), label


def test_disconnect_flushes_open_rollout_and_clears_buffer() -> None:
    """Disconnecting after 300 ticks emits truncated segment with V(s_{t-1}) and clears `_bufs`."""
    q: queue.Queue[RolloutSegment] = queue.Queue()
    collector = RolloutCollector(q, rollout_horizon=512)
    engine = PolicyServerEngine(
        TacticalPolicyNet(),
        device="cpu",
        deterministic=False,
        policy_version=1,
        rollout_horizon=512,
        step_callback=collector.on_steps,
        terminal_callback=collector.on_terminal,
        disconnect_callback=collector.on_disconnect,
    )

    obs_base = make_solo_obs(tick_ms=1000)
    obs_base = dataclasses.replace(
        obs_base,
        self_state=dataclasses.replace(obs_base.self_state, pos=(0.0, 0.0, 0.0)),
        goal=GoalDirective(kind="HoldCamp", x=0.0, y=0.0, z=0.0, radius=30.0),
    )
    for t in range(300):
        batch = TickBatch(
            protocol_version=PROTOCOL_VERSION,
            schema_version=OBS_SCHEMA_VERSION,
            batch_tick_id=t,
            steps=(
                AgentStepInput(
                    agent_id=7,
                    session_id=42,
                    control_epoch=1,
                    episode_id=1,
                    tick_id=t,
                    episode_reset=(t == 0),
                    recurrent_reset=(t == 0),
                    prev_tick_fallback=False,
                    obs=dataclasses.replace(obs_base, tick_ms=1000 + t * 100),
                ),
            ),
        )
        engine.step_batch(conn_id=9, tick_batch=batch)

    assert q.empty()
    assert (9, 7) in collector._bufs
    expected_bootstrap = collector._bufs[(9, 7)].last_record.value  # type: ignore[union-attr]

    engine.clear_connection(9)

    assert (9, 7) not in collector._bufs
    assert len(collector._bufs) == 0
    seg = q.get_nowait()
    assert len(seg.rewards) == 299
    assert bool(seg.done_terminal[-1]) is False
    assert bool(seg.done_truncated[-1]) is True
    assert seg.bootstrap_value == pytest.approx(expected_bootstrap)


def test_learner_thread_error_stops_server_and_propagates_exception() -> None:
    """An unhandled error in the learner thread stops the IPC server and raises out of the loop."""
    learner = AsyncPPOLearner(
        TacticalPolicyNet(),
        PPOConfig(device="cpu", enable_tensorboard=False),
        initial_policy_version=1,
    )

    def _boom(_segments):
        raise RuntimeError("simulated checkpoint save failure")

    learner.update_from_rollouts = _boom  # type: ignore[method-assign]

    rollout_q: queue.Queue[RolloutSegment] = queue.Queue()
    rollout_q.put(_make_synthetic_segment(length=4, policy_version=1))

    engine = PolicyServerEngine(TacticalPolicyNet(), device="cpu")
    server = AsyncIpcServer(engine, host="127.0.0.1", port=0)

    async def _run() -> None:
        await asyncio.wait_for(
            run_ppo_server_and_learner(
                server,
                learner,
                rollout_q,
                min_rollouts_per_update=1,
                coalesce_s=0.0,
            ),
            timeout=5.0,
        )

    with pytest.raises(RuntimeError, match="simulated checkpoint save failure"):
        asyncio.run(_run())
    assert server._server is None


def test_on_terminal_rejects_mismatched_identity_or_tick_without_closing_buffer(
    caplog: pytest.LogCaptureFixture,
) -> None:
    """Mismatched `TerminalStepRecord` rows are ignored; a matching next-tick row still closes."""
    q: queue.Queue[RolloutSegment] = queue.Queue()
    collector = RolloutCollector(q, rollout_horizon=16)
    obs0 = make_solo_obs(tick_ms=1000)
    obs1 = make_solo_obs(tick_ms=1100)
    obs_died = dataclasses.replace(obs1, tick_ms=1200, events=(AgentEvent(kind="SelfDied"),))

    def _rec(tid: int, obs, val: float) -> StepInferenceRecord:
        return StepInferenceRecord(
            conn_id=1,
            agent_id=0,
            session_id=10,
            control_epoch=1,
            episode_id=1,
            tick_id=tid,
            episode_reset=(tid == 0),
            recurrent_reset=(tid == 0),
            prev_tick_fallback=False,
            policy_version=2,
            obs=obs,
            featurized=featurize_observation(obs),
            h_in=torch.zeros(1, 1, 256),
            locomotion_mode=0,
            steer=(0.0, 0.0, 0.0),
            target_ptr=0,
            auto_attack=0,
            ability=0,
            posture=0,
            log_prob=-1.0,
            value=val,
        )

    collector.on_steps([_rec(0, obs0, 1.0)])
    collector.on_steps([_rec(1, obs1, 1.5)])

    base_term = TerminalStepRecord(
        conn_id=1,
        agent_id=0,
        session_id=10,
        control_epoch=1,
        episode_id=1,
        tick_id=2,
        prev_tick_fallback=False,
        policy_version=3,  # swapped policy_version on boundary must still match identity
        obs=obs_died,
        featurized=featurize_observation(obs_died),
    )
    mismatches = [
        dataclasses.replace(base_term, session_id=11),
        dataclasses.replace(base_term, control_epoch=2),
        dataclasses.replace(base_term, episode_id=2),
        dataclasses.replace(base_term, tick_id=1),
        dataclasses.replace(base_term, tick_id=3),
    ]
    with caplog.at_level(logging.WARNING):
        for bad in mismatches:
            collector.on_terminal([bad])
            assert q.empty()
            assert (1, 0) in collector._bufs
    assert collector.mismatched_terminals == len(mismatches)
    assert sum("Ignoring mismatched terminal row" in r.message for r in caplog.records) == len(
        mismatches
    )

    # Matching terminal row still closes the untouched buffer as a true terminal.
    collector.on_terminal([base_term])
    assert (1, 0) not in collector._bufs
    seg = q.get_nowait()
    assert len(seg.rewards) == 2
    assert bool(seg.done_terminal[-1]) is True
    assert bool(seg.done_truncated[-1]) is False
    assert seg.bootstrap_value == 0.0


@pytest.mark.parametrize("greedy", [True, False])
def test_frozen_run_scores_without_mutating_checkpoint_or_queueing(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, greedy: bool
) -> None:
    from eq_agent_trainer import train_ppo

    model = TacticalPolicyNet()
    with torch.no_grad():
        model.steer_log_std.fill_(-0.4)
    ckpt = tmp_path / "initial.pt"
    save_policy_weights(model, ckpt, policy_version=0)
    run = tmp_path / "run"
    host = tmp_path / "host.json"

    async def play(server: AsyncIpcServer, path: Path) -> None:
        assert path == host
        engine = server.engine
        assert engine.deterministic is greedy
        assert engine._watch_path is None
        for t in range(8):
            step = AgentStepInput(
                agent_id=1,
                session_id=1,
                control_epoch=1,
                episode_id=1,
                tick_id=t,
                episode_reset=t == 0,
                recurrent_reset=t == 0,
                prev_tick_fallback=t in (1, 2, 3),
                obs=make_solo_obs(tick_ms=t * 100),
            )
            batch = TickBatch(
                protocol_version=PROTOCOL_VERSION,
                schema_version=OBS_SCHEMA_VERSION,
                batch_tick_id=t,
                steps=(step,),
            )
            assert engine.step_batch(1, batch).actions[0].policy_version == 0
        for name, value in model.state_dict().items():
            assert torch.equal(engine.model.state_dict()[name], value)
        # Leave the last partial segment open. Shutdown must still score it.
        host.write_text(
            json.dumps(
                {
                    "version": 1,
                    "duration_ms": 1800000,
                    "expected_slots": 2,
                    "wipes": 1,
                    "slots": [
                        {
                            "slot": 1,
                            "decisions": 10,
                            "model_decisions": 8,
                            "kills": 3,
                            "experience_rises": 20,
                            "deaths": [{"at_ms": 100, "next_blow_ms": 200}],
                        },
                        {
                            "slot": 2,
                            "decisions": 10,
                            "model_decisions": 0,
                            "kills": 2,
                            "experience_rises": 12,
                            "deaths": [{"at_ms": 200, "next_blow_ms": None}],
                        },
                    ],
                }
            ),
            encoding="utf-8",
        )

    monkeypatch.setattr(train_ppo, "_serve_run", play)
    train_ppo.main(
        [
            "--init-checkpoint",
            str(ckpt),
            "--run-dir",
            str(run),
            "--no-learn",
            "--device",
            "cpu",
            "--rollout-horizon",
            "3",
            "--host-report",
            str(host),
            *(["--deterministic"] if greedy else []),
        ]
    )
    report = json.loads((run / "report.json").read_text())
    assert not (run / "model_best.pt").exists()
    assert report["policy_version"] == 0
    assert report["rollouts"]["mismatched_terminals"] == 0
    assert report["rollouts"]["kept"] == 2
    assert report["rollouts"]["dropped_by_reason"] == {"all_fallback": 1, "stale": 0, "shutdown": 0}
    assert report["rollouts"]["valid_steps"] == 4
    assert report["rollouts"]["fallback_steps"] == 3
    assert report["rollouts"]["reward_sum"] != 0
    assert report["model_share"] == 0.4
    assert report["group_experience_per_hour"] == 64
    assert report["deaths_per_hour"] == 4
    assert report["wipes_per_hour"] == 2
    assert report["kills_per_hour"] == 10
    assert [d["next_blow_ms"] for d in report["recovery"]] == [200, None]


def test_learning_rejects_best_guess_and_missing_experience_is_unknown(tmp_path: Path) -> None:
    from eq_agent_trainer.run_report import host_summary
    from eq_agent_trainer.train_ppo import main

    with pytest.raises(SystemExit):
        main(["--init-checkpoint", "unused", "--run-dir", "unused", "--deterministic"])
    host = tmp_path / "score.json"
    assert host_summary(host)["experience_status"] == "missing"
    host.write_text("{}", encoding="utf-8")
    assert host_summary(host)["host_status"] == "invalid"
    host.write_text(
        json.dumps(
            {
                "version": 1,
                "duration_ms": 1000,
                "expected_slots": 1,
                "wipes": 0,
                "slots": [
                    {"slot": 1, "decisions": 0, "model_decisions": 0, "kills": 1, "deaths": []}
                ],
            }
        )
    )
    report = host_summary(host)
    assert report["experience_status"] == "missing"
    assert report["group_experience_per_hour"] is None
    assert report["model_share"] is None
    assert report["kills_per_hour"] == 3600
    host.write_text(host.read_text().replace('"version": 1', '"version": true'))
    invalid = host_summary(host)
    assert invalid["host_status"] == "invalid"
    assert invalid["host_error"]


def test_one_hour_at_ten_hz_keeps_only_one_horizon_and_current_revisions() -> None:
    from eq_agent_trainer.run_report import RolloutCounts
    from eq_agent_trainer.train_ppo import _evaluate_segment

    counts = RolloutCounts()
    cfg = PPOConfig(rollout_horizon=128)
    collector = RolloutCollector(
        lambda seg: _evaluate_segment(seg, cfg, counts), rollout_horizon=cfg.rollout_horizon
    )
    engine = PolicyServerEngine(device="cpu", step_callback=collector.on_steps)
    obs = make_solo_obs()
    first = AgentStepInput(
        agent_id=1,
        session_id=1,
        control_epoch=1,
        episode_id=1,
        tick_id=0,
        episode_reset=True,
        recurrent_reset=True,
        prev_tick_fallback=False,
        obs=obs,
    )
    engine.step_batch(
        1,
        TickBatch(
            protocol_version=PROTOCOL_VERSION,
            schema_version=OBS_SCHEMA_VERSION,
            batch_tick_id=0,
            steps=(first,),
        ),
    )
    template = collector._bufs[1, 1].last_record
    assert template is not None and obs.target is not None
    for t in range(1, 36001):
        target = dataclasses.replace(obs.target, revision=t + 3)
        current = dataclasses.replace(obs, tick_ms=1000 + t * 100, target=target, nearby=(target,))
        rec = dataclasses.replace(
            template, obs=current, tick_id=t, episode_reset=False, recurrent_reset=False
        )
        collector.on_steps([rec])
        assert len(collector._bufs[1, 1].records) < 128
    assert len(collector._bufs[1, 1].reward_engine._target_hp) <= len(obs.nearby) + 1
    collector.finish()
    assert not collector._bufs
    assert counts.valid_steps == 36000
    assert counts.kept == math.ceil(36000 / 128)


@pytest.mark.parametrize("allow_steer", [False, True])
def test_greedy_uses_serving_config(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, allow_steer: bool
) -> None:
    from eq_agent_trainer import train_ppo
    from eq_agent_trainer.featurizer import FeaturizerConfig
    from eq_agent_trainer.ipc_server import load_engine_from_checkpoint

    ckpt = tmp_path / "model.pt"
    saved_cfg = FeaturizerConfig(allow_steer=allow_steer, mask_stuck=allow_steer)
    save_policy_weights(TacticalPolicyNet(), ckpt, policy_version=1, featurizer_config=saved_cfg)
    expected = load_engine_from_checkpoint(ckpt, device="cpu").featurizer_config

    async def inspect(server: AsyncIpcServer) -> None:
        assert server.engine.featurizer_config == expected
        assert expected.allow_steer is allow_steer
        assert expected.mask_stuck is allow_steer

    monkeypatch.setattr(AsyncIpcServer, "serve_forever", inspect)
    train_ppo.main(
        [
            "--init-checkpoint",
            str(ckpt),
            "--run-dir",
            str(tmp_path / "run"),
            "--no-learn",
            "--deterministic",
            "--device",
            "cpu",
        ]
    )


def test_auto_exit_waits_for_publication_and_last_connection(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from eq_agent_trainer.train_ppo import _serve_run

    report = tmp_path / "host.json"
    server = AsyncIpcServer(PolicyServerEngine(device="cpu"), port=0, warmup_on_start=False)
    checks = []
    writer = None
    original_sleep = asyncio.sleep

    async def poll(_delay: float) -> None:
        nonlocal writer
        checks.append((report.exists(), server.has_clients))
        if len(checks) == 1:
            _, writer = await asyncio.open_connection(server.host, server.bound_port)
            while not server.has_clients:
                await original_sleep(0)
            report.write_text('{"version": 1}')
        else:
            assert writer is not None
            writer.close()
            await writer.wait_closed()
            while server.has_clients:
                await original_sleep(0)

    async def run() -> None:
        monkeypatch.setattr(asyncio, "sleep", poll)
        await asyncio.wait_for(_serve_run(server, report), timeout=5)
        assert checks == [(False, False), (True, True)]
        assert server._server is None

    asyncio.run(run())


def test_refuse_old_host_report_before_creating_a_run(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    from eq_agent_trainer.train_ppo import main

    host = tmp_path / "host.json"
    host.write_text('{"version":1}', encoding="utf-8")
    run = tmp_path / "run"
    with pytest.raises(SystemExit) as exc:
        main(
            [
                "--init-checkpoint",
                "unused",
                "--run-dir",
                str(run),
                "--no-learn",
                "--host-report",
                str(host),
            ]
        )
    assert exc.value.code == 2
    assert "--host-report already exists" in capsys.readouterr().err
    assert not run.exists()
    assert host.read_text(encoding="utf-8") == '{"version":1}'


def test_temperature_cli_validation_and_report_logging(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    """`--temperature != 1.0` is refused while learning or deterministic, and logged in report."""
    from eq_agent_trainer import train_ppo

    # Refused while learning (without --no-learn).
    with pytest.raises(SystemExit) as exc_learn:
        train_ppo.main(
            [
                "--init-checkpoint",
                "unused",
                "--run-dir",
                str(tmp_path / "run_learn"),
                "--temperature",
                "0.5",
            ]
        )
    assert exc_learn.value.code == 2
    assert "requires --no-learn" in capsys.readouterr().err

    # Refused when combined with --deterministic.
    with pytest.raises(SystemExit) as exc_det:
        train_ppo.main(
            [
                "--init-checkpoint",
                "unused",
                "--run-dir",
                str(tmp_path / "run_det"),
                "--no-learn",
                "--deterministic",
                "--temperature",
                "0.5",
            ]
        )
    assert exc_det.value.code == 2
    assert "cannot be combined with --deterministic" in capsys.readouterr().err

    # Refused when non-positive.
    with pytest.raises(SystemExit) as exc_zero:
        train_ppo.main(
            [
                "--init-checkpoint",
                "unused",
                "--run-dir",
                str(tmp_path / "run_zero"),
                "--no-learn",
                "--temperature",
                "0",
            ]
        )
    assert exc_zero.value.code == 2
    assert "finite positive" in capsys.readouterr().err

    # Accepted with --no-learn, passed to PolicyServerEngine, and recorded in config.json + report.
    ckpt = tmp_path / "bc.pt"
    save_policy_weights(TacticalPolicyNet(), ckpt, policy_version=3)
    run_dir = tmp_path / "run_temp"
    seen_temps: list[float] = []

    async def _fake_serve(server: AsyncIpcServer, _host_report: Path | None) -> None:
        seen_temps.append(server.engine.temperature)

    monkeypatch.setattr(train_ppo, "_serve_run", _fake_serve)
    train_ppo.main(
        [
            "--init-checkpoint",
            str(ckpt),
            "--run-dir",
            str(run_dir),
            "--no-learn",
            "--temperature",
            "0.4",
            "--device",
            "cpu",
        ]
    )
    assert seen_temps == [pytest.approx(0.4)]
    cfg_json = json.loads((run_dir / "config.json").read_text(encoding="utf-8"))
    rep_json = json.loads((run_dir / "report.json").read_text(encoding="utf-8"))
    assert cfg_json["temperature"] == pytest.approx(0.4)
    assert rep_json["temperature"] == pytest.approx(0.4)
