"""Async length-prefixed MessagePack loopback IPC server for live policy serving.

Matches `docs/agent-architecture-spec.md` Sections 6-7 and `docs/agent-training-spec.md`
Sections 4, 5, and 8:
- Loopback TCP (`127.0.0.1` / `::1`) with `TCP_NODELAY = true` and 4 MiB frame cap.
- Per-`(conn_id, agent_id)` GRU hidden-state & `EventRingAccumulator` tracking with
  exact zeroing on `recurrent_reset`, session change, or client disconnect.
- Exact echoing of `(agent_id, session_id, control_epoch, tick_id, policy_version)`.
- Two-stage target-mutation barrier decoding (`AttackOff` stays unmasked on target change).
- Rollout-boundary weight hot-swap (`rollout_horizon = 512` default) for all characters
  simultaneously using `torch.load(..., weights_only=True)`.
- Built-in fault-injection mode (artificial delay, dropped/duplicate/stale replies, forced
  disconnect) for validating Rust host resilience.
"""

from __future__ import annotations

import asyncio
import contextlib
import copy
import dataclasses
import logging
import math
import socket
import struct
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

import msgpack
import numpy as np
import torch
from torch import Tensor

from eq_agent_trainer.constants import (
    MAX_GROUP_MEMBERS,
    MAX_IPC_FRAME_BYTES,
    MAX_NEARBY_ACTORS,
    OBS_SCHEMA_VERSION,
    PROTOCOL_VERSION,
)
from eq_agent_trainer.contract import (
    ActionBatch,
    AgentActionReply,
    AgentObservation,
    TickBatch,
    decode_msgpack,
    encode_msgpack,
    pack_length_prefixed,
)
from eq_agent_trainer.featurizer import (
    ABILITY_DIM,
    AUTO_ATTACK_DIM,
    DEFAULT_FEATURIZER_CONFIG,
    ENTITY_DIM,
    FEATURIZER_VERSION,
    GROUP_DIM,
    LOCOMOTION_MODE_DIM,
    POSTURE_DIM,
    SELF_DIM,
    TARGET_PTR_DIM,
    EventRingAccumulator,
    FeaturizedObservation,
    FeaturizerConfig,
    compute_action_masks,
    decode_actions_to_intent,
    featurize_observation,
    should_reset_combat_memory,
    target_ptr_changes_target,
)
from eq_agent_trainer.model import (
    ModelConfig,
    TacticalPolicyNet,
    masked_logits,
    unpack_policy_checkpoint_metadata,
    validate_policy_state_dict,
)

LOGGER = logging.getLogger(__name__)
_FRAME_HEADER = struct.Struct(">I")
_LOOPBACK_HOSTS: frozenset[str] = frozenset({"127.0.0.1", "::1", "localhost"})


@dataclass(frozen=True, slots=True)
class FaultInjectionConfig:
    """Optional fault-injection knobs for testing Rust host deadlines & rejection rules."""

    delay_ms: float = 0.0
    drop_every_n: int = 0
    duplicate_reply: bool = False
    stale_tick_offset: int = 0
    stale_epoch_offset: int = 0
    stale_session_offset: int = 0
    disconnect_after_n: int = 0

    def is_active(self) -> bool:
        return any(
            (
                self.delay_ms > 0.0,
                self.drop_every_n > 0,
                self.duplicate_reply,
                self.stale_tick_offset != 0,
                self.stale_epoch_offset != 0,
                self.stale_session_offset != 0,
                self.disconnect_after_n > 0,
            )
        )


@dataclass(slots=True)
class _AgentRuntimeState:
    hidden: Tensor  # [1, 1, gru_hidden]
    event_ring: EventRingAccumulator
    last_session_id: int
    last_control_epoch: int
    last_obs: AgentObservation | None = None
    ticks_since_swap: int = 0


@dataclass(frozen=True, slots=True)
class StepInferenceRecord:
    """Optional per-step metadata emitted to online RL collectors (Stage 3 PPO)."""

    conn_id: int
    agent_id: int
    session_id: int
    control_epoch: int
    episode_id: int
    tick_id: int
    episode_reset: bool
    recurrent_reset: bool
    prev_tick_fallback: bool
    policy_version: int
    obs: AgentObservation
    featurized: FeaturizedObservation
    h_in: Tensor
    locomotion_mode: int
    steer: tuple[float, float, float]
    target_ptr: int
    auto_attack: int
    ability: int
    posture: int
    log_prob: float
    value: float


@dataclass(frozen=True, slots=True)
class TerminalStepRecord:
    """Terminal closing observation (`SelfDied`) forwarded to the learner with no action reply."""

    conn_id: int
    agent_id: int
    session_id: int
    control_epoch: int
    episode_id: int
    tick_id: int
    prev_tick_fallback: bool
    policy_version: int
    obs: AgentObservation
    featurized: FeaturizedObservation


StepCallback = Callable[[list[StepInferenceRecord]], None]
TerminalCallback = Callable[[list[TerminalStepRecord]], None]
DisconnectCallback = Callable[[int], None]


def _validate_temperature(temperature: float) -> float:
    temp = float(temperature)
    if not math.isfinite(temp) or temp <= 0.0:
        raise ValueError(f"temperature must be finite and positive, got {temperature!r}")
    return temp


def _sample_categorical(
    logits: Tensor,
    mask: Tensor,
    *,
    deterministic: bool,
    generator: torch.Generator | None,
    temperature: float = 1.0,
) -> tuple[Tensor, Tensor]:
    """Sample or argmax a masked categorical head in FP32, returning `(indices, log_probs)`."""
    temp = _validate_temperature(temperature)
    safe_logits = masked_logits(logits, mask)
    if not deterministic and temp != 1.0:
        safe_logits = safe_logits / temp
    log_probs = torch.log_softmax(safe_logits, dim=-1)
    if deterministic:
        idx = safe_logits.argmax(dim=-1)
    else:
        probs = torch.softmax(safe_logits, dim=-1)
        idx = torch.multinomial(probs, num_samples=1, generator=generator).squeeze(-1)
    chosen_lp = log_probs.gather(-1, idx.unsqueeze(-1)).squeeze(-1)
    return idx, chosen_lp


def _sample_squashed_steer(
    mean: Tensor,
    log_std: Tensor,
    *,
    deterministic: bool,
    generator: torch.Generator | None,
    temperature: float = 1.0,
) -> tuple[Tensor, Tensor]:
    """Sample or take mean of `tanh`-squashed 3D steer in `[-1, 1]^3`, returning `(steer, lp)`."""
    temp = _validate_temperature(temperature)
    mean_f = mean.float()
    effective_log_std = log_std.float()
    if not deterministic and temp != 1.0:
        effective_log_std = effective_log_std + math.log(temp)
    std_f = effective_log_std.exp()
    if deterministic:
        raw = torch.atanh(torch.clamp(mean_f, -0.9999, 0.9999))
        action = mean_f
    else:
        eps = torch.randn(
            mean_f.shape, device=mean_f.device, dtype=torch.float32, generator=generator
        )
        pre_mean = torch.atanh(torch.clamp(mean_f, -0.9999, 0.9999))
        raw = pre_mean + std_f * eps
        action = torch.tanh(raw)
    # Gaussian log-prob with tanh Jacobian correction
    pre_mean = torch.atanh(torch.clamp(mean_f, -0.9999, 0.9999))
    var = std_f.pow(2)
    gauss_lp = -0.5 * (
        ((raw - pre_mean).pow(2) / var) + 2.0 * effective_log_std + np.log(2.0 * np.pi)
    )
    jacobian = torch.log(torch.clamp(1.0 - action.pow(2), min=1e-6))
    lp = (gauss_lp - jacobian).sum(dim=-1)
    return action, lp


class PolicyServerEngine:
    """Stateful inference engine managing per-agent GRU state and rollout-boundary hot-swaps."""

    def __init__(
        self,
        model: TacticalPolicyNet | None = None,
        *,
        device: torch.device | str = "cpu",
        use_bf16: bool = True,
        deterministic: bool = True,
        temperature: float = 1.0,
        policy_version: int = 0,
        rollout_horizon: int = 512,
        watch_checkpoint: Path | str | None = None,
        featurizer_config: FeaturizerConfig = DEFAULT_FEATURIZER_CONFIG,
        seed: int | None = None,
        step_callback: StepCallback | None = None,
        terminal_callback: TerminalCallback | None = None,
        disconnect_callback: DisconnectCallback | None = None,
    ) -> None:
        if rollout_horizon <= 0:
            raise ValueError(f"rollout_horizon must be positive, got {rollout_horizon}")
        self.temperature = _validate_temperature(temperature)
        self.device = torch.device(device)
        self.use_bf16 = bool(
            use_bf16 and self.device.type == "cuda" and torch.cuda.is_bf16_supported()
        )
        self.infer_dtype = torch.bfloat16 if self.use_bf16 else torch.float32
        self.deterministic = deterministic
        self.rollout_horizon = rollout_horizon
        self.featurizer_config = featurizer_config
        self.step_callback = step_callback
        self.terminal_callback = terminal_callback
        self.disconnect_callback = disconnect_callback

        # Deep-copy any caller-provided model so BF16 conversion never mutates a shared learner.
        base_model = copy.deepcopy(model) if model is not None else TacticalPolicyNet()
        self.model = base_model.to(device=self.device, dtype=self.infer_dtype).eval()
        if self.device.type == "cuda":
            self.model.gru.flatten_parameters()

        self._policy_version = int(policy_version)
        self._staged_weights: tuple[int, dict[str, Tensor]] | None = None
        self._watch_path: Path | None = None if watch_checkpoint is None else Path(watch_checkpoint)
        self._last_watch_sig: tuple[int, int] | None = self._stat_sig(self._watch_path)

        self._agents: dict[tuple[int, int], _AgentRuntimeState] = {}
        self._warmed_up: bool = False
        self._generator: torch.Generator | None = None
        if seed is not None:
            self._generator = torch.Generator(device=self.device)
            self._generator.manual_seed(seed)

    @property
    def policy_version(self) -> int:
        """Currently active policy weight version stamped on every reply."""
        return self._policy_version

    @property
    def ticks_since_swap(self) -> int:
        """Maximum ticks processed by any active agent since the last rollout boundary."""
        if not self._agents:
            return 0
        return max(st.ticks_since_swap for st in self._agents.values())

    @staticmethod
    def _stat_sig(path: Path | None) -> tuple[int, int] | None:
        if path is None or not path.exists():
            return None
        try:
            st = path.stat()
        except OSError:
            return None
        return (st.st_mtime_ns, st.st_size)

    @property
    def active_agent_count(self) -> int:
        """Number of tracked per-agent recurrent states."""
        return len(self._agents)

    @property
    def is_warmed_up(self) -> bool:
        """Whether at least one synthetic warm-up forward pass has completed."""
        return self._warmed_up

    @torch.inference_mode()
    def warmup(self, *, batch_size: int = 1) -> float:
        """Run one synthetic inference pass to pay one-time device/kernel initialization up front.

        Leaves per-agent hidden state, RNG generator state, rollout swap counters, and callbacks
        completely untouched. Returns elapsed warm-up time in milliseconds.
        """
        if batch_size <= 0:
            raise ValueError(f"batch_size must be positive, got {batch_size}")
        t0 = time.perf_counter()
        self_t = torch.zeros((batch_size, SELF_DIM), device=self.device, dtype=self.infer_dtype)
        ent_t = torch.zeros(
            (batch_size, MAX_NEARBY_ACTORS, ENTITY_DIM),
            device=self.device,
            dtype=self.infer_dtype,
        )
        ent_m = torch.zeros((batch_size, MAX_NEARBY_ACTORS), device=self.device, dtype=torch.bool)
        ent_m[:, 0] = True
        grp_t = torch.zeros(
            (batch_size, MAX_GROUP_MEMBERS, GROUP_DIM),
            device=self.device,
            dtype=self.infer_dtype,
        )
        grp_m = torch.zeros((batch_size, MAX_GROUP_MEMBERS), device=self.device, dtype=torch.bool)
        grp_m[:, 0] = True
        h_in = self.model.initial_hidden(batch_size, device=self.device, dtype=self.infer_dtype)

        out, _ = self.model.forward_step(self_t, ent_t, ent_m, grp_t, grp_m, h_in)
        ptr_mask = torch.ones((batch_size, TARGET_PTR_DIM), device=self.device, dtype=torch.bool)
        loco_mask = torch.ones(
            (batch_size, LOCOMOTION_MODE_DIM), device=self.device, dtype=torch.bool
        )
        atk_mask = torch.ones((batch_size, AUTO_ATTACK_DIM), device=self.device, dtype=torch.bool)
        ab_mask = torch.ones((batch_size, ABILITY_DIM), device=self.device, dtype=torch.bool)
        pos_mask = torch.ones((batch_size, POSTURE_DIM), device=self.device, dtype=torch.bool)
        _sample_categorical(out.target_logits, ptr_mask, deterministic=True, generator=None)
        _sample_categorical(out.locomotion_logits, loco_mask, deterministic=True, generator=None)
        _sample_squashed_steer(
            out.steer_mean, out.steer_log_std, deterministic=True, generator=None
        )
        _sample_categorical(out.auto_attack_logits, atk_mask, deterministic=True, generator=None)
        _sample_categorical(out.ability_logits, ab_mask, deterministic=True, generator=None)
        _sample_categorical(out.posture_logits, pos_mask, deterministic=True, generator=None)
        if self.device.type == "cuda":
            torch.cuda.synchronize(self.device)
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        self._warmed_up = True
        LOGGER.info(
            "PolicyServerEngine warmup complete (device=%s, dtype=%s, batch_size=%d, %.1f ms)",
            self.device,
            self.infer_dtype,
            batch_size,
            elapsed_ms,
        )
        return elapsed_ms

    def get_agent_hidden(self, conn_id: int, agent_id: int) -> Tensor | None:
        """Return a clone of an agent's current GRU hidden state (for inspection/tests)."""
        st = self._agents.get((conn_id, agent_id))
        return None if st is None else st.hidden.detach().clone()

    def clear_connection(self, conn_id: int) -> None:
        """Drop all GRU hidden states and EventRings belonging to a disconnected client."""
        to_remove = [key for key in self._agents if key[0] == conn_id]
        for key in to_remove:
            del self._agents[key]
        if self.disconnect_callback is not None:
            self.disconnect_callback(conn_id)

    def stage_weights(
        self,
        weights: dict[str, Tensor] | Path | str,
        new_version: int | None = None,
        *,
        immediate: bool = False,
    ) -> bool:
        """Validate and stage new weights to activate at the next rollout boundary.

        Checks parameter names, shapes, and finiteness before staging or applying so an invalid
        checkpoint never half-loads into the live model. When `weights` is a file path, it is
        loaded strictly with `torch.load(..., weights_only=True)` and uses its embedded
        `policy_version` when `new_version` is omitted. Returns `True` if accepted.
        """
        source_desc = (
            str(weights)
            if isinstance(weights, (str, Path))
            else f"in-memory checkpoint (version={new_version})"
        )
        try:
            if isinstance(weights, (str, Path)):
                raw = torch.load(Path(weights), map_location="cpu", weights_only=True)
                sd_raw, file_ver, file_fcfg = unpack_policy_checkpoint_metadata(raw)
                resolved_ver = file_ver if new_version is None else int(new_version)
            else:
                sd_raw, embedded_ver, file_fcfg = unpack_policy_checkpoint_metadata(weights)
                resolved_ver = embedded_ver if new_version is None else int(new_version)

            if isinstance(weights, (str, Path)) and file_fcfg is None:
                raise ValueError(
                    "Checkpoint is missing featurizer_config metadata; "
                    f"featurizer_version={FEATURIZER_VERSION} is required."
                )
            if file_fcfg is not None and file_fcfg != self.featurizer_config:
                raise ValueError(
                    "Checkpoint featurizer_config does not match active server featurizer_config"
                )
            if resolved_ver is None:
                raise ValueError(
                    "Checkpoint has no embedded policy_version and new_version was not provided"
                )
            if resolved_ver <= self._policy_version:
                return False
            if self._staged_weights is not None and resolved_ver <= self._staged_weights[0]:
                return False

            validated = validate_policy_state_dict(self.model, sd_raw)
        except Exception as exc:
            LOGGER.warning("Refusing invalid policy checkpoint (%s): %s", source_desc, exc)
            return False

        if immediate:
            self._apply_weights(resolved_ver, validated)
        else:
            self._staged_weights = (int(resolved_ver), validated)
        return True

    def _poll_watch_checkpoint(self) -> None:
        sig = self._stat_sig(self._watch_path)
        if sig is None or sig == self._last_watch_sig:
            return
        assert self._watch_path is not None
        self._last_watch_sig = sig
        try:
            raw = torch.load(self._watch_path, map_location="cpu", weights_only=True)
            sd_raw, file_ver, file_fcfg = unpack_policy_checkpoint_metadata(raw)
            if file_fcfg is None:
                raise ValueError(
                    "Watched checkpoint is missing featurizer_config metadata; "
                    f"featurizer_version={FEATURIZER_VERSION} is required."
                )
            if file_fcfg != self.featurizer_config:
                raise ValueError(
                    "Watched checkpoint featurizer_config does not match active server config"
                )
            if file_ver is None:
                raise ValueError("Watched checkpoint must store an explicit integer policy_version")
            if file_ver <= self._policy_version:
                return
            if self._staged_weights is not None and file_ver <= self._staged_weights[0]:
                return
            validated = validate_policy_state_dict(self.model, sd_raw)
        except Exception as exc:
            LOGGER.warning(
                "Refusing updated checkpoint %s (keeping policy_version=%d): %s",
                self._watch_path,
                self._policy_version,
                exc,
            )
            return
        self._staged_weights = (int(file_ver), validated)

    def _apply_weights(self, new_version: int, state_dict: dict[str, Tensor]) -> None:
        validated = validate_policy_state_dict(self.model, state_dict)
        converted = {
            k: v.to(
                device=self.device,
                dtype=self.infer_dtype if v.dtype.is_floating_point else v.dtype,
            )
            for k, v in validated.items()
        }
        self.model.load_state_dict(converted)
        self.model.eval()
        if self.device.type == "cuda":
            self.model.gru.flatten_parameters()
        self._policy_version = int(new_version)
        self._staged_weights = None
        LOGGER.info("Hot-swapped policy weights to policy_version=%d", self._policy_version)

    def _maybe_swap_at_rollout_boundary(self, batch_states: list[_AgentRuntimeState]) -> None:
        self._poll_watch_checkpoint()
        if any(st.ticks_since_swap >= self.rollout_horizon for st in batch_states):
            for st in self._agents.values():
                st.ticks_since_swap = 0
            if self._staged_weights is not None:
                new_ver, sd = self._staged_weights
                self._apply_weights(new_ver, sd)

    @torch.inference_mode()
    def step_batch(self, conn_id: int, tick_batch: TickBatch) -> ActionBatch:
        """Run one batched inference tick for all agents in `tick_batch`."""
        if not tick_batch.steps:
            return ActionBatch(
                protocol_version=PROTOCOL_VERSION,
                schema_version=OBS_SCHEMA_VERSION,
                batch_tick_id=tick_batch.batch_tick_id,
                actions=(),
            )

        feats: list[FeaturizedObservation] = []
        h_list: list[Tensor] = []
        states: list[_AgentRuntimeState] = []
        active_steps = []
        active_recurrent_resets: list[bool] = []
        terminal_records: list[TerminalStepRecord] = []

        for step in tick_batch.steps:
            key = (conn_id, step.agent_id)
            st = self._agents.get(key)
            same_session = st is not None and st.last_session_id == step.session_id
            if same_session and step.control_epoch < st.last_control_epoch:
                LOGGER.warning(
                    "Ignoring stale step for conn_id=%d agent_id=%d session_id=%d "
                    "(control_epoch=%d < last_control_epoch=%d, tick_id=%d)",
                    conn_id,
                    step.agent_id,
                    step.session_id,
                    step.control_epoch,
                    st.last_control_epoch,
                    step.tick_id,
                )
                continue

            epoch_rose = same_session and step.control_epoch > st.last_control_epoch
            need_hidden_reset = (
                st is None
                or step.recurrent_reset
                or step.episode_reset
                or not same_session
                or epoch_rose
            )
            if st is None:
                st = _AgentRuntimeState(
                    hidden=self.model.initial_hidden(1, device=self.device, dtype=self.infer_dtype),
                    event_ring=EventRingAccumulator(config=self.featurizer_config),
                    last_session_id=step.session_id,
                    last_control_epoch=step.control_epoch,
                )
                self._agents[key] = st
                reset_memory = True
            else:
                reset_memory = should_reset_combat_memory(
                    st.last_obs,
                    step.obs,
                    same_session=same_session,
                    episode_reset=step.episode_reset,
                    recurrent_reset=bool(step.recurrent_reset or epoch_rose),
                )
                if need_hidden_reset:
                    st.hidden.zero_()
                    st.last_session_id = step.session_id
                    st.last_control_epoch = step.control_epoch

            feat = featurize_observation(
                step.obs,
                event_ring=st.event_ring,
                reset_event_ring=reset_memory,
                config=self.featurizer_config,
            )
            st.last_obs = step.obs

            # A SelfDied row closes the last transition terminally: no action, no reply,
            # and no action rollout step, while still delivering the terminal row to the learner.
            if any(ev.kind == "SelfDied" for ev in step.obs.events):
                st.hidden.zero_()
                st.event_ring.reset()
                if self.terminal_callback is not None:
                    terminal_records.append(
                        TerminalStepRecord(
                            conn_id=conn_id,
                            agent_id=step.agent_id,
                            session_id=step.session_id,
                            control_epoch=step.control_epoch,
                            episode_id=step.episode_id,
                            tick_id=step.tick_id,
                            prev_tick_fallback=step.prev_tick_fallback,
                            policy_version=self._policy_version,
                            obs=step.obs,
                            featurized=feat,
                        )
                    )
                continue

            active_steps.append(step)
            active_recurrent_resets.append(bool(step.recurrent_reset or epoch_rose))
            feats.append(feat)
            h_list.append(st.hidden)
            states.append(st)

        if self.terminal_callback is not None and terminal_records:
            self.terminal_callback(terminal_records)

        if not active_steps:
            return ActionBatch(
                protocol_version=PROTOCOL_VERSION,
                schema_version=OBS_SCHEMA_VERSION,
                batch_tick_id=tick_batch.batch_tick_id,
                actions=(),
            )

        self._maybe_swap_at_rollout_boundary(states)

        self_t = torch.from_numpy(np.stack([f.self_vec for f in feats])).to(
            device=self.device, dtype=self.infer_dtype
        )
        ent_t = torch.from_numpy(np.stack([f.entities for f in feats])).to(
            device=self.device, dtype=self.infer_dtype
        )
        ent_m = torch.from_numpy(np.stack([f.entity_mask for f in feats])).to(device=self.device)
        grp_t = torch.from_numpy(np.stack([f.group for f in feats])).to(
            device=self.device, dtype=self.infer_dtype
        )
        grp_m = torch.from_numpy(np.stack([f.group_mask for f in feats])).to(device=self.device)
        h_in = torch.cat(h_list, dim=1)  # [1, B, 256]

        out, h_out = self.model.forward_step(self_t, ent_t, ent_m, grp_t, grp_m, h_in)

        # Stage 1: Decode Head 2 (Target Pointer) first for the target-mutation barrier
        ptr_mask_t = torch.from_numpy(np.stack([f.masks.target_ptr for f in feats])).to(self.device)
        ptr_idx_t, ptr_lp_t = _sample_categorical(
            out.target_logits,
            ptr_mask_t,
            deterministic=self.deterministic,
            generator=self._generator,
            temperature=self.temperature,
        )
        ptr_idx_list = ptr_idx_t.cpu().tolist()

        # Recompute combat masks per agent respecting the target-mutation barrier
        post_masks = []
        for i, (step, feat) in enumerate(zip(active_steps, feats, strict=True)):
            t_changed = target_ptr_changes_target(step.obs, ptr_idx_list[i], feat.ordered_entities)
            if t_changed:
                post_masks.append(
                    compute_action_masks(
                        step.obs,
                        feat.ordered_entities,
                        feat.ordered_group,
                        target_changed=True,
                        allow_steer=self.featurizer_config.allow_steer,
                    )
                )
            else:
                post_masks.append(feat.masks)

        # Stage 2: Decode remaining heads with barrier-updated masks
        loco_mask_t = torch.from_numpy(np.stack([m.locomotion_mode for m in post_masks])).to(
            self.device
        )
        atk_mask_t = torch.from_numpy(np.stack([m.auto_attack for m in post_masks])).to(self.device)
        ab_mask_t = torch.from_numpy(np.stack([m.ability for m in post_masks])).to(self.device)
        pos_mask_t = torch.from_numpy(np.stack([m.posture for m in post_masks])).to(self.device)

        loco_idx_t, loco_lp_t = _sample_categorical(
            out.locomotion_logits,
            loco_mask_t,
            deterministic=self.deterministic,
            generator=self._generator,
            temperature=self.temperature,
        )
        steer_t, steer_lp_t = _sample_squashed_steer(
            out.steer_mean,
            out.steer_log_std,
            deterministic=self.deterministic,
            generator=self._generator,
            temperature=self.temperature,
        )
        atk_idx_t, atk_lp_t = _sample_categorical(
            out.auto_attack_logits,
            atk_mask_t,
            deterministic=self.deterministic,
            generator=self._generator,
            temperature=self.temperature,
        )
        ab_idx_t, ab_lp_t = _sample_categorical(
            out.ability_logits,
            ab_mask_t,
            deterministic=self.deterministic,
            generator=self._generator,
            temperature=self.temperature,
        )
        pos_idx_t, pos_lp_t = _sample_categorical(
            out.posture_logits,
            pos_mask_t,
            deterministic=self.deterministic,
            generator=self._generator,
            temperature=self.temperature,
        )

        # Update per-agent hidden states
        for i, st in enumerate(states):
            st.hidden = h_out[:, i : i + 1, :].detach().clone()

        loco_list = loco_idx_t.cpu().tolist()
        steer_np = steer_t.cpu().numpy()
        atk_list = atk_idx_t.cpu().tolist()
        ab_list = ab_idx_t.cpu().tolist()
        pos_list = pos_idx_t.cpu().tolist()

        # Total log_prob includes steer log_prob only when locomotion_mode == Steer (1)
        is_steer_t = (loco_idx_t == 1).float()
        total_lp_list = (
            (loco_lp_t + steer_lp_t * is_steer_t + ptr_lp_t + atk_lp_t + ab_lp_t + pos_lp_t)
            .cpu()
            .tolist()
        )
        values_list = out.value.float().cpu().tolist()

        replies: list[AgentActionReply] = []
        records: list[StepInferenceRecord] = []
        active_ver = self._policy_version

        for i, (step, feat) in enumerate(zip(active_steps, feats, strict=True)):
            steer_tuple = (
                float(steer_np[i, 0]),
                float(steer_np[i, 1]),
                float(steer_np[i, 2]),
            )
            intent = decode_actions_to_intent(
                step.obs,
                feat.ordered_entities,
                feat.ordered_group,
                locomotion_mode=loco_list[i],
                steer=steer_tuple,
                target_ptr=ptr_idx_list[i],
                auto_attack=atk_list[i],
                ability=ab_list[i],
                posture=pos_list[i],
            )
            replies.append(
                AgentActionReply(
                    agent_id=step.agent_id,
                    session_id=step.session_id,
                    control_epoch=step.control_epoch,
                    tick_id=step.tick_id,
                    policy_version=active_ver,
                    intent=intent,
                )
            )
            if self.step_callback is not None:
                records.append(
                    StepInferenceRecord(
                        conn_id=conn_id,
                        agent_id=step.agent_id,
                        session_id=step.session_id,
                        control_epoch=step.control_epoch,
                        episode_id=step.episode_id,
                        tick_id=step.tick_id,
                        episode_reset=step.episode_reset,
                        recurrent_reset=active_recurrent_resets[i],
                        prev_tick_fallback=step.prev_tick_fallback,
                        policy_version=active_ver,
                        obs=step.obs,
                        featurized=feat,
                        h_in=h_in[:, i : i + 1, :].detach().cpu(),
                        locomotion_mode=loco_list[i],
                        steer=steer_tuple,
                        target_ptr=ptr_idx_list[i],
                        auto_attack=atk_list[i],
                        ability=ab_list[i],
                        posture=pos_list[i],
                        log_prob=float(total_lp_list[i]),
                        value=float(values_list[i]),
                    )
                )

        if self.step_callback is not None and records:
            self.step_callback(records)

        for st in states:
            st.ticks_since_swap += 1
        return ActionBatch(
            protocol_version=PROTOCOL_VERSION,
            schema_version=OBS_SCHEMA_VERSION,
            batch_tick_id=tick_batch.batch_tick_id,
            actions=tuple(replies),
        )


def _apply_fault_to_batch(batch: ActionBatch, fault: FaultInjectionConfig) -> ActionBatch:
    if (
        fault.stale_tick_offset == 0
        and fault.stale_epoch_offset == 0
        and fault.stale_session_offset == 0
    ):
        return batch
    mutated = tuple(
        dataclasses.replace(
            a,
            tick_id=max(0, a.tick_id - fault.stale_tick_offset),
            control_epoch=max(0, a.control_epoch - fault.stale_epoch_offset),
            session_id=max(0, a.session_id - fault.stale_session_offset),
        )
        for a in batch.actions
    )
    return dataclasses.replace(
        batch,
        batch_tick_id=max(0, batch.batch_tick_id - fault.stale_tick_offset),
        actions=mutated,
    )


async def _read_frame_async(reader: asyncio.StreamReader) -> bytes | None:
    """Read one `[u32 BE len][payload]` frame asynchronously; returns `None` on clean EOF."""
    try:
        header = await reader.readexactly(_FRAME_HEADER.size)
    except asyncio.IncompleteReadError as exc:
        if not exc.partial:
            return None
        raise EOFError(f"Truncated IPC frame header: {len(exc.partial)} bytes") from exc

    (length,) = _FRAME_HEADER.unpack(header)
    if length > MAX_IPC_FRAME_BYTES:
        raise ValueError(
            f"IPC frame length {length} exceeds MAX_IPC_FRAME_BYTES ({MAX_IPC_FRAME_BYTES})"
        )
    if length == 0:
        return b""
    try:
        return await reader.readexactly(length)
    except asyncio.IncompleteReadError as exc:
        raise EOFError(
            f"Truncated IPC frame body: expected {length} bytes, got {len(exc.partial)}"
        ) from exc


class AsyncIpcServer:
    """Asyncio TCP server serving `TickBatch` -> `ActionBatch` over loopback MessagePack."""

    def __init__(
        self,
        engine: PolicyServerEngine,
        *,
        host: str = "127.0.0.1",
        port: int = 7777,
        allow_non_loopback: bool = False,
        fault_config: FaultInjectionConfig | None = None,
        warmup_on_start: bool = True,
    ) -> None:
        if not allow_non_loopback and host not in _LOOPBACK_HOSTS:
            raise ValueError(
                f"Refusing non-loopback bind address {host!r} (pass allow_non_loopback=True "
                "only if explicitly intended)."
            )
        self.engine = engine
        self.host = host
        self.port = port
        self.fault_config = fault_config or FaultInjectionConfig()
        self.warmup_on_start = warmup_on_start
        self._server: asyncio.AbstractServer | None = None
        self._client_writers: set[asyncio.StreamWriter] = set()
        self._next_conn_id = 1
        self._batch_counter = 0

    @property
    def has_clients(self) -> bool:
        """Include connections that have not sent a tick yet."""
        return bool(self._client_writers)

    @property
    def bound_port(self) -> int:
        if self._server is None or not self._server.sockets:
            raise RuntimeError("Server is not started")
        return int(self._server.sockets[0].getsockname()[1])

    async def start(self) -> None:
        """Warm up the engine (if enabled) and start listening on `host:port`."""
        if self.warmup_on_start and not self.engine.is_warmed_up:
            self.engine.warmup()
        self._server = await asyncio.start_server(self._handle_client, self.host, self.port)
        LOGGER.info("IPC server listening on %s:%d", self.host, self.bound_port)

    async def serve_forever(self) -> None:
        """Start (if not already started) and serve until cancelled."""
        if self._server is None:
            await self.start()
        assert self._server is not None
        async with self._server:
            await self._server.serve_forever()

    async def stop(self) -> None:
        """Gracefully close the listening socket and all active client connections."""
        if self._server is not None:
            self._server.close()
            for writer in list(self._client_writers):
                writer.close()
            await self._server.wait_closed()
            self._server = None

    async def _handle_client(
        self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter
    ) -> None:
        sock = writer.get_extra_info("socket")
        if sock is not None:
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

        conn_id = self._next_conn_id
        self._next_conn_id += 1
        conn_batches = 0
        self._client_writers.add(writer)

        try:
            while True:
                payload = await _read_frame_async(reader)
                if payload is None:
                    break
                tick_batch = TickBatch.from_wire(decode_msgpack(payload))
                action_batch = self.engine.step_batch(conn_id, tick_batch)

                self._batch_counter += 1
                conn_batches += 1
                fault = self.fault_config

                if fault.delay_ms > 0.0:
                    await asyncio.sleep(fault.delay_ms / 1000.0)

                if fault.drop_every_n > 0 and (self._batch_counter % fault.drop_every_n == 0):
                    continue

                out_batch = _apply_fault_to_batch(action_batch, fault)
                frame = pack_length_prefixed(encode_msgpack(out_batch))
                writer.write(frame)
                if fault.duplicate_reply:
                    writer.write(frame)
                await writer.drain()

                if fault.disconnect_after_n > 0 and conn_batches >= fault.disconnect_after_n:
                    break
        except (
            ValueError,
            TypeError,
            KeyError,
            EOFError,
            msgpack.ExtraData,
            msgpack.UnpackException,
        ) as exc:
            LOGGER.warning("Closing IPC connection %d due to protocol error: %s", conn_id, exc)
        except ConnectionError as exc:
            LOGGER.info("IPC connection %d closed by peer: %s", conn_id, exc)
        finally:
            self._client_writers.discard(writer)
            self.engine.clear_connection(conn_id)
            writer.close()
            with contextlib.suppress(OSError):
                await writer.wait_closed()


class AsyncIpcClient:
    """Lightweight async MessagePack IPC client (`TCP_NODELAY`) for tests and local harnesses."""

    def __init__(self, host: str = "127.0.0.1", port: int = 7777) -> None:
        self.host = host
        self.port = port
        self._reader: asyncio.StreamReader | None = None
        self._writer: asyncio.StreamWriter | None = None

    async def connect(self) -> None:
        self._reader, self._writer = await asyncio.open_connection(self.host, self.port)
        sock = self._writer.get_extra_info("socket")
        if sock is not None:
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

    async def send_tick_batch(self, tick_batch: TickBatch) -> None:
        assert self._writer is not None
        self._writer.write(pack_length_prefixed(encode_msgpack(tick_batch)))
        await self._writer.drain()

    async def recv_action_batch(self, *, timeout_sec: float = 2.0) -> ActionBatch | None:
        assert self._reader is not None
        payload = await asyncio.wait_for(_read_frame_async(self._reader), timeout=timeout_sec)
        if payload is None:
            return None
        return ActionBatch.from_wire(decode_msgpack(payload))

    async def step(self, tick_batch: TickBatch, *, timeout_sec: float = 2.0) -> ActionBatch | None:
        await self.send_tick_batch(tick_batch)
        return await self.recv_action_batch(timeout_sec=timeout_sec)

    async def close(self) -> None:
        if self._writer is not None:
            self._writer.close()
            with contextlib.suppress(OSError):
                await self._writer.wait_closed()
            self._writer = None
            self._reader = None


def checkpoint_featurizer(
    path: Path | str, saved: FeaturizerConfig | None, requested: FeaturizerConfig | None = None
) -> FeaturizerConfig:
    """Resolve and strictly validate checkpoint input metadata (no old-format fallback)."""
    if saved is None:
        sibling = Path(path).with_name("featurizer_config.json")
        if sibling.is_file():
            saved = FeaturizerConfig.load_json(sibling)
    if saved is None:
        raise ValueError(
            f"Checkpoint {path} is missing featurizer_config metadata; "
            f"old checkpoints without featurizer_version={FEATURIZER_VERSION} are not supported."
        )
    if saved.featurizer_version != FEATURIZER_VERSION:
        raise ValueError(
            f"Checkpoint {path} has featurizer_version={saved.featurizer_version}, "
            f"expected {FEATURIZER_VERSION}."
        )
    if requested is not None and saved != requested:
        raise ValueError("Checkpoint featurizer_config does not match requested featurizer_config")
    return saved


def load_engine_from_checkpoint(
    checkpoint_path: Path | str | None,
    *,
    config_path: Path | str | None = None,
    featurizer_config: FeaturizerConfig | None = None,
    device: str = "cuda",
    deterministic: bool = True,
    temperature: float = 1.0,
    rollout_horizon: int = 512,
    watch: bool = False,
) -> PolicyServerEngine:
    """Build a `PolicyServerEngine`, loading checkpoints safely with `weights_only=True`."""
    if device == "cuda" and not torch.cuda.is_available():
        LOGGER.warning("Requested --device cuda but CUDA is unavailable; falling back to CPU.")
        resolved_device = "cpu"
    else:
        resolved_device = device

    model_cfg = ModelConfig.load_json(config_path) if config_path is not None else ModelConfig()
    model = TacticalPolicyNet(model_cfg)

    version = 0
    resolved_fcfg = featurizer_config or DEFAULT_FEATURIZER_CONFIG
    if checkpoint_path is None:
        LOGGER.warning(
            "No --checkpoint provided; serving randomly initialized weights (policy_version=0)."
        )
    else:
        raw = torch.load(Path(checkpoint_path), map_location="cpu", weights_only=True)
        sd_raw, file_ver, file_fcfg = unpack_policy_checkpoint_metadata(raw)
        resolved_fcfg = checkpoint_featurizer(checkpoint_path, file_fcfg, featurizer_config)
        validated = validate_policy_state_dict(model, sd_raw)
        model.load_state_dict(validated)
        version = file_ver if file_ver is not None else 1

    return PolicyServerEngine(
        model,
        device=resolved_device,
        deterministic=deterministic,
        temperature=temperature,
        policy_version=version,
        rollout_horizon=rollout_horizon,
        watch_checkpoint=checkpoint_path if watch else None,
        featurizer_config=resolved_fcfg,
    )
