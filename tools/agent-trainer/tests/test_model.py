"""Unit tests for the ~0.9M Entity-Attention + GRU Actor-Critic model."""

from __future__ import annotations

import math
from pathlib import Path

import pytest
import torch

from eq_agent_trainer.constants import MAX_GROUP_MEMBERS, MAX_NEARBY_ACTORS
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
)
from eq_agent_trainer.model import (
    DEFAULT_STEER_STD,
    MAX_STEER_LOG_STD,
    MIN_STEER_LOG_STD,
    ModelConfig,
    TacticalPolicyNet,
    load_policy_weights,
    masked_logits,
    save_policy_weights,
)


def _random_inputs(
    batch_size: int,
    seq_len: int | None = None,
    *,
    all_empty: bool = False,
    device: str = "cpu",
) -> tuple[torch.Tensor, torch.Tensor, torch.Tensor, torch.Tensor, torch.Tensor]:
    shape_prefix = (batch_size,) if seq_len is None else (batch_size, seq_len)
    self_vec = torch.randn((*shape_prefix, SELF_DIM), device=device)
    entities = torch.randn((*shape_prefix, MAX_NEARBY_ACTORS, ENTITY_DIM), device=device)
    group = torch.randn((*shape_prefix, MAX_GROUP_MEMBERS, GROUP_DIM), device=device)
    if all_empty:
        entity_mask = torch.zeros(
            (*shape_prefix, MAX_NEARBY_ACTORS), dtype=torch.bool, device=device
        )
        group_mask = torch.zeros(
            (*shape_prefix, MAX_GROUP_MEMBERS), dtype=torch.bool, device=device
        )
    else:
        entity_mask = torch.rand((*shape_prefix, MAX_NEARBY_ACTORS), device=device) > 0.4
        group_mask = torch.rand((*shape_prefix, MAX_GROUP_MEMBERS), device=device) > 0.5
    return self_vec, entities, entity_mask, group, group_mask


def test_parameter_budget_is_approx_900k() -> None:
    """Verify the model parameter count sits cleanly in the ~0.9M spec budget."""
    model = TacticalPolicyNet()
    n_params = model.parameter_count()
    assert 750_000 <= n_params <= 1_100_000, f"Unexpected parameter count: {n_params:,}"


def test_forward_step_shapes_and_zero_nans_even_when_all_entities_and_group_empty() -> None:
    """Single-step forward produces exact head shapes and finite outputs even with empty masks."""
    model = TacticalPolicyNet().eval()
    for all_empty in (False, True):
        self_vec, entities, entity_mask, group, group_mask = _random_inputs(4, all_empty=all_empty)
        h0 = model.initial_hidden(4)
        out, h1 = model.forward_step(self_vec, entities, entity_mask, group, group_mask, h0)

        assert out.locomotion_logits.shape == (4, LOCOMOTION_MODE_DIM)
        assert out.steer_mean.shape == (4, STEER_DIM)
        assert out.steer_log_std.shape == (4, STEER_DIM)
        assert out.target_logits.shape == (4, TARGET_PTR_DIM)
        assert out.auto_attack_logits.shape == (4, AUTO_ATTACK_DIM)
        assert out.ability_logits.shape == (4, ABILITY_DIM)
        assert out.posture_logits.shape == (4, POSTURE_DIM)
        assert out.value.shape == (4,)
        assert h1.shape == (1, 4, 256)

        assert torch.all(out.steer_mean >= -1.0) and torch.all(out.steer_mean <= 1.0)
        for t in (
            out.locomotion_logits,
            out.steer_mean,
            out.steer_log_std,
            out.target_logits,
            out.auto_attack_logits,
            out.ability_logits,
            out.posture_logits,
            out.value,
            h1,
        ):
            assert torch.isfinite(t).all()


def test_forward_sequence_matches_step_by_step_with_recurrent_resets() -> None:
    """`forward_sequence` with mid-chunk `recurrent_reset` matches exact step-by-step rollout."""
    torch.manual_seed(7)
    model = TacticalPolicyNet().eval()
    bsz, seq_len = 3, 10
    self_vec, entities, entity_mask, group, group_mask = _random_inputs(bsz, seq_len)
    h_start = torch.randn(1, bsz, 256)
    recurrent_reset = torch.zeros((bsz, seq_len), dtype=torch.bool)
    recurrent_reset[0, 3] = True
    recurrent_reset[1, 7] = True
    recurrent_reset[2, 0] = True

    with torch.no_grad():
        seq_out, seq_h = model.forward_sequence(
            self_vec, entities, entity_mask, group, group_mask, h_start, recurrent_reset
        )

        # Reference step-by-step execution
        h = h_start.clone()
        step_values: list[torch.Tensor] = []
        step_targets: list[torch.Tensor] = []
        for t in range(seq_len):
            keep = (~recurrent_reset[:, t]).float().view(1, bsz, 1)
            h = h * keep
            out_t, h = model.forward_step(
                self_vec[:, t],
                entities[:, t],
                entity_mask[:, t],
                group[:, t],
                group_mask[:, t],
                h,
            )
            step_values.append(out_t.value)
            step_targets.append(out_t.target_logits)

        ref_values = torch.stack(step_values, dim=1)
        ref_targets = torch.stack(step_targets, dim=1)

    torch.testing.assert_close(seq_out.value, ref_values, rtol=1e-5, atol=1e-5)
    torch.testing.assert_close(seq_out.target_logits, ref_targets, rtol=1e-5, atol=1e-5)
    torch.testing.assert_close(seq_h, h, rtol=1e-5, atol=1e-5)


def test_steer_log_std_init_clamping_and_safe_checkpoint_roundtrip(tmp_path: Path) -> None:
    """Verify `steer_log_std` defaults to `log(0.25)`, clamps, and loads `weights_only=True`."""
    model = TacticalPolicyNet()
    assert model.steer_log_std.detach().tolist() == pytest.approx(
        [math.log(DEFAULT_STEER_STD)] * 3, rel=1e-5
    )

    with torch.no_grad():
        model.steer_log_std.fill_(10.0)
    self_vec, entities, entity_mask, group, group_mask = _random_inputs(2)
    out, _ = model.forward_step(
        self_vec, entities, entity_mask, group, group_mask, model.initial_hidden(2)
    )
    assert float(out.steer_log_std.max().item()) == pytest.approx(MAX_STEER_LOG_STD)

    with torch.no_grad():
        model.steer_log_std.fill_(-10.0)
    out_low, _ = model.forward_step(
        self_vec, entities, entity_mask, group, group_mask, model.initial_hidden(2)
    )
    assert float(out_low.steer_log_std.min().item()) == pytest.approx(MIN_STEER_LOG_STD)

    model.reset_steer_log_std(0.25)
    ckpt = tmp_path / "model_best.pt"
    cfg = tmp_path / "config.json"
    save_policy_weights(model, ckpt)
    model.config.save_json(cfg)

    reloaded_cfg = ModelConfig.load_json(cfg)
    reloaded = load_policy_weights(TacticalPolicyNet(reloaded_cfg), ckpt)
    for p1, p2 in zip(model.parameters(), reloaded.parameters(), strict=True):
        torch.testing.assert_close(p1, p2)


def test_save_policy_weights_retries_windows_permission_error_and_cleans_tmp(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """`save_policy_weights` retries transient `PermissionError` on replace and cleans `.tmp`."""
    import os

    model = TacticalPolicyNet()
    ckpt = tmp_path / "watched.pt"
    real_replace = os.replace
    calls = {"n": 0}

    def _flaky_replace(src: Path | str, dst: Path | str) -> None:
        calls["n"] += 1
        if calls["n"] <= 2:
            raise PermissionError("file temporarily locked by reader")
        real_replace(src, dst)

    monkeypatch.setattr(os, "replace", _flaky_replace)
    save_policy_weights(
        model,
        ckpt,
        policy_version=3,
        replace_retries=5,
        replace_retry_delay_s=0.0,
    )
    assert calls["n"] == 3
    assert ckpt.is_file()
    assert list(tmp_path.glob("*.tmp")) == []

    # Exhausted retries still clean up temp file and re-raise PermissionError
    def _always_locked(_src: Path | str, _dst: Path | str) -> None:
        raise PermissionError("permanently locked")

    monkeypatch.setattr(os, "replace", _always_locked)
    with pytest.raises(PermissionError, match="permanently locked"):
        save_policy_weights(
            model,
            ckpt,
            policy_version=4,
            replace_retries=3,
            replace_retry_delay_s=0.0,
        )
    assert list(tmp_path.glob("*.tmp")) == []


def test_masked_logits_prevents_nan_softmax_in_bf16() -> None:
    """Masked softmax in FP32 via `masked_logits` never produces NaN even on BF16 logits."""
    logits = torch.randn(4, 13, dtype=torch.bfloat16)
    mask = torch.zeros(4, 13, dtype=torch.bool)
    mask[:, 0] = True
    probs = torch.softmax(masked_logits(logits, mask), dim=-1)
    assert torch.isfinite(probs).all()
    torch.testing.assert_close(probs[:, 0], torch.ones(4))


@pytest.mark.gpu
def test_model_bf16_cuda_forward_and_backward() -> None:
    """Verify full model forward+backward runs cleanly in BF16 on the Blackwell GPU."""
    if not torch.cuda.is_available():
        pytest.skip("CUDA GPU not available")

    device = "cuda"
    model = TacticalPolicyNet().to(device)
    self_vec, entities, entity_mask, group, group_mask = _random_inputs(16, 8, device=device)
    h0 = model.initial_hidden(16, device=device)
    resets = torch.zeros(16, 8, dtype=torch.bool, device=device)
    resets[0, 4] = True

    with torch.autocast(device_type="cuda", dtype=torch.bfloat16):
        out, hn = model.forward_sequence(
            self_vec, entities, entity_mask, group, group_mask, h0, resets
        )
        loss = (
            out.locomotion_logits.float().pow(2).mean()
            + out.steer_mean.float().pow(2).mean()
            + out.steer_log_std.float().pow(2).mean()
            + out.target_logits.float().pow(2).mean()
            + out.auto_attack_logits.float().pow(2).mean()
            + out.ability_logits.float().pow(2).mean()
            + out.posture_logits.float().pow(2).mean()
            + out.value.float().pow(2).mean()
            + hn.float().pow(2).mean()
        )
    loss.backward()
    torch.cuda.synchronize()
    assert torch.isfinite(loss).item()
    assert all(p.grad is not None and torch.isfinite(p.grad).all() for p in model.parameters())


def test_benchmark_cpu_smoke() -> None:
    """Verify the 4-component benchmark pipeline runs end-to-end and produces finite metrics."""
    from eq_agent_trainer.benchmark import format_markdown_table, run_benchmark

    report = run_benchmark(batch_sizes=(1, 2), warmup=1, iters=3, device_str="cpu")
    assert len(report.results) == 2
    assert report.parameter_count == TacticalPolicyNet().parameter_count()
    for r in report.results:
        assert r.serialization.p50_ms >= 0.0
        assert r.loopback_tcp.p50_ms >= 0.0
        assert r.gpu_forward_only.p50_ms >= 0.0
        assert r.featurize_plus_inference.p50_ms >= 0.0
        assert r.end_to_end.p50_ms >= 0.0
    md = format_markdown_table(report)
    assert "| B |" in md and "| 2 |" in md
