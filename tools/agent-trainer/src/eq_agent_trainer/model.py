"""~0.9M-parameter Entity-Attention + GRU Actor-Critic tactical melee policy.

Architecture (docs/agent-training-spec.md Section 4):
- self_vec [B, D_self] -> MLP(256 -> 128) -> self_emb [B, 128]
- entities [B, 24, D_ent] -> MLP(128) -> 2x TransformerEncoderLayer(d=128, heads=4, ff=256)
- group    [B, 6, D_grp]  -> MLP(128)
- CrossAttention(Q=self_emb, K/V=[self_emb, entities, group]) -> ctx [B, 128]
- concat([self_emb, ctx]) [B, 256] -> 1-layer GRU(256 -> 256)
- Factored masked actor heads + Value head V(s):
  - LocomotionMode(4) + SteerMean/LogStd(3) (tanh-squashed Gaussian)
  - TargetPointer(32): [NoChange, ClearTarget] + dot(proj(h_t), [group_tokens, entity_tokens])
  - AutoAttack(3), Ability(13), Posture(3)
  - Value MLP(256 -> 128 -> 1)
"""

from __future__ import annotations

import json
import math
import os
import tempfile
import time
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

import torch
import torch.nn.functional as F
from torch import Tensor, nn

from eq_agent_trainer.constants import MAX_GROUP_MEMBERS, MAX_NEARBY_ACTORS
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
    STEER_DIM,
    FeaturizerConfig,
)

DEFAULT_STEER_STD: float = 0.25
MIN_STEER_LOG_STD: float = math.log(0.05)
MAX_STEER_LOG_STD: float = math.log(0.5)
MASK_NEG_INF: float = -1e9


@dataclass(frozen=True, slots=True)
class ModelConfig:
    """Hyperparameters for `TacticalPolicyNet`, serializable to `config.json`."""

    self_dim: int = SELF_DIM
    entity_dim: int = ENTITY_DIM
    group_dim: int = GROUP_DIM
    max_nearby_actors: int = MAX_NEARBY_ACTORS
    max_group_members: int = MAX_GROUP_MEMBERS
    d_model: int = 128
    n_heads: int = 4
    d_ff: int = 256
    n_entity_layers: int = 2
    gru_hidden: int = 256
    init_steer_std: float = DEFAULT_STEER_STD

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)

    def save_json(self, path: Path | str) -> None:
        Path(path).write_text(json.dumps(self.to_dict(), indent=2) + "\n", encoding="utf-8")

    @classmethod
    def load_json(cls, path: Path | str) -> ModelConfig:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
        return cls(**data)


@dataclass(frozen=True, slots=True)
class PolicyOutputs:
    """Raw (unmasked) head logits, steer distribution params, and state value."""

    locomotion_logits: Tensor  # [..., 4]
    steer_mean: Tensor  # [..., 3] (pre-tanh mean in R^3, or bounded via tanh)
    steer_log_std: Tensor  # [..., 3] clamped to [log(0.05), log(0.5)]
    target_logits: Tensor  # [..., 32]
    auto_attack_logits: Tensor  # [..., 3]
    ability_logits: Tensor  # [..., 13]
    posture_logits: Tensor  # [..., 3]
    value: Tensor  # [...]


def _orthogonal_init(module: nn.Module, gain: float) -> None:
    if isinstance(module, nn.Linear):
        nn.init.orthogonal_(module.weight, gain=gain)
        if module.bias is not None:
            nn.init.zeros_(module.bias)


class _AttentionBlock(nn.Module):
    """Pre-norm Multi-Head Attention + FFN block using explicit SDPA (fast in BF16, ONNX-clean)."""

    def __init__(self, d_model: int, n_heads: int, d_ff: int) -> None:
        super().__init__()
        if d_model % n_heads != 0:
            raise ValueError(f"d_model={d_model} must be divisible by n_heads={n_heads}")
        self.d_model = d_model
        self.n_heads = n_heads
        self.head_dim = d_model // n_heads
        self.scale = 1.0 / math.sqrt(self.head_dim)

        self.norm1 = nn.LayerNorm(d_model)
        self.qkv = nn.Linear(d_model, 3 * d_model)
        self.out_proj = nn.Linear(d_model, d_model)

        self.norm2 = nn.LayerNorm(d_model)
        self.ff1 = nn.Linear(d_model, d_ff)
        self.ff2 = nn.Linear(d_ff, d_model)

    def forward(self, x: Tensor, valid_mask: Tensor) -> Tensor:
        """Self-attention over `x: [B, S, D]` with `valid_mask: bool[B, S]` (True = valid)."""
        bsz, seq_len, _ = x.shape
        h = self.norm1(x)
        qkv = self.qkv(h).view(bsz, seq_len, 3, self.n_heads, self.head_dim)
        q = qkv[:, :, 0].transpose(1, 2)  # [B, H, S, Dh]
        k = qkv[:, :, 1].transpose(1, 2)
        v = qkv[:, :, 2].transpose(1, 2)

        # Additive float mask avoids nested-tensor issues and exports cleanly to ONNX.
        attn_bias = torch.zeros((bsz, 1, 1, seq_len), device=x.device, dtype=q.dtype)
        attn_bias = attn_bias.masked_fill(~valid_mask[:, None, None, :], -1e4)

        scores = torch.matmul(q, k.transpose(-2, -1)) * self.scale + attn_bias
        weights = torch.softmax(scores.float(), dim=-1).to(q.dtype)
        ctx = torch.matmul(weights, v).transpose(1, 2).contiguous().view(bsz, seq_len, self.d_model)

        x = x + self.out_proj(ctx)
        x = x + self.ff2(F.gelu(self.ff1(self.norm2(x))))
        return x


class _CrossAttentionBlock(nn.Module):
    """Single-query cross-attention from `self_emb` to `[self_emb, entities, group]`."""

    def __init__(self, d_model: int, n_heads: int) -> None:
        super().__init__()
        self.d_model = d_model
        self.n_heads = n_heads
        self.head_dim = d_model // n_heads
        self.scale = 1.0 / math.sqrt(self.head_dim)

        self.norm_q = nn.LayerNorm(d_model)
        self.norm_kv = nn.LayerNorm(d_model)
        self.q_proj = nn.Linear(d_model, d_model)
        self.kv_proj = nn.Linear(d_model, 2 * d_model)
        self.out_proj = nn.Linear(d_model, d_model)
        self.out_norm = nn.LayerNorm(d_model)

    def forward(self, query: Tensor, kv: Tensor, valid_mask: Tensor) -> Tensor:
        """Attend `query: [B, 1, D]` over `kv: [B, S, D]` with `valid_mask: bool[B, S]`."""
        bsz, seq_len, _ = kv.shape
        q = (
            self.q_proj(self.norm_q(query))
            .view(bsz, 1, self.n_heads, self.head_dim)
            .transpose(1, 2)
        )  # [B, H, 1, Dh]
        kv_proj = self.kv_proj(self.norm_kv(kv)).view(bsz, seq_len, 2, self.n_heads, self.head_dim)
        k = kv_proj[:, :, 0].transpose(1, 2)
        v = kv_proj[:, :, 1].transpose(1, 2)

        attn_bias = torch.zeros((bsz, 1, 1, seq_len), device=kv.device, dtype=q.dtype)
        attn_bias = attn_bias.masked_fill(~valid_mask[:, None, None, :], -1e4)

        scores = torch.matmul(q, k.transpose(-2, -1)) * self.scale + attn_bias
        weights = torch.softmax(scores.float(), dim=-1).to(q.dtype)
        ctx = torch.matmul(weights, v).transpose(1, 2).contiguous().view(bsz, self.d_model)
        return self.out_norm(query.squeeze(1) + self.out_proj(ctx))


class TacticalPolicyNet(nn.Module):
    """~0.9M-parameter Entity-Attention + GRU Actor-Critic for Phase 1 melee combat."""

    def __init__(self, config: ModelConfig | None = None) -> None:
        super().__init__()
        self.config = config or ModelConfig()
        c = self.config

        # Encoders
        self.self_encoder = nn.Sequential(
            nn.Linear(c.self_dim, 256),
            nn.LayerNorm(256),
            nn.GELU(),
            nn.Linear(256, c.d_model),
            nn.LayerNorm(c.d_model),
            nn.GELU(),
        )
        self.entity_encoder = nn.Sequential(
            nn.Linear(c.entity_dim, c.d_model),
            nn.LayerNorm(c.d_model),
            nn.GELU(),
        )
        self.entity_layers = nn.ModuleList(
            [_AttentionBlock(c.d_model, c.n_heads, c.d_ff) for _ in range(c.n_entity_layers)]
        )
        self.entity_out_norm = nn.LayerNorm(c.d_model)

        self.group_encoder = nn.Sequential(
            nn.Linear(c.group_dim, c.d_model),
            nn.LayerNorm(c.d_model),
            nn.GELU(),
        )
        self.cross_attn = _CrossAttentionBlock(c.d_model, c.n_heads)

        # Recurrent core
        self.gru = nn.GRU(
            input_size=c.d_model * 2,
            hidden_size=c.gru_hidden,
            num_layers=1,
            batch_first=True,
        )

        # Actor heads
        self.locomotion_mode_head = nn.Linear(c.gru_hidden, LOCOMOTION_MODE_DIM)
        self.steer_mean_head = nn.Linear(c.gru_hidden, STEER_DIM)
        self.steer_log_std = nn.Parameter(
            torch.full((STEER_DIM,), math.log(c.init_steer_std), dtype=torch.float32)
        )

        # Target pointer: [NoChange, ClearTarget] + dot(proj(h), [group_tokens, entity_tokens])
        self.target_fixed_head = nn.Linear(c.gru_hidden, 2)
        self.target_query_proj = nn.Linear(c.gru_hidden, c.d_model)
        self.target_entity_key = nn.Linear(c.d_model, c.d_model)
        self.target_group_key = nn.Linear(c.d_model, c.d_model)
        self._ptr_scale = 1.0 / math.sqrt(c.d_model)

        self.auto_attack_head = nn.Linear(c.gru_hidden, AUTO_ATTACK_DIM)
        self.ability_head = nn.Linear(c.gru_hidden, ABILITY_DIM)
        self.posture_head = nn.Linear(c.gru_hidden, POSTURE_DIM)

        # Value head
        self.value_head = nn.Sequential(
            nn.Linear(c.gru_hidden, 128),
            nn.GELU(),
            nn.Linear(128, 1),
        )

        self._init_weights()

    def _init_weights(self) -> None:
        sqrt2 = math.sqrt(2.0)
        for module in (
            self.self_encoder,
            self.entity_encoder,
            self.entity_layers,
            self.group_encoder,
            self.cross_attn,
            self.target_query_proj,
            self.target_entity_key,
            self.target_group_key,
        ):
            module.apply(lambda m: _orthogonal_init(m, gain=sqrt2))

        for name, param in self.gru.named_parameters():
            if "weight_ih" in name or "weight_hh" in name:
                nn.init.orthogonal_(param, gain=1.0)
            elif "bias" in name:
                nn.init.zeros_(param)

        # Actor heads: gain = 0.01 (spec Section 4)
        for head in (
            self.locomotion_mode_head,
            self.steer_mean_head,
            self.target_fixed_head,
            self.auto_attack_head,
            self.ability_head,
            self.posture_head,
        ):
            _orthogonal_init(head, gain=0.01)

        # Value head: hidden gain = sqrt(2), final linear gain = 1.0
        _orthogonal_init(self.value_head[0], gain=sqrt2)
        _orthogonal_init(self.value_head[2], gain=1.0)

    def parameter_count(self) -> int:
        """Total number of trainable parameters."""
        return sum(p.numel() for p in self.parameters())

    def initial_hidden(
        self,
        batch_size: int,
        device: torch.device | str = "cpu",
        dtype: torch.dtype = torch.float32,
    ) -> Tensor:
        """Create a zeroed initial GRU hidden state of shape `[1, B, gru_hidden]`."""
        return torch.zeros((1, batch_size, self.config.gru_hidden), device=device, dtype=dtype)

    def reset_steer_log_std(self, std: float = DEFAULT_STEER_STD) -> None:
        """Reset `steer_log_std` to a fixed exploration value before Stage 3 PPO."""
        clamped = max(MIN_STEER_LOG_STD, min(MAX_STEER_LOG_STD, math.log(std)))
        with torch.no_grad():
            self.steer_log_std.fill_(clamped)

    def _encode_spatial(
        self,
        self_vec: Tensor,
        entities: Tensor,
        entity_mask: Tensor,
        group: Tensor,
        group_mask: Tensor,
    ) -> tuple[Tensor, Tensor, Tensor]:
        """Encode `[N, ...]` frames into `(gru_input, entity_tokens, group_tokens)`."""
        bsz = self_vec.shape[0]
        self_emb = self.self_encoder(self_vec)  # [N, 128]
        ent_emb = self.entity_encoder(entities)  # [N, 24, 128]
        grp_emb = self.group_encoder(group)  # [N, 6, 128]

        # Prepend self_emb as an always-valid anchor so attention never sees all-masked rows.
        ones_valid = torch.ones((bsz, 1), device=self_vec.device, dtype=torch.bool)
        ent_tokens = torch.cat([self_emb.unsqueeze(1), ent_emb], dim=1)  # [N, 25, 128]
        ent_valid = torch.cat([ones_valid, entity_mask], dim=1)  # [N, 25]
        for layer in self.entity_layers:
            ent_tokens = layer(ent_tokens, ent_valid)
        ent_encoded = self.entity_out_norm(ent_tokens[:, 1:, :])  # [N, 24, 128]

        # Zero out padded entity/group embeddings cleanly
        ent_encoded = ent_encoded * entity_mask.unsqueeze(-1).to(ent_encoded.dtype)
        grp_encoded = grp_emb * group_mask.unsqueeze(-1).to(grp_emb.dtype)

        # CrossAttention(Q=self_emb, K/V=[self_emb, entities, group])
        kv = torch.cat([self_emb.unsqueeze(1), ent_encoded, grp_encoded], dim=1)  # [N, 31, 128]
        kv_valid = torch.cat([ones_valid, entity_mask, group_mask], dim=1)  # [N, 31]
        ctx = self.cross_attn(self_emb.unsqueeze(1), kv, kv_valid)  # [N, 128]

        gru_in = torch.cat([self_emb, ctx], dim=-1)  # [N, 256]
        return gru_in, ent_encoded, grp_encoded

    def _compute_heads(self, h: Tensor, ent_tokens: Tensor, grp_tokens: Tensor) -> PolicyOutputs:
        """Compute actor heads and critic value from GRU output `h: [N, 256]`."""
        loco_logits = self.locomotion_mode_head(h)
        steer_mean = torch.tanh(self.steer_mean_head(h))
        clamped_log_std = torch.clamp(self.steer_log_std, MIN_STEER_LOG_STD, MAX_STEER_LOG_STD)
        steer_log_std = clamped_log_std.unsqueeze(0).expand(h.shape[0], -1)

        # Target pointer: [NoChange, ClearTarget, Assist_0..5, Entity_0..23]
        fixed_logits = self.target_fixed_head(h)  # [N, 2]
        query = self.target_query_proj(h).unsqueeze(1)  # [N, 1, 128]
        grp_keys = self.target_group_key(grp_tokens)  # [N, 6, 128]
        ent_keys = self.target_entity_key(ent_tokens)  # [N, 24, 128]
        assist_logits = torch.bmm(query, grp_keys.transpose(1, 2)).squeeze(1) * self._ptr_scale
        entity_logits = torch.bmm(query, ent_keys.transpose(1, 2)).squeeze(1) * self._ptr_scale
        target_logits = torch.cat([fixed_logits, assist_logits, entity_logits], dim=-1)

        auto_attack_logits = self.auto_attack_head(h)
        ability_logits = self.ability_head(h)
        posture_logits = self.posture_head(h)
        value = self.value_head(h).squeeze(-1)

        return PolicyOutputs(
            locomotion_logits=loco_logits,
            steer_mean=steer_mean,
            steer_log_std=steer_log_std,
            target_logits=target_logits,
            auto_attack_logits=auto_attack_logits,
            ability_logits=ability_logits,
            posture_logits=posture_logits,
            value=value,
        )

    def forward_step(
        self,
        self_vec: Tensor,
        entities: Tensor,
        entity_mask: Tensor,
        group: Tensor,
        group_mask: Tensor,
        h_in: Tensor,
    ) -> tuple[PolicyOutputs, Tensor]:
        """Single-step forward pass for live inference and stateless-step ONNX export.

        Args:
            self_vec: `[B, D_self]`
            entities: `[B, 24, D_ent]`
            entity_mask: `bool[B, 24]`
            group: `[B, 6, D_grp]`
            group_mask: `bool[B, 6]`
            h_in: `[1, B, 256]`

        Returns:
            `(PolicyOutputs, h_out)` where `h_out` has shape `[1, B, 256]`.
        """
        gru_in, ent_tokens, grp_tokens = self._encode_spatial(
            self_vec, entities, entity_mask, group, group_mask
        )
        gru_out, h_out = self.gru(gru_in.unsqueeze(1), h_in.to(gru_in.dtype))
        h = gru_out.squeeze(1)
        outputs = self._compute_heads(h, ent_tokens, grp_tokens)
        return outputs, h_out

    def forward_sequence(
        self,
        self_vec: Tensor,
        entities: Tensor,
        entity_mask: Tensor,
        group: Tensor,
        group_mask: Tensor,
        h_start: Tensor,
        recurrent_reset: Tensor | None = None,
    ) -> tuple[PolicyOutputs, Tensor]:
        """Sequence forward `[B, T, ...]` resetting GRU state internally on `recurrent_reset`."""
        bsz, seq_len = self_vec.shape[0], self_vec.shape[1]
        flat = bsz * seq_len

        gru_in_flat, ent_flat, grp_flat = self._encode_spatial(
            self_vec.reshape(flat, -1),
            entities.reshape(flat, self.config.max_nearby_actors, -1),
            entity_mask.reshape(flat, self.config.max_nearby_actors),
            group.reshape(flat, self.config.max_group_members, -1),
            group_mask.reshape(flat, self.config.max_group_members),
        )
        gru_in = gru_in_flat.view(bsz, seq_len, -1)

        h = h_start.to(gru_in.dtype)
        if recurrent_reset is None or not bool(recurrent_reset.any().item()):
            gru_out, h_out = self.gru(gru_in, h)
        else:
            # Split along time at any reset tick so contiguous spans keep fused cuDNN GRU.
            reset_steps = (
                torch.nonzero(recurrent_reset.any(dim=0), as_tuple=False).flatten().tolist()
            )
            chunks: list[Tensor] = []
            cursor = 0
            for t in reset_steps:
                if t > cursor:
                    seg_out, h = self.gru(gru_in[:, cursor:t, :], h)
                    chunks.append(seg_out)
                keep = (~recurrent_reset[:, t]).to(h.dtype).view(1, bsz, 1)
                h = h * keep
                step_out, h = self.gru(gru_in[:, t : t + 1, :], h)
                chunks.append(step_out)
                cursor = t + 1
            if cursor < seq_len:
                seg_out, h = self.gru(gru_in[:, cursor:seq_len, :], h)
                chunks.append(seg_out)
            gru_out = torch.cat(chunks, dim=1)
            h_out = h

        heads_flat = self._compute_heads(gru_out.reshape(flat, -1), ent_flat, grp_flat)
        outputs = PolicyOutputs(
            locomotion_logits=heads_flat.locomotion_logits.view(bsz, seq_len, LOCOMOTION_MODE_DIM),
            steer_mean=heads_flat.steer_mean.view(bsz, seq_len, STEER_DIM),
            steer_log_std=heads_flat.steer_log_std.view(bsz, seq_len, STEER_DIM),
            target_logits=heads_flat.target_logits.view(bsz, seq_len, -1),
            auto_attack_logits=heads_flat.auto_attack_logits.view(bsz, seq_len, AUTO_ATTACK_DIM),
            ability_logits=heads_flat.ability_logits.view(bsz, seq_len, ABILITY_DIM),
            posture_logits=heads_flat.posture_logits.view(bsz, seq_len, POSTURE_DIM),
            value=heads_flat.value.view(bsz, seq_len),
        )
        return outputs, h_out

    def forward(
        self,
        self_vec: Tensor,
        entities: Tensor,
        entity_mask: Tensor,
        group: Tensor,
        group_mask: Tensor,
        h_in: Tensor,
    ) -> tuple[Tensor, Tensor, Tensor, Tensor, Tensor, Tensor, Tensor, Tensor, Tensor]:
        """Tuple-returning single-step forward pass for clean `torch.onnx.export`."""
        out, h_out = self.forward_step(self_vec, entities, entity_mask, group, group_mask, h_in)
        return (
            out.locomotion_logits,
            out.steer_mean,
            out.steer_log_std,
            out.target_logits,
            out.auto_attack_logits,
            out.ability_logits,
            out.posture_logits,
            out.value,
            h_out,
        )


def masked_logits(logits: Tensor, mask: Tensor) -> Tensor:
    """Apply boolean validity mask in FP32 so masked softmax never yields NaN in BF16."""
    return logits.float().masked_fill(~mask, MASK_NEG_INF)


def unpack_policy_checkpoint_metadata(
    payload: Any,
) -> tuple[dict[str, Tensor], int | None, FeaturizerConfig | None]:
    """Extract `(state_dict, policy_version, featurizer_config)` from a `weights_only=True` file."""
    if not isinstance(payload, dict):
        raise ValueError(f"Expected checkpoint dict, got {type(payload).__name__}")
    if "state_dict" in payload and isinstance(payload["state_dict"], dict):
        raw_ver = payload.get("policy_version")
        if raw_ver is not None and (
            not isinstance(raw_ver, int) or isinstance(raw_ver, bool) or raw_ver < 0
        ):
            raise ValueError(f"Invalid checkpoint policy_version: {raw_ver!r}")
        raw_fcfg = payload.get("featurizer_config")
        fcfg = None if raw_fcfg is None else FeaturizerConfig.from_dict(raw_fcfg)
        return payload["state_dict"], raw_ver, fcfg
    return payload, None, None


def unpack_policy_checkpoint(payload: Any) -> tuple[dict[str, Tensor], int | None]:
    """Extract `(state_dict, policy_version)` from a `weights_only=True` checkpoint payload.

    Accepts either a versioned envelope `{"policy_version": int, "state_dict": dict}` or a bare
    `state_dict` mapping parameter names to tensors.
    """
    sd, ver, _ = unpack_policy_checkpoint_metadata(payload)
    return sd, ver


def validate_policy_state_dict(model: TacticalPolicyNet, state_dict: Any) -> dict[str, Tensor]:
    """Validate parameter names, shapes, and finiteness before mutating `model`.

    Returns a cloned CPU `state_dict` only when every tensor matches `model.state_dict()`
    and contains strictly finite values, preventing partial `load_state_dict` corruption.
    """
    if not isinstance(state_dict, dict):
        raise ValueError(f"Expected state_dict mapping, got {type(state_dict).__name__}")
    expected = model.state_dict()
    expected_keys = set(expected.keys())
    actual_keys = set(state_dict.keys())
    if actual_keys != expected_keys:
        missing = sorted(expected_keys - actual_keys)
        unexpected = sorted(actual_keys - expected_keys)
        raise ValueError(
            f"State dict key mismatch (missing={missing[:5]}, unexpected={unexpected[:5]})"
        )

    validated: dict[str, Tensor] = {}
    for name, ref in expected.items():
        tensor = state_dict[name]
        if not isinstance(tensor, Tensor):
            raise ValueError(f"Parameter {name!r} is not a Tensor ({type(tensor).__name__})")
        if tensor.shape != ref.shape:
            raise ValueError(
                f"Parameter {name!r} shape mismatch: got {tuple(tensor.shape)}, "
                f"expected {tuple(ref.shape)}"
            )
        if tensor.dtype.is_floating_point and not bool(torch.isfinite(tensor).all().item()):
            raise ValueError(f"Parameter {name!r} contains non-finite values (NaN or Inf)")
        validated[name] = tensor.detach().cpu().clone()
    return validated


def save_policy_weights(
    model: TacticalPolicyNet,
    path: Path | str,
    *,
    policy_version: int | None = None,
    featurizer_config: FeaturizerConfig | None = None,
    replace_retries: int = 20,
    replace_retry_delay_s: float = 0.02,
) -> None:
    """Atomically save `state_dict` (+ optional `policy_version`/`featurizer_config`).

    Writes to a sibling temporary file, fsyncs, and renames via `os.replace` (retrying briefly
    on Windows `PermissionError` while a watching server has the file open) so a watching
    inference server never observes a half-written file. Always loadable with `weights_only=True`.
    """
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    cpu_sd = {k: v.detach().cpu() for k, v in model.state_dict().items()}
    if policy_version is not None and policy_version < 0:
        raise ValueError(f"policy_version must be non-negative, got {policy_version}")
    fcfg = featurizer_config or DEFAULT_FEATURIZER_CONFIG
    payload: Any = {
        "policy_version": None if policy_version is None else int(policy_version),
        "featurizer_config": fcfg.to_dict(),
        "state_dict": cpu_sd,
    }

    fd, tmp_name = tempfile.mkstemp(
        dir=str(target.parent), prefix=f".{target.name}.", suffix=".tmp"
    )
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as f:
            torch.save(payload, f)
            f.flush()
            os.fsync(f.fileno())
        attempts = max(1, int(replace_retries))
        base_delay = max(0.0, float(replace_retry_delay_s))
        for attempt in range(attempts):
            try:
                os.replace(tmp_path, target)
                break
            except PermissionError:
                if attempt + 1 >= attempts:
                    raise
                if base_delay > 0.0:
                    time.sleep(min(0.1, base_delay * (attempt + 1)))
    except Exception:
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)
        raise


def load_policy_weights(
    model: TacticalPolicyNet,
    path: Path | str,
    *,
    map_location: torch.device | str = "cpu",
    featurizer_config: FeaturizerConfig | None = None,
) -> TacticalPolicyNet:
    """Safely load and validate a versioned checkpoint using `weights_only=True`."""
    raw = torch.load(Path(path), map_location=map_location, weights_only=True)
    state_dict, _, file_fcfg = unpack_policy_checkpoint_metadata(raw)
    if file_fcfg is None:
        raise ValueError(
            f"Checkpoint {path} is missing featurizer_config metadata; "
            f"featurizer_version={FEATURIZER_VERSION} is required."
        )
    if featurizer_config is not None and file_fcfg != featurizer_config:
        raise ValueError(
            f"Checkpoint {path} featurizer_config does not match requested featurizer_config"
        )
    validated = validate_policy_state_dict(model, state_dict)
    model.load_state_dict(validated)
    return model
