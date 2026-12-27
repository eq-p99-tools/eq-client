"""GPU environment and Blackwell (sm_120) BF16 execution smoke test."""

from __future__ import annotations

import argparse
import json
from dataclasses import asdict, dataclass

import torch
from torch import nn


@dataclass(frozen=True, slots=True)
class GpuSmokeReport:
    """Result of probing the local PyTorch CUDA runtime and BF16 kernels."""

    cuda_available: bool
    torch_version: str
    cuda_version: str | None
    device_name: str | None
    compute_capability: tuple[int, int] | None
    bf16_supported: bool
    matmul_ok: bool
    transformer_gru_ok: bool
    peak_memory_mb: float


def run_gpu_smoke(*, require_blackwell: bool = False) -> GpuSmokeReport:
    """Verify CUDA availability, BF16 autocast matmul, and Transformer+GRU kernels.

    Raises:
        RuntimeError: If CUDA or BF16 is unavailable, Blackwell capability is
            required but missing, or any kernel produces non-finite values.
    """
    torch_version = torch.__version__
    cuda_version = torch.version.cuda

    if not torch.cuda.is_available():
        raise RuntimeError(
            f"CUDA is not available (torch={torch_version}, torch.version.cuda={cuda_version})."
        )

    device = torch.device("cuda", 0)
    device_name = torch.cuda.get_device_name(device)
    capability = torch.cuda.get_device_capability(device)
    bf16_supported = bool(torch.cuda.is_bf16_supported())

    if require_blackwell and capability < (12, 0):
        raise RuntimeError(
            f"Expected Blackwell GPU (sm_120, capability >= (12, 0)), "
            f"found {device_name} with capability {capability}."
        )
    if not bf16_supported:
        raise RuntimeError(f"GPU {device_name} ({capability}) does not report BF16 support.")

    torch.cuda.reset_peak_memory_stats(device)
    torch.manual_seed(0)

    # 1. BF16 matmul check
    a = torch.randn((128, 256), device=device, dtype=torch.bfloat16)
    b = torch.randn((256, 128), device=device, dtype=torch.bfloat16)
    c = a @ b
    torch.cuda.synchronize(device)
    matmul_ok = bool(c.dtype == torch.bfloat16 and torch.isfinite(c).all().item())
    if not matmul_ok:
        raise RuntimeError("BF16 matmul produced non-finite output or unexpected dtype.")

    # 2. Mini Transformer + GRU forward/backward check matching the Tier 1 model ops
    encoder_layer = nn.TransformerEncoderLayer(
        d_model=128,
        nhead=4,
        dim_feedforward=256,
        dropout=0.0,
        batch_first=True,
    ).to(device)
    gru = nn.GRU(input_size=128, hidden_size=256, num_layers=1, batch_first=True).to(device)

    tokens = torch.randn((16, 24, 128), device=device, dtype=torch.float32)
    h0 = torch.zeros((1, 16, 256), device=device, dtype=torch.float32)

    with torch.autocast(device_type="cuda", dtype=torch.bfloat16):
        encoded = encoder_layer(tokens)
        pooled = encoded.mean(dim=1, keepdim=True)
        out, hn = gru(pooled, h0)
        loss = out.float().pow(2).mean() + hn.float().pow(2).mean()

    loss.backward()
    torch.cuda.synchronize(device)

    grads_finite = all(
        p.grad is not None and bool(torch.isfinite(p.grad).all().item())
        for p in (*encoder_layer.parameters(), *gru.parameters())
    )
    transformer_gru_ok = bool(
        torch.isfinite(out).all().item()
        and torch.isfinite(hn).all().item()
        and torch.isfinite(loss).item()
        and grads_finite
    )
    if not transformer_gru_ok:
        raise RuntimeError("BF16 Transformer+GRU forward/backward produced non-finite values.")

    peak_memory_mb = torch.cuda.max_memory_allocated(device) / (1024.0 * 1024.0)
    return GpuSmokeReport(
        cuda_available=True,
        torch_version=torch_version,
        cuda_version=cuda_version,
        device_name=device_name,
        compute_capability=capability,
        bf16_supported=bf16_supported,
        matmul_ok=matmul_ok,
        transformer_gru_ok=transformer_gru_ok,
        peak_memory_mb=round(peak_memory_mb, 2),
    )


def main() -> None:
    """CLI entry point for GPU smoke verification."""
    parser = argparse.ArgumentParser(
        description="Verify CUDA and BF16 execution for eq-agent-trainer."
    )
    parser.add_argument(
        "--require-blackwell",
        action="store_true",
        help="Fail unless the active GPU has compute capability >= (12, 0) (sm_120).",
    )
    args = parser.parse_args()
    report = run_gpu_smoke(require_blackwell=args.require_blackwell)
    print(json.dumps(asdict(report), indent=2))


if __name__ == "__main__":
    main()
