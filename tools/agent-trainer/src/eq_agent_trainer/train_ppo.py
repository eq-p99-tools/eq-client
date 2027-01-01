"""Stage 3 Online Asynchronous Vectorized PPO trainer (`train_ppo.py`).

Implements `docs/agent-training-spec.md` Sections 4, 5, and 8:
- Decoupled Actor (`PolicyServerEngine`) / Learner (`AsyncPPOLearner`) with rollout-boundary
  weight hot-swaps (`T = 512`) and `policy_version` staleness rejection (`> 1` version dropped).
- Fixed initial `steer_log_std = log(0.25)` on BOTH the initial PPO policy and frozen BC-KL anchor
  (clamped to `[log(0.05), log(0.5)]`).
- `gamma = 0.998`, `gae_lambda = 0.97`, `T = 512`, `chunk_len = 64..128` with saved `h_start`,
  `ppo_epochs = 4`, `clip_eps = 0.15`, entropy bonus `0.005`, BC-KL `0.05 -> 0.01`.
- True terminal (`done_terminal = True`, `V_next = 0.0`) ONLY on `SelfDied`; rollout boundary,
  `ZoneChanged`, and disconnect/reconnect are truncations bootstrapping `V(s_next)`.
- Off-by-one fallback masking: `prev_tick_fallback == True` on step `t` masks out transition `t-1`
  (zero policy/value loss weight and breaks GAE accumulation) while keeping step `t` valid.
"""

from __future__ import annotations

import argparse
import asyncio
import copy
import json
import logging
import math
import queue
import threading
import time
from collections.abc import Callable, Sequence
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

import numpy as np
import torch
import torch.nn.functional as F
from torch import Tensor
from torch.utils.tensorboard import SummaryWriter

from eq_agent_trainer.contract import AgentObservation
from eq_agent_trainer.featurizer import (
    ABILITY_DIM,
    AUTO_ATTACK_DIM,
    DEFAULT_FEATURIZER_CONFIG,
    LOCOMOTION_MODE_DIM,
    POSTURE_DIM,
    TARGET_PTR_DIM,
    FeaturizerConfig,
    compute_action_masks,
    target_ptr_changes_target,
)
from eq_agent_trainer.ipc_server import (
    AsyncIpcServer,
    PolicyServerEngine,
    StepInferenceRecord,
    TerminalStepRecord,
    checkpoint_featurizer,
)
from eq_agent_trainer.model import (
    DEFAULT_STEER_STD,
    ModelConfig,
    TacticalPolicyNet,
    load_policy_weights,
    masked_logits,
    save_policy_weights,
    unpack_policy_checkpoint_metadata,
)
from eq_agent_trainer.rewards import GAMMA_DEFAULT, RewardEngine
from eq_agent_trainer.run_report import RolloutCounts, host_summary

LOGGER = logging.getLogger(__name__)


@dataclass(frozen=True, slots=True)
class PPOConfig:
    """Hyperparameters for Stage 3 Asynchronous Vectorized PPO."""

    gamma: float = GAMMA_DEFAULT  # 0.998 -> ~50 s horizon at 10 Hz
    gae_lambda: float = 0.97
    rollout_horizon: int = 512
    chunk_len: int = 64
    ppo_epochs: int = 4
    minibatch_chunks: int = 16
    clip_eps: float = 0.15
    value_coef: float = 0.5
    entropy_coef: float = 0.005
    bc_kl_start: float = 0.05
    bc_kl_end: float = 0.01
    bc_kl_anneal_updates: int = 200
    init_steer_std: float = DEFAULT_STEER_STD  # 0.25 -> log(0.25) ≈ -1.39
    lr: float = 1e-4
    grad_clip_norm: float = 0.5
    max_policy_lag: int = 1  # discard rollouts older than 1 policy_version
    device: str = "cuda"
    use_bf16: bool = True
    seed: int = 42
    enable_tensorboard: bool = True

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass(slots=True)
class RolloutSegment:
    """Completed single-agent rollout segment (length `<= T`) stamped with `policy_version`."""

    policy_version: int
    h_start: np.ndarray  # float32[1, 1, 256]
    self_vec: np.ndarray  # float32[L, SELF_DIM]
    entities: np.ndarray  # float32[L, 24, ENTITY_DIM]
    entity_mask: np.ndarray  # bool[L, 24]
    group: np.ndarray  # float32[L, 6, GROUP_DIM]
    group_mask: np.ndarray  # bool[L, 6]
    recurrent_reset: np.ndarray  # bool[L]

    locomotion_mode: np.ndarray  # int64[L]
    steer: np.ndarray  # float32[L, 3]
    target_ptr: np.ndarray  # int64[L]
    auto_attack: np.ndarray  # int64[L]
    ability: np.ndarray  # int64[L]
    posture: np.ndarray  # int64[L]

    locomotion_mask: np.ndarray  # bool[L, 4]
    target_ptr_mask: np.ndarray  # bool[L, 32]
    auto_attack_mask: np.ndarray  # bool[L, 3]
    ability_mask: np.ndarray  # bool[L, 13]
    posture_mask: np.ndarray  # bool[L, 3]

    old_log_probs: np.ndarray  # float32[L]
    rewards: np.ndarray  # float32[L]
    values: np.ndarray  # float32[L]
    prev_tick_fallback: np.ndarray  # bool[L] (True on step t masks out transition t-1!)
    done_terminal: np.ndarray  # bool[L] (True ONLY on SelfDied!)
    done_truncated: np.ndarray  # bool[L] (True on rollout boundary / ZoneChanged / disconnect)
    bootstrap_value: float  # 0.0 if final step is SelfDied terminal, else V(s_next)
    terminal_prev_tick_fallback: bool = False  # True if closing next obs reported fallback on L-1
    h_states: np.ndarray | None = None  # optional float32[L, 256] saved per-step GRU h_in


def compute_gae_with_fallback_mask(
    *,
    rewards: np.ndarray,
    values: np.ndarray,
    prev_tick_fallback: np.ndarray,
    done_terminal: np.ndarray,
    done_truncated: np.ndarray,
    bootstrap_value: float,
    terminal_prev_tick_fallback: bool = False,
    gamma: float = GAMMA_DEFAULT,
    gae_lambda: float = 0.97,
) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Compute GAE advantages, value returns, and transition `loss_mask` (`bool[T]`).

    Off-by-one fallback rule (`docs/agent-training-spec.md` §5):
    - `prev_tick_fallback[t] == True` on step `t` indicates transition `t - 1` missed its
      80 ms deadline and used fallback -> sets `loss_mask[t - 1] = False` (while keeping step `t`
      valid!) and breaks GAE accumulation across the masked gap.
    - `done_terminal[t] == True` (`SelfDied` ONLY) sets `V_next = 0.0`.
    - `done_truncated[t] == True` (rollout boundary, `ZoneChanged`, disconnect) bootstraps
      `V_next` while breaking GAE carry-over.
    """
    n = len(rewards)
    if n == 0:
        empty_f = np.zeros(0, dtype=np.float32)
        return empty_f, empty_f, np.zeros(0, dtype=np.bool_)

    loss_mask = np.ones(n, dtype=np.bool_)
    for t in range(1, n):
        if bool(prev_tick_fallback[t]):
            loss_mask[t - 1] = False
    if terminal_prev_tick_fallback:
        loss_mask[n - 1] = False

    advantages = np.zeros(n, dtype=np.float32)
    returns = np.zeros(n, dtype=np.float32)
    gae = 0.0

    for t in range(n - 1, -1, -1):
        if not loss_mask[t]:
            advantages[t] = 0.0
            returns[t] = float(values[t])
            gae = 0.0
            continue

        if bool(done_terminal[t]):
            next_val = 0.0
            cont = 0.0
        else:
            next_val = float(bootstrap_value) if t == n - 1 else float(values[t + 1])
            if bool(done_truncated[t]):
                cont = 0.0
            elif t + 1 < n and not loss_mask[t + 1]:
                # Break GAE recursion across a masked fallback transition at t+1.
                cont = 0.0
            else:
                cont = 1.0

        delta = float(rewards[t]) + gamma * next_val - float(values[t])
        gae = delta + gamma * gae_lambda * cont * gae
        advantages[t] = float(gae)
        returns[t] = float(gae + float(values[t]))

    return advantages, returns, loss_mask


def _evaluate_segment(
    seg: RolloutSegment, cfg: PPOConfig, counts: RolloutCounts | None
) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    """Use the very same transition and fallback checks with or without updates."""
    result = compute_gae_with_fallback_mask(
        rewards=seg.rewards,
        values=seg.values,
        prev_tick_fallback=seg.prev_tick_fallback,
        done_terminal=seg.done_terminal,
        done_truncated=seg.done_truncated,
        bootstrap_value=seg.bootstrap_value,
        terminal_prev_tick_fallback=seg.terminal_prev_tick_fallback,
        gamma=cfg.gamma,
        gae_lambda=cfg.gae_lambda,
    )
    if counts is not None:
        valid = int(result[2].sum())
        counts.valid_steps += valid
        counts.fallback_steps += len(seg.rewards) - valid
        counts.reward_sum += float(seg.rewards.sum(dtype=np.float64))
        if valid:
            counts.kept += 1
        else:
            counts.all_fallback += 1
    return result


def _evaluate_factored_policy(
    model: TacticalPolicyNet,
    *,
    self_vec: Tensor,
    entities: Tensor,
    entity_mask: Tensor,
    group: Tensor,
    group_mask: Tensor,
    h_start: Tensor,
    recurrent_reset: Tensor,
    locomotion_mode: Tensor,
    steer: Tensor,
    target_ptr: Tensor,
    auto_attack: Tensor,
    ability: Tensor,
    posture: Tensor,
    locomotion_mask: Tensor,
    target_ptr_mask: Tensor,
    auto_attack_mask: Tensor,
    ability_mask: Tensor,
    posture_mask: Tensor,
) -> tuple[Tensor, Tensor, Tensor, dict[str, Tensor]]:
    """Evaluate joint log-prob, entropy, value, and distributions for PPO & BC-KL."""
    out, _ = model.forward_sequence(
        self_vec, entities, entity_mask, group, group_mask, h_start, recurrent_reset
    )

    def _cat_lp_ent(logits: Tensor, mask: Tensor, act: Tensor) -> tuple[Tensor, Tensor, Tensor]:
        safe = masked_logits(logits, mask)
        log_p = F.log_softmax(safe, dim=-1)
        probs = log_p.exp()
        lp = log_p.gather(-1, act.unsqueeze(-1)).squeeze(-1)
        ent = -(probs * log_p).sum(dim=-1)
        return lp, ent, log_p

    loco_lp, loco_ent, loco_logp = _cat_lp_ent(
        out.locomotion_logits, locomotion_mask, locomotion_mode
    )
    ptr_lp, ptr_ent, ptr_logp = _cat_lp_ent(out.target_logits, target_ptr_mask, target_ptr)
    atk_lp, atk_ent, atk_logp = _cat_lp_ent(out.auto_attack_logits, auto_attack_mask, auto_attack)
    ab_lp, ab_ent, ab_logp = _cat_lp_ent(out.ability_logits, ability_mask, ability)
    pos_lp, pos_ent, pos_logp = _cat_lp_ent(out.posture_logits, posture_mask, posture)

    # Tanh-squashed Gaussian log-prob & entropy for Steer (active only when mode == 1)
    mean_f = out.steer_mean.float()
    log_std_f = out.steer_log_std.float()
    std_f = log_std_f.exp()
    pre_mean = torch.atanh(torch.clamp(mean_f, -0.9999, 0.9999))
    clamped_act = torch.clamp(steer.float(), -0.9999, 0.9999)
    raw_act = torch.atanh(clamped_act)
    gauss_lp = -0.5 * (
        ((raw_act - pre_mean) / std_f).pow(2) + 2.0 * log_std_f + math.log(2.0 * math.pi)
    )
    jacobian = torch.log(torch.clamp(1.0 - clamped_act.pow(2), min=1e-6))
    steer_lp = (gauss_lp - jacobian).sum(dim=-1)
    steer_ent = (0.5 + 0.5 * math.log(2.0 * math.pi) + log_std_f).sum(dim=-1)

    is_steer = (locomotion_mode == 1).float()
    joint_lp = loco_lp + steer_lp * is_steer + ptr_lp + atk_lp + ab_lp + pos_lp
    joint_ent = loco_ent + steer_ent * is_steer + ptr_ent + atk_ent + ab_ent + pos_ent

    dist_info = {
        "loco_logp": loco_logp,
        "ptr_logp": ptr_logp,
        "atk_logp": atk_logp,
        "ab_logp": ab_logp,
        "pos_logp": pos_logp,
        "steer_pre_mean": pre_mean,
        "steer_log_std": log_std_f,
        "is_steer": is_steer,
    }
    return joint_lp, joint_ent, out.value.float(), dist_info


def _bc_kl_divergence(curr: dict[str, Tensor], anchor: dict[str, Tensor]) -> Tensor:
    """Exact KL(pi_theta || pi_bc) summed over categorical heads + Gaussian steer (when Steer)."""
    kl = torch.zeros_like(curr["is_steer"])
    for key in ("loco_logp", "ptr_logp", "atk_logp", "ab_logp", "pos_logp"):
        p_curr = curr[key].exp()
        kl = kl + (p_curr * (curr[key] - anchor[key])).sum(dim=-1)

    # Closed-form KL between diagonal Gaussians in pre-tanh space (invariant under tanh bijection)
    mu1, ls1 = curr["steer_pre_mean"], curr["steer_log_std"]
    mu0, ls0 = anchor["steer_pre_mean"], anchor["steer_log_std"]
    var1 = (2.0 * ls1).exp()
    var0 = (2.0 * ls0).exp()
    steer_kl = (ls0 - ls1 + (var1 + (mu1 - mu0).pow(2)) / (2.0 * var0) - 0.5).sum(dim=-1)
    return kl + steer_kl * curr["is_steer"]


@dataclass(frozen=True, slots=True)
class PPOUpdateStats:
    """Diagnostics returned by one `AsyncPPOLearner.update_from_rollouts` call."""

    policy_version: int
    accepted_rollouts: int
    dropped_stale_rollouts: int
    valid_transitions: int
    masked_fallback_transitions: int
    policy_loss: float
    value_loss: float
    entropy: float
    bc_kl: float
    total_loss: float


class AsyncPPOLearner:
    """Asynchronous PPO Learner with staleness rejection, BC-KL anchor, and atomic saves."""

    def __init__(
        self,
        model: TacticalPolicyNet,
        cfg: PPOConfig | None = None,
        *,
        featurizer_config: FeaturizerConfig = DEFAULT_FEATURIZER_CONFIG,
        initial_policy_version: int = 1,
        checkpoint_path: Path | str | None = None,
        run_dir: Path | str | None = None,
    ) -> None:
        self.cfg = cfg or PPOConfig()
        self.featurizer_config = featurizer_config
        use_cuda = self.cfg.device == "cuda" and torch.cuda.is_available()
        if self.cfg.device == "cuda" and not use_cuda:
            LOGGER.warning(
                "CUDA requested for AsyncPPOLearner but unavailable; falling back to CPU."
            )
        self.device = torch.device("cuda", 0) if use_cuda else torch.device("cpu")
        self.use_bf16 = bool(
            self.cfg.use_bf16 and self.device.type == "cuda" and torch.cuda.is_bf16_supported()
        )

        # Reset steer_log_std to fixed exploration value log(0.25) on BOTH policy and BC anchor!
        self.policy = copy.deepcopy(model).to(self.device)
        self.policy.reset_steer_log_std(self.cfg.init_steer_std)

        self.bc_anchor = copy.deepcopy(self.policy).to(self.device).eval()
        for p in self.bc_anchor.parameters():
            p.requires_grad_(False)

        self.optimizer = torch.optim.AdamW(self.policy.parameters(), lr=self.cfg.lr)
        self._policy_version = int(initial_policy_version)
        self._update_count = 0
        self.dropped_stale_rollouts = 0
        self.counts = RolloutCounts()
        self.checkpoint_path = None if checkpoint_path is None else Path(checkpoint_path)
        self.run_dir = None if run_dir is None else Path(run_dir)
        self._writer: SummaryWriter | None = None
        if self.run_dir is not None:
            self.run_dir.mkdir(parents=True, exist_ok=True)
            self.featurizer_config.save_json(self.run_dir / "featurizer_config.json")
            if self.cfg.enable_tensorboard:
                self._writer = SummaryWriter(log_dir=str(self.run_dir / "tb"))

    @property
    def policy_version(self) -> int:
        return self._policy_version

    def current_bc_kl_coef(self) -> float:
        frac = min(1.0, self._update_count / max(1, self.cfg.bc_kl_anneal_updates))
        return self.cfg.bc_kl_start + frac * (self.cfg.bc_kl_end - self.cfg.bc_kl_start)

    def is_rollout_fresh(self, segment: RolloutSegment) -> bool:
        """Accept only rollouts within `max_policy_lag` (default `<= 1` version old)."""
        return (self._policy_version - segment.policy_version) <= self.cfg.max_policy_lag

    def close(self) -> None:
        if self._writer is not None:
            self._writer.close()
            self._writer = None

    def _slice_into_chunks(
        self, segments: Sequence[RolloutSegment], counts: RolloutCounts | None = None
    ) -> tuple[dict[str, np.ndarray], int, int]:
        chunk_len = self.cfg.chunk_len
        chunks: list[dict[str, np.ndarray]] = []
        valid_total = 0
        masked_total = 0

        for seg in segments:
            adv, ret, loss_mask = _evaluate_segment(seg, self.cfg, counts)
            valid_total += int(loss_mask.sum())
            masked_total += int((~loss_mask).sum())

            n = len(seg.rewards)
            for start in range(0, n, chunk_len):
                end = min(n, start + chunk_len)
                k = end - start
                if k == 0:
                    continue

                def _pad(
                    arr: np.ndarray,
                    pad_val: float | bool | int = 0,
                    s: int = start,
                    e: int = end,
                    length: int = k,
                ) -> np.ndarray:
                    out = np.full((chunk_len, *arr.shape[1:]), pad_val, dtype=arr.dtype)
                    out[:length] = arr[s:e]
                    return out

                loco_m = _pad(seg.locomotion_mask, False)
                loco_m[k:, 0] = True
                ptr_m = _pad(seg.target_ptr_mask, False)
                ptr_m[k:, 0] = True
                atk_m = _pad(seg.auto_attack_mask, False)
                atk_m[k:, 0] = True
                ab_m = _pad(seg.ability_mask, False)
                ab_m[k:, 0] = True
                pos_m = _pad(seg.posture_mask, False)
                pos_m[k:, 0] = True

                # Preserve saved actor GRU hidden state at every chunk boundary.
                if seg.h_states is not None:
                    h_chunk = seg.h_states[start].astype(np.float32, copy=False)
                elif start == 0:
                    h_chunk = seg.h_start[0, 0].astype(np.float32, copy=False)
                else:
                    h_chunk = np.zeros(seg.h_start.shape[-1], dtype=np.float32)
                chunks.append(
                    {
                        "h_start": h_chunk,  # [256]
                        "self_vec": _pad(seg.self_vec, 0.0),
                        "entities": _pad(seg.entities, 0.0),
                        "entity_mask": _pad(seg.entity_mask, False),
                        "group": _pad(seg.group, 0.0),
                        "group_mask": _pad(seg.group_mask, False),
                        "recurrent_reset": _pad(seg.recurrent_reset, False),
                        "locomotion_mode": _pad(seg.locomotion_mode, 0),
                        "steer": _pad(seg.steer, 0.0),
                        "target_ptr": _pad(seg.target_ptr, 0),
                        "auto_attack": _pad(seg.auto_attack, 0),
                        "ability": _pad(seg.ability, 0),
                        "posture": _pad(seg.posture, 0),
                        "locomotion_mask": loco_m,
                        "target_ptr_mask": ptr_m,
                        "auto_attack_mask": atk_m,
                        "ability_mask": ab_m,
                        "posture_mask": pos_m,
                        "old_log_probs": _pad(seg.old_log_probs, 0.0),
                        "advantages": _pad(adv, 0.0),
                        "returns": _pad(ret, 0.0),
                        "loss_mask": _pad(loss_mask, False),
                    }
                )

        if not chunks:
            return {}, 0, masked_total

        stacked = {key: np.stack([c[key] for c in chunks], axis=0) for key in chunks[0]}
        # Normalize advantages strictly across valid (non-fallback, non-padded) transitions
        valid_adv = stacked["advantages"][stacked["loss_mask"]]
        if len(valid_adv) > 1:
            std = float(valid_adv.std())
            if std > 1e-8:
                stacked["advantages"] = (stacked["advantages"] - float(valid_adv.mean())) / (
                    std + 1e-8
                )
        return stacked, valid_total, masked_total

    def update_from_rollouts(self, segments: Sequence[RolloutSegment]) -> PPOUpdateStats | None:
        """Consume rollouts, drop stale ones (`> 1` version old), and run `ppo_epochs` updates."""
        fresh: list[RolloutSegment] = []
        dropped_here = 0
        for seg in segments:
            if self.is_rollout_fresh(seg):
                fresh.append(seg)
            else:
                dropped_here += 1
                self.dropped_stale_rollouts += 1
                self.counts.stale += 1

        if not fresh:
            return None

        stacked, valid_total, masked_total = self._slice_into_chunks(fresh, self.counts)
        if not stacked or valid_total == 0:
            return None

        n_chunks = stacked["self_vec"].shape[0]
        kl_coef = self.current_bc_kl_coef()
        rng = np.random.default_rng(self.cfg.seed + self._update_count)

        self.policy.train()
        pg_losses: list[float] = []
        vf_losses: list[float] = []
        entropies: list[float] = []
        bc_kls: list[float] = []
        tot_losses: list[float] = []

        for _ in range(self.cfg.ppo_epochs):
            perm = rng.permutation(n_chunks)
            for start in range(0, n_chunks, self.cfg.minibatch_chunks):
                idx = perm[start : start + self.cfg.minibatch_chunks]
                dev = self.device

                def _t(
                    name: str,
                    indices: np.ndarray = idx,
                    device: torch.device = dev,
                ) -> Tensor:
                    return torch.from_numpy(stacked[name][indices]).to(device)

                h_start = _t("h_start").unsqueeze(0)  # [1, B, 256]
                self_vec = _t("self_vec")
                entities = _t("entities")
                entity_mask = _t("entity_mask")
                group = _t("group")
                group_mask = _t("group_mask")
                recurrent_reset = _t("recurrent_reset")
                loco_act = _t("locomotion_mode")
                steer_act = _t("steer")
                ptr_act = _t("target_ptr")
                atk_act = _t("auto_attack")
                ab_act = _t("ability")
                pos_act = _t("posture")
                loco_m = _t("locomotion_mask")
                ptr_m = _t("target_ptr_mask")
                atk_m = _t("auto_attack_mask")
                ab_m = _t("ability_mask")
                pos_m = _t("posture_mask")
                old_lp = _t("old_log_probs")
                adv = _t("advantages")
                ret = _t("returns")
                lmask = _t("loss_mask").float()

                denom = lmask.sum()
                if float(denom.item()) <= 0.0:
                    continue

                with torch.autocast(
                    device_type=dev.type, dtype=torch.bfloat16, enabled=self.use_bf16
                ):
                    new_lp, ent, vals, curr_dist = _evaluate_factored_policy(
                        self.policy,
                        self_vec=self_vec,
                        entities=entities,
                        entity_mask=entity_mask,
                        group=group,
                        group_mask=group_mask,
                        h_start=h_start,
                        recurrent_reset=recurrent_reset,
                        locomotion_mode=loco_act,
                        steer=steer_act,
                        target_ptr=ptr_act,
                        auto_attack=atk_act,
                        ability=ab_act,
                        posture=pos_act,
                        locomotion_mask=loco_m,
                        target_ptr_mask=ptr_m,
                        auto_attack_mask=atk_m,
                        ability_mask=ab_m,
                        posture_mask=pos_m,
                    )
                    with torch.no_grad():
                        _, _, _, anchor_dist = _evaluate_factored_policy(
                            self.bc_anchor,
                            self_vec=self_vec,
                            entities=entities,
                            entity_mask=entity_mask,
                            group=group,
                            group_mask=group_mask,
                            h_start=h_start,
                            recurrent_reset=recurrent_reset,
                            locomotion_mode=loco_act,
                            steer=steer_act,
                            target_ptr=ptr_act,
                            auto_attack=atk_act,
                            ability=ab_act,
                            posture=pos_act,
                            locomotion_mask=loco_m,
                            target_ptr_mask=ptr_m,
                            auto_attack_mask=atk_m,
                            ability_mask=ab_m,
                            posture_mask=pos_m,
                        )

                ratio = torch.exp(torch.clamp(new_lp - old_lp, -20.0, 20.0))
                surr1 = ratio * adv
                surr2 = torch.clamp(ratio, 1.0 - self.cfg.clip_eps, 1.0 + self.cfg.clip_eps) * adv
                pg_loss = -(torch.minimum(surr1, surr2) * lmask).sum() / denom
                vf_loss = (0.5 * (vals - ret).pow(2) * lmask).sum() / denom
                ent_mean = (ent * lmask).sum() / denom
                kl_mean = (_bc_kl_divergence(curr_dist, anchor_dist) * lmask).sum() / denom

                total_loss = (
                    pg_loss
                    + self.cfg.value_coef * vf_loss
                    - self.cfg.entropy_coef * ent_mean
                    + kl_coef * kl_mean
                )

                self.optimizer.zero_grad(set_to_none=True)
                total_loss.backward()
                torch.nn.utils.clip_grad_norm_(self.policy.parameters(), self.cfg.grad_clip_norm)
                self.optimizer.step()

                pg_losses.append(float(pg_loss.detach().item()))
                vf_losses.append(float(vf_loss.detach().item()))
                entropies.append(float(ent_mean.detach().item()))
                bc_kls.append(float(kl_mean.detach().item()))
                tot_losses.append(float(total_loss.detach().item()))

        self._policy_version += 1
        self._update_count += 1

        if self.checkpoint_path is not None:
            save_policy_weights(
                self.policy,
                self.checkpoint_path,
                policy_version=self._policy_version,
                featurizer_config=self.featurizer_config,
            )

        stats = PPOUpdateStats(
            policy_version=self._policy_version,
            accepted_rollouts=len(fresh),
            dropped_stale_rollouts=dropped_here,
            valid_transitions=valid_total,
            masked_fallback_transitions=masked_total,
            policy_loss=float(np.mean(pg_losses)) if pg_losses else 0.0,
            value_loss=float(np.mean(vf_losses)) if vf_losses else 0.0,
            entropy=float(np.mean(entropies)) if entropies else 0.0,
            bc_kl=float(np.mean(bc_kls)) if bc_kls else 0.0,
            total_loss=float(np.mean(tot_losses)) if tot_losses else 0.0,
        )
        if self._writer is not None:
            step = self._update_count
            self._writer.add_scalar("ppo/policy_loss", stats.policy_loss, step)
            self._writer.add_scalar("ppo/value_loss", stats.value_loss, step)
            self._writer.add_scalar("ppo/entropy", stats.entropy, step)
            self._writer.add_scalar("ppo/bc_kl", stats.bc_kl, step)
            self._writer.add_scalar("ppo/dropped_stale", stats.dropped_stale_rollouts, step)
        return stats


@dataclass(slots=True)
class _AgentRolloutBuf:
    policy_version: int
    h_start: np.ndarray
    reward_engine: RewardEngine
    last_obs: AgentObservation | None = None
    last_record: StepInferenceRecord | None = None
    last_masks: Any = None
    records: list[StepInferenceRecord] = None  # type: ignore[assignment]
    masks_list: list[Any] = None  # type: ignore[assignment]
    rewards: list[float] = None  # type: ignore[assignment]
    done_terminal: list[bool] = None  # type: ignore[assignment]
    done_truncated: list[bool] = None  # type: ignore[assignment]
    prev_tick_fallback: list[bool] = None  # type: ignore[assignment]

    def __post_init__(self) -> None:
        self.records = []
        self.masks_list = []
        self.rewards = []
        self.done_terminal = []
        self.done_truncated = []
        self.prev_tick_fallback = []


class RolloutCollector:
    """Bridges `PolicyServerEngine` callbacks (`step_callback`, `terminal_callback`) to PPO."""

    def __init__(
        self,
        rollout_queue: queue.Queue[RolloutSegment] | Callable[[RolloutSegment], None],
        *,
        rollout_horizon: int = 512,
        gamma: float = GAMMA_DEFAULT,
    ) -> None:
        self._consume = (
            rollout_queue.put if isinstance(rollout_queue, queue.Queue) else rollout_queue
        )
        self.emitted = 0
        self.mismatched_terminals = 0
        self.rollout_horizon = rollout_horizon
        self.gamma = gamma
        self._bufs: dict[tuple[int, int], _AgentRolloutBuf] = {}

    def _emit_segment(
        self,
        buf: _AgentRolloutBuf,
        *,
        bootstrap_value: float,
        terminal_prev_tick_fallback: bool = False,
    ) -> None:
        if not buf.records:
            return
        n = len(buf.records)
        self_vec = np.stack([r.featurized.self_vec for r in buf.records]).astype(np.float32)
        entities = np.stack([r.featurized.entities for r in buf.records]).astype(np.float32)
        entity_mask = np.stack([r.featurized.entity_mask for r in buf.records]).astype(np.bool_)
        group = np.stack([r.featurized.group for r in buf.records]).astype(np.float32)
        group_mask = np.stack([r.featurized.group_mask for r in buf.records]).astype(np.bool_)
        recurrent_reset = np.asarray([r.recurrent_reset for r in buf.records], dtype=np.bool_)

        loco_mode = np.asarray([r.locomotion_mode for r in buf.records], dtype=np.int64)
        steer = np.asarray([r.steer for r in buf.records], dtype=np.float32)
        target_ptr = np.asarray([r.target_ptr for r in buf.records], dtype=np.int64)
        auto_attack = np.asarray([r.auto_attack for r in buf.records], dtype=np.int64)
        ability = np.asarray([r.ability for r in buf.records], dtype=np.int64)
        posture = np.asarray([r.posture for r in buf.records], dtype=np.int64)

        loco_m = np.zeros((n, LOCOMOTION_MODE_DIM), dtype=np.bool_)
        ptr_m = np.zeros((n, TARGET_PTR_DIM), dtype=np.bool_)
        atk_m = np.zeros((n, AUTO_ATTACK_DIM), dtype=np.bool_)
        ab_m = np.zeros((n, ABILITY_DIM), dtype=np.bool_)
        pos_m = np.zeros((n, POSTURE_DIM), dtype=np.bool_)
        for i, m in enumerate(buf.masks_list):
            loco_m[i] = m.locomotion_mode
            ptr_m[i] = m.target_ptr
            atk_m[i] = m.auto_attack
            ab_m[i] = m.ability
            pos_m[i] = m.posture

        seg = RolloutSegment(
            policy_version=buf.policy_version,
            h_start=buf.h_start,
            h_states=np.stack([r.h_in.float().numpy()[0, 0] for r in buf.records]).astype(
                np.float32
            ),
            self_vec=self_vec,
            entities=entities,
            entity_mask=entity_mask,
            group=group,
            group_mask=group_mask,
            recurrent_reset=recurrent_reset,
            locomotion_mode=loco_mode,
            steer=steer,
            target_ptr=target_ptr,
            auto_attack=auto_attack,
            ability=ability,
            posture=posture,
            locomotion_mask=loco_m,
            target_ptr_mask=ptr_m,
            auto_attack_mask=atk_m,
            ability_mask=ab_m,
            posture_mask=pos_m,
            old_log_probs=np.asarray([r.log_prob for r in buf.records], dtype=np.float32),
            rewards=np.asarray(buf.rewards, dtype=np.float32),
            values=np.asarray([r.value for r in buf.records], dtype=np.float32),
            prev_tick_fallback=np.asarray(buf.prev_tick_fallback, dtype=np.bool_),
            done_terminal=np.asarray(buf.done_terminal, dtype=np.bool_),
            done_truncated=np.asarray(buf.done_truncated, dtype=np.bool_),
            bootstrap_value=float(bootstrap_value),
            terminal_prev_tick_fallback=bool(terminal_prev_tick_fallback),
        )
        self._consume(seg)
        self.emitted += 1

    def finish(self) -> None:
        """Close any live connections left by server cancellation."""
        for conn in {key[0] for key in self._bufs}:
            self.on_disconnect(conn)

    def on_steps(self, records: list[StepInferenceRecord]) -> None:
        """Ingest live action steps and emit completed segments at boundaries or `T = 512`."""
        for rec in records:
            key = (rec.conn_id, rec.agent_id)
            obs = rec.obs
            buf = self._bufs.get(key)
            if buf is None:
                buf = _AgentRolloutBuf(
                    policy_version=rec.policy_version,
                    h_start=rec.h_in.float().numpy(),
                    reward_engine=RewardEngine(gamma=self.gamma),
                )
                self._bufs[key] = buf

            if buf.last_record is not None and buf.last_obs is not None:
                prev_rec = buf.last_record
                discontinuity = (
                    rec.episode_reset
                    or rec.recurrent_reset
                    or rec.session_id != prev_rec.session_id
                    or rec.control_epoch != prev_rec.control_epoch
                    or rec.episode_id != prev_rec.episode_id
                    or rec.tick_id != prev_rec.tick_id + 1
                )
                if discontinuity:
                    # Human takeover/handback, session/epoch/episode change, recurrent reset,
                    # or tick gap: never compute reward across the unowned gap. End the open
                    # segment at the last step before the break and bootstrap with its own value.
                    if buf.records:
                        buf.done_truncated[-1] = True
                        self._emit_segment(
                            buf,
                            bootstrap_value=prev_rec.value,
                            terminal_prev_tick_fallback=prev_rec.prev_tick_fallback,
                        )
                    buf.reward_engine.reset()
                    buf = _AgentRolloutBuf(
                        policy_version=rec.policy_version,
                        h_start=rec.h_in.float().numpy(),
                        reward_engine=buf.reward_engine,
                    )
                    self._bufs[key] = buf
                else:
                    # Close previous transition (last_obs -> obs) within the same owned run
                    zone_changed = any(ev.kind == "ZoneChanged" for ev in obs.events)
                    rb = buf.reward_engine.step(
                        buf.last_obs,
                        obs,
                        steer=prev_rec.steer,
                        is_moving_intent=(prev_rec.locomotion_mode != 0),
                    )
                    should_emit = (
                        zone_changed
                        or rec.policy_version != buf.policy_version
                        or (len(buf.records) + 1) >= self.rollout_horizon
                    )
                    buf.records.append(prev_rec)
                    buf.masks_list.append(buf.last_masks)
                    buf.rewards.append(rb.total)
                    buf.done_terminal.append(False)
                    buf.done_truncated.append(should_emit)
                    buf.prev_tick_fallback.append(prev_rec.prev_tick_fallback)

                    if should_emit:
                        self._emit_segment(
                            buf,
                            bootstrap_value=rec.value,
                            terminal_prev_tick_fallback=rec.prev_tick_fallback,
                        )
                        if zone_changed:
                            buf.reward_engine.reset()
                        buf = _AgentRolloutBuf(
                            policy_version=rec.policy_version,
                            h_start=rec.h_in.float().numpy(),
                            reward_engine=buf.reward_engine,
                        )
                        self._bufs[key] = buf

            t_changed = target_ptr_changes_target(
                obs, rec.target_ptr, rec.featurized.ordered_entities
            )
            post_masks = (
                compute_action_masks(
                    obs,
                    rec.featurized.ordered_entities,
                    rec.featurized.ordered_group,
                    target_changed=True,
                    allow_steer=bool(rec.featurized.masks.locomotion_mode[1]),
                )
                if t_changed
                else rec.featurized.masks
            )
            buf.last_obs = obs
            buf.last_record = rec
            buf.last_masks = post_masks

    def on_terminal(self, terminals: list[TerminalStepRecord]) -> None:
        """Close the agent's final transition on `SelfDied` with `done_terminal=True, V_next=0`.

        Ignores any terminal row whose `(session_id, control_epoch, episode_id, tick_id)`
        does not directly follow the open buffer's last recorded step, leaving the buffer intact.
        """
        for term in terminals:
            key = (term.conn_id, term.agent_id)
            buf = self._bufs.get(key)
            if buf is None or buf.last_record is None or buf.last_obs is None:
                self.mismatched_terminals += 1
                continue
            prev_rec = buf.last_record
            if (
                term.session_id != prev_rec.session_id
                or term.control_epoch != prev_rec.control_epoch
                or term.episode_id != prev_rec.episode_id
                or term.tick_id != prev_rec.tick_id + 1
            ):
                self.mismatched_terminals += 1
                LOGGER.warning(
                    "Ignoring mismatched terminal row for (%d, %d): "
                    "got (session=%d, epoch=%d, episode=%d, tick=%d), "
                    "expected (session=%d, epoch=%d, episode=%d, tick=%d)",
                    term.conn_id,
                    term.agent_id,
                    term.session_id,
                    term.control_epoch,
                    term.episode_id,
                    term.tick_id,
                    prev_rec.session_id,
                    prev_rec.control_epoch,
                    prev_rec.episode_id,
                    prev_rec.tick_id + 1,
                )
                continue
            self._bufs.pop(key, None)
            rb = buf.reward_engine.step(
                buf.last_obs,
                term.obs,
                steer=prev_rec.steer,
                is_moving_intent=(prev_rec.locomotion_mode != 0),
            )
            buf.records.append(prev_rec)
            buf.masks_list.append(buf.last_masks)
            buf.rewards.append(rb.total)
            buf.done_terminal.append(True)
            buf.done_truncated.append(False)
            buf.prev_tick_fallback.append(prev_rec.prev_tick_fallback)
            self._emit_segment(
                buf,
                bootstrap_value=0.0,  # SelfDied ONLY -> true terminal V_next = 0.0
                terminal_prev_tick_fallback=term.prev_tick_fallback,
            )

    def on_disconnect(self, conn_id: int) -> None:
        """Close and drop all open rollout buffers belonging to a disconnected client."""
        keys = [key for key in self._bufs if key[0] == conn_id]
        for key in keys:
            buf = self._bufs.pop(key)
            if buf.records and buf.last_record is not None:
                buf.done_truncated[-1] = True
                self._emit_segment(
                    buf,
                    bootstrap_value=buf.last_record.value,
                    terminal_prev_tick_fallback=buf.last_record.prev_tick_fallback,
                )


def drain_rollout_batch(
    rollout_q: queue.Queue[RolloutSegment],
    *,
    min_rollouts: int,
    stop_event: threading.Event,
    poll_timeout_s: float = 0.2,
    coalesce_s: float = 0.05,
) -> list[RolloutSegment]:
    """Collect at least `min_rollouts` and drain all queued/co-arriving segments into one batch.

    Ensures all characters finishing on the same rollout boundary are consumed in a single
    `AsyncPPOLearner.update_from_rollouts` call (bumping `policy_version` once per boundary)
    rather than splitting a large fleet into multiple version bumps that drop later agents.
    """
    batch: list[RolloutSegment] = []
    target_min = max(1, int(min_rollouts))
    while len(batch) < target_min and not stop_event.is_set():
        try:
            batch.append(rollout_q.get(timeout=poll_timeout_s))
        except queue.Empty:
            continue

    if not batch or (stop_event.is_set() and len(batch) < target_min):
        return []

    # Drain everything already waiting in the queue immediately.
    while True:
        try:
            batch.append(rollout_q.get_nowait())
        except queue.Empty:
            break

    # Briefly coalesce co-arriving segments from sibling connections at the same rollout boundary.
    if coalesce_s > 0.0 and not stop_event.is_set():
        deadline = time.monotonic() + coalesce_s
        while not stop_event.is_set():
            remaining = deadline - time.monotonic()
            if remaining <= 0.0:
                break
            try:
                batch.append(rollout_q.get(timeout=min(remaining, 0.01)))
                # Extend slightly while sibling connections are actively draining
                while True:
                    try:
                        batch.append(rollout_q.get_nowait())
                    except queue.Empty:
                        break
            except queue.Empty:
                break
    return batch


async def _serve_run(server: AsyncIpcServer, host_report: Path | None) -> None:
    if host_report is None:
        await server.serve_forever()
        return
    # The host publishes the final name atomically. Wait for disconnect
    # callbacks to flush the last transitions even if publication wins.
    await server.start()
    try:
        while server.has_clients or not host_report.is_file():
            await asyncio.sleep(0.25)
    finally:
        await server.stop()


async def run_ppo_server_and_learner(
    server: AsyncIpcServer,
    learner: AsyncPPOLearner,
    rollout_q: queue.Queue[RolloutSegment],
    *,
    min_rollouts_per_update: int = 4,
    coalesce_s: float = 0.05,
    on_update: Any = None,
    host_report: Path | None = None,
) -> None:
    """Run the async Actor IPC server alongside the background PPO learner thread.

    If the learner thread raises an unhandled exception, logs the failure, shuts down the
    IPC server cleanly, and re-raises the exception so training never stalls silently.
    """
    loop = asyncio.get_running_loop()
    stop_event = threading.Event()
    learner_error: list[BaseException] = []
    server_task = asyncio.create_task(_serve_run(server, host_report))

    def _learner_loop() -> None:
        try:
            while not stop_event.is_set():
                batch = drain_rollout_batch(
                    rollout_q,
                    min_rollouts=min_rollouts_per_update,
                    stop_event=stop_event,
                    coalesce_s=coalesce_s,
                )
                if not batch:
                    continue
                st = learner.update_from_rollouts(batch)
                if st is not None:
                    LOGGER.info(
                        "PPO v%d: accepted=%d dropped=%d pg=%.4f vf=%.4f ent=%.4f kl=%.4f",
                        st.policy_version,
                        st.accepted_rollouts,
                        st.dropped_stale_rollouts,
                        st.policy_loss,
                        st.value_loss,
                        st.entropy,
                        st.bc_kl,
                    )
                    if on_update is not None:
                        on_update(st)
        except BaseException as exc:
            LOGGER.exception("PPO learner thread failed; stopping Actor IPC server.")
            learner_error.append(exc)
            stop_event.set()
            loop.call_soon_threadsafe(server_task.cancel)

    worker = threading.Thread(target=_learner_loop, daemon=True)
    worker.start()

    try:
        await server_task
    except asyncio.CancelledError:
        if not learner_error:
            raise
    finally:
        stop_event.set()
        await server.stop()
        worker.join()

    if learner_error:
        raise learner_error[0]


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Stage 3 Online Asynchronous Vectorized PPO trainer + loopback Actor server."
    )
    parser.add_argument("--init-checkpoint", required=True, help="Stage 1/2 BC checkpoint (.pt).")
    parser.add_argument("--run-dir", required=True, help="Output directory under runs/<run_name>.")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=7777)
    parser.add_argument("--rollout-horizon", type=int, default=512)
    parser.add_argument("--min-rollouts-per-update", type=int, default=4)
    parser.add_argument("--coalesce-ms", type=float, default=50.0)
    parser.add_argument("--device", choices=["cuda", "cpu"], default="cuda")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument(
        "--no-learn", action="store_true", help="Score play with fixed weights and version."
    )
    parser.add_argument(
        "--deterministic",
        action="store_true",
        help="Best guess instead of sampling (requires --no-learn).",
    )
    parser.add_argument(
        "--temperature",
        type=float,
        default=1.0,
        help="Sampling temperature (< 1.0 lowers randomness; requires --no-learn, default 1.0).",
    )
    parser.add_argument(
        "--host-report",
        type=Path,
        help="Exit after ma-headless publishes this new report and all clients disconnect.",
    )
    return parser


def main(argv: list[str] | None = None) -> None:
    """Run decoupled Actor IPC server + background Learner PPO thread."""
    logging.basicConfig(
        level=logging.INFO, format="%(asctime)s %(levelname)s %(name)s: %(message)s"
    )
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    if args.deterministic and not args.no_learn:
        parser.error("--deterministic requires --no-learn; PPO learning samples actions")
    if not math.isfinite(args.temperature) or args.temperature <= 0.0:
        parser.error("--temperature must be a finite positive number")
    if args.temperature != 1.0 and not args.no_learn:
        parser.error("--temperature != 1.0 requires --no-learn; PPO learning uses unscaled policy")
    if args.temperature != 1.0 and args.deterministic:
        parser.error("--temperature != 1.0 cannot be combined with --deterministic")
    run_dir = Path(args.run_dir)
    if args.host_report and args.host_report.resolve() == (run_dir / "report.json").resolve():
        parser.error("--host-report must be separate from the trainer's report.json")
    if args.host_report and args.host_report.exists():
        parser.error("--host-report already exists, choose a new path for this run")
    run_dir.mkdir(parents=True, exist_ok=True)
    live_ckpt = run_dir / "model_best.pt"

    raw = torch.load(Path(args.init_checkpoint), map_location="cpu", weights_only=True)
    _, init_ver, fcfg = unpack_policy_checkpoint_metadata(raw)
    featurizer_cfg = checkpoint_featurizer(args.init_checkpoint, fcfg)
    model = TacticalPolicyNet()
    load_policy_weights(model, args.init_checkpoint, map_location="cpu")

    ppo_cfg = PPOConfig(
        rollout_horizon=args.rollout_horizon,
        device=args.device,
        seed=args.seed,
    )
    (run_dir / "config.json").write_text(
        json.dumps(
            {
                "model": ModelConfig().to_dict(),
                "ppo": ppo_cfg.to_dict(),
                "learning": not args.no_learn,
                "deterministic": args.deterministic,
                "temperature": float(args.temperature),
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )

    version = init_ver if args.no_learn and init_ver is not None else (init_ver or 1)
    learner = None
    if args.no_learn:
        # Do not initialize PPO exploration weights or watch a changing checkpoint.
        counts = RolloutCounts()

        def score(segment: RolloutSegment) -> None:
            if segment.policy_version != version:
                counts.stale += 1
            else:
                _evaluate_segment(segment, ppo_cfg, counts)

        # Consume at each boundary, so there can be no backlog of tensors.
        sink = score
    else:
        rollout_q: queue.Queue[RolloutSegment] = queue.Queue()
        learner = AsyncPPOLearner(
            model,
            ppo_cfg,
            featurizer_config=featurizer_cfg,
            initial_policy_version=version,
            checkpoint_path=live_ckpt,
            run_dir=run_dir,
        )
        counts = learner.counts
        save_policy_weights(
            learner.policy,
            live_ckpt,
            policy_version=version,
            featurizer_config=featurizer_cfg,
        )
        sink = rollout_q.put
    collector = RolloutCollector(sink, rollout_horizon=ppo_cfg.rollout_horizon, gamma=ppo_cfg.gamma)
    actor_engine = PolicyServerEngine(
        model if learner is None else learner.policy,
        device=args.device,
        deterministic=args.deterministic,
        temperature=args.temperature,
        policy_version=version,
        rollout_horizon=ppo_cfg.rollout_horizon,
        watch_checkpoint=None if learner is None else live_ckpt,
        featurizer_config=featurizer_cfg,
        step_callback=collector.on_steps,
        terminal_callback=collector.on_terminal,
        disconnect_callback=collector.on_disconnect,
    )

    server = AsyncIpcServer(actor_engine, host=args.host, port=args.port)
    try:
        if learner is None:
            asyncio.run(_serve_run(server, args.host_report))
        else:
            asyncio.run(
                run_ppo_server_and_learner(
                    server,
                    learner,
                    rollout_q,
                    host_report=args.host_report,
                    min_rollouts_per_update=args.min_rollouts_per_update,
                    coalesce_s=max(0.0, float(args.coalesce_ms) / 1000.0),
                )
            )
    except KeyboardInterrupt:
        pass
    finally:
        collector.finish()
        if learner is not None:
            learner.close()
        summary = {
            "learning": not args.no_learn,
            "deterministic": args.deterministic,
            "temperature": float(args.temperature),
            "policy_version": version if learner is None else learner.policy_version,
            "rollouts": {
                **counts.summary(collector.emitted),
                "mismatched_terminals": collector.mismatched_terminals,
            },
            **host_summary(args.host_report),
        }
        (run_dir / "report.json").write_text(
            json.dumps(summary, indent=2, allow_nan=False) + "\n", encoding="utf-8"
        )


if __name__ == "__main__":
    main()
