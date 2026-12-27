"""Unit tests for Stage 3 Asynchronous Vectorized PPO (`train_ppo.py`)."""

from __future__ import annotations

import dataclasses
import math
import queue
from pathlib import Path

import numpy as np
import pytest
import torch

from eq_agent_trainer.constants import MAX_GROUP_MEMBERS, MAX_NEARBY_ACTORS
from eq_agent_trainer.contract import AgentEvent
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
from eq_agent_trainer.ipc_server import StepInferenceRecord, TerminalStepRecord
from eq_agent_trainer.model import TacticalPolicyNet, unpack_policy_checkpoint
from eq_agent_trainer.train_ppo import (
    AsyncPPOLearner,
    PPOConfig,
    RolloutCollector,
    RolloutSegment,
    compute_gae_with_fallback_mask,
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
