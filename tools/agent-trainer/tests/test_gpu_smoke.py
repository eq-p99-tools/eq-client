"""Bootstrap tests for contract constants and Blackwell (sm_120) BF16 GPU execution."""

from __future__ import annotations

import pytest
import torch

from eq_agent_trainer import (
    ABILITY_SLOTS,
    ACTOR_KINDS,
    COMBAT_ROLES,
    CON_COLOR_SLOTS,
    EQTRAJ_MAGIC,
    GOAL_DIRECTIVE_KINDS,
    HOSTILITY_KINDS,
    LOCOMOTION_MODES,
    MAX_GROUP_MEMBERS,
    MAX_IPC_FRAME_BYTES,
    MAX_NEARBY_ACTORS,
    OBS_SCHEMA_VERSION,
    POSTURE_KINDS,
    PROTOCOL_VERSION,
    TURN_RATE_HEADING_UNITS_PER_SEC,
)
from eq_agent_trainer.gpu_smoke import run_gpu_smoke


def test_contract_constants() -> None:
    """Verify Phase 1 wire/schema constants match docs/agent-architecture-spec.md."""
    assert PROTOCOL_VERSION == 1
    assert OBS_SCHEMA_VERSION == 1
    assert EQTRAJ_MAGIC == b"EQTRJ001"
    assert len(EQTRAJ_MAGIC) == 8
    assert MAX_NEARBY_ACTORS == 24
    assert MAX_GROUP_MEMBERS == 6
    assert MAX_IPC_FRAME_BYTES == 4_194_304
    assert TURN_RATE_HEADING_UNITS_PER_SEC == 240.0

    assert len(ABILITY_SLOTS) == 12
    assert len(set(ABILITY_SLOTS)) == 12
    assert len(CON_COLOR_SLOTS) == 8
    assert len(POSTURE_KINDS) == 5
    assert len(ACTOR_KINDS) == 4
    assert len(HOSTILITY_KINDS) == 4
    assert len(COMBAT_ROLES) == 3
    assert len(GOAL_DIRECTIVE_KINDS) == 7
    assert LOCOMOTION_MODES == ("Idle", "Steer", "StickTarget", "NavigateToGoal")


@pytest.mark.gpu
def test_gpu_bf16_smoke() -> None:
    """Verify CUDA BF16 matmul and Transformer+GRU execution when a CUDA GPU is present."""
    if not torch.cuda.is_available():
        pytest.skip("CUDA GPU not available on this host")

    report = run_gpu_smoke(require_blackwell=False)
    assert report.cuda_available is True
    assert report.bf16_supported is True
    assert report.matmul_ok is True
    assert report.transformer_gru_ok is True
    assert report.compute_capability is not None
    assert report.cuda_version is not None
    assert report.peak_memory_mb > 0.0


def test_gpu_smoke_raises_without_cuda(monkeypatch: pytest.MonkeyPatch) -> None:
    """Verify run_gpu_smoke fails fast when CUDA is unavailable."""
    monkeypatch.setattr(torch.cuda, "is_available", lambda: False)
    with pytest.raises(RuntimeError, match="CUDA is not available"):
        run_gpu_smoke()


def test_gpu_smoke_rejects_non_blackwell_when_required(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Verify --require-blackwell rejects pre-sm_120 GPUs."""
    monkeypatch.setattr(torch.cuda, "is_available", lambda: True)
    monkeypatch.setattr(torch.cuda, "get_device_name", lambda _dev: "Mock Ada GPU")
    monkeypatch.setattr(torch.cuda, "get_device_capability", lambda _dev: (8, 9))
    monkeypatch.setattr(torch.cuda, "is_bf16_supported", lambda: True)

    with pytest.raises(RuntimeError, match="Expected Blackwell GPU"):
        run_gpu_smoke(require_blackwell=True)
